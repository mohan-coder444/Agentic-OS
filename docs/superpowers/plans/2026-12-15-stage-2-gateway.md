# Nexus AI Stage 2: gateway in the Rust core Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Serve RC3's gateway from the Rust core inside the Tauri app, with the four services reachable only on 127.0.0.1 and only with a secret service key, so the 98 recorded RC3 cases replay at 100% through it.

**Architecture:** A `gateway` module in the existing `nexus_desktop` crate (axum server + hyper proxy client + JWT + Redis) is started by the Tauri app on 8005 and also built as a standalone `nexus-gateway` binary for replay. The services gain one key check each. Compose publishes them on loopback and keeps the Node gateway behind a `legacy-gateway` profile.

**Tech Stack:** Rust (axum 0.8, hyper 1, hyper-util, jsonwebtoken, redis, tokio), Node 22 Express 5 services, Python FastAPI Cookbook, Docker Compose, rust-anything 5.3 for replay.

**Spec:** `docs/superpowers/specs/2026-12-15-stage-2-gateway-design.md` (read with its "Decisions from the builder check"); parent `docs/superpowers/specs/2026-12-11-rust-migration-design.md`.

## Global Constraints

- Same HTTP paths, status codes, JSON bodies, cookies and CORS headers as RC3; the frontend does not change.
- Public routes exactly: `GET /api`, `POST /auth/google`, `POST /auth/logout`, `GET /auth/api`, `GET /chat/api`, `GET /agent/api`, `GET /cookbook/api`. `OPTIONS` passes the session check.
- Session rule exactly as `backend/gateway/middleware/requireSession.js`: `sessionId` cookie → HS256 JWT with `JWT_SECRET` → `sid` and `userId` present → Redis `session:<sid>` JSON whose `userId` equals the token's (string compare). Failures: `NOT_AUTHENTICATED` 401; Redis error: `SERVICE_UNAVAILABLE` 503 with message `Session store unavailable`. Error body shape `{"message","code","retryable"}` from `backend/shared/http/errors.mjs`.
- Proxy strips client `expect`, `x-user-id`, `x-from-agent`, `x-role`, `x-nexus-service-key`, then sets `x-user-id` (verified session only) and `x-nexus-service-key`. Prefix `/auth|/chat|/agent|/cookbook` is removed (`/x` → `/x`, `/auth` → `/`). Bodies stream; no gateway body limit.
- CORS: allowlist `http://localhost:5173,http://localhost:4321` (trailing `/` ignored), credentials true, unknown origin → no `Access-Control-Allow-Origin`, no request without `Origin` is refused.
- Service key: header `x-nexus-service-key`, env `NEXUS_SERVICE_KEY`, 32 random bytes base64url (43 chars), constant-time compare, missing or wrong → 403 `FORBIDDEN` RC3 body; `GET /api` of each service stays open.
- Service ports on the host: auth 127.0.0.1:8001, chat 8002, agent 8003, cookbook 8004. Record stack: 127.0.0.1:18101–18104. Never `0.0.0.0`.
- Gateway listen: 127.0.0.1 and ::1 port 8005, both or neither, `SO_EXCLUSIVEADDRUSE`.
- Secrets (`JWT_SECRET`, `REDIS_PASSWORD`, `NEXUS_SERVICE_KEY`) are never printed, logged, committed, embedded or sent to the renderer. The shipped app reads them only from the project folder's `.env` files.
- Attendance and the nine bridge actions do not change. No new renderer privileges.
- Only synthetic records against `nexus_rust_record`. The real `1cortexai` stack is changed only by the owner's own `startServices`; tests never stop or start it.
- Cargo env for every build: `CARGO_BUILD_JOBS=2 CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0`. Node 22 and Python 3.11 as already used.

## Review Focus

1. A request with a forged `x-user-id` or `x-nexus-service-key` from the browser must never reach a service as that user or with that key (Task 2, Task 3).
2. A service reached directly on 127.0.0.1 without the key must refuse every route except `/api` (Task 1).
3. Redis down or slow must give RC3's 503 JSON within a few seconds, never hang the request (Task 2).
4. The app must open its window even when Docker is down or the project folder is unset; the gateway must then answer `/api` and `SERVICE_UNAVAILABLE` elsewhere (Task 4).
5. A running Node gateway container on 8005 must not leave the upgraded app unable to start, and must be retired by `startServices` (Task 4).

---

### Task 1: Service key in the four services and in Compose

