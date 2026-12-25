# Stage 6 Key Server Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Invited friends use the whole app with the owner's database and paid keys, which never reach their machines; other people use their own keys.

**Architecture:** A second binary, `nexus-server`, mounts the app's existing sign-in and chat routers behind a session and invite check, and forwards provider calls with the real keys. In invited mode the desktop serves a loopback relay on 8001/8002 in place of those routers, so the gateway and the agent keep talking to loopback. In own-keys mode the app runs as today with values from Windows Credential Manager.

**Tech Stack:** Rust (axum, hyper, rustls, MongoDB), Node agent, React start screen, cargo-zigbuild for the Linux binary, systemd and Caddy on an Oracle VM.

**Spec:** `docs/superpowers/specs/2026-12-25-stage-6-key-server-design.md`

## Global Constraints

- Branch `rust/stage-6-key-server` from `rust/migration-design`, worktree `D:\AisOS-projects\temp-ais\nexus-stage6`. Ledger in `.superpowers/sdd/2026-12-25-stage-6-key-server/`.
- Cargo: `CARGO_TARGET_DIR=C:\nexus-target\stage3`, `CARGO_BUILD_JOBS=2`, `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`. Run tests through `isolated-cargo.ps1`. Never create `desktop/src-tauri/target`. Stop if C: has under 8 GiB free.
- No new Rust crate at run time. No new Node package is downloaded.
- Nobody reads or prints `.env` values, provider keys, the Mongo URI or JWTs. Never log prompts, replies, tokens or keys.
- No live app, runtime folder, Docker, Ollama, Oracle VM or Atlas change without the owner's approval. Push, merge and deletions need separate approval.
- Project-folder mode behaves as today. Every new setting is absent in that mode and in the replays.
- Daily limits per friend: standard 200, premium 20, search 30, upload 10, embedding 300. All friends together: 5 × each. Reset at midnight India time (UTC+5:30).
- Server request bodies: 20 MB on provider routes, today's limits elsewhere. Files: PNG, PDF, PPTX, 10 MB, links valid 7 days. Invite and session answers cached at most 60 seconds.
- Models for delegated work: `magpie/kiro/claude-sonnet-5.5#high` to implement and review; DeepSeek V4.1 Flash after 2026-12-26 15:36 IST; Haiku 5.5 (magpie) for small mechanical work; Muse Ember for scoped reviews. No other paid model without approval.

## Builder's calls in this plan (owner to check)

| Call | Value |
|---|---|
| Per-address limit (the spec names no number) | 240 requests per minute; 10 per minute for sign-in |
| Output cap on every model call | 8000 tokens, the largest the app asks for today |
| Allowed models | the ones the agent can request today (Task 5) |
| A limit hit when a free or cheaper fallback exists | the fallback answers (web search uses DuckDuckGo, coding moves to a standard model); the limit message appears only when the request fails |
| Linux build | cargo-zigbuild on the owner's PC, `x86_64` or `aarch64`, glibc 2.39 (VM image Ubuntu 24.04) |
| Friends' database | named explicitly in the server's Mongo URI; the server refuses an empty name and `test` |

## Review Focus

1. A friend sends a forged `x-user-id`, or writes with `x-from-agent` into another friend's conversation: refused (Task 3).
2. A provider path with `..`, a query string or an encoded model ID: refused unless listed (Task 5).
3. Two calls arrive with one call left: exactly one is forwarded (Task 4).
4. The app restarted and the agent calls before the window did: a clear "Sign in again", no hang; an unreachable server gives a clear message within the timeout (Task 9).
5. A provider's own 429 is not the friend's daily limit: the user sees today's provider error (Task 8).

---

## Phase 0: preflight (owner approval needed)

- [ ] Free disk space. D: has 0.8 GiB and C: has 9.9 GiB (floor 8). Proposed deletions, both build output: `D:\AisOS-projects\temp-ais\nexus-stage2\desktop\src-tauri\target` (7.2 GiB) and `C:\nexus-target\stage3\debug` (6.1 GiB). Before deleting, confirm no shortcut or process points inside either.
- [ ] Install for the Linux build: zig (portable zip), `cargo install cargo-zigbuild`, `rustup target add x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu`.
- [ ] Create the branch, worktree and ledger; copy `isolated-cargo.ps1` and `final-check.ps1` from the Stage 5 ledger.

