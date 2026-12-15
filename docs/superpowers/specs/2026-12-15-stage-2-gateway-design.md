# Nexus AI Stage 2: gateway in the Rust core — design

Date: 2026-12-15 · Base: `rust/migration-design` at `24c2a88` · Branch: `rust/stage-2-gateway`
Parent spec: `docs/superpowers/specs/2026-12-11-rust-migration-design.md` (Stage 2)

## Why

Stage 2 moves the gateway out of its Node container and into the Rust core inside the Tauri app. It is the first backend piece in Rust, and every later stage (auth, chat, Cookbook, agent) plugs into it. It saves the gateway container (about 20 MB) and one network hop through Docker's port forwarding. The large saving (Docker itself) comes in Stage 5.

## What the gateway does today (RC3, `backend/gateway/index.js`)

1. **CORS** with an allowlist (`FRONTEND_URLS`, default `http://localhost:5173,http://localhost:4321`), credentials on, unknown origins denied by omitting the header.
2. **Session check** (`middleware/requireSession.js`): seven public routes; otherwise the `sessionId` cookie must be an HS256 JWT signed with `JWT_SECRET` that carries `sid` and `userId`, and Redis key `session:<sid>` must hold the same `userId`. Failures answer RC3's error JSON (`NOT_AUTHENTICATED` 401, `SERVICE_UNAVAILABLE` 503 when Redis fails).
3. `GET /api` → `{"msg":"gateway"}`.
4. **Proxy** `/auth`, `/chat`, `/agent`, `/cookbook` to the four services, stripping the prefix. It removes client `expect`, `x-user-id`, `x-from-agent`, `x-role` and then sets `x-user-id` from the verified session. Bodies stream unbuffered.

The four services trust `x-user-id` without checking it. That is safe today only because they publish no host ports: only containers on the Docker network can reach them.

## Owner decision (2026-12-15): gateway in the app, with a service key

The Rust gateway runs inside the Tauri app (Stage 2 of the roadmap). Because it is outside Docker, the four services must be reachable from the host. To keep the "nobody can name themselves" guarantee:

- Each service publishes its port on **127.0.0.1 only** (never `0.0.0.0`, never the LAN).
- A random **service key** (32 bytes, base64url) is generated on the PC and passed to the services and to the gateway. Every request from the gateway carries it in `x-nexus-service-key`. A service **refuses every request without the matching key** (before it reads `x-user-id`), except its own `/api` health route.
- The gateway strips any client-supplied `x-nexus-service-key`, the same way it strips `x-user-id`.
- Service-to-service calls inside Docker (agent → chat, agent → Cookbook) also send the key, so the rule is the same everywhere.

Rejected alternatives: (2) a Rust gateway as its own container — keeps Docker isolation but saves only ~15 MB and Stage 3 throws it away; (3) open ports with no key — any local program could act as any user.

The old Node gateway stays in the repo and in `docker-compose.yml` behind a Compose **profile** (`legacy-gateway`), so RC3 can still be run as the way back.

## Goals

- The 98 recorded RC3 cases replay at 100% through the Rust gateway (roadmap "done when").
- Exactly the same status codes, bodies, cookies, CORS headers and session rules as RC3.
- The four services are unreachable from the LAN, and refuse any request that lacks the key.
- The Tauri app starts the gateway itself; the frontend still talks to `http://localhost:8005`, unchanged.
- The 29-step desktop proof still passes against the Tauri build.

## Non-goals

- Porting auth, chat, agent or Cookbook (Stages 3–5). Redis stays.
- Changing the frontend, routes, response shapes or cookies.
- Removing Docker.
- Owner-hosted key server (Stage 6).

## Anti-goals (a failure even if it runs)

- Any way for a request that did not pass the gateway's session check to reach a service as a user.
- A service port reachable from another machine.
- The service key, `JWT_SECRET` or the Redis password printed, logged, committed, or sent to the renderer.
- Attendance behavior changing in any way.

## Architecture after Stage 2

```
Nexus.exe (Tauri)
 ├─ WebView2 → React (unchanged) → http://localhost:8005
 ├─ loopback UI server 4321 (Stage 1)
 └─ Rust gateway on 127.0.0.1 + ::1 : 8005   (new)
     ├─ CORS, session check (JWT + Redis), /api
     └─ proxy → 127.0.0.1:8001 auth | 8002 chat | 8003 agent | 8004 cookbook
                 (+ x-nexus-service-key, + x-user-id from the session)
Docker: auth, chat, agent, cookbook (127.0.0.1 ports, key required), redis, chromadb
```

## Where the secrets come from

- The gateway needs `JWT_SECRET`, the Redis URL/password and the service key at runtime. It reads them from the same files the Node gateway uses today (`backend/gateway/.env` for `JWT_SECRET`, the root `.env` for `REDIS_PASSWORD`) under a configured project folder — the one the Stage 1 folder picker already stores (`settings.json` `projectFolder`). Nothing is embedded in the exe.
- The service key lives in a new root `.env` entry `NEXUS_SERVICE_KEY`. A small one-time setup script creates it if missing (random, never printed). Compose passes it to the four services.
- Stage 6 replaces this file-based approach for invited friends.

