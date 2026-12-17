# Nexus AI Stage 3: auth and chat in the Rust core Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Serve RC3's auth and chat services from the Rust core inside the Tauri app, behind the Stage 2 gateway and service key, so every recorded RC3 case for them replays at 100% and the two Node containers can be retired.

**Architecture:** Two new loopback servers in the existing `nexus_desktop` crate (auth on 127.0.0.1/::1:8001, chat on 8002), built on the Stage 2 `axum` + bind code. One shared MongoDB client (`mongodb` crate) and the Stage 2 Redis client (adding `SET EX` and `DEL`). They are started by the Tauri app in the background and also built as a standalone `nexus-core` binary for replay. Compose retires the Node auth and chat under the `legacy-gateway` profile; the agent reaches chat at `host.docker.internal:8002`.

**Tech Stack:** Rust 2024 (axum 0.8, hyper 1, tokio, `mongodb` 3.x, `bson`, hand-written HS256 and RESP already in the crate), x509 and RS256 for Firebase ID tokens (crate choice left to the builder; no OpenSSL, no C build step), Node 22 and Zod 4 as the behavioral oracle, Docker Compose, rust-anything 5.3 for replay.

**Spec:** `docs/superpowers/specs/2026-12-16-stage-3-auth-chat-design.md` (decisions 1-18 are binding); parent `docs/superpowers/specs/2026-12-11-rust-migration-design.md`.

## Global Constraints

- Same HTTP paths, status codes, JSON bodies **including key order**, headers, cookies and MongoDB effects as RC3. The frontend does not change.
- Routes exactly. **Auth:** `GET /api`, `POST /google`, `POST /logout`, `GET /me`. **Chat:** `GET /api`, `GET|POST /conversations`, `DELETE /conversations/:id`, `GET|POST /conversations/:id/messages`, `GET|POST /builds`, `GET|DELETE /builds/:id`. Everything else answers Express's `Cannot <METHOD> <path>` page, as the gateway already does.
- Service key: header `x-nexus-service-key`, env `NEXUS_SERVICE_KEY`; constant-time compare; missing or wrong key answers `FORBIDDEN` 403 with RC3's body before any other check; only `GET /api` of each service is open; an unset key fails closed.
- Identity in chat comes only from the `x-user-id` header the gateway sets. Writing a message needs `x-from-agent` (403 `FORBIDDEN` "Messages are sent through /agent/run." otherwise) and `x-role` of `user` or `assistant` (default `user`).
- Error body shapes exactly as `backend/shared/http/errors.mjs`, `errorHandler.mjs` and `validate.mjs`: `{"message","code","retryable"}` plus `issues` on `INVALID_INPUT`. Validation message text comes from the Node oracle fixtures (Task 1), never from memory.
- Body limits: auth 64 KB, chat 5 MB, answering `PAYLOAD_TOO_LARGE` 413 as `errorHandler.mjs` does. Validation limits count Unicode code points; derived titles and the retitle rule count UTF-16 code units (design decision 18, corrected 2026-12-17).
- Cookies: local mode only (design decision 17). `sessionId`, `HttpOnly`, `SameSite=Lax`, `Path=/`, `Max-Age` 604800 s; clear string as recorded.
- Sessions stay in Redis: key `session:<uuid>`, JSON `{"userId","createdAt"}`, `SET ... EX 604800`; logout `DEL`. JWT HS256 with `JWT_SECRET`, claims in order `userId,name,email,avatar,sid,iat,exp`, header `{"alg":"HS256","typ":"JWT"}`.
- MongoDB: official `mongodb` crate, one client, database from the URI path (`test` only when empty). Collections and shapes unchanged. Indexes are checked and created only when missing (decision 12). The Rust code never drops, renames or rewrites existing documents.
- Replays use only the `nexus_rust_record` database and the `nexus-record` Compose project (decisions 13, 14). The standalone binary refuses `--replay` against any other database. The real `1cortexai` stack and the owner's `.env` files are never touched by a task.
- Secrets (`JWT_SECRET`, `REDIS_PASSWORD`, `NEXUS_SERVICE_KEY`, the Atlas URI, Firebase ID tokens, the service-account private key) are never printed, logged, committed, embedded or sent to the renderer. From the service-account file Rust takes only `project_id`.
- Attendance and the nine bridge actions do not change. No new renderer privileges.
- Build environment for every cargo command: `CARGO_BUILD_JOBS=2 CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_TARGET_DIR=C:\nexus-target\stage3` (D: has about 3.9 GB free; do not build on D:). Stop and report if C: drops below 8 GB free.
- Replay environment: `NEXUS_TEST_ROOT=D:\MY PROJECTS\CLG projects\Multi Agentic platform\1.cortexAI`, `RUST_ANYTHING_COMMAND_TIMEOUT=300`. After every record or replay run `node rust/stage0/reset-test-db.mjs`.
- Case 103 (`103-cookbook-models`, hardware-bound) stays the one approved exception; this stage does not touch the Cookbook.

