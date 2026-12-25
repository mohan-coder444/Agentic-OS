# Stage 5 Implementation Plan: agent sidecar, embedded vectors, no Redis

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The desktop app runs the agent as a bundled Node sidecar, keeps vectors and sign-in sessions in the Rust core, and no longer starts the agent, Redis or ChromaDB containers.

**Architecture:** A new `core::vectors` store (exact squared-L2 search over a JSON file) is served on a new keyed loopback port 8007; the agent keeps embedding text and calls it instead of Chroma. A `core::session_store::SessionStore` (memory plus file) replaces `gateway::session::RedisClient` in auth, sessions and the gateway, shared by one `Arc` because the app runs core and gateway in one process; `nexus-core` gains an in-process gateway so replays test the same shape. `desktop/src-tauri/src/sidecar.rs` starts `node.exe` with the agent in a Windows Job Object.

**Tech Stack:** Rust (tokio, axum 0.8, serde_json, sha2, windows-sys 0.60), Node 22 LTS for the sidecar, existing `rust-anything app replay` harness.

**Spec:** `docs/superpowers/specs/2026-12-24-stage-5-agent-design.md` (approved 2026-12-24). Also read `rust/HANDOFF-STAGE5.md`.

## Global Constraints

- Every cargo shell: `CARGO_TARGET_DIR=C:\nexus-target\stage3`, `CARGO_BUILD_JOBS=2`, `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`. Rust tests run through `isolated-cargo.ps1`; use `RUST_TEST_THREADS=2` when RAM is tight.
- Stop if C: has under 8 GiB free. Never create `desktop/src-tauri/target`. Build the desktop frontend (both pages) before Rust tests.
- No new crates. Allowed features on the existing `windows-sys`: `Win32_System_JobObjects`, `Win32_System_Threading`, `Win32_Security`, `Win32_Foundation`, `Win32_System_Diagnostics_ToolHelp`. The owner approved ToolHelp on 2026-12-24 so the app can find and resume the suspended agent thread after assigning the process to its Windows job.
- Live ports 8001-8006 keep their roles; new live port 8007 (vectors, both loopbacks, service key required). Agent sidecar keeps 8003, both loopbacks. Replay ports stay in 181xx; vectors use 18107.
- Paths: vectors `%LOCALAPPDATA%\Nexus AI\Vectors\cortex_docs.json` (+ `.sha256`), sessions `%LOCALAPPDATA%\Nexus AI\Sessions\sessions.json`, uploads `%LOCALAPPDATA%\Nexus AI\Agent\uploads`, agent log `%LOCALAPPDATA%\Nexus AI\Agent\agent.log` (cap 5 MiB, one rotation). All derive from `LOCALAPPDATA`.
- Session key format stays `session:<sid>`, TTL 7 days (`SESSION_TTL_SECONDS = 604800`). Agent memory TTL 86400 s, rate-limit window 60 s (unchanged JS).
- Replays touch only the database `nexus_rust_record`; run `node rust/stage0/reset-test-db.mjs` after every replay. Never write production Atlas collections.
- Never print or copy secrets, service keys, the Mongo URI, JWTs, session ids, or document text from the real store. UI shows fixed labels only.
- Owner gates (ask each time): Docker use for recording, reading the live Chroma for the real export, the proof window, the live transition, rollback exercise, merge, push, any deletion. Never use G:.
- Models: implementers and reviewers `magpie/kiro/claude-sonnet-5.5#high`; Haiku `magpie/kiro/claude-haiku-5.5` for small mechanical checks; DeepSeek `magpie/commandcode-plan/deepseek/deepseek-v4.1-flash` only after 2026-12-26; Muse `opencode/muse-ember-1.1-free` for scoped reviews. No paid or Astra fallback.

## Review Focus