## Decisions from the builder check (2026-12-15)

1. **Configuration is loaded when the services start, not at app launch.** The gateway listener on 8005 binds at launch together with the UI server (both-or-neither, Stage 1 pattern), so the window always opens. Until a configuration is loaded, every route except `GET /api` answers RC3's `SERVICE_UNAVAILABLE` JSON. The configuration is (re)loaded from the configured project folder when `startServices` succeeds, and when `status()` finds a folder but no loaded configuration (covers an already-running stack at launch). The shipped exe reads secrets only from the project folder's files — no environment overrides for secrets. The standalone replay binary is a separate target and takes its configuration from explicit command-line paths and endpoints, so replay never depends on `settings.json`. *Controller's call: the safest option that needs no frontend change.*
2. **`reachable` now means all four services are up — owner decision.** `status()` asks each service's public `/api` through the in-process gateway; `reachable` is true only when auth, chat, agent and Cookbook all answer 200. `detail` names what is down (e.g. "The cookbook service is not running."), or "Gateway is running." when all answer, so the existing services gate works unchanged.
3. **The app makes sure the service key exists, fail-closed.** Before `docker compose up -d`, the app ensures `NEXUS_SERVICE_KEY` exists in the project folder's root `.env` (creates a random one if missing, never prints it). Compose interpolates it with `${NEXUS_SERVICE_KEY:?...}`, so a missing key is a clear Compose error, never an open service. A service with no key configured refuses every non-`/api` request. A changed key is picked up when the services are recreated by `startServices`, and the gateway reloads with it (decision 1). The record harness reads the key from the test root's `.env` like `REDIS_PASSWORD`. *Controller's call.*
4. **Replay keeps the record stack beside the real one.** The record override publishes the four services on offset loopback ports (18101–18104) and the standalone Rust gateway runs on 18006 behind the existing 18005 proxy with explicit upstream, Redis (16379), `JWT_SECRET` and key arguments. The real stack is never stopped by replay. *Controller's call, matching the Stage 0 rule.*
5. **Rollback stays real, and the Node gateway container is retired cleanly.** The legacy Node gateway (profile `legacy-gateway`) is updated to strip client `x-nexus-service-key` and add the configured key, so RC3 still works with the new services. Because a running gateway container would hold 8005, `startServices` stops and removes the `gateway` container of the project (`docker compose rm -sf gateway`) before `up -d`, and the Stage 1 startup dialog gains a specific message when 8005 is held by the Docker gateway. *Controller's call.*

## Builder decisions (proposed)

- **Gateway as a library module of the existing crate** (`desktop/src-tauri/src/gateway/`), started by `main.rs` next to the UI server, both-or-neither binding on `127.0.0.1` and `::1`, port 8005, `SO_EXCLUSIVEADDRUSE` (Stage 1 pattern).
- **A standalone binary target** (`nexus-gateway`) built from the same module, so the recording replay can run the Rust gateway without the desktop window. Replay: `rust-anything app replay . --build "<start script that runs the Rust gateway against the nexus-record stack>"`.
- **JWT**: `jsonwebtoken` crate, HS256 only. **Redis**: `redis` crate with a short connect/command timeout, matching RC3's `maxRetriesPerRequest: 2, connectTimeout: 3000`. **Proxy**: `hyper` client, streaming bodies, no body size limit at the gateway (services enforce theirs, as RC3).
- **Header parity**: Express adds `ETag` on JSON bodies and `X-Powered-By: Express`; the recording wildcards `etag` and does not list `x-powered-by`. The Rust gateway forwards the upstream response headers unchanged and, for its own two responses (`/api` and the error JSON), reproduces Express's `content-type` and adds an `ETag` (weak, as Express) so the recorded header set matches. The recording decides: replay must pass with no new wildcards.
- **Key check in the services**: one shared Express middleware (`backend/shared/http/requireServiceKey.mjs`) in auth, chat and agent; one FastAPI dependency/middleware in Cookbook. Constant-time comparison. Missing or wrong key → `403` with RC3's error shape (`FORBIDDEN`). `/api` stays open for health checks.

## Verification

- `rust-anything app replay` of the 98 Stage 0 cases through the Rust gateway: 98/98, twice, with no new normalizers or wildcards (roadmap "done when").
- New tests: the key is required by every service route (direct requests to 127.0.0.1:8001–8004 without the key → 403; with it → normal); a client `x-nexus-service-key` header is stripped by the gateway; the service ports are bound to 127.0.0.1 only (checked from `docker ps` port mappings).
- The 29-step desktop proof passes against the Tauri build using the Rust gateway.
- Measurements remeasured with the Stage 1 method (gateway container gone).

## Left to the builder

- Exact crate choices within the ones named above, internal module layout, and the replay start-script details.

## Open items

- None blocking. Services down is covered by decisions 1 and 2: the gateway answers `/api` and RC3's error JSON, and the services gate waits for all four services.