## Review Focus

1. A chat route reached without the service key, or with a forged `x-user-id`, must never read or write another user's data (Task 5, Task 6).
2. A user must never see, delete or fetch another user's conversation or build, including by a valid-looking id (Task 5, Task 6).
3. Atlas unreachable, slow or failing mid-request must give RC3's 503 (sign-in) or 500 (chat) within a few seconds and never hang or crash the app (Task 2, Task 4).
4. A malformed, expired, wrong-audience, wrong-issuer, unsigned or wrong-algorithm Firebase token must give 401, never create a user or a session (Task 4).
5. The app must open and the gateway must keep working while 8001 or 8002 is held by the old containers, and again after they are retired (Task 7, Task 8).
6. A user document, conversation or message written by Rust must be read correctly by the Node build and the reverse (Task 6, Task 9).

---

### Task 1: Recording inputs and oracle fixtures

**Files:**
- Create: `rust/stage3/oracle/gen-fixtures.mjs`, `rust/stage3/oracle/fixtures.json`, `rust/stage3/inputs-extra.jsonl`, `rust/stage3/build-extra.mjs`, `rust/stage3/oracle.test.mjs`
- Modify: none in `backend/` or `rust/stage0/` (the 98 recorded cases and `inputs.jsonl` are immutable)

**Interfaces:**
- Produces: `fixtures.json` = array of `{ service: "auth"|"chat", route, method, request: { body?, params?, headers? }, status, response }` generated by running the real Zod schemas and error handler (import `backend/services/{auth,chat}/schemas.js`, `backend/shared/http/validate.mjs`, `errorHandler.mjs`); `inputs-extra.jsonl` in the same shape as `rust/stage0/inputs.template.jsonl` with names `200-…` to `229-…` (outside the Stage 0 numbering); `node rust/stage3/build-extra.mjs` writes recorded-case inputs the way `rust/stage0/build-inputs.mjs` does.
- Consumes: Stage 0 session helpers (`rust/stage0/sessions.mjs`).