1. Vector file missing, truncated or with a wrong `.sha256`: routes answer 503 `VECTOR_UNAVAILABLE`, the file is left as is, nothing returns an empty result. Test in Task 1 (`corrupt_file_is_unavailable_not_empty`).
2. Two ingests at once: both sets of records persist; a crash between temp write and rename leaves the previous file valid. Test in Task 1 (`concurrent_adds_lose_nothing`, `interrupted_write_keeps_previous_file`).
3. Dimension mismatch (stub 768 vs real 1024): the whole add is refused, nothing written. Test in Task 1 (`mismatched_dimension_refuses_whole_batch`).
4. Session file corrupt at startup: moved aside to `sessions.json.corrupt-<unix>`, store starts empty, fixed label logged; app still starts. Test in Task 4 (`corrupt_session_file_is_set_aside`).
5. App killed while the sidecar runs: `node.exe` dies with it (Job Object), and the next start finds 8003 free. Test in Task 6 (`job_object_kills_child_when_handle_drops`).

---

### Task 0: Record RC3 behaviour for the Stage 5 extras (owner gate: Docker)

Originals already cover `/agent/run`, `/upload`, `/vector/ingest|search|docs`, `/agents`, `/api`, `/ledger`, `/models` (24 files). This task records only what they miss, against RC3 in the isolated `nexus-record` stack, using `rust/stage0/start-rc3.mjs` and `rust/stage0/model-stub.mjs` (stub embedder, 768 dims).

**Files:**
- Create: `rust/stage5/build-extra.mjs`, `rust/stage5/build-extra.test.mjs`, `rust/stage5/inputs-extra.jsonl`, `rust/app-cases-stage5/` (recorded), `rust/stage5/README.md`
- Pattern: `rust/stage4/build-extra.mjs`

- [ ] **Step 1:** Ask the owner for Docker use for the isolated `nexus-record` stack. Do not proceed without it.
- [ ] **Step 2:** Write `build-extra.test.mjs` asserting the input list contains exactly these cases, each with synthetic users `access-test-a` / `access-test-b` and marker text: `search_rate_limit_sixth_call_429` (six `/agent/run` with agent `search`, sixth answers 429 with `code: RATE_LIMITED`, `agent`, `limit: 5`, `resetIn`), `memory_reused_within_conversation` (two `/agent/run` in one conversation; second prompt sent to the stub contains the first exchange), `vector_k_respected` (`k: 1` and `k: 5` over 6 docs), `vector_search_other_user_empty` (5b), `vector_metadata_cannot_set_owner` (6a), `vector_foreign_write_lands_under_writer` (6b), `vector_ingest_ok` (5a), `vector_embedder_down_503` (stub embed answers 500 → ingest and search 503 `VECTOR_UNAVAILABLE`), `vector_docs_count_after_ingest`, `upload_pdf_chunks_counted`.
- [ ] **Step 3:** Run `node --test rust/stage5/build-extra.test.mjs`; expect FAIL (module missing). Implement `build-extra.mjs`; expect PASS.
- [ ] **Step 4:** Record twice against RC3 with `rust-anything app record` in the throwaway root (recipe in the handoff). Expectations come from RC3 only. Mask: session ids, conversation ids, upload file names, timestamps, `resetIn` (range 1-60).
- [ ] **Step 5:** `node rust/stage0/reset-test-db.mjs`; `node rust/stage0/secret-scan.mjs` → "N secrets checked, 0 matches". Commit `rust/stage5/*` and `rust/app-cases-stage5/`.

### Task 1: Embedded vector store `core::vectors`

**Files:**
- Create: `desktop/src-tauri/src/core/vectors/mod.rs`, `desktop/src-tauri/src/core/vectors/file.rs`
- Modify: `desktop/src-tauri/src/core/mod.rs` (add `pub mod vectors;`)
- Test: unit tests in both files

**Interfaces (Produces):**
- `pub struct NewRecord { pub id: String, pub document: String, pub metadata: serde_json::Map<String, Value>, pub embedding: Vec<f32> }`
- `pub enum VectorError { Unavailable, DimensionMismatch { expected: usize, got: usize }, InvalidMetadata(&'static str), Conflict }` (no file contents in messages)
- `pub struct VectorStore` (`Send + Sync`), `pub fn open(dir: &Path, collection: &str) -> Result<VectorStore, VectorError>` (missing file → empty store with no dimension; bad hash/JSON → `Unavailable` on every call), `pub fn add(&self, records: Vec<NewRecord>) -> Result<(), VectorError>`, `pub fn query(&self, embedding: &[f32], user_id: &str, k: usize) -> Result<Vec<String>, VectorError>` (documents, nearest first), `pub fn count(&self, user_id: &str) -> Result<usize, VectorError>`, `pub fn import(dir: &Path, collection: &str, file: ImportFile) -> Result<usize, VectorError>` (refuses an existing non-empty store with `Conflict`).
- File shape: `{ "version": 1, "collection", "embedder", "dimension", "distance": "l2", "records": [{ "id", "document", "metadata", "embedding" }] }`; `<collection>.json.sha256` holds lowercase hex of the JSON bytes.