**Files:**
- Create: `backend/shared/http/requireServiceKey.mjs`, `backend/shared/http/requireServiceKey.test.mjs`, `backend/services/cookbook/service_key.py`, `backend/services/cookbook/test_service_key.py`, `scripts/ensure-service-key.mjs`
- Modify: `backend/services/{auth,chat,agent}/index.js` (mount the middleware first), `backend/services/agent/controllers/agentController.js` and `backend/services/agent/agents/local.agent.js` and `backend/services/agent/routes/agent.js` (send the key on calls to chat and Cookbook), `backend/services/cookbook/app.py`, `docker-compose.yml`, `docker-compose.record.yml`, `backend/gateway/utils/proxySanitize.js` + its test (legacy gateway strips the client key and adds the configured one), `rust/stage0/record-env.mjs` (read `NEXUS_SERVICE_KEY` from the test root `.env`).

**Interfaces:**
- Produces: `requireServiceKey({ key = process.env.NEXUS_SERVICE_KEY, open = ["GET /api"] })` Express middleware; header name `x-nexus-service-key`; FastAPI middleware `ServiceKeyMiddleware`; `node scripts/ensure-service-key.mjs <rootEnvPath>` that appends `NEXUS_SERVICE_KEY=<43 chars>` if absent and prints only `created` or `present`.
- Consumes: `fail(res, "FORBIDDEN")` from `backend/shared/http/errors.mjs`.

- [ ] **Step 1: Write the failing tests.** `requireServiceKey.test.mjs`: no header → 403 `{"code":"FORBIDDEN"}`; wrong key → 403; right key → next(); `GET /api` without key → next(); key unset in env → every non-`/api` request 403 (fail closed); comparison uses `timingSafeEqual` on equal-length buffers. `test_service_key.py`: the same five cases through FastAPI `TestClient`. `proxySanitize.test.mjs`: a client `x-nexus-service-key` is removed and the configured key is set.
- [ ] **Step 2: Run them** — `node --test backend/shared/http/requireServiceKey.test.mjs backend/gateway/utils/proxySanitize.test.mjs` and `python -m pytest backend/services/cookbook/test_service_key.py` — expect FAIL (missing modules / assertion).
- [ ] **Step 3: Implement** the middleware, the FastAPI middleware, mount them first in each service, send the key on agent → chat and agent → Cookbook calls, update the legacy gateway's sanitize, and write `ensure-service-key.mjs` (random via `crypto.randomBytes(32).toString("base64url")`, file written with the existing line endings, never echo the value).
- [ ] **Step 4: Compose.** In `docker-compose.yml`: each of auth/chat/agent/cookbook gets `environment: - NEXUS_SERVICE_KEY=${NEXUS_SERVICE_KEY:?Run scripts/ensure-service-key.mjs}` and `ports: ["127.0.0.1:800N:800N"]`; the `gateway` service gets `profiles: ["legacy-gateway"]` and `NEXUS_SERVICE_KEY` too. In `docker-compose.record.yml`: `ports: !override ["127.0.0.1:1810N:800N"]` for the four. Run `docker compose config -q` (with a dummy key in a throwaway env file, never the real one) to validate both files.
- [ ] **Step 5: Run the existing service suites** — `npm --prefix backend/services/auth test`, `chat`, `agent`, `npm --prefix backend/gateway test` — all green (update test fixtures that call a service without a key only by adding the key, never by weakening the check).
- [ ] **Step 6: Commit** `feat(services): require a local service key and publish services on loopback only`.

### Task 2: Rust gateway core

**Files:**
- Create: `desktop/src-tauri/src/gateway/{mod.rs,config.rs,session.rs,cors.rs,proxy.rs,errors.rs}`, `desktop/src-tauri/tests/gateway.rs`
- Modify: `desktop/src-tauri/Cargo.toml` (add `hyper = { version = "1", features = ["client","http1"] }`, `hyper-util = { version = "0.1", features = ["client-legacy","http1","tokio"] }`, `http-body-util = "0.1"`, `jsonwebtoken = "9"`, `redis = { version = "0.27", default-features = false, features = ["tokio-comp"] }`; prefer versions already in the lock), `desktop/src-tauri/src/lib.rs`.