- [ ] **Step 1: Write `oracle.test.mjs`** asserting the generator is deterministic (two runs produce byte-identical `fixtures.json`) and that fixtures cover every rule in both `schemas.js` files: each field present, wrong type, empty string, over-limit, `files` of 51, `artifacts` of 11, id not 24 hex, unknown extra field (Zod strips it), body `null`, body `[]`, `idToken` of 8193 chars, title of 201 UTF-16 units made of emoji.
- [ ] **Step 2: Run it:** `node --test rust/stage3/oracle.test.mjs` - FAIL (missing files).
- [ ] **Step 3: Implement** `gen-fixtures.mjs` by invoking each schema's `safeParse` through the same `toIssues` path as `validate.mjs`, and the body-parser errors (`entity.parse.failed`, `entity.too.large`) through `errorHandler.mjs`, with no network and no database. Write about 25 extra recorded inputs for the live RC3 stack: 64 KB+1 auth body, 5 MB+1 chat body, urlencoded body, wrong content type, unicode title, 50- and 51-file builds, a message with an artifact lacking `files`, two conversations listed after the first is touched, a build with `title` omitted (derived from the prompt, 60 units), a message that retitles "New chat" and one that does not (50 units, role assistant).
- [ ] **Step 4: Record the extras** with the Stage 0 method (README in `rust/stage0/RESULTS.md`): start RC3 with `node rust/stage0/start-rc3.mjs` under `rust-anything app record`, writing to a **new** folder `rust/app-cases-stage3/` so `rust/app-cases/` is untouched. Run `node rust/stage0/secret-scan.mjs` against the new folder; expect 0 matches. Run `node rust/stage0/reset-test-db.mjs`. If Docker or Atlas is unreachable, stop and report.
- [ ] **Step 5: Run the test again** - PASS. Verify `git status` shows no change under `rust/app-cases/`.
- [ ] **Step 6: Commit** `test(stage3): record extra RC3 cases and generate the validation oracle`.

### Task 2: MongoDB spike and shared data layer

**Files:**
- Create: `desktop/src-tauri/src/core/mod.rs`, `desktop/src-tauri/src/core/db.rs`, `desktop/src-tauri/src/bin/nexus-spike.rs` (deleted at the end of the task), `desktop/src-tauri/tests/db.rs`
- Modify: `desktop/src-tauri/Cargo.toml`, `desktop/src-tauri/src/lib.rs` (`pub mod core;`)