- [ ] **Step 1:** Write failing tests: `query_orders_by_squared_l2_f32`, `ties_keep_insertion_order`, `query_filters_by_user_id`, `k_larger_than_matches_returns_all`, `count_by_user`, `mismatched_dimension_refuses_whole_batch`, `nested_metadata_is_invalid`, `concurrent_adds_lose_nothing` (two threads × 50 records → reopen → 100), `interrupted_write_keeps_previous_file` (leave a stray `.tmp`, reopen → previous records), `corrupt_file_is_unavailable_not_empty` (flip one byte; `query` and `count` → `Unavailable`), `reopen_round_trips_f32_exactly`, `import_refuses_non_empty_store`.
- [ ] **Step 2:** Run `isolated-cargo.ps1 test --lib core::vectors`; expect FAIL.
- [ ] **Step 3:** Implement. Distance is `Σ (a_i - b_i)²` in `f32`. One `std::sync::Mutex` around the in-memory records; each `add` writes `<file>.tmp`, fsyncs, writes the hash file the same way, renames both. Metadata values must be string, number or bool.
- [ ] **Step 4:** Run the tests; expect PASS. Run `cargo fmt --check` and `clippy --all-targets -D warnings`.
- [ ] **Step 5:** Commit `feat(core): embedded vector store`.

### Task 2: Vector routes on port 8007