**Interfaces:**
- Produces: `pub struct GatewayConfig { jwt_secret: SecretString, redis_url: SecretString, service_key: SecretString, upstreams: Upstreams, allowed_origins: Vec<String> }` with `Debug` that redacts; `pub struct Upstreams { auth, chat, agent, cookbook: Uri }`; `pub struct Gateway` with `pub fn new() -> Self` (unconfigured), `pub fn configure(&self, GatewayConfig)`, `pub fn is_configured(&self) -> bool`, `pub fn router(&self) -> axum::Router`; `pub async fn serve_gateway(gateway: Gateway, port: u16) -> Result<server::Server, server::Error>` reusing Stage 1's both-or-neither bind.
- Consumes: `server::bind_both`-style listener code (factor the Stage 1 bind into a reusable `pub(crate)` function rather than copying it).

- [ ] **Step 1: Write the failing tests** in `tests/gateway.rs`, all over real loopback HTTP with stub upstreams and a stub Redis (a tiny RESP responder, or a real `redis-server` only if present — prefer the stub):
  - `GET /api` → 200 `{"msg":"gateway"}` with `content-type: application/json; charset=utf-8`.
  - unknown path signed out → 401 RC3 body; each of the seven public routes is forwarded without a cookie; `OPTIONS` forwards/answers CORS without a session.
  - valid cookie + matching Redis record → forwarded with `x-user-id` = token userId and the service key; prefix stripped (`/chat/conversations?x=1` → `/conversations?x=1`, `/auth` → `/`).
  - forged client `x-user-id`, `x-from-agent`, `x-role`, `x-nexus-service-key`, `expect` never reach the upstream.
  - bad signature, `alg: none`, HS512, missing `sid`, missing `userId`, Redis miss, Redis `userId` mismatch → 401; Redis down → 503 `SERVICE_UNAVAILABLE` "Session store unavailable" within 4 s.
  - CORS: allowed origin echoed with credentials; unknown origin → no ACAO header and the request still proceeds; preflight returns 204 with RC3's methods list `GET,HEAD,PUT,PATCH,POST,DELETE` and echoed request headers.
  - upstream response status, headers (incl. `set-cookie`, `content-type`) and body pass through unchanged; a 10 MB streaming request body reaches the upstream intact.
  - unconfigured gateway: `/api` → 200, every other route → 503 `SERVICE_UNAVAILABLE`.
  - upstream unreachable (connection refused) → 503 `SERVICE_UNAVAILABLE` RC3 JSON body. Upstream reset/timeout → 504 with an empty `text/plain` body and header `X-Timeout-Reason: express-http-proxy reset the request.` (RC3 `express-http-proxy` 2.1.2 `handleProxyErrors.js`). Deliberate deviation for refused: RC3 passed it to Express's default handler (an HTML 500 page); no recorded case covers it, and the JSON shape is what the frontend's error handling reads.
- [ ] **Step 2: Run** `cargo test --test gateway` — expect FAIL (missing module).
- [ ] **Step 3: Implement** the module. Keep `requireSession` logic in `session.rs`, header strip/inject in `proxy.rs`, the RC3 error bodies in `errors.rs`. Redis: one multiplexed connection, 3 s connect and command timeouts, reconnect on error. Never log tokens, cookies or secrets.
- [ ] **Step 4: Run** `cargo test --test gateway`, then `cargo test --locked`, `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings` — all green.
- [ ] **Step 5: Commit** `feat(gateway): serve RC3's gateway from the Rust core`.

### Task 3: Standalone gateway binary and 98/98 replay

**Files:**
- Create: `desktop/src-tauri/src/bin/nexus-gateway.rs`, `rust/stage2/start-rust-gateway.mjs`, `rust/stage2/RESULTS.md`
- Modify: `desktop/src-tauri/Cargo.toml` (`[[bin]] name = "nexus-gateway"`), `rust/stage0/start-rc3.mjs` only if a shared helper must be exported (no behavior change).

**Interfaces:**
- Produces: `nexus-gateway --port <p> --env-file <gateway .env> --root-env <root .env> --redis <host:port> --auth <url> --chat <url> --agent <url> --cookbook <url>`; it reads `JWT_SECRET` from `--env-file`, `REDIS_PASSWORD` and `NEXUS_SERVICE_KEY` from `--root-env`, prints only `ready` on stdout when listening.
- `start-rust-gateway.mjs`: same as `start-rc3.mjs` (model stub, `nexus-record` stack up with the record override, wait, write sessions, 18005 proxy) except the Node gateway is not started (profile off) and `nexus-gateway` listens on 18006 against 127.0.0.1:18101–18104 and Redis 16379.