---

### Task 1: Build the shared code without Tauri

**Files:** modify `desktop/src-tauri/Cargo.toml`, `desktop/src-tauri/build.rs`.

**Produces:** feature `desktop` (default). `--no-default-features` builds the library and server binaries with no Tauri, `rfd` or WebView2.

- [ ] Make `tauri`, `rfd`, `tauri-build`, `webview2-com`, `windows-core` optional under `desktop`. Declare `[[bin]] nexus-ai-desktop` (`src/main.rs`) with `required-features = ["desktop"]`.
- [ ] In `build.rs`, when `CARGO_FEATURE_DESKTOP` is unset: skip `tauri_build` and `--check-dist`, and write an empty `embedded_dist.rs`. Keep the attendance export.
- [ ] Verify: `cargo tree --no-default-features -e normal -i tauri` reports no matching package.
- [ ] Verify: `cargo zigbuild --no-default-features --release --bin nexus-core --target x86_64-unknown-linux-gnu.2.39` succeeds. Fix any Linux-only compile error with `cfg(windows)`.
- [ ] Verify the default build and full test suite still pass. Commit `build: compile the shared code without Tauri`.

### Task 2: One HTTPS client

**Files:** create `src/net_https.rs`, `tests/net_https.rs`; export from `src/lib.rs`.

**Produces:**
```rust
pub enum Schemes { HttpsOnly, HttpsOrLoopback }
pub type HttpsClient = hyper_util::client::legacy::Client<HttpsConnector, axum::body::Body>;
pub fn https_client(schemes: Schemes, extra_roots: Vec<CertificateDer<'static>>) -> HttpsClient;
```
Roots: `webpki_roots::TLS_SERVER_ROOTS` with the ring provider, as in `core/cookbook/hub.rs:238-253`. Connect timeout 10 s. The connector is a `tower_service::Service<Uri>`.

- [ ] Tests (rcgen certificate, loopback server): `round_trips_over_tls` (status 200, body echoed); `rejects_an_untrusted_certificate`; `https_only_rejects_http`; `http_is_allowed_only_to_loopback` (`http://192.0.2.1/` errors).
- [ ] See them fail, implement, see them pass. Commit `feat: https client for the key server and relay`.

### Task 3: Server core: invites, identity and routes

**Files:** create `src/keyserver/{mod.rs,invites.rs,rate.rs}`, `tests/keyserver.rs`; modify `src/core/auth.rs` (`google_login`, `AuthState`), `src/core/firebase.rs:35-41,292-303`, `src/gateway/session.rs:18-23` (add `email: Option<String>` to `Claims`), and the `VerifiedToken` literals in `tests/auth.rs`, `tests/gateway.rs`, `src/core/lifecycle.rs`.

**Produces:**
```rust
// core/auth.rs
pub trait Admission: Send + Sync {
    fn admit<'a>(&'a self, email: &'a str) -> BoxFut<'a, Result<bool, StoreError>>;
}
impl AuthState { pub fn with_admission(self, admission: Arc<dyn Admission>) -> Self; }
// core/firebase.rs: VerifiedToken gains `pub email_verified: bool`
// keyserver/invites.rs
pub trait InviteStore: Send + Sync { /* add, remove, list, contains: emails stored lowercased */ }
pub struct MemoryInvites;  pub struct MongoInvites;   // collection "invites", _id = email
pub struct CachedInvites { /* store, ttl */ }          // implements Admission
// keyserver/mod.rs
pub struct ServerDeps { pub jwt_secret: Secret, pub service_key: Secret, pub sessions: Arc<SessionStore>,
    pub users: Arc<dyn UserStore>, pub chat: Arc<dyn ChatStore>, pub verifier: Arc<dyn IdTokenVerifier>,
    pub project_id: String, pub invites: Arc<CachedInvites> }   // Tasks 4-6 add fields
pub fn server_router(deps: ServerDeps) -> Router;
```
Routes: `GET /health` → `{"ok":true,"providers":[...]}`; `GET /session` → `{"userId":…,"email":…}`; `auth_router` nested at `/auth`; `chat_router` at `/chat`.