**Interfaces:**
- Produces: `pub struct Db` with `pub async fn connect(uri: &Secret, replay: bool) -> Result<Db, DbError>`, `pub fn database_name(uri: &str) -> String` (URI path, else `"test"`), `pub async fn ensure_indexes(&self) -> Result<IndexReport, DbError>`, typed collection accessors `users()`, `conversations()`, `messages()`, `builds()` over `bson::Document` or small structs; `DbError` with `Unavailable` (maps to RC3's 503/500) and no URI in `Display`.
- Consumes: `gateway::config::Secret`.

- [ ] **Step 1: Write failing tests** in `tests/db.rs`: `database_name` for `mongodb+srv://u:p@h/nexus_rust_record?x=1` is `nexus_rust_record`, with no path is `test`, with `/` and query only is `test`; `DbError` and `Debug` of `Db` never contain the URI; `connect(.., replay = true)` against a name other than `nexus_rust_record` returns an error before any network I/O; `ensure_indexes` decision logic (pure function over a list of existing index descriptions) creates only the missing ones, leaves a same-key different-options index alone and reports it by name.
- [ ] **Step 2: Run:** `cargo test --locked --test db` - FAIL.
- [ ] **Step 3: Implement** `Db` over `mongodb::Client` with `max_pool_size` small (4), `server_selection_timeout` 3 s for requests, retry-connect loop every 3 s outside the request path (as `connectDB.js` does), and the pure index-decision function. Follow the SRV note in `rust/stage0/dump-test-db.mjs` only if the driver's own SRV lookup stalls on this network; measure first.
- [ ] **Step 4: The spike (`nexus-spike`, throwaway):** against the `nexus_rust_record` database from `rust/stage0/record-env.mjs`, connect, `ensure_indexes`, insert and read back one synthetic user document, then drop nothing. Print only timings (`cold_connect_ms`, `index_check_ms`, `roundtrip_ms`), release build time, and the process working set before and after connect. **Gate:** cold connect under 3000 ms and working-set increase under 40 MB. If either fails, stop, write the numbers to `.superpowers/sdd/.../spike-report.md`, and report; do not continue.
- [ ] **Step 5: Run the tests** - PASS. Delete `nexus-spike.rs` and its `[[bin]]` entry, keeping the report.
- [ ] **Step 6: Commit** `feat(core): MongoDB client with index checks (spike passed)`.

### Task 3: Shared HTTP layer for the two services

**Files:**
- Create: `desktop/src-tauri/src/core/{http.rs,errors.rs,validate.rs,key.rs,cookies.rs}`, `desktop/src-tauri/tests/core_http.rs`
- Modify: `desktop/src-tauri/src/core/mod.rs`

**Interfaces:**
- Produces: `errors::fail(code: Code, message: Option<&str>, extra: Option<Value>) -> Response` with `Code` for every entry of `CODES` in `errors.mjs` (status, retryable, default message copied exactly); `errors::invalid_input(issues: Vec<Issue>) -> Response`; `validate::*` helpers that return `Result<T, Response>` for a JSON body with a size limit, producing the oracle fixture messages for each rule; `key::require_service_key(expected: &Secret) -> impl Layer` (constant-time compare, open only for `GET /api`, fail closed when unset); `cookies::session_cookie(token: &str) -> HeaderValue`, `cookies::clear_cookie() -> HeaderValue`; `http::json_response(status, value)` setting `content-type: application/json; charset=utf-8` and the weak `etag` the gateway already computes in `gateway::errors::etag`; `http::utf16_len(&str) -> usize` and `http::js_slice(&str, n) -> String` (UTF-16 cut, lone surrogate kept as JavaScript does); validators count code points.
- Consumes: `fixtures.json` from Task 1; `gateway::errors::{etag, not_found_page}`.

- [ ] **Step 1: Write failing tests** driven by `fixtures.json`: every fixture request run through the Rust validators gives the fixture's status and byte-identical body. Plus: wrong or missing key gives the `FORBIDDEN` RC3 body; unset key fails closed; `GET /api` open; malformed JSON gives `entity.parse.failed` body; a body of 64 KB+1 (auth) gives `entity.too.large` 413; `utf16_len("😀")` is 2 and a 100-emoji title passes `max(150)` as Zod does (code points); cookie strings equal the recorded `set-cookie` of cases 021 (clear) and the Node cookie options (`HttpOnly; SameSite=Lax`, attribute order as Express writes them).
- [ ] **Step 2: Run** `cargo test --locked --test core_http` - FAIL.
- [ ] **Step 3: Implement** with plain axum extractors replaced by one body-reading helper that enforces the per-service limit and parses JSON with `serde_json` into `Value`, then validates by explicit rule functions (not a derive), so error text stays under test. Reuse the Stage 2 bind and server code; do not copy it.
- [ ] **Step 4: Run** the tests - PASS; run `cargo test --locked --test gateway` unchanged - PASS.
- [ ] **Step 5: Commit** `feat(core): shared error, validation, key and cookie layer`.

### Task 4: Auth service

**Files:**
- Create: `desktop/src-tauri/src/core/{auth.rs,firebase.rs,sessions.rs}`, `desktop/src-tauri/tests/auth.rs`
- Modify: `desktop/src-tauri/src/gateway/session.rs` (add `set_ex` and `del` to the Redis client, with the same timeouts and CRLF-injection protection as `get_session`), `desktop/src-tauri/src/core/mod.rs`

**Interfaces:**
- Produces: `pub fn auth_router(state: AuthState) -> axum::Router` where `AuthState { db: Db, redis: RedisClient, jwt_secret: Secret, service_key: Secret, verifier: Arc<dyn IdTokenVerifier>, project_id: String }`; `pub trait IdTokenVerifier { async fn verify(&self, id_token: &str) -> Result<VerifiedToken, VerifyError> }` with `VerifiedToken { uid, email: Option<String>, name: Option<String>, picture: Option<String> }` and `VerifyError::{Rejected, Unavailable}`; `firebase::GoogleVerifier::new(project_id, certs: CertSource)` fetching `googleapis.com/robot/v1/metadata/x509/securetoken@system.gserviceaccount.com`, caching by `max-age`, checking RS256 signature, `aud == project_id`, `iss == https://securetoken.google.com/<project_id>`, `sub` non-empty, `exp` and `iat`/`auth_time` with 5 s skew; `sessions::{create(userId) -> sid, remove(sid)}`; `pub fn issue_session_token(user, sid, secret) -> String` and `pub async fn end_session(token, secret)`.
- Consumes: Task 2 `Db`, Task 3 layers.

- [ ] **Step 1: Write failing tests** against a real in-process auth server with a stub RESP Redis, a local fake certificate source (the test signs tokens with a generated RSA key) and the `nexus_rust_record`-free in-memory `Db` double only for logic that does not need Mongo (user find-or-create is behind a small trait so it can be tested without a database; the replay in Task 7 covers the real driver):
  - the five recorded cases 010-023 shapes: `/api` 200 `{"message":"Hello from Auth"}` (read exact text from `backend/services/auth/routes/auth.js`); `/me` signed out 401; `/me` with a valid cookie returns `{"user":{"_id","name","email","avatar"}}` in that key order from the JWT, with no Redis access; `/me` with an expired or tampered token 401; logout with no cookie 200 `{"message":"Logged out"}` and the clear cookie; logout with a valid cookie removes the Redis record, with a forged-signature cookie removes nothing, with an expired-but-genuine cookie removes it.
  - `POST /google`: valid token for a new uid creates a user with fields in the order `firebaseUID,email,name,avatar` then `_id,createdAt,updatedAt,__v` and returns `{"user":{...}}` plus the session cookie; same uid again returns the existing user and creates a second session; missing email or name stores `""`; rejected token (bad signature, wrong `aud`, wrong `iss`, expired, `alg: none`, HS256-signed with the public key as secret) answers 401 "Invalid or expired token" and creates nothing; certificate fetch failure answers 503 "Sign-in service unavailable"; database failure answers 503 "Account database unavailable"; Redis failure answers 503 "Session store unavailable" and no cookie is set.
  - every route except `GET /api` refuses a missing key with 403 before parsing the body.
- [ ] **Step 2: Run** `cargo test --locked --test auth` - FAIL.
- [ ] **Step 3: Implement** the router and verifier. JWT signing is HS256 over the exact claim order; `iat` and `exp` in seconds; `me` verifies with `exp` checked and `ignoreExpiration` only in logout, as `sessionToken.js` does. Certificates are parsed to RSA public keys with a pure-Rust crate; the builder picks it.
- [ ] **Step 4: Run** the tests - PASS.
- [ ] **Step 5: Commit** `feat(core): auth service in Rust`.

### Task 5: Chat conversations and messages

**Files:**
- Create: `desktop/src-tauri/src/core/{chat.rs,conversations.rs,messages.rs}`, `desktop/src-tauri/tests/chat.rs`
- Modify: `desktop/src-tauri/src/core/mod.rs`

**Interfaces:**
- Produces: `pub fn chat_router(state: ChatState) -> axum::Router` where `ChatState { store: Arc<dyn ChatStore>, service_key: Secret }`; `pub trait ChatStore` (async) with `list_conversations(user)`, `create_conversation(user, title)`, `find_conversation(user, id) -> Option<Conversation>`, `delete_conversation(user, id)` (messages first, then the conversation), `list_messages(conv_id)`, `add_message(conv, role, content, artifacts)` (inserts, sets `updatedAt`, applies the retitle rule), plus the same for builds from Task 6; `MongoChatStore` implements it over `Db`; an in-memory `FakeChatStore` is test-only.
- Consumes: Task 3 layers, Task 2 `Db`.

- [ ] **Step 1: Write failing tests** per recorded cases 030-048 plus the Task 1 extras, with exact bodies:
  - `GET /api` text; list empty; create with `{}` gives `{"conversation":{"userId","title":"New chat","_id","createdAt","updatedAt","__v":0}}` in that key order, status 201; no body gives the `expected object, received undefined` issue; title `5` gives the type issue; title of 201 units gives the max issue.
  - list order by `updatedAt` descending; user B's list is empty; the forged `x-user-id` case: without the key 403, with the key and B's id returns only B's data.
  - messages list ascending by `createdAt`; bad id gives the 24-hex issue; unknown or other-user id gives 404 "Conversation not found".
  - add message: browser (no `x-from-agent`) 403 with the exact message; invalid body issues; bad id; `x-role: system` gives 400 with RC3's custom body (`issues: [{ path: "x-role", message: "must be user or assistant" }]`); success returns 201 `{"userMsg":{...}}`; the conversation's `updatedAt` moves; the title changes only when it is "New chat", content under 50 units and role `user`; an assistant message with artifacts keeps `artifacts[].files` and gives `files: []` to an artifact without it; `artifacts` absent stores `[]`.
  - delete: other user 404; own id removes messages then the conversation, answers `{"message":"Deleted","conversationId":"<id>"}`; again 404.
  - a store error in any handler answers 500 `INTERNAL` with RC3's body and logs only the error kind, never a URI.
- [ ] **Step 2: Run** `cargo test --locked --test chat` - FAIL.
- [ ] **Step 3: Implement** handlers, `MongoChatStore` for conversations and messages (ObjectId parsing from 24 hex, `_id` and timestamps as Mongoose writes them, `__v: 0`), and the `ChatStore` trait.
- [ ] **Step 4: Run** the tests - PASS.
- [ ] **Step 5: Commit** `feat(core): chat conversations and messages in Rust`.

### Task 6: Chat build sessions

**Files:**
- Create: `desktop/src-tauri/src/core/builds.rs`
- Modify: `desktop/src-tauri/src/core/{chat.rs,mod.rs}`, `desktop/src-tauri/tests/chat.rs`

**Interfaces:**
- Produces: the four build routes on `chat_router`; `ChatStore::{list_builds(user), create_build(user, prompt, files, model_used, title), find_build(user, id), delete_build(user, id)}`.
- Consumes: Task 5.

- [ ] **Step 1: Write failing tests** from cases 050-060 plus extras: list omits `files` and is ordered by `updatedAt` descending; create `{}` gives the `prompt` issue; create with prompt only gives `files: []`, `modelUsed: "auto"`, `title` = first 60 UTF-16 units of the prompt; explicit title wins; 50 files accepted, 51 rejected; a file with empty name rejected; content over 1,000,000 units rejected; get own build returns `{"build":{...,"files":[...]}}` with `files` items `{name,content}` only (no `_id`); other user 404 "Build session not found"; bad id issue; delete returns `{"message":"Deleted","buildId":"<id>"}`; delete again 404; key and forged-user cases as in Task 5.
- [ ] **Step 2: Run** `cargo test --locked --test chat` - the new tests FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the tests - PASS.
- [ ] **Step 5: Commit** `feat(core): chat build sessions in Rust`.

### Task 7: Standalone binary and replay at 100%

**Files:**
- Create: `desktop/src-tauri/src/bin/nexus-core.rs`, `rust/stage3/start-rust-core.mjs`, `rust/stage3/RESULTS.md`
- Modify: `desktop/src-tauri/Cargo.toml` (`[[bin]] name = "nexus-core"`), `docker-compose.record.yml` (record stack: `agent` gets `CHAT_SERVICE_URL=http://host.docker.internal:18102`; `auth` and `chat` under `profiles: ["legacy-gateway"]`), `docker-compose.yml` (see Task 8 for the user-facing part; here only what the record stack needs), `rust/app-cases-stage3/rust-anything.json`

**Interfaces:**
- Produces: `nexus-core --port-auth P --port-chat P --root-env PATH --gateway-env PATH --redis HOST:PORT --replay` (flags mirror `nexus-gateway`; secrets are read from the files, never passed on the command line); `node rust/stage3/start-rust-core.mjs` as the `--build` command for `rust-anything app replay`: starts the model stub, the `nexus-record` stack **without** auth, chat and the Node gateway (redis, chromadb, agent, cookbook only), the Rust gateway on 18006 (reuse `rust/stage2/start-rust-gateway.mjs` logic), `nexus-core` with auth on 18101 and chat on 18102, fixed sessions in Redis, and the 18005 proxy.
- Consumes: Tasks 2-6.

- [ ] **Step 1: Write a failing test** `rust/stage3/start-rust-core.test.mjs` for the pure parts of the starter (argument building, readiness list, refusal when the database name is not `nexus_rust_record`). Run it - FAIL.
- [ ] **Step 2: Implement** `nexus-core` (both servers, shared `Db` and Redis client, background bind with retry for each port, `--replay` check) and the starter. The agent container must reach the Rust chat: verify with a request to `http://host.docker.internal:18102/api` from inside the record agent container (read-only `docker exec`).
- [ ] **Step 3: Replay** the original 98 (`rust-anything app replay . --build "node rust/stage3/start-rust-core.mjs"` from the repo root, recording folder `rust/app-cases/`) and the extras (`rust/app-cases-stage3/`): expect every case to pass except 103, validated with `node rust/stage2/check-case-103.mjs`. Run it twice. After each run `node rust/stage0/reset-test-db.mjs`. The DB dump comparison (`effects.db_dump`) must match for every write case.
- [ ] **Step 4: Triage differences.** Each failing case is fixed in Rust, or (only when RC3's behavior is hardware, time or network dependent) listed in `rust/stage3/RESULTS.md` with a recorded reason and owner approval requested. Never edit a recording or add a normalizer to pass.
- [ ] **Step 5: Run** `node rust/stage0/secret-scan.mjs` on both case folders (0 matches), `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked`.
- [ ] **Step 6: Commit** `test(core): replay RC3 through Rust auth and chat`.

### Task 8: Inside the app: bind, configuration, Start services, Compose

**Files:**
- Modify: `desktop/src-tauri/src/{window.rs,services.rs,main.rs}`, `desktop/src-tauri/tests/services.rs`, `desktop/src-tauri/examples/fake_docker.rs`, `docker-compose.yml`, `frontend/scripts/smoke-tauri.mjs`
- Create: `desktop/src-tauri/src/core/config.rs`, `desktop/src-tauri/tests/core_config.rs`

**Interfaces:**
- Produces: `core::config::load(project_folder: &Path) -> Result<CoreConfig, ConfigError>` reading `MONGO_URI`, `JWT_SECRET`, `REDIS_URL` password from the services' `.env` files and `NEXUS_SERVICE_KEY` from the root `.env`, plus the Firebase project id (design decision 6 order); errors name file and variable only. `CoreConfigurer` with the same TTL, folder memory and clear-on-failure behavior as `GatewayConfigurer`. `CoreState` (`Starting`, `Listening`, `PortBusy { by_docker }`, `Failed`) per port. Compose: `auth` and `chat` under `profiles: ["legacy-gateway"]`; agent's `CHAT_SERVICE_URL=http://host.docker.internal:8002`; agent `depends_on` loses `chat`; `extra_hosts` or Docker Desktop's built-in `host.docker.internal` as already used by the agent for Ollama. `start_services` runs `compose rm -sf gateway auth chat` (one command, same narrow "no such service" ignore) then `up -d`.
- Consumes: Tasks 2-7, Stage 2 `GatewayConfigurer` pattern.

- [ ] **Step 1: Write failing tests:** config loads from temp folders (with spaces) and errors never contain a value; a missing `MONGO_URI` or `JWT_SECRET` names the file and variable; project-id order (env var first, then service-account `project_id`, never any other field in `Debug`); `start_services` argv recorded by the fake docker: key ensured, one `rm -sf gateway auth chat`, `up -d`, then config loaded into gateway and core; an `rm` daemon-down failure stops before `up`; a folder change reloads both and clears both when the new folder cannot load; status says "The old Docker auth service is still running on port 8001..." when Docker holds a port and the app is not blocked.
- [ ] **Step 2: Run** `cargo test --locked --test core_config --test services` - FAIL.
- [ ] **Step 3: Implement.** Background bind for 8001 and 8002 (both loopbacks or neither, retry every 2 s, stop on exit, bounded shutdown), started before the window like the gateway; configuration loaded after Start and lazily from `status()`. The health probe still checks the four services directly (their `GET /api`), so "reachable" is true only when auth, chat, agent and cookbook answer. Update `docker-compose.yml` as above and run `docker compose config --quiet` and `config --services` with a throwaway env file; confirm default services are `redis, chromadb, agent, cookbook` and that `--profile legacy-gateway` adds `gateway, auth, chat`. Do **not** run Docker `up` or touch the real project; use the fake docker only.
- [ ] **Step 4: Update** `smoke-tauri.mjs` for the new port ownership (with the old containers holding 8001 or 8002 the app opens and shows the old-service message; with fakes free it answers `GET /api` on both ports), explicit SKIP lines for anything needing the real stack.
- [ ] **Step 5: Run** `cargo test --locked`, `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo build --release --locked --bin nexus-ai-desktop`, `node frontend/scripts/smoke-tauri.mjs` (0 FAIL; the real stack is untouched).
- [ ] **Step 6: Commit** `feat(desktop): run auth and chat in the app and retire their containers`.

### Task 9: Live proof, rollback proof, measurements and results

**Files:**
- Modify: `rust/stage3/RESULTS.md`; the vault note `2026-12-16 - Stage 3 Results.md` (new) and `Nexus Ai.md`
- Controller only: `D:\AisOS-projects\Nexus-Stage2-Runtime\{docker-compose.yml,docker-compose.override.yml}` and its `backend/services/auth/serviceAccountKey.json` link (design decision 16)

**Interfaces:**
- Consumes: everything above.

- [ ] **Step 1: Announce and prepare the runtime folder.** Copy the old Compose files to `*.stage2`, install the Stage 3 Compose and an override that drops the `auth` and `chat` images, link the service-account file as the `.env` files are linked. Run `docker compose config --quiet` and a `--dry-run up -d` in that folder; expect: only `agent` recreated (new `CHAT_SERVICE_URL`), `auth` and `chat` not started, redis and chromadb untouched. Save the agent image build for the Stage 3 source under a new tag, as in Stage 2.
- [ ] **Step 2: The owner clicks Start services** in the new app (folder `Nexus-Stage2-Runtime`). The controller then verifies: four containers, no auth or chat container, 8001 and 8002 held by `nexus-ai-desktop`, `GET /api` 200 on all four service ports, an unkeyed request to each Rust service 403, the owner signs in with Google once and confirms conversations and builds from the real account load.
- [ ] **Step 3: Rollback proof, with the owner's agreement:** close the app, `docker compose --profile legacy-gateway up -d` in the runtime folder, confirm RC3 behavior and that the same session and the same data work in the Node services (reverse direction of Review Focus 6), then switch back.
- [ ] **Step 4: Run** the 29-step proof and 12 attendance checks (`NEXUS_TAURI_EXE=<release exe> NEXUS_TEST_ROOT=<original checkout> NEXUS_PROJECT_FOLDER=<runtime folder> node frontend/scripts/verify-desktop-attendance.mjs`), warm model first: 29/0/0, names identical to `rust/stage1/desktop-proof.json`.
- [ ] **Step 5: Measure** with `rust/stage0/measure.ps1 -Phase running -Shell Tauri -ExpectedContainers 4 -ProjectFolder <runtime folder>` twice, report against Stage 2 (app working set, containers MB, Docker VM, free RAM, gateway median), with the same caveats as Stage 2. Report honestly if total memory is not lower.
- [ ] **Step 6: Write** `rust/stage3/RESULTS.md` and the vault note with the replay tables, the spike numbers, the accepted differences, the measurements and anything not verified. Commit `test(stage3): prove the desktop app through Rust auth and chat`.