**Files:**
- Create: `desktop/src-tauri/src/core/vectors/routes.rs`
- Modify: `desktop/src-tauri/src/core/lifecycle.rs` (listener and ownership like the Cookbook's 8004), `desktop/src-tauri/src/core/standalone.rs` and `desktop/src-tauri/src/bin/nexus-core.rs` (flags `--vectors-port <u16>`, `--vectors-dir <path>`)
- Test: `routes.rs` unit tests, `desktop/src-tauri/src/core/lifecycle/` ownership test for 8007

**Interfaces:**
- Consumes: Task 1 `VectorStore`.
- Produces (all require `x-nexus-service-key`, else 401 as other keyed routes; JSON only):
  - `POST /vectors/cortex_docs/add` body `{ "records": [NewRecord] }` → `200 { "added": n }`
  - `POST /vectors/cortex_docs/query` body `{ "embedding": [f32], "userId": str, "k": 1..=20 }` → `200 { "documents": [str] }`
  - `GET /vectors/cortex_docs/count?userId=<str>` → `200 { "count": n }`
  - `VectorError::Unavailable` → `503 { "message": "Vector store unavailable", "code": "VECTOR_UNAVAILABLE", "retryable": true }`; `DimensionMismatch` → `400 { "code": "INVALID_INPUT" }`.
- `pub fn router(store: Arc<VectorStore>, key: Secret) -> axum::Router`

- [ ] **Step 1:** Failing tests: `unkeyed_request_is_refused`, `add_query_count_round_trip`, `unavailable_maps_to_503_body`, `k_out_of_range_is_400`, `body_over_8_mib_is_413`, `listens_on_both_loopbacks_only` (lifecycle).
- [ ] **Step 2:** Run; expect FAIL. Implement; run; expect PASS. fmt, Clippy.
- [ ] **Step 3:** Commit `feat(core): keyed vector routes on 8007`.

### Task 3: Agent uses the core vector store

**Files:**
- Modify: `backend/services/agent/vector/vectorStore.js` (drop `chromadb`; keep embedder code and the test seam), `backend/services/agent/package.json` and lockfile (remove `chromadb`)
- Test: `backend/services/agent/vector/vectorStore.test.mjs` (extend or create; use `node:test`)

**Interfaces:** Consumes Task 2 routes. Env: `VECTOR_SERVICE_URL` (default `http://127.0.0.1:8007`), `NEXUS_SERVICE_KEY`. Exports unchanged: `addDocuments(newDocs, userId)`, `similaritySearch(query, k = 3, userId)`, `listDocs(userId)`, `__setVectorBackendForTest`.

- [ ] **Step 1:** Failing tests against a local fake 8007 server: `ingest_sends_embeddings_and_owner_last`, `search_joins_with_separator` (`"\n---\n"`), `search_without_user_returns_empty_string`, `core_503_makes_add_throw`, `list_docs_unavailable_returns_count_0_with_error`, `service_key_header_sent`.
- [ ] **Step 2:** Run `node --test backend/services/agent/vector/`; expect FAIL. Implement with `fetch`; expect PASS. Run the full agent Node suite.
- [ ] **Step 3:** Commit `feat(agent): vectors through the core store`.

### Task 4: Sessions in the core, Redis removed

**Files:**
- Create: `desktop/src-tauri/src/core/session_store.rs`
- Modify: `desktop/src-tauri/src/core/sessions.rs`, `core/auth.rs`, `core/config.rs`, `core/standalone.rs`, `core/lifecycle.rs`, `gateway/mod.rs`, `gateway/config.rs`, `gateway/session.rs` (delete the RESP client and `RedisTarget`), `bin/nexus-core.rs` (add `--gateway-port <u16>` serving the gateway in-process with the same store; add `--sessions-file <path>`; remove `--redis`), `services.rs` (drop `REDIS_PORT`, Redis password from redaction list stays harmless but unused config goes), `Cargo.toml` (remove the `nexus-gateway` bin and delete `src/bin/nexus-gateway.rs`)
- Test: `session_store.rs` unit tests; update existing auth, gateway and lifecycle tests that used the stub Redis

**Interfaces (Produces):**
- `pub struct SessionStore`, `pub fn open(path: &Path) -> SessionStore` (never fails; see Review Focus 4), `pub async fn get(&self, key: &str) -> Result<Option<String>, StoreError>`, `pub async fn set_ex(&self, key: &str, value: &str, seconds: u64) -> Result<(), StoreError>`, `pub async fn del(&self, key: &str) -> Result<(), StoreError>`, `pub fn prune_expired(&self)`. `StoreError` keeps RC3's 503 mapping where `RedisError` was used. Shared as `Arc<SessionStore>` by core auth and the gateway.
- `sessions::create(store: &SessionStore, user_id: &str)`, `remove(store, sid)`, `end_session(store, token, secret)` keep their behaviour.

- [ ] **Step 1:** Failing tests: `set_get_del_round_trip`, `expired_entry_is_a_miss`, `survives_reopen`, `prune_runs_on_open_and_hourly`, `corrupt_session_file_is_set_aside`, `write_is_atomic_temp_then_rename`, `gateway_and_auth_share_one_store` (sign in through auth, gateway accepts the cookie), `nexus_core_gateway_flag_serves_8005_shape`.
- [ ] **Step 2:** Run; expect FAIL. Implement; replace every `RedisClient` use; delete the RESP client. Run the full Rust suite; expect PASS. fmt, Clippy.
- [ ] **Step 3:** Commit `feat(core): sessions in the core, Redis removed`.

### Task 5: Agent desktop mode (bind, uploads, memory text)

**Files:**
- Modify: `backend/services/agent/index.js` (listen on each host in `HOST`, comma list, default `127.0.0.1,::1`), `backend/services/agent/config/multer.js` (`AGENT_UPLOAD_DIR`, created if missing; default unchanged `config/temp` when unset), `backend/shared/redis/redis.js` (warning text when `REDIS_URL` unset: `"[session] REDIS_URL not set — using in-process store (desktop mode)"`)
- Test: `backend/services/agent/index.test.mjs`, `config/multer.test.mjs`

- [ ] **Step 1:** Failing tests: `listens_on_each_host_in_HOST`, `does_not_listen_on_lan_address`, `upload_dir_from_env_is_created`, `memory_and_limits_work_without_redis_url` (rate-limit sixth `search` call throws `RATE_LIMITED`).
- [ ] **Step 2:** Run; expect FAIL. Implement; expect PASS. Full Node suite.
- [ ] **Step 3:** Commit `feat(agent): desktop mode bind and upload folder`.

### Task 6: Sidecar lifecycle in the app

**Files:**
- Create: `desktop/src-tauri/src/sidecar.rs`
- Modify: `desktop/src-tauri/src/lib.rs`, `desktop/src-tauri/src/services.rs` (stop starting `agent`, `redis`, `chromadb`; `SERVICE_NAMES` no longer lists `agent`), `desktop/src-tauri/src/main.rs`, `desktop/src-tauri/src/window.rs` or the existing status bridge (fixed labels), `desktop/src-tauri/Cargo.toml` (windows-sys features), `docker-compose.yml` (agent, redis, chromadb under a `legacy` profile so a plain `up` no longer starts them; attendance services unchanged)
- Test: unit tests in `sidecar.rs` using a fake `node.exe` (a small test binary or `cmd` script that serves `GET /api`)

**Interfaces (Produces):**
- `pub struct SidecarPaths { pub node: PathBuf, pub agent_dir: PathBuf }`; `pub fn locate(exe_dir: &Path) -> Result<SidecarPaths, SidecarError>` (looks only in `<exe_dir>\sidecar\node\node.exe` and `<exe_dir>\sidecar\agent\index.js`; dev override env `NEXUS_SIDECAR_DIR`)
- `pub fn agent_env(root_env: &BTreeMap<String,String>, agent_env: &BTreeMap<String,String>, local_app_data: &Path) -> Vec<(String,String)>`: drops `REDIS_URL`, `REDIS_PASSWORD`, `CHROMA_URL`; sets `PORT=8003`, `HOST=127.0.0.1,::1`, `CHAT_SERVICE_URL=http://127.0.0.1:8002`, `COOKBOOK_SERVICE_URL=http://127.0.0.1:8004`, `VECTOR_SERVICE_URL=http://127.0.0.1:8007`, `LOCAL_LLM_URL=http://127.0.0.1:11434/v1`, `OLLAMA_EMBED_URL=http://127.0.0.1:11434/v1`, `AGENT_UPLOAD_DIR=<lad>\Nexus AI\Agent\uploads`; removes `NODE_EXTRA_CA_CERTS`. Does not read `PATH`.
- `pub async fn start(paths: &SidecarPaths, env: Vec<(String,String)>, log: &Path) -> Result<SidecarHandle, SidecarError>`: refuses when 8003 is taken on either loopback; `CREATE_NO_WINDOW`; assigns the child to a Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`; health `GET http://127.0.0.1:8003/api` within 30 s.
- `impl SidecarHandle { pub async fn stop(self, bound: Duration) ; pub fn exited(&self) -> bool }` (stop: graceful then kill; whole stop at most `bound`, app uses 10 s).
- `SidecarError` → fixed labels: `PortInUse` "Agent port 8003 is already in use, probably by the old Nexus AI agent container. Stop that container (for example with docker stop), then start again" (changed from "Agent port 8003 is in use" after the whole-branch review), `Missing` "Agent files are missing", `Unhealthy` "Agent did not become healthy", `Exited` "Agent stopped unexpectedly". Log lines never reach the UI.

- [ ] **Step 1:** Failing tests: `locate_ignores_path`, `env_drops_redis_and_chroma_and_sets_loopback_urls`, `env_keeps_api_keys_unprinted` (Debug of the env redacts values), `port_in_use_refuses_start`, `health_timeout_is_unhealthy`, `stop_is_bounded_when_child_ignores_signal`, `job_object_kills_child_when_handle_drops`, `crash_reports_exited_and_start_again_works`, `services_no_longer_start_agent_redis_chroma`.
- [ ] **Step 2:** Run; expect FAIL. Implement; expect PASS. Full Rust suite, fmt, Clippy.
- [ ] **Step 3:** Commit `feat(desktop): agent sidecar lifecycle`.

### Task 7: Sidecar folder assembly

**Files:**
- Create: `rust/stage5/build-sidecar.mjs`, `rust/stage5/build-sidecar.test.mjs`

**Interfaces:** `node rust/stage5/build-sidecar.mjs --out <dir>` produces `<dir>\sidecar\node\node.exe` and `<dir>\sidecar\agent\` (agent source without tests, `shared\` beside it so `../../../shared` imports resolve as `agent\..\..\shared` is laid out identically to the repo, production `node_modules` via `npm ci --omit=dev`). Node version: the newest 22.x on nodejs.org at task time, pinned with its `node-v22.x.y-win-x64.zip` SHA-256 from that release's `SHASUMS256.txt`, both written as constants in the script. Download goes to the opencode temp folder; mismatch aborts.

- [ ] **Step 1:** Failing tests: `refuses_hash_mismatch`, `layout_matches_locate` (paths `locate()` expects), `excludes_tests_and_env_files` (no `.env*`, no `*.test.*`), `no_chromadb_or_ioredis_required_at_runtime` (ioredis may remain installed; `chromadb` absent).
- [ ] **Step 2:** Run; expect FAIL. Implement; expect PASS. Build into the opencode temp folder and start the agent with the bundled node against fakes once.
- [ ] **Step 3:** Commit `build(stage5): sidecar folder assembly`.

### Task 8: Chroma export and import

**Files:**
- Create: `rust/stage5/export-chroma.mjs`, `rust/stage5/export-chroma.test.mjs`, `desktop/src-tauri/src/bin/nexus-vector-import.rs`, `rust/stage5/compare-vectors.mjs`
- Modify: `desktop/src-tauri/Cargo.toml` (new bin)

**Interfaces:**
- `node rust/stage5/export-chroma.mjs --chroma <url> --out <dir>`: reads `cortex_docs` (paged, `include: documents, embeddings, metadatas`) into `cortex_docs.export.json` plus `manifest.json` `{ count, dimension, embedder: "mistral", sha256 }`; writes `odysseus-backup.json` with the three `odysseus_*` collections as-is. Read-only (GET and `/get` POST only; test asserts no other method is sent). Prints counts only.
- `nexus-vector-import --export <dir> --vectors-dir <dir>`: exit 0 imported or identical no-op, 3 conflict (nothing changed), 2 invalid manifest/hash/dimension. Uses Task 1 `VectorStore::import`.
- `node rust/stage5/compare-vectors.mjs --chroma <url> --core <url> --export <dir>`: for every user id in the export and every exported embedding of that user, query both with `k: 3`; prints `N queries, M identical` and exits 1 on any difference. Never prints text.

- [ ] **Step 1:** Failing tests (fake Chroma server and temp dirs): `export_pages_until_done`, `export_is_read_only`, `manifest_hash_matches`, `odysseus_backup_written`, `import_identical_is_noop`, `import_conflict_exit_3`, `import_bad_hash_exit_2`, `compare_reports_difference_exit_1`.
- [ ] **Step 2:** Run; expect FAIL. Implement; expect PASS.
- [ ] **Step 3:** Commit `feat(stage5): Chroma export, vector import and comparison`.
- [ ] **Step 4 (owner gate):** Ask before reading the live Chroma on 8100. Export to `D:\AisOS-projects\Nexus-Stage2-Runtime\stage5-export\`, import into an isolated vectors dir, run `compare-vectors.mjs` against a core started on 18107 with that dir. Record counts in the task report only.
- [ ] **Step 5 (owner approved 2026-12-24):** Keep strict comparison as the default. Test and run `--verify-equivalence` to report strict matches, equivalent results and failures separately. Require owner-scoped IDs, identical ordered text from Chroma and Rust matching the export, and an absolute squared L2 gap below 0.00001 for each differing ID pair using f32 arithmetic. Any other difference blocks migration.

### Task 9: Stage 5 replay starter and Half gate

**Files:**
- Create: `rust/stage5/start-rust-core.mjs`, `rust/stage5/start-rust-core.test.mjs`
- Pattern: `rust/stage4/start-rust-core.mjs` (keep its database guard, TLS init and Cookbook ports)

**Behaviour:** no Redis, Chroma or agent container. Seeds the fixed sessions from `rust/stage0/sessions.mjs` (`sessionCommands`) into a `sessions.json` written in `SessionStore`'s format under the run's `LOCALAPPDATA`. Starts `nexus-core` with `--gateway-port 18005`-equivalent replay ports and `--vectors-port 18107`, then the native agent (`node backend/services/agent/index.js`) with Task 6's env shape pointed at replay ports and `model-stub.mjs`. Compose files are still copied into the throwaway root because the attendance cases use them.

- [ ] **Step 1:** Failing tests: `refuses_other_database_names`, `writes_sessions_file_not_redis`, `starts_no_containers_except_attendance`, `agent_env_has_no_redis_or_chroma`.
- [ ] **Step 2:** Run; expect FAIL. Implement; expect PASS.
- [ ] **Step 3:** Run all four suites once each (originals 98, Stage 3 25, Stage 4 10, Stage 5 extras) with `node rust/stage4/compare-cookbook.mjs` for originals. Expected 100%, zero skipped, no fallback. Reset the test DB after each. Record any first failure separately.
- [ ] **Step 4:** Commit `test(stage5): replay starter without Redis or Chroma`.

### Task 10: Access checks for the new shape

**Files:**
- Modify: `frontend/scripts/verify-access-control.mjs`, `frontend/scripts/test-session.mjs`
- Test: `frontend/scripts/verify-access-control.test.mjs` (create if absent)

**Behaviour:** `createTestSession` writes into the session file of an isolated profile given by `--local-app-data <dir>` (refuses the real `%LOCALAPPDATA%`). Steps 1-7 keep meaning; 5a-6b unchanged. Step 8 becomes "8. Vector routes refuse a request without the service key" (403 on 8007, the core key guard); 9a "9a. Agent port 8003 answers on loopback"; 9b "9b. Agent port 8003 and vector port 8007 are closed on the LAN address"; new 9c "9c. No route serves the session file" (GET `/sessions.json`, `/Sessions/sessions.json` on 8001-8007 → not 200).

- [ ] **Step 1:** Failing tests: `refuses_real_local_app_data`, `step_labels_match_list`, `session_written_to_file`.
- [ ] **Step 2:** Run; expect FAIL. Implement; expect PASS. Run the script against a replay-port stack; all steps pass.
- [ ] **Step 3:** Commit `test(access): checks for the Stage 5 shape`.

### Task 11: Proof window, measurements and rollback note

**Files:**
- Create: `rust/stage5/transition/README.md` (switch steps: stop old agent first, export, import, compare, install release exe and sidecar folder, start app, owner signs in), `rust/stage5/transition/rollback-to-stage4.md` (restore `rollback\stage5` exe and Compose pair, start agent/Redis/ChromaDB, reverse export of new vectors with a `nexus-vector-import --to-chroma` note, sign in again)
- Copy and modify (ledger workspace, git-ignored): `prepare-proof.ps1`, `proof-stack.ps1`, `proof-window.ps1` so the proof stops and restarts the app's sidecar with the other live services, and the container-ID guard lists only containers that still exist.

- [ ] **Step 1 (owner gate):** Ask for the proof window. Run attendance proof (29 steps, 12 checks) and desktop smoke (≥55 pass, ≤2 skip, 0 fail). Attendance rules unchanged.
- [ ] **Step 2:** `rust/stage0/measure.ps1` twice; compare with Stage 4.
- [ ] **Step 3:** Commit `docs(stage5): transition and rollback notes`.

### Task 12: Final gates, results and live transition (owner gates)

- [ ] **Step 1:** Whole-branch review (fresh reviewer, Sonnet 5.5 high).
- [ ] **Step 2:** `final-check.ps1 <rev>`: guard, fmt, full Rust and Node suites, Clippy strict, release build and SHA-256.
- [ ] **Step 3:** All four suites twice on the final binaries, zero skipped; secret scans.
- [ ] **Step 4:** Write `rust/stage5/RESULTS.md`; copy to Obsidian (`2026-12-xx - Stage 5 Results - Agent.md`); update the roadmap row and `Nexus Ai.md`.
- [ ] **Step 5 (owner gate):** Live transition per `rust/stage5/transition/README.md`. Redis and ChromaDB are stopped, not removed.
- [ ] **Step 6 (owner gates, separately):** rollback exercise, local merge into `rust/migration-design`, push.