One middleware on every route: drop incoming `x-user-id` and `x-nexus-service-key`; set the service key; for non-public routes run cookie → `verify_token` → session record → matching `userId` → invite by `Claims.email`, then set `x-user-id`. Public: `GET /health`, `GET /auth/api`, `GET /chat/api`, `POST /auth/google`, `POST /auth/logout`. No session → 401; not invited → 403 `FORBIDDEN`; store error → 503. `x-from-agent` and `x-role` pass through. Admission in `google_login` runs after token verification and before `find_or_create`, and requires `email_verified`. Without `with_admission`, sign-in is unchanged.

Rate limit: client address is the last `X-Forwarded-For` entry when the peer is loopback, else the peer. Over limit → 429 with `x-nexus-limit: rate`.

- [ ] Tests (in-memory stores, fake certs as in `tests/auth.rs`):
  - `uninvited_sign_in_gets_403_and_creates_no_user`
  - `unverified_email_is_refused`
  - `invite_matches_any_letter_case` (`Friend@Example.com` invited, token says `friend@example.com` → 200)
  - `removed_friend_gets_403_once_the_cache_expires` (ttl 0)
  - `forged_x_user_id_is_ignored` (A sends `x-user-id: B`, lists only A's conversations)
  - `agent_headers_cannot_write_into_another_friends_conversation` (404 `Conversation not found`, B's messages unchanged)
  - `address_over_the_limit_gets_429` (241st request; 11th sign-in)
  - `desktop_sign_in_without_admission_is_unchanged`
- [ ] See them fail, implement, see them pass with the existing auth and gateway tests. Commit `feat(server): invites, identity and account routes`.

### Task 4: Daily limits

**Files:** create `src/keyserver/limits.rs`, tests in `tests/keyserver_limits.rs`.

**Produces:**
```rust
pub enum Kind { Standard, Premium, Search, Upload, Embedding }
pub struct Limits { pub per_user: [u32; 5], pub total_factor: u32 }   // 200, 20, 30, 10, 300; 5
pub fn day_key(now: SystemTime) -> String;                             // date in UTC+5:30
pub trait CountStore: Send + Sync { /* try_take(key, limit) -> bool; give_back(key); read(day) */ }
pub struct MemoryCounts;  pub struct MongoCounts;                      // collection "usage"
pub async fn charge(store: &dyn CountStore, limits: &Limits, user_id: &str, kind: Kind, now: SystemTime)
    -> Result<(), Refused>;                                            // Refused: Limit(Kind) | Store
```
Keys `"{day}:{user}:{kind}"` and `"{day}:all:{kind}"`. Mongo `try_take`: `findOneAndUpdate({_id, count: {$lt: limit}}, {$inc: {count: 1}}, upsert)`; duplicate key (11000) means at the limit.

- [ ] Tests: `the_201st_standard_call_is_refused`; `two_calls_with_one_left_admit_exactly_one`; `total_refusal_does_not_charge_the_friend`; `the_day_changes_at_india_midnight` (18:29:59Z and 18:30:00Z give different keys).
- [ ] See them fail, implement, see them pass. Commit `feat(server): daily limits`.

### Task 5: Provider routes

**Files:** create `src/keyserver/providers.rs`, `tests/keyserver_providers.rs`; modify `src/keyserver/mod.rs`.

**Produces:** `POST /p/{provider}/{*path}`.

| Provider | Allowed path | Kind | Upstream | Default models |
|---|---|---|---|---|
| `groq` | `openai/v1/chat/completions` | Standard | `api.groq.com` | `openai/gpt-oss-20b` |
| `mistral` | `v1/chat/completions` | Standard | `api.mistral.ai` | `mistral-small-latest` |
| `mistral` | `v1/embeddings` | Embedding | `api.mistral.ai` | `mistral-embed` |
| `openrouter` | `api/v1/chat/completions` | Premium | `openrouter.ai` | `deepseek/deepseek-chat` |
| `opencode` | `zen/v1/chat/completions` | Premium | `opencode.ai` | `gpt-5.3-codex` |
| `bedrock` | `model/{id}/converse` | Premium | `bedrock-runtime.{region}.amazonaws.com` | the five Bedrock IDs in `backend/services/agent/config/models.js` |
| `tavily` | `search` | Search | `api.tavily.com` | none |

Order for each request: size (413) → exact path, no query, no `..` (404) → provider has a key (503) → model listed, Bedrock ID percent-decoded (403) → cap `max_tokens`, `max_completion_tokens` and `inferenceConfig.maxTokens` at 8000, adding the provider's field only when a chat call has none → replace the key (`Authorization`, or Tavily `api_key` in the body); send no other app header except content type and accept → `charge` → forward → return status, content type and body only.

Limit refusal: 429, `x-nexus-limit: <kind>`, `{"code":"RATE_LIMITED","message":"Daily limit reached. It resets at midnight India time."}`. A provider's own 429 passes through without that header.

- [ ] Tests (loopback fake upstream via a base override): `listed_paths_are_forwarded_with_the_real_key`; `unlisted_paths_are_refused_and_not_forwarded` (`openai/v1/models`, `openai/v1/../models`, `?x=1`); `unlisted_models_are_refused` (including an encoded Bedrock ID); `output_is_capped`; `the_apps_key_is_removed` (header and Tavily body); `over_limit_is_not_forwarded`; `provider_429_passes_without_the_limit_header`; `no_reply_or_header_contains_a_real_key`.
- [ ] See them fail, implement, see them pass. Commit `feat(server): provider routes`.

### Task 6: File uploads

**Files:** create `src/keyserver/files.rs`, `tests/keyserver_files.rs`; modify `src/keyserver/mod.rs`.

**Produces:** `POST /files` (raw body, content type) → `{"url": …}`; and
```rust
pub fn presign(creds: &S3Creds, method: &str, host: &str, path: &str, region: &str,
    expires_secs: u32, now: SystemTime) -> String;   // SigV4 query signing, hmac + sha2
```
Key `friends/{userId}/{32 random hex}.{png|pdf|pptx}`. Check content type and magic bytes. Upload with a presigned PUT, answer with a presigned GET valid 604800 s. Counts as `Upload`.

- [ ] Tests: `presign_matches_the_aws_documented_example` (access key `AKIAIOSFODNN7EXAMPLE`, secret `wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY`, `GET examplebucket.s3.amazonaws.com/test.txt`, `us-east-1`, 86400 s, `20130524T000000Z` → signature `aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404`); `wrong_type_or_over_10_mb_is_refused`; `the_server_picks_the_name_under_the_user`; `upload_counts_against_the_limit`.
- [ ] See them fail, implement, see them pass. Commit `feat(server): file uploads`.

### Task 7: The `nexus-server` program and invite commands

**Files:** create `src/bin/nexus-server.rs`, `src/keyserver/config.rs`, `tests/nexus_server.rs`; add the `[[bin]]`.

**Produces:**
```
nexus-server serve --env <file>
nexus-server invite add|remove <email> --env <file>
nexus-server invite list --env <file>
nexus-server usage --env <file>
```
Env file keys: `MONGO_URI`, `JWT_SECRET`, `FIREBASE_PROJECT_ID`, `SESSIONS_FILE`, `LISTEN` (default `127.0.0.1:8080`), `GROQ_API_KEY`, `MISTRAL_API_KEY`, `OPENROUTER_API_KEY`, `OPENCODE_ZEN_API_KEY`, `AWS_BEARER_TOKEN_BEDROCK`, `BEDROCK_REGION` (default `eu-north-1`), `TAVILY_API_KEY`, `S3_BUCKET`, `S3_REGION`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `ALLOW_<PROVIDER>` (comma list), `LIMIT_<KIND>`. Process environment overrides the file. `invite` and `usage` need only `MONGO_URI`. The internal service key is random at each start.

- [ ] Tests: `a_mongo_uri_without_a_named_database_is_refused` (also `test`); `a_provider_without_a_key_is_not_offered`; `invite_add_lowercases_the_email`; `startup_output_names_providers_and_no_values`; `missing_jwt_secret_names_the_variable_only`.
- [ ] See them fail, implement, see them pass, and repeat the zigbuild of Task 1 for `nexus-server`. Commit `feat(server): nexus-server binary and invite commands`.

### Task 8: Agent: provider addresses, uploads and limit replies

**Files:** create `backend/services/agent/config/relay.js`, `config/relay.test.mjs`; modify `config/llm.js`, `config/s3.js`, `vector/vectorStore.js`, `agents/search.agent.js`, `agents/pdf.agent.js`, `agents/ppt.agent.js`, `controllers/agentController.js`, `index.js`.

**Settings, all optional:** `NEXUS_RELAY=1`, `GROQ_BASE_URL`, `MISTRAL_BASE_URL` (chat and embeddings), `OPENROUTER_BASE_URL`, `OPENCODE_ZEN_BASE_URL` (exists), `BEDROCK_ENDPOINT`, `TAVILY_BASE_URL`, `NEXUS_UPLOAD_URL`.

**Produces:** `relayMode()`, `watchLimits(fn)` (AsyncLocalStorage per request), `limitHit() -> string | null`, `installLimitWatch()` (wraps `globalThis.fetch` before any client is built).

- In relay mode turn retries off: Groq `maxRetries: 0`, ChatOpenAI `maxRetries: 0`, Bedrock `maxAttempts: 1`.
- Bedrock with `BEDROCK_ENDPOINT` passes its own `BedrockRuntimeClient` (endpoint, bearer token, one attempt, a middleware that records `x-nexus-limit`), because `endpointHost` forces https.
- `@aws-sdk/client-bedrock-runtime` becomes a direct dependency in `package.json` at the version already installed.
- With `NEXUS_UPLOAD_URL`, `uploadToS3` posts the bytes there with `x-nexus-service-key` and returns `url`.
- `decideFailure`: if `limitHit()`, answer 429 `RATE_LIMITED` with the server's message. `pdf` and `ppt` rethrow on a refused upload instead of answering "No PDF file was created". The image agent keeps its Pollinations fallback.

- [ ] Tests (`node --test`, stubbed `fetch`; a loopback server for Bedrock): `without_relay_settings_every_client_calls_the_provider`; `each_client_calls_its_relay_address` (`…/relay/groq/openai/v1/chat/completions`, `…/relay/mistral/v1/chat/completions`, `…/relay/mistral/v1/embeddings`, `…/relay/openrouter/api/v1/chat/completions`, `…/relay/opencode/zen/v1/chat/completions`, `…/relay/bedrock/model/{id}/converse`, `…/relay/tavily/search`); `a_daily_limit_becomes_RATE_LIMITED_after_one_call`; `a_provider_429_stays_MODEL_UNAVAILABLE`; `a_refused_pdf_upload_shows_the_limit`; `a_refused_image_upload_uses_pollinations`.
- [ ] See them fail, implement, see the whole agent suite pass. Commit `feat(agent): configurable provider addresses and limit replies`.

### Task 9: Desktop relay and remote session check

**Files:** create `src/relay.rs`, `tests/relay.rs`; modify `src/gateway/config.rs:55-62`, `src/gateway/mod.rs:283-317`, and the `GatewayConfig` literals.

**Produces:**
```rust
// gateway
pub trait RemoteSession: Send + Sync {
    fn check<'a>(&'a self, token: &'a str) -> BoxFut<'a, Result<String, SessionRefusal>>;  // userId
}
pub enum SessionRefusal { Unauthorized, Unreachable }
// GatewayConfig gains `pub remote: Option<Arc<dyn RemoteSession>>`
// relay
pub struct Relay;  // implements RemoteSession
impl Relay {
    pub fn new(server: Uri, client: HttpsClient, service_key: Secret) -> Arc<Self>;
    pub fn auth_router(self: &Arc<Self>) -> Router;   // 8001: /api, /google, /logout, /me
    pub fn chat_router(self: &Arc<Self>) -> Router;   // 8002: chat routes, /relay/{provider}/…, /relay/files
}
```
`/relay/{provider}/x` forwards to `{server}/p/{provider}/x` and `/relay/files` to `{server}/files`, with bodies up to 20 MB.

Rules: every route but `GET /api` needs the internal key (`x-nexus-service-key`, `Authorization: Bearer`, or Tavily `api_key`), else 403. Remove the key, `Authorization` and `x-user-id` before forwarding. A request with no cookie gets the stored token; with no token, 401 `Sign in again.`. The token is stored only after a successful check, in memory, and forgotten on logout. A check is cached 60 s; the server's 401 or 403 → 401; unreachable → 503 `The key server is not reachable.`. Timeouts: 10 s to connect, 180 s per request.

- [ ] Tests (fake server on loopback): `agent_call_without_a_token_says_sign_in_again`; `calls_without_the_internal_key_are_refused`; `browser_cookie_is_forwarded_and_identity_headers_are_not`; `agent_calls_carry_the_last_checked_token`; `session_check_is_cached_for_60_seconds`; `removed_friend_gets_401_after_the_cache`; `logout_forgets_the_token`; `unreachable_server_is_503`.
- [ ] See them fail, implement, see them pass with all gateway tests. Commit `feat: loopback relay and remote session check`.

### Task 10: Run modes and "I was invited"

**Files:** create `src/modes.rs`; modify `src/services.rs:89-124,1444-1530`, `src/core/config.rs:26-36`, `src/core/lifecycle.rs:962-1020`, `src/window.rs`, `src/bridge.js`, `build.rs`, `tauri.conf.json`, `desktop/build-tauri.mjs`, `frontend/src/components/ServicesGate.jsx`, `frontend/scripts/services-gate.test.mjs`.

**Produces:**
```rust
pub enum RunMode { Project, Invited, OwnKeys }        // settings.json "runMode"; absent = Project if a folder is set
// CoreConfig gains `pub remote: Option<RemoteCore>`
pub struct RemoteCore { pub auth: Router, pub chat: Router }   // apply_config installs them, no database
pub fn invited_agent_env(providers: &[String], service_key: &str, local_app_data: &Path) -> AgentEnv;
```
The start screen keeps a way to switch mode while services are stopped. Bridge command `nexus_set_run_mode(mode)`, refused while services run; `nexus_status` adds `runMode` and `invitedAvailable`. Build-time `NEXUS_KEY_SERVER_URL` and `NEXUS_FIREBASE_PROJECT_ID` through `option_env!` (`build.rs` adds `rerun-if-env-changed`; `build-tauri.mjs` sets the project ID from `VITE_FIREBASE_PROJECT_ID`). Without a server URL the invited choice is not shown. Fixed folder: `%LOCALAPPDATA%\Nexus AI\Standalone`.

Invited start: `GET {server}/health` → relay, Cookbook state and certificate under the fixed folder, gateway with `remote`, agent environment with keys only for offered providers, each equal to the internal key, and relay addresses. No Docker command runs.

- [ ] Tests: `invited_agent_env_holds_no_secret` (every key equals the internal key; addresses start `http://127.0.0.1:8002/relay`; no `MONGO_URI`, no `AWS_ACCESS_KEY_ID`); `providers_the_server_lacks_get_no_key`; `invited_start_runs_no_compose_command`; `invited_start_reports_an_unreachable_server`; `remote_core_is_configured_without_a_database`; `run_mode_is_remembered`; gate test: the three choices render before the folder button.
- [ ] See them fail, implement, see Rust, gate and frontend tests pass and the frontend build succeed. Commit `feat: run modes and invited mode`.

### Task 11: "Use my own keys"

**Files:** create `src/credentials.rs`, `tests/credentials.rs`, `frontend/src/components/OwnKeysForm.jsx`; modify `src/modes.rs`, `src/window.rs`, `src/bridge.js`, `build.rs`, `tauri.conf.json`, `ServicesGate.jsx`, `Cargo.toml` (windows-sys feature `Win32_Security_Credentials`).

**Produces:**
```rust
pub trait SecretStore: Send + Sync { /* get(name) -> Option<Secret>; set(name, value); delete(name) */ }
pub struct WindowsCredentials;   // new(prefix): generic credential "{prefix}/{name}", ≤ 2560 bytes
pub struct MemorySecrets;
```
Stored names: `MONGO_URI`, `GROQ_API_KEY`, `MISTRAL_API_KEY`, `OPENROUTER_API_KEY`, `OPENCODE_ZEN_API_KEY`, `TAVILY_API_KEY`, `AWS_BEARER_TOKEN_BEDROCK`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_REGION`, `AWS_S3_BUCKET`, plus generated `JWT_SECRET` and `NEXUS_SERVICE_KEY`. Commands `nexus_save_keys(values)` (empty string deletes; unknown names and generated names refused), `nexus_key_status()` (names only), `nexus_clear_keys()`. No command returns a value. The start screen has a "Change keys" button that reopens the form.

- [ ] Tests: `round_trip_in_credential_manager` (prefix `NexusAI-test/<random>`, deleted afterwards); `unknown_and_oversize_values_are_refused`; `status_lists_names_only`; `own_keys_start_needs_a_mongo_uri`; `generated_secrets_are_made_once`; `own_keys_agent_env_uses_stored_keys_and_no_relay_settings`; `own_keys_start_runs_no_compose_command`.
- [ ] See them fail, implement, see them pass and the frontend build succeed. Commit `feat: run with your own keys`.

### Task 12: Deployment kit (no VM change yet)

**Files:** create `deploy/keyserver/{build.ps1,deploy.ps1,setup.sh,nexus-server.service,Caddyfile,server.env.example,README.md}`.

- `build.ps1 -Arch x64|arm64` builds with zigbuild and prints the SHA-256.
- `deploy.ps1 -Server <ip> -Domain <name>.duckdns.org -Identity <ssh key> -Arch …` copies the binary and runs `setup.sh`. It never copies a secrets file; the owner writes `/etc/nexus/server.env` (root, 0600) on the VM.
- `setup.sh` (Ubuntu 24.04, safe to rerun): user `nexus`, systemd unit reading `EnvironmentFile`, hardening (`NoNewPrivileges`, `ProtectSystem=strict`, `ProtectHome`, writable state folder only), Caddy, and ports 80 and 443 opened in the image's own iptables rules as well as 22. The server listens on loopback behind Caddy.

- [ ] Verify: `bash -n setup.sh`; `build.ps1 -Arch x64` and `-Arch arm64` produce ELF binaries for that architecture; `git grep` finds no address or secret in `deploy/`. Commit `feat(deploy): key server setup`.

### Task 13: Gates before deployment

- [ ] Full Rust and Node suites, `cargo fmt --check`, Clippy `-D warnings` with and without default features, release build and hash (`final-check.ps1`).
- [ ] Replays twice each: originals 98/98, Stage 3 extras 25/25, Stage 4 extras 10/10, Stage 5 22/22; reset the test database after each; `node rust/stage0/secret-scan.mjs`.
- [ ] Whole-branch security review (independent): identity, invite and limit enforcement, key handling, the relay.

### Task 14: Deployment and proofs (owner gate)

Owner first: Oracle account and VM (Ubuntu 24.04) with ports 80 and 443 in the security list, SSH key; a DuckDNS name; an Atlas database user limited to the friends' database, and the VM's address on the access list; separate provider keys with spending limits; an AWS key limited to `friends/` in the bucket; friends' emails; a scratch MongoDB string for the own-keys proof.

- [ ] Deploy, then check `GET https://<domain>/health` and that ports other than 22, 80, 443 are closed.
- [ ] Check the Mongo invite and count stores against the friends' database: invite add, list, remove; a lowered limit refuses the next call.
- [ ] Desktop proof, invited mode, empty profile: sign-in, chat, history, search, coding, image, PDF, slides, document question; removal signs out within 60 s.
- [ ] Desktop proof, own-keys mode, empty profile.
- [ ] Search the built app, the invited-mode data folder, the agent's environment and the logs for every server secret: no match.
- [ ] Measure the added delay: 20 chat calls direct and through the server, median and 95th percentile.
- [ ] Project-folder mode: the owner's app starts and chats as before.

### Task 15: Record

- [ ] `rust/stage6/RESULTS.md`, Obsidian copy, roadmap and index. State what friends need that does not exist yet: the installer (Stage 7). `deploy/keyserver/README.md` and the results note say that the owner can read friends' chats and files, so friends are told before they are invited.
- [ ] Ask the owner about merge and push. Rollback is the Stage 5 build.