- [ ] **Step 1:** Prebuild images (`node rust/stage0/prebuild.mjs`), set `$env:RUST_ANYTHING_COMMAND_TIMEOUT="300"`, and replay the ORIGINAL first with the new services and Node gateway to confirm the key change kept RC3 behavior: `rust-anything app replay .` → expect 98/98. (If not 98/98, stop and fix Task 1.)
- [ ] **Step 2:** Replay through the Rust gateway: `rust-anything app replay . --build "node rust/stage2/start-rust-gateway.mjs"` → expect 98/98. Fix mismatches in the gateway only; never edit the recording or add normalizers. Run it a second time → 98/98.
- [ ] **Step 3:** `node rust/stage0/reset-test-db.mjs` after each replay; `node rust/stage0/secret-scan.mjs` → `18+ secrets checked, 0 matches`.
- [ ] **Step 4:** Write `rust/stage2/RESULTS.md` (both replays with times, any mismatches found and how fixed, secret scan). Commit `test(gateway): replay RC3 at 100% through the Rust gateway`.

### Task 4: Run the gateway inside the Tauri app

**Files:**
- Modify: `desktop/src-tauri/src/main.rs`, `desktop/src-tauri/src/window.rs`, `desktop/src-tauri/src/services.rs`, `desktop/src-tauri/tests/services.rs`, `frontend/scripts/smoke-tauri.mjs`.

**Interfaces:**
- Consumes: Task 2 `Gateway`, `serve_gateway`, `GatewayConfig`.
- Produces: `fn load_gateway_config(project_folder: &Path) -> Result<GatewayConfig, ConfigError>` (reads the two `.env` files; upstreams `127.0.0.1:8001–8004`); `Health::services()` replacing `Health::gateway()` for `status()`.

- [ ] **Step 1: Write the failing tests** in `tests/services.rs`: `status()` with stub services → `reachable` true and detail `Gateway is running.` only when all four `/api` answer 200; one down → false and detail `The <name> service is not running.` (names auth, chat, agent, cookbook, first down in that order); `start_services` runs `docker compose rm -sf gateway` then `docker compose up -d` in the folder (fake docker records both), and calls `ensure-service-key` first; config loader errors name files and variables only.
- [ ] **Step 2: Run** `cargo test --test services` — expect FAIL.
- [ ] **Step 3: Implement.** `main.rs` binds the UI server and the gateway (both before any window; a 8005 conflict shows "The Docker gateway is still running on port 8005. Stop it with `docker compose rm -sf gateway` in the project folder, or start services once from RC3's folder." when `docker ps` shows the `gateway` container holding it, else the Stage 1 message). `startServices`: ensure key → `compose rm -sf gateway` → `compose up -d` → load config into the gateway. `status()`: if a folder is set and the gateway is unconfigured, try to load config; then probe the four services. The key is generated in Rust (same 32 bytes base64url) — `scripts/ensure-service-key.mjs` is for the record harness and manual setups.
- [ ] **Step 4:** Extend `smoke-tauri.mjs`: the in-app gateway answers `GET http://localhost:8005/api` with `{"msg":"gateway"}`; with fake services down, `status()` reports `reachable:false` and names the service; nothing else changes. Run `cargo test --locked`, fmt, clippy, `cargo build --release --locked`, `node frontend/scripts/smoke-tauri.mjs` — all green.
- [ ] **Step 5: Commit** `feat(desktop): run the gateway in the app and wait for all four services`.

### Task 5: Proof, measurement and results

**Files:**
- Modify: `rust/stage2/RESULTS.md`; vault `2026-12-15 - Stage 2 Results.md` (new) and the Baseline note.

- [ ] **Step 1:** On the owner's real stack, after the owner has run `startServices` once from the new Tauri build (so the key exists and the Docker gateway container is retired), run the 29-step proof: `NEXUS_TAURI_EXE=<release exe> node frontend/scripts/verify-desktop-attendance.mjs` → 29/0/0, step names identical to the baseline. If the owner has not yet migrated, record the step as pending and continue.
- [ ] **Step 2:** Measure with `rust/stage0/measure.ps1 -Phase running -Shell Tauri` (and record that the `gateway` container is gone, `containersMb` for six containers). Compare with Stage 1's Tauri readings.
- [ ] **Step 3:** Confirm from `docker ps` that 8001–8004 map to `127.0.0.1` only and that a direct `GET http://127.0.0.1:8002/conversations` without the key returns 403.
- [ ] **Step 4:** Write results to `rust/stage2/RESULTS.md` and the vault. Commit `test(stage2): prove the desktop app through the Rust gateway`.
