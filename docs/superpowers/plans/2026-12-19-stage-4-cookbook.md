# Stage 4 Cookbook Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Run the Cookbook (model scoring, Hugging Face downloads, Ollama registration) inside the Windows app and retire the Python container, with RC3 behavior replayed against the recordings.

**Architecture:** A new `core::cookbook` module family in the existing Rust core serves the 8004 Cookbook routes on both loopbacks, a read-only TLS listener on 8006 for the Docker agent, and one-time import tooling. Scoring is ported first and compared to Python output; downloads and Ollama writes come second. The lifecycle, gateway and Start flow grow a third owned service. Docker keeps agent, Redis and ChromaDB.

**Tech Stack:** Rust 2024 (axum 0.8, hyper, tokio, tokio-rustls with ring, serde_json `preserve_order`), Node `node --test` scripts, Python 3.10 for development-only oracle capture, PowerShell, Docker Compose.

**Spec:** `docs/superpowers/specs/2026-12-19-stage-4-cookbook-design.md`. Parent: `docs/superpowers/specs/2026-12-11-rust-migration-design.md`. Executors read both.

## Global Constraints

- Work in `D:\AisOS-projects\temp-ais\nexus-stage4` on `rust/stage-4-cookbook` (base `a139b4d`). Never touch the original checkout, `phase2/isolated-build`, RC3 branches or other worktrees.
- Cargo env for every cargo run and smoke: `CARGO_BUILD_JOBS=2`, `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`, `CARGO_TARGET_DIR=C:\nexus-target\stage3` (reused cache). Before and after builds: C: free above 8 GiB and no `desktop/src-tauri/target` directory. Never build on D:.
- Replays use isolated Docker project `nexus-record`, database `nexus_rust_record` only, the model stub on 18434, record ports 18100 to 18106, and no paid calls. The 98 original recordings and `rust/app-cases/rust-anything.json` normalizers stay byte-unchanged.
- No new TLS stack: rustls with `ring` only. `cargo tree` must show no `aws-lc*`, `openssl*` or `native-tls`.
- Python exists only as a development oracle (`python -B`, never shipped). Existing Python service stays unchanged until Task 16.
- Live Docker, runtime folder, Ollama and the 4 live containers are off limits to implementers. Task 16 is the only live task and needs the owner's authorization at each marked gate.
- Windows: quote paths with spaces; PowerShell 7; no destructive commands (`rm -rf`, `git reset --hard`, volume or image deletion) anywhere.
- Secrets never printed or committed. Fixtures contain synthetic data only.
- Every Rust change passes `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, and the touched tests before commit. Commit per task with conventional messages.
- Spec values used below: scores compared as serialized JSON including int versus float; 24 h hardware cache; 10 s probe bound; 2 concurrent downloads (third returns 429); 4 range segments at or above 32 MiB; 4 attempts; history cap 50 rows; ports 8004 (HTTP), 8006 (TLS), replay 18104 and 18106; pinned case-103 profile `available_ram_gb = 6.2`.
- Suggested executors: DeepSeek V4.1 Flash (`magpie/commandcode-plan/deepseek/deepseek-v4.1-flash#high`) for implementation and task reviews; Haiku 5.5 (`magpie/kiro/claude-haiku-5.5#high`) for mechanical tasks and fact checks; the controller for every live action and gate.

## Review Focus

Inputs the spec implies that no single task's recordings exercise. Each has a test in the task named.

1. **Scores that differ only by int versus float or tie rounding** (`100` against `100.0`, `2.5` rounds to `2`): task 2 and 3 compare serialized JSON and pin `py_round` ties.
2. **Windows-hostile repo and file names** (`CON`, `aux.gguf`, trailing dot or space, `..`, `a/b:c`, alternate streams, case-folded duplicates, junctions): task 5 and 10.
3. **A partial or sparse download that looks complete** (preallocated length, killed worker, disk full, validator change): task 10.
4. **Ollama offline, unreachable mid-register, or two tags of one model**: task 9 and 11.
5. **A port taken by something else on 8004 or 8006, or a restart after folder switch, so the service key goes to a stranger**: task 7 and 12. A Cookbook port conflict must not stop sign-in.

---

### Task 0: Preserve the Stage 3 release for rollback

**Executor:** Haiku (mechanical).

**Files:** Create `D:\AisOS-projects\Nexus-Stage2-Runtime\rollback\stage3\nexus-ai-desktop.exe` and `SHA256.txt` beside it. No repo files.

- [ ] **Step 1:** Verify `C:\nexus-target\stage3\release\nexus-ai-desktop.exe` has SHA-256 `FFA3B40D36D11ADA98EC235C2FFB978DDD0C5734D71DF97C76AA47CF75A1CF93` and length 30,423,552. If not, stop and report; do not copy.
- [ ] **Step 2:** Copy it to the path above (create directories; no overwrite), write `SHA256.txt`, re-hash the copy. Expected: identical hash.
- [ ] **Step 3:** Report free space on C: and D:. No commit.

### Task 1: Scoring oracle from Python

**Executor:** DeepSeek.

**Files:**
- Create: `rust/stage4/capture-scoring.py`, `rust/stage4/profiles/*.json` (8 hardware profiles), `rust/stage4/oracle/scoring/*.json`, `rust/stage4/oracle/helpers.json`, `rust/stage4/README.md`
- Test: `rust/stage4/capture-scoring.test.mjs`

**Interfaces:**
- Produces: `rust/stage4/profiles/<name>.json` (a `system` dict as `detect_system` returns it) for `case-103` (CPU name and 16 cores from case 102, total 7.4, available 6.2, no GPU, `cpu_x86`, same key order as case 102 with `gpu_error: null`), `cpu-64g`, `amd-igpu` (`has_gpu:false`, `gpu_error` text), `nvidia-6g`, `nvidia-24g`, `nvidia-2x24g` (`gpu_count:2`, `homogeneous:true`), `rocm-rdna` (`backend:"rocm"`, `gpu_family:"rdna"`), `apple-mps` (`backend:"mps"`).
- Produces: per profile `oracle/scoring/<name>.json`: `{"system":…, "all":[…rank_models(system, limit=100000, sort="score")], "cases":[{"args":{…},"rows":[…]}]}`. Case args cover: `use_case` chat and coding and `image_gen`, every `sort` key in `SORT_KEYS`, `quant` Q4_K_M and Q8_0 and `AWQ-4bit`, `target_context` 0, 2048, 1_000_000, `search` hit and miss, `fit_only` true, `limit` 1 and 5, and `gpu_count=0` zeroing as app.py:401-411 does.
- Produces: `oracle/helpers.json`: for every catalog entry `{name, params_b, active_params_b, use_case, prequantized}` plus `estimate_memory_gb` for every quant in `QUANT_BYTES_PER_PARAM` at ctx 2048, 4096 and 131072.
- JSON written with `ensure_ascii=False, separators=(",", ":")`; every file ends with one newline.

- [ ] **Step 1:** Write `capture-scoring.test.mjs`: `profiles_have_case_102_cpu_fields` (case-103 profile fields equal the recorded body of case 102 with the RAM wildcard filled), `capture_is_deterministic` (run twice to temp dirs; SHA-256 per file identical), `capture_script_does_not_read_recordings` (the script source contains neither `app-cases` nor `103-cookbook`, so it cannot inject recorded answers), `oracle_has_no_exponent_floats` (no number in any oracle file matches `/[0-9][eE][+-]?[0-9]/`), `case_103_oracle_matches_recording` (the oracle's `cases` entry for `{"limit":5,"gpu_count":"0"}` serialized with `{"system":…,"models":…}` equals `rust/app-cases/http/103-cookbook-models.body` with the wildcard filled by `"available_ram_gb":6.2`).
- [ ] **Step 2:** Run `node --test rust/stage4/capture-scoring.test.mjs`. Expected: FAIL (no script).
- [ ] **Step 3:** Implement `capture-scoring.py` (argument `--out DIR`): adds `backend/services/cookbook` to `sys.path`, imports `hwfit.fit` and `hwfit.models`, never starts the service.
- [ ] **Step 4:** Run the script, then the test. Expected: PASS. Run the script twice more and `git diff --exit-code rust/stage4/oracle`.
- [ ] **Step 5:** Check committed size (`git count-objects -vH` delta). If oracle files exceed 12 MiB total, drop the `all` array for `apple-mps` and `rocm-rdna` only and say so in the README.
- [ ] **Step 6:** Commit `test: capture Python scoring oracle for Stage 4`.

### Task 2: Catalog and model helpers in Rust

**Executor:** DeepSeek.

**Files:**
- Create: `desktop/src-tauri/resources/cookbook/hf_models.json` (copy), `desktop/src-tauri/resources/cookbook/THIRD_PARTY_NOTICES.md` (byte copy of `backend/services/cookbook/THIRD_PARTY_NOTICES.md`; a test asserts equality), `desktop/src-tauri/src/core/cookbook/mod.rs`, `desktop/src-tauri/src/core/cookbook/models.rs`
- Modify: `desktop/src-tauri/src/core/mod.rs` (add `pub mod cookbook;`)
- Test: `desktop/src-tauri/tests/cookbook_models.rs`

**Interfaces:**
- Produces in `models.rs`:
  - `pub fn catalog() -> &'static [serde_json::Value]` (normalized entries via `include_str!`, parsed once with `OnceLock`)
  - `pub fn py_round(x: f64, ndigits: i32) -> f64`
  - `pub fn params_b(model: &Value) -> f64`, `pub fn active_params_b(model: &Value) -> f64`, `pub fn infer_use_case(model: &Value) -> &'static str`, `pub fn is_prequantized(model: &Value) -> bool`, `pub fn estimate_memory_gb(model: &Value, quant: &str, ctx: i64) -> f64`, `pub fn best_quant_for_budget(model: &Value, budget_gb: f64, ctx: i64) -> Option<String>`, and the constants `QUANT_BYTES_PER_PARAM`, `QUANT_SPEED_MULT`, `QUANT_QUALITY_PENALTY`, `QUANT_BPP`, ported from `hwfit/models.py`.
- Consumes: oracle files from task 1.

- [ ] **Step 1:** Write `cookbook_models.rs` tests: `catalog_copy_is_byte_identical_to_python_catalog` (bytes of the resource equal `backend/services/cookbook/hwfit/data/hf_models.json`; a comment says Stage 5 deletes this test with the Python tree), `catalog_has_911_entries`, `third_party_notice_copy_is_identical`, `py_round_matches_python_ties` (`py_round(0.5,0)==0.0`, `(1.5,0)==2.0`, `(2.5,0)==2.0`, `(2.675,2)==2.67`, `(0.125,2)==0.12`, `(-0.5,0)==-0.0`), `helpers_match_oracle_for_every_entry` (params_b, active_params_b, use_case, prequantized, each memory estimate compared as `serde_json::to_string(&Value::from(x))` strings).
- [ ] **Step 2:** Run `cargo test --locked --test cookbook_models` with the Cargo env. Expected: FAIL to compile.
- [ ] **Step 3:** Implement the module per the signatures; read `hwfit/models.py:1-268` and keep the catalog normalization (`_normalize_model_entry`) identical. A missing or invalid catalog is a build-time `compile_error`-free runtime panic only in tests; production returns an empty slice and the route reports "model catalog missing" (task 6).
- [ ] **Step 4:** Run the test. Expected: PASS. Also run `cargo tree --locked -i aws-lc-sys` (expected: not found).
- [ ] **Step 5:** Commit `feat(cookbook): port model catalog and helpers`.

### Task 3: Fit scoring and ranking in Rust

**Executor:** DeepSeek.

**Files:**
- Create: `desktop/src-tauri/src/core/cookbook/fit.rs`, `rust/stage4/RA-REPORT.md`
- Modify: `desktop/src-tauri/src/core/cookbook/mod.rs`
- Test: `desktop/src-tauri/tests/cookbook_fit.rs`

**Interfaces:**
- Consumes: `models.rs` (task 2); the profiles and oracle (task 1).
- Produces in `fit.rs`:
  - `pub type System = serde_json::Map<String, Value>;`
  - `pub fn analyze_model(model: &Value, system: &System, target_quant: Option<&str>, scoring_use_case: Option<&str>, target_context: Option<i64>) -> Option<Value>`
  - `pub struct RankOptions { pub use_case: Option<String>, pub limit: usize, pub search: Option<String>, pub sort: String, pub quant: Option<String>, pub target_context: Option<i64>, pub fit_only: bool }` with `Default` matching Python (`limit` 50, `sort` "score")
  - `pub fn rank_models(system: &System, options: &RankOptions) -> Vec<Value>`
  - Output rows keep Python key order and int-versus-float types (use `Value::from(i64)` only where Python produced an int).

- [ ] **Step 1:** Write `cookbook_fit.rs`: `all_ranked_rows_match_oracle_for_every_profile` (loop over the eight profile and oracle pairs; compare `serde_json::to_string` of the `all` array), `every_oracle_case_matches` (rebuild `RankOptions` from each case's args, including the `gpu_count=0` zeroing, which the route does and the test copies), `case_103_serialized_body_equals_recording` (body from `{"system":…,"models":…}` with wildcard filled with 6.2 equals the recorded file), `equal_score_and_equal_version_key_keep_catalog_order` (two synthetic entries whose names differ only by provider prefix), `version_key_breaks_score_ties` (synthetic names `x-2` and `x-10` with equal scores rank by `_version_key` from `fit.py:474`, so port `_version_key` and `SORT_KEYS` exactly), `image_gen_branch_matches_python_when_present`, `zero_param_models_are_dropped`.
- [ ] **Step 2:** Run the test file. Expected: FAIL to compile.
- [ ] **Step 3:** Implement from `hwfit/fit.py:1-670`. Preserve the ROCm, Apple and consumer-AMD filters (`fit.py:570-630`), the native-quant filter and `SORT_KEYS`. Use `py_round` wherever Python used `round`.
- [ ] **Step 4:** Run the test; on any mismatch find the first differing entry and fix the port, never the oracle. Expected: PASS for all eight profiles.
- [ ] **Step 5 (Rust Anything pilot):** The design requires the project's Rust Anything comparison workflow for `hwfit.fit.analyze_model`. Call the rust-anything MCP `rules` tool first (it reads or creates `rust/RULES.md` in the directory it is pointed at, so point it at the scratch directory, not the repo). In a scratch directory outside the repo (`C:\Users\mohan\AppData\Local\Temp\opencode\ra-analyze`) run its analyze, record and diff steps for that Python unit against the eight profiles, using a small example binary that calls the in-tree Rust `analyze_model`. Save its report as `rust/stage4/RA-REPORT.md` (counts and any mismatches only). Never copy its generated crate into the repo; the repo oracle in task 1 stays the pass gate. If the tool cannot call the in-tree function, write that in the report and continue on the oracle.
- [ ] **Step 6:** Commit `feat(cookbook): port fit scoring and ranking`.

### Task 4: Windows hardware probe and cache

**Executor:** DeepSeek.

**Files:**
- Create: `desktop/src-tauri/src/core/cookbook/hardware.rs`, `desktop/src-tauri/examples/cookbook_scan.rs`
- Modify: `desktop/src-tauri/src/core/cookbook/mod.rs`
- Test: `desktop/src-tauri/tests/cookbook_hardware.rs`

**Interfaces:**
- Produces:
  - `pub use crate::attendance::worker::BoxFut;` from `cookbook::mod` (the alias already exists at `attendance/worker.rs:36`; do not define a second one). All later traits use it
  - `pub trait HardwareProbe: Send + Sync { fn probe(&self) -> Result<System, String>; }` (blocking; called inside `spawn_blocking`)
  - `pub struct FixedProbe(pub System)` and `pub fn fixed_probe_from_file(path: &Path) -> Result<FixedProbe, String>` (replay only)
  - `pub struct WindowsProbe { pub powershell: PathBuf, pub nvidia_smi: Option<PathBuf> }` with `WindowsProbe::discover() -> Self` (absolute `%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe`; `nvidia-smi` only at `%SystemRoot%\System32\nvidia-smi.exe` or `%ProgramFiles%\NVIDIA Corporation\NVSMI\nvidia-smi.exe`; never `PATH` lookup)
  - `pub struct HardwareCache` with `HardwareCache::new(probe: Arc<dyn HardwareProbe>, ttl: Duration, timeout: Duration, clock: Arc<dyn Fn() -> Instant + Send + Sync>) -> Self` and `pub async fn system(&self, fresh: bool) -> System` (returns a system dict with an `"error"` key when basic memory detection fails; failures are never cached)
- Result field values (decision): `has_gpu` true only for an NVIDIA adapter confirmed by `nvidia-smi` memory (`backend:"cuda"`, VRAM from nvidia-smi MiB / 1024); any other adapter gives `has_gpu:false`, `gpu_name:<adapter>`, `gpu_vram_gb:null`, `gpu_count:0`, `backend:"cpu_x86"`, `gpu_error:"<adapter> shares system memory; scored as CPU"`. The Windows system dict also carries `homogeneous: true`, `gpu_only: false` and a `gpus` list for NVIDIA cards (total VRAM as the sum, `gpu_count` the number of NVIDIA cards); `gpu_family` is omitted unless known. When an NVIDIA card and an integrated adapter coexist, the integrated one is ignored. Every key `fit.py` reads (`has_gpu`, `gpu_vram_gb`, `gpu_count`, `available_ram_gb`, `total_ram_gb`, `backend`, `gpu_only`, `gpu_family`) must resolve without error.

- [ ] **Step 1:** Write tests with an injected probe and clock: `coalesces_concurrent_calls_into_one_probe` (8 concurrent callers, counting probe: 1 call), `cache_holds_24_hours_and_fresh_bypasses`, `probe_timeout_returns_error_and_is_not_cached` (timeout 50 ms, probe sleeps 500 ms), `failed_probe_is_retried_next_call`, `cim_json_parses_to_python_key_order` (fixture JSON text modeled on `hardware.py:470-540` output gives keys in the `_detect_windows` order), `integrated_amd_is_cpu_scored_with_diagnostic` (Radeon 780M fixture), `nvidia_smi_vram_wins_over_cim_adapter_ram` (4 GiB CIM cap versus 8188 MiB), `fixed_probe_replays_case_103_profile`, `windows_system_dict_feeds_rank_models_for_every_fixture` (the CIM-only, integrated-AMD, NVIDIA and NVIDIA-plus-integrated fixtures each rank 5 rows without panic and with the expected `run_mode` for a small model), `probe_runs_off_the_async_thread` (a probe that blocks 200 ms does not delay a concurrent 10 ms tokio timer past 100 ms).
- [ ] **Step 2:** Run the file. Expected: FAIL.
- [ ] **Step 3:** Implement. The PowerShell command string is the one in `hardware.py:470-504` with `-NoProfile -NonInteractive -Command`; kill the child on timeout; cap stdout at 64 KiB.
- [ ] **Step 4:** Run the tests. Expected: PASS. Add `#[cfg(windows)] #[ignore]` test `real_probe_reports_this_machine` that prints only field names; run it manually once (`cargo test -- --ignored`) and record the RAM and CPU line in the task report.
- [ ] **Step 5:** Create `desktop/src-tauri/examples/cookbook_scan.rs`: it runs `WindowsProbe::discover()`, prints only `total_ram_gb`, `available_ram_gb`, `cpu_cores`, adapter names, `has_gpu` and the first five ranked model names (no ports, no state, no network). Run `cargo run --locked --example cookbook_scan` once and put its output in the task report. Task 16 reuses it.
- [ ] **Step 6:** Commit `feat(cookbook): Windows hardware probe with bounded cache`.

### Task 5: Paths, state store and model identity

**Executor:** DeepSeek.

**Files:**
- Create: `desktop/src-tauri/src/core/cookbook/paths.rs`, `state.rs`, `identity.rs`
- Modify: `desktop/src-tauri/src/core/cookbook/mod.rs`
- Test: `desktop/src-tauri/tests/cookbook_state.rs`

**Interfaces:**
- `paths.rs`:
  - `pub struct CookbookPaths { root: PathBuf }`, `CookbookPaths::new(root: PathBuf) -> io::Result<Self>` (creates `root`, `downloads`, `tls`)
  - `pub fn project_id(runtime_folder: &Path) -> io::Result<String>` (first 16 hex chars of SHA-256 over the lowercased canonical path with no trailing separator; `runtime_folder` is the folder the user selects in the app, for example `D:\AisOS-projects\Nexus-Stage2-Runtime`, never the source checkout, so moving or rebuilding the checkout does not change it; renaming the runtime folder starts empty and is a documented limitation)
  - `CookbookPaths::for_project(local_app_data: &Path, runtime_folder: &Path) -> io::Result<Self>` (root `<local_app_data>\Nexus AI\Cookbook\<project_id>`; the first call writes `runtime-folder.txt` holding the canonical runtime folder path, later calls refuse a root whose marker names another folder, so the app and the importer provably agree)
  - methods `downloads_dir()`, `registry_file()`, `active_file()`, `jobs_file()`, `tls_dir()`, `import_manifest()`, and `pub fn repo_dir(&self, repo_id: &str) -> Result<PathBuf, PathError>` plus `pub fn file_path(&self, repo_id: &str, relative: &str) -> Result<PathBuf, PathError>`
  - `pub fn valid_repo_id(s: &str) -> bool` (regex from `app.py:52`), `pub fn valid_include(s: &str) -> bool` (`app.py:53`), `pub enum PathError { Reserved, Traversal, Alias, Reparse, Collision }`
- `state.rs`:
  - `pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()>` (temp file in the same directory, flush, `sync_all`, rename; refuses a destination that is a symlink or junction. It is a new helper on purpose: `services.rs:963 write_atomically` deliberately follows symlinks for the runtime folder's linked `.env` files, which Cookbook state must never do)
  - `pub struct Store` with `Store::open(paths: CookbookPaths) -> io::Result<Self>`, `pub async fn registry(&self) -> Registry`, `pub async fn update_registry<R>(&self, f: impl FnOnce(&mut Registry) -> R) -> io::Result<R>`, `pub async fn active(&self) -> Option<String>`, `pub async fn set_active(&self, name: Option<&str>) -> io::Result<()>`, `pub async fn jobs_history(&self) -> Vec<Value>`, `pub async fn record_job(&self, job: Value) -> io::Result<()>` (newest first, cap 50); every method that touches state is `async` and takes the one `tokio::sync::Mutex`
  - `pub struct Registry(pub serde_json::Map<String, Value>)` (entries: `repo_id`, `gguf`, `size_bytes`, `blob_digest`, optional `local_sha256`, optional `config`)
- `state.rs` also: `pub struct KeyedLocks` with `pub fn new() -> Self` and `pub async fn lock(&self, key: &str) -> KeyGuard` where `pub struct KeyGuard(tokio::sync::OwnedMutexGuard<()>)` (one async mutex per key; the same key serializes, different keys do not). `Store` exposes `pub fn locks(&self) -> &KeyedLocks`. Later tasks lock `repo:<repo_id>` and `model:<resolved full tag>` for every conflicting operation. Rule: an operation holds at most one key (deleting a download no longer touches registrations, so no operation needs both); a debug assertion in `KeyedLocks::lock` panics if a task already holds a guard. A download job holds `repo:<id>` only while touching files and releases it before auto-registration, which takes `model:<name>` alone; the concurrency slot is a separate counter, not a key.
- `identity.rs`:
  - `pub fn display_names(tags: &[String]) -> Vec<(String, String)>` (tag, shown): shown is the part before `:` when that base has exactly one tag, otherwise the full tag
  - `pub enum Resolution { Exact(String), Unique(String), Ambiguous(Vec<String>), Missing }` and `pub fn resolve(tags: &[String], requested: &str) -> Resolution`

- [ ] **Step 1:** Write `cookbook_state.rs`: `repo_dir_rejects_hostile_names` (table: `..`, `a/../b`, `CON/x`, `org/aux`, `org/nul.txt`, `org/name.`, `org/name `, `org/a:b`, `org/a::$DATA`, `ORG/Name` against existing `org/name` gives `Collision`, `\\?\C:\x`, `C:/x`), `repo_dir_maps_slash_to_double_dash`, `repo_dir_refuses_junction` (create a junction in a temp dir with `cmd /c mklink /J`; `Reparse`), `write_atomic_leaves_old_file_on_failure` (fail by making the destination a directory), `jobs_history_caps_at_50_newest_first`, `concurrent_registry_updates_serialize` (50 tasks each append one key; all 50 present), `marker_is_written_once_and_a_different_folder_is_refused`, `project_id_is_stable_across_path_spellings_and_differs_per_folder` (`D:\x\Runtime` and `d:/x/runtime/` give the same id; a sibling folder differs), `keyed_locks_serialize_same_key_and_not_different_keys`, `nested_acquisition_panics_in_debug`, `display_names_use_short_name_only_when_unique` (`["qwen2.5-coder:3b","nomic-embed-text:latest"]` gives `qwen2.5-coder`, `nomic-embed-text`; `["m:7b","m:14b"]` gives full tags for both), `resolve_exact_beats_short`, `resolve_short_with_two_tags_is_ambiguous`, `resolve_missing_returns_missing`.
- [ ] **Step 2:** Run the file. Expected: FAIL.
- [ ] **Step 3:** Implement. Use one `tokio::sync::Mutex` in `Store` for all state files. Case-insensitive collision detection compares ASCII-lowercased names within `downloads_dir`.
- [ ] **Step 4:** Run the tests. Expected: PASS.
- [ ] **Step 5:** Commit `feat(cookbook): paths, atomic state store and model identity`.

### Task 6: Read routes with FastAPI-compatible validation

**Executor:** DeepSeek.

**Files:**
- Create: `desktop/src-tauri/src/core/cookbook/routes.rs`, `ollama.rs`
- Modify: `desktop/src-tauri/src/core/cookbook/mod.rs`, `desktop/src-tauri/Cargo.toml` (dev-dependency `tower` with `default-features = false` and feature `util`, for `ServiceExt::oneshot`)
- Test: `desktop/src-tauri/tests/cookbook_routes.rs`

**Interfaces:**
- `ollama.rs`: `pub struct OllamaModel { pub name: String, pub size: u64 }`, `pub struct Loaded { pub name: String, pub size_vram: u64, pub size: u64, pub context_length: u64, pub expires_at: String }`, `pub enum OllamaError { Unreachable, Status(u16), Invalid }`, `pub trait OllamaApi: Send + Sync { fn tags(&self) -> BoxFut<'_, Result<Vec<OllamaModel>, OllamaError>>; fn ps(&self) -> BoxFut<'_, Result<Vec<Loaded>, OllamaError>>; fn reachable(&self) -> BoxFut<'_, bool>; }` and `pub struct HttpOllama { base: Uri }` with `HttpOllama::loopback(port: u16)`. The base is always `127.0.0.1`; the constructor takes no host.
- `routes.rs`: `#[derive(Clone)] pub struct CookbookContext { pub store: Arc<Store>, pub hardware: Arc<HardwareCache>, pub ollama: Arc<dyn OllamaApi>, pub catalog_loaded: bool, pub hf_token: Option<Secret> }` (task 10 adds `downloads: Arc<DownloadManager>` and task 11 adds `registrar: Arc<Registrar>`; until then the download and serve write routes answer `501`). It is built only through `pub async fn build_cookbook_context(deps: CookbookDeps) -> io::Result<CookbookContext>` in `cookbook/mod.rs`, with `pub struct CookbookDeps { pub paths: CookbookPaths, pub probe: Arc<dyn HardwareProbe>, pub ollama_port: u16, pub hf_token: Option<Secret> }` (task 10 adds `pub hub: Arc<dyn HubApi>`); the builder supplies the hardware cache defaults (24 h ttl, 10 s timeout, `Instant::now`). Both `nexus-core` and the lifecycle call this builder; the standalone binary passes `hf_token: None` (`GET /downloads` reports `hf_token_configured` from `hf_token.is_some()`; the token itself is never serialized or logged) and `pub fn cookbook_router(state: CookbookContext, key: &Secret) -> Router`. Routes at the service root (the gateway strips `/cookbook`): `GET /api`, `/system`, `/models`, `/cached`, `/downloads`, `/download/{job_id}`, `/serve/models`, `/serve/active`, `/serve/options/schema`, `/serve/{name}/config`, `/serve/{name}/command`, `/serve/running`; validation-only paths for `POST /download`, `POST /download/{job_id}/cancel`, `DELETE /downloaded/{*repo_id}` (wildcard capture: repo ids contain `/`, and the UI sends `/cookbook/downloaded/org/name`), `POST /serve/{name}/stop`, `POST /serve/{name}/start`, `POST /serve`, `POST /serve/active`, `POST /serve/{name}/config`, `DELETE /serve/{name}` that return the recorded 400/404/422 answers and, for valid input, `501 {"detail":"not implemented in this build step"}` until task 9. `GET /api` returns `{"msg":"cookbook"}`. Wrap with `core::key::protect` (key checked before any body). Unknown paths return `404 {"detail":"Not Found"}`, wrong methods `405 {"detail":"Method Not Allowed"}`. Content type `application/json` with no charset, as uvicorn sends (the gateway's `proxy.rs` normalizes it).
- Behavior copied from `app.py`: `/models` query parsing and clamping (`app.py:383-428`: `gpu_count` int or 400 text, `ctx` clamp 1024..1_000_000, `limit` int else 422 detail list), `/serve/models` merge of Ollama tags with the registry (`app.py:884-905`) using `identity::display_names`, `/cached` (`app.py:567-590`) listing only complete managed files, `/downloads` (`app.py:1105-1150`) with orphan-job repair and the new field `local_files` (bool) on done download rows, `/serve/options/schema` (`app.py:940-985`), config merge (`app.py:988-1002`), `/serve/running` (`app.py:1073-1087`; names go through the same `identity::display_names` mapping over the live tags as `/serve/models`, so `m:7b` and `m:14b` are never both reported as `m`; if `ps` fails the answer is `{"models": []}` as RC3; if `ps` succeeds but `tags` fails, names fall back to `name.split(":")[0]` as RC3 did; both calls use the same `HttpOllama::loopback` client). `/serve/active` default is `{"name": ""}` unless `LOCAL_LLM_MODEL` is set in the process environment.

- [ ] **Step 1:** Write `cookbook_routes.rs` using `tower::ServiceExt::oneshot` against the router with `FixedProbe` (case-103 profile), a temp `Store`, and a `StubOllama`: `health_needs_no_key_and_everything_else_does`, `unkeyed_request_is_403_before_body_is_read`, `system_returns_pinned_profile`, `models_match_case_103_body` (compare the recorded body with the wildcard filled), `models_bad_gpu_count_matches_case_104`, `models_bad_limit_matches_case_105_422_shape`, `serve_models_use_short_names_for_single_tags` (case 113), `serve_models_show_full_tags_when_two_tags_exist`, `serve_models_offline_ollama_returns_registry_only_and_reachable_false`, `active_defaults_to_empty_name`, `schema_matches_case_116`, `config_default_matches_case_117`, `command_matches_cases_119_and_120`, `running_matches_case_121`, `unknown_route_matches_case_124`, `delete_downloaded_route_accepts_org_slash_name_and_percent_encoded_slash` (a multi-segment path reaches the handler: validation answer for `bad/..` and the 501 stub for `org/name`, never 404), `running_uses_full_tags_for_ambiguous_models`, `downloads_marks_orphans_interrupted`, `cached_excludes_files_with_parts_sidecars`, plus one test per recorded validation case 108 to 112, 115, 118, 122, 123 (status and body equal the recording).
- [ ] **Step 2:** Run the file. Expected: FAIL.
- [ ] **Step 3:** Implement. Share one JSON helper that serializes with `preserve_order` and no charset.
- [ ] **Step 4:** Run the file. Expected: PASS. Run `cargo clippy` for the crate.
- [ ] **Step 5:** Commit `feat(cookbook): read routes and validation matching FastAPI`.

### Task 7: TLS listener, certificate material and agent hardening

**Executor:** DeepSeek.

**Files:**
- Create: `desktop/src-tauri/src/core/cookbook/tls.rs`, `backend/services/agent/utils/cookbookClient.js`, `backend/services/agent/utils/cookbookClient.test.mjs`
- Modify: `desktop/src-tauri/src/server.rs` (add `serve_tls_router`), `desktop/src-tauri/Cargo.toml` (add hyper `server` and hyper-util `server`, `server-auto`, `server-graceful` and `service` features for an accept loop built from `tokio_rustls::TlsAcceptor` and `TowerToHyperService`, because `axum::serve` cannot wrap a TLS stream; add `rcgen` with `default-features = false` and features `crypto`, `ring`, `pem`; confirm exact feature names with Context7 and `cargo tree`), `backend/services/agent/agents/local.agent.js`, `backend/services/agent/routes/agent.js`
- Test: `desktop/src-tauri/tests/cookbook_tls.rs`

**Interfaces:**
- `tls.rs`: `pub struct TlsMaterial { pub cert_pem: String, pub key_der: Vec<u8> }`, `pub fn ensure_material(dir: &Path) -> io::Result<TlsMaterial>` (reuses valid files; regenerates when missing or expiring within 30 days; writes `cert.pem` and `key.pem` via `write_atomic`; names `host.docker.internal` and `localhost` as SANs; 10-year validity; leaf is self-signed and is also the CA to trust), `pub fn read_only_router(inner: Router) -> Router` (allows only `GET /serve/models`, `GET /serve/active`, `GET /serve/{name}/config`; anything else `404 {"detail":"Not Found"}`).
- `server.rs`: `pub async fn serve_tls_router(router: Router, port: u16, material: &TlsMaterial) -> Result<Server, Error>` binding both loopbacks like `serve_router`; TLS 1.2 or 1.3, ring provider, HTTP/1.1 only.
- Agent: `cookbookFetch(path: string, { timeoutMs }: { timeoutMs: number }): Promise<Response>` in `cookbookClient.js` that calls `fetch(COOKBOOK_SERVICE_URL + path, { headers: {"x-nexus-service-key": process.env.NEXUS_SERVICE_KEY}, signal: AbortSignal.timeout(timeoutMs), redirect: "error" })`. The three call sites use it. Trust comes from `NODE_EXTRA_CA_CERTS` (set by compose in task 15); no code path disables certificate checking.

- [ ] **Step 1:** Write Rust tests: `material_is_generated_once_and_reused`, `material_regenerates_when_near_expiry` (inject a clock), `tls_listener_serves_on_both_loopbacks` (client trusts the generated cert and calls `GET /serve/active` with key), `tls_rejects_plain_http`, `tls_rejects_a_client_that_trusts_a_different_cert`, `read_only_router_blocks_mutations_and_downloads` (POST `/serve/active`, GET `/system`, DELETE `/serve/x`, GET `/models` all 404), `key_still_required_on_tls`, `a_listener_taking_over_the_port_after_close_is_refused_by_the_old_pin` (shut the first listener down, start a second with different material on the same port; a client trusting only the first cert fails the handshake and sends no request), `regenerated_material_fails_a_client_pinned_to_the_old_cert_until_it_reloads`.
- [ ] **Step 2:** Write agent tests (`node --test`, `cookbookClient.test.mjs`): `sends_key_and_uses_error_redirect` (local HTTPS test server with a generated cert, passing `NODE_EXTRA_CA_CERTS`), `a_redirect_response_is_an_error_and_key_is_not_resent`, `untrusted_certificate_fails_closed` (a second server whose cert is not in the extra file), `timeout_is_enforced`, `missing_extra_ca_fails_closed`. `NODE_EXTRA_CA_CERTS` is read when Node starts, so these tests spawn `node` as a child process per case.
- [ ] **Step 3:** Run both. Expected: FAIL.
- [ ] **Step 4:** Implement. Do not add a default HTTP fallback in the agent. `COOKBOOK_SERVICE_URL` stays the only source of the base URL.
- [ ] **Step 5:** Run Rust tests and `node --test` in `backend/services/agent`. Expected: PASS (existing 25 agent tests included). Then run `cargo tree --locked | rg "aws-lc|openssl|native-tls"` (shell, outside any test, so it never contends for the target lock). Expected: no match. If the Node child only accepts the self-signed leaf as a trust anchor when it is marked as a CA, set `is_ca` and the matching key usages in `ensure_material` and keep the test that proves it.
- [ ] **Step 6:** Commit `feat(cookbook): TLS listener and hardened agent client`.

### Task 8: Standalone core, replay stack and Half A gate

**Executor:** DeepSeek builds; controller runs the gate.

**Files:**
- Create: `rust/stage4/start-rust-core.mjs`, `rust/stage4/start-rust-core.test.mjs`, `rust/stage4/compare-cookbook.mjs`
- Modify: `desktop/src-tauri/src/core/standalone.rs` (flags and `CoreArgs`), `desktop/src-tauri/src/bin/nexus-core.rs`, `docker-compose.record.yml` Create also `docker-compose.record-cookbook-tls.yml`.
- Test: `desktop/src-tauri/tests/nexus_core.rs`, `rust/stage4/start-rust-core.test.mjs`

**Interfaces:**
- New `nexus-core` flags (all required together or all absent): `--port-cookbook`, `--port-cookbook-tls`, `--cookbook-state-dir`, `--ollama-port`; replay-only (refused without `--replay`): `--hardware-profile <file>`; `--init-tls` (an early mode exempt from the quartet rule: with it only `--cookbook-state-dir` is accepted and no other flag is required; creates the TLS material with `ensure_material` and exits 0 printing nothing, so the starter can run it before `compose up` and the CA file exists when Docker mounts it). `parse_core_args` keeps its error style (names the flag, never the value) and checks all four ports are distinct.
- `CoreServers` gains `cookbook: Server` and `cookbook_tls: Server` plus `cookbook_port()`, `cookbook_tls_port()`. `serve_core` is extended with a cookbook pair that is all-or-nothing within itself; auth and chat pair behavior is unchanged.
- Replay starter: copy of `rust/stage3/start-rust-core.mjs` where `RECORD_SERVICES = ["redis","chromadb","agent"]` (cookbook container stays off), cookbook on 18104 and 18106, state in a fresh temp dir per run, `--hardware-profile rust/stage4/profiles/case-103.json`, stub Ollama on 18434. `docker-compose.record.yml` stays unchanged, so `rust/stage0/start-rc3.mjs` (used to record Python extras in task 9) keeps working with the agent inheriting `http://cookbook:8004`. The Rust starter adds one more `-f` file, new `docker-compose.record-cookbook-tls.yml`, whose agent block sets `COOKBOOK_SERVICE_URL=https://host.docker.internal:18106`, `NODE_EXTRA_CA_CERTS=/run/nexus/cookbook-ca.pem`, and a read-only volume mounting the `cert.pem` that `nexus-core --init-tls` created (path passed by the starter as `NEXUS_COOKBOOK_CA_FILE`) at that target. It uses no `!override` (Compose merges `environment` by variable name and `volumes` by target; `!override` would drop the base `NEXUS_SERVICE_KEY`, `REDIS_URL` and `CHROMA_URL`). The record `cookbook` service block stays for recording Python extras in task 9.
- `compare-cookbook.mjs`: compares replay output for cases 100 to 124 and fails if any shape-only exception is used.

- [ ] **Step 1:** Add tests: `parses_cookbook_flags`, `cookbook_ports_must_be_distinct_from_auth_and_chat`, `hardware_profile_requires_replay`, `init_tls_creates_material_and_exits_without_binding_ports`, `init_tls_accepts_only_the_state_dir_flag`, `cookbook_flags_are_all_or_nothing`, `a_failed_cookbook_tls_bind_releases_the_http_port`; starter tests `record_services_exclude_cookbook`, `cookbook_ports_are_record_only` (none of 8001 to 8006 appears), `agent_uses_tls_url_and_extra_ca`.
- [ ] **Step 2:** Run them. Expected: FAIL.
- [ ] **Step 3:** Implement the flags, binary wiring and starter. The binary builds `CookbookContext` with `FixedProbe` in replay and `WindowsProbe` otherwise, `HttpOllama::loopback(args.ollama_port)`.
- [ ] **Step 4:** Run the Rust tests, `node --test "rust/stage4/**/*.test.mjs"`, and `cargo build --locked --bin nexus-core --bin nexus-gateway` (debug).
- [ ] **Step 5 (controller gate):** Seed the record database (`rust/stage3/seed-record-db.mjs`), then run `rust-anything app replay . --build "node rust/stage4/start-rust-core.mjs" --json` twice. Expected: all 98 originals pass including case 103 with no exception (Python-recorded body, pinned profile), and then run the 25 Stage 3 extras twice. If case 103 differs, stop and report the first differing key.
- [ ] **Step 6:** Remove isolated resources with the Stage 3 reset helper; confirm no live container changed (`docker ps` names match the four known containers).
- [ ] **Step 7:** Commit `feat(cookbook): serve Cookbook from nexus-core and replay Half A`.

### Task 9: Extras, writes and registrations without network downloads

**Executor:** DeepSeek.

**Files:**
- Create: `rust/stage4/inputs-extra.jsonl`, `rust/stage4/build-extra.mjs`, `rust/stage4/build-extra.test.mjs`, `desktop/src-tauri/src/core/cookbook/serve.rs`, `backend/services/agent/routes/agentModels.test.mjs`
- Modify: `routes.rs`, `ollama.rs`, `desktop/src-tauri/tests/cookbook_routes.rs` (the `StubOllama` gains the new `OllamaApi` methods), `rust/stage0/model-stub.mjs`, `rust/stage0/model-stub.test.mjs`, `rust/stage4/start-rust-core.mjs`, `backend/services/agent/agents/local.agent.js`, `backend/services/agent/routes/agent.js`, `backend/services/agent/agents/codingModel.test.mjs`
- Test: `desktop/src-tauri/tests/cookbook_serve.rs`, `rust/stage4/build-extra.test.mjs`

**Interfaces:**
- `ollama.rs` adds to `OllamaApi`: `fn delete(&self, name: &str) -> BoxFut<'_, Result<(), OllamaError>>`, `fn unload(&self, name: &str) -> BoxFut<'_, Result<(), OllamaError>>`, `fn load(&self, name: &str) -> BoxFut<'_, Result<(), OllamaError>>` (`/api/generate` with `keep_alive` 0 and `"30m"`).
- `serve.rs`: `pub async fn set_active(state: &CookbookContext, requested: &str) -> Result<String, ServeError>`, `pub async fn set_config(state, requested: &str, backend: &str, port: u16, options: Map) -> Result<(Value /*config*/, Vec<String> /*rejected*/), ServeError>`, `pub async fn remove_registration(state, requested: &str) -> Result<Value, ServeError>` (Ollama API delete only, then registry entry and a matching active selection cleared; never touches Ollama's files), `pub async fn stop(state, name)`, `pub async fn start(state, name)`; `ServeError` variants map to 400, 404, 409 (ambiguous or changed), 502.
- Resolution rules (spec "Model identity"): exact tag first; a short name resolves only against a unique live match; ambiguous returns 409 with the candidate tags in `detail`; if Ollama is unreachable the request is accepted only for names already in the registry; the full resolved tag is stored in active and config.
- Agent model identity (spec "Model identity"): in `backend/services/agent/agents/local.agent.js`, stop stripping `:latest` for the option lookup (`line 54`); call `cookbookFetch("/serve/" + encodeURIComponent(model) + "/config")` with the exact name from the active selection or the `local:` pick, and let Cookbook resolve it (exact tag first, then a unique short match). `routes/agent.js` `GET /models` checks `r.ok` before parsing and keeps `local:<name>` ids exactly as Cookbook lists them. Tests extend `agents/codingModel.test.mjs` (it already mocks `fetch`): `option_lookup_uses_the_exact_model_name`, `latest_tag_is_not_stripped`, `attendance_model_name_is_passed_unchanged` (an explicit `local:qwen2.5-coder:3b` reaches the Ollama request body and the option lookup as `qwen2.5-coder:3b`, never shortened or resolved to another tag), `models_route_ignores_non_ok_cookbook_answers` (new file `routes/agentModels.test.mjs`, same mock style). Case 073 and 078 recordings still replay.
- Extras to record (cases 125 to 134, flow-ordered, against RC3 Python in the record stack, then replayed against Rust): `POST /cookbook/serve/active` success, `GET /cookbook/serve/active`, `POST /cookbook/serve/qwen2.5-coder/config` with a valid option and one unknown key, `GET` of that config, `POST …/stop`, `POST …/start`, `GET /cookbook/serve/running` (the stub's `/api/ps` is stateful: empty until a `POST /api/generate` with a non-zero `keep_alive` marks a model loaded, and `keep_alive: 0` unloads it, so recorded case 121 stays `{"models":[]}`; add stub tests for both transitions in `rust/stage0/model-stub.test.mjs`), `DELETE /cookbook/serve/nomic-embed-text` (stub `/api/delete` ok; expect `{"ok":true,"freed_bytes":0,"removed":["manifest(api)"]}`), `GET …/command?backend=sglang&port=8080`, `POST /cookbook/download` with `{"repo_id":"a/b","include":"bad include"}` (400).

- [ ] **Step 1:** Write `cookbook_serve.rs`: `set_active_stores_the_full_tag`, `short_name_with_two_tags_is_409_with_candidates`, `unknown_name_with_live_ollama_is_404`, `offline_ollama_keeps_registered_selection_readable`, `config_roundtrip_drops_unknown_keys_and_reports_them`, `remove_registration_calls_api_delete_only` (stub records requests; no filesystem effects outside the temp store), `remove_clears_matching_active_but_not_others`, `changed_target_between_resolve_and_remove_is_409`, `stop_and_start_preserve_registration`, `one_model_operations_never_overlap` (test hook: the first operation parks inside its `model:<tag>` lock on a `Notify`; a second spawned operation for the same model must not have entered after 100 ms, and does enter after the first is released; an operation for a different model enters immediately).
- [ ] **Step 2:** First update `rust/stage0/model-stub.mjs` and its tests: a mutable `tags` list reset per stub instance; `DELETE /api/delete` removes a model from it; `/api/ps` is stateful as described above; `POST /api/generate` with `keep_alive` loads or unloads. Run `node --test rust/stage0/model-stub.test.mjs` (expected PASS) and re-run the existing recorded cases through the stub if available to confirm case 121 still sees `{"models":[]}`. Only then add extras with `build-extra.mjs` following `rust/stage3/build-extra.mjs`. Record against Python with the existing `rust/stage0/start-rc3.mjs` starter, unchanged. Verify the recording secret scan (`rust/stage0/secret-scan.mjs`) finds nothing.
- [ ] **Step 3:** Run tests and recording builds. Expected: Rust tests FAIL before implementation.
- [ ] **Step 4:** Implement writes in `routes.rs` and `serve.rs`; replace the 501 stubs for these routes only. Update `StubOllama` for the new `OllamaApi` methods and run `cargo test --locked`. Expected: PASS (every earlier cookbook test still green).
- [ ] **Step 5 (controller gate):** Run the replay twice for originals, Stage 3 extras and these 10 extras. Expected: all pass, none skipped.
- [ ] **Step 6:** Commit `feat(cookbook): serve writes and registrations with extras`.

### Task 10: Download engine

**Executor:** DeepSeek.

**Files:**
- Create: `desktop/src-tauri/src/core/cookbook/hub.rs`, `downloads.rs`
- Modify: `routes.rs`, `state.rs` (job record shape), `mod.rs`, `desktop/src-tauri/src/bin/nexus-core.rs` and `desktop/src-tauri/tests/cookbook_routes.rs`, `cookbook_serve.rs` (constructor calls gain `hub`)
- Test: `desktop/src-tauri/tests/cookbook_downloads.rs`

**Interfaces:**
- `hub.rs`: `pub struct Listing { pub revision: String, pub files: Vec<String> }`, `pub struct Head { pub length: Option<u64>, pub accepts_ranges: bool, pub etag: Option<String> }`, `pub enum HubError { NotFound, Unauthorized, Transient(String), Invalid }`, `pub trait HubApi: Send + Sync { fn list(&self, repo_id: &str, token: Option<&str>) -> BoxFut<'_, Result<Listing, HubError>>; fn head(&self, repo_id: &str, revision: &str, file: &str, token: Option<&str>) -> BoxFut<'_, Result<Head, HubError>>; fn get(&self, repo_id: &str, revision: &str, file: &str, range: Option<(u64, u64)>, token: Option<&str>) -> BoxFut<'_, Result<HubBody, HubError>>; }` where `HubBody` is a stream of `Bytes` plus the response `length` and `etag`. `HttpHub` implements it over HTTPS with ring and webpki roots. Allowed hosts: exactly `huggingface.co` and any host ending `.huggingface.co` or `.hf.co`; redirects followed manually (max 5), each target checked, `Authorization` sent only to `huggingface.co`.
- `downloads.rs`: `pub struct JobHandle { … }` (cheap clone; `update(&self, fields: Map<String, Value>)`, `is_cancelled(&self) -> bool`), `pub enum RegisterError { Collision, OllamaUnavailable, Cancelled, Failed(String) }`, `pub trait AutoRegister: Send + Sync { fn register_auto(&self, repo_id: &str, gguf: &Path, job: &JobHandle) -> BoxFut<'_, Result<String, RegisterError>>; }` (task 11's `Registrar` implements it; this task tests with a fake), `pub struct HubBody { pub length: Option<u64>, pub etag: Option<String>, pub stream: Pin<Box<dyn Stream<Item = Result<Bytes, HubError>> + Send>> }`, `pub enum CancelError { Unknown }`, `pub enum DeleteError { Running, Invalid, Io(String) }`, `pub struct DownloadManager { … }`, `DownloadManager::new(store: Arc<Store>, hub: Arc<dyn HubApi>, ollama: Arc<dyn OllamaApi>, registrar: Arc<dyn AutoRegister>, cfg: DownloadConfig) -> Self`, `pub struct DownloadConfig { pub max_concurrent: usize /*2*/, pub segment_threshold: u64 /*32 MiB*/, pub segments: usize /*4*/, pub attempts: u32 /*4*/, pub connect_timeout: Duration, pub idle_timeout: Duration, pub reserve_bytes: u64 /*8 GiB*/, pub free_space: Arc<dyn Fn(&Path) -> u64 + Send + Sync> }`, `pub async fn start(&self, repo_id: &str, include: Option<&str>, token: Option<&str>) -> Result<String /*job id*/, StartError>` (`StartError::{Invalid(400), TooMany(429)}`; job ids `cookbook-dl-<8 hex>`), `pub async fn cancel(&self, job_id: &str) -> Result<Value, CancelError>`, `pub fn status(&self, job_id: &str) -> Option<Value>`, `pub async fn delete_repo(&self, repo_id: &str) -> Result<Value, DeleteError>` (`DeleteError::Running` (the route answers 409); removes only the managed folder and history rows; response `{"ok":true,"removed":[…],"history_purged":n,"ollama_purged":[],"bytes_freed":0}`).
- Job JSON fields as `app.py` (`job_id`, `repo_id`, `status`, `kind`, `bytes_done`, `bytes_total`, `speed_bps`, `eta_s`, `started_at`, `files_total`, `files_done`, `current_file`, `elapsed_s`, `path`, `ollama_name`, `run_note`, `error`). Final states: `done`, `error`, `cancelled`.
- Partial data lives in `<repo_dir>/.partial/<file>.part` plus `<file>.parts.json` (segment boundaries verified, not inferred from length); a file appears under its final name only after full coverage, length match and, when the hub supplies one, SHA-256 verification.

- [ ] **Step 1:** Write tests with a `FakeHub` (in-memory files, scriptable failures): `lists_includes_by_path_and_basename`, `third_concurrent_download_is_429`, `slot_is_held_through_registration_and_cancel` (with a fake `AutoRegister`), `four_segments_for_large_files_and_single_stream_for_small`, `ignored_range_restarts_as_single_stream`, `validator_change_restarts_the_file`, `transient_failure_retries_four_times_then_errors`, `resume_uses_verified_segments_not_file_length` (preallocated sparse file with one verified segment: only the rest is fetched), `killed_worker_leaves_no_final_file` (drop the manager mid-download), `disk_reserve_blocks_before_writing` (free-space probe below `reserve_bytes`), `hostile_remote_names_are_rejected` (`../x`, `a/CON`, `x:y`, absolute), `redirect_to_foreign_host_is_refused`, `authorization_not_sent_to_cdn_host`, `request_token_overrides_configured_token`, `delete_while_running_is_409`, `delete_removes_files_and_history_only`, `cancel_keeps_partials_and_reports_cancelled`, `interrupted_job_after_restart_is_listed_error` (task 6 behavior holds), `secrets_never_appear_in_job_or_error_text` (token string absent), `two_operations_on_one_repo_serialize` (delete and a new download of the same repo lock `repo:<id>`; use the parked-first `Notify` pattern of task 9's `one_model_operations_never_overlap`, no sleeps as proof), `delete_route_removes_org_slash_name_files` (through the router, not the manager).
- [ ] **Step 2:** Run. Expected: FAIL.
- [ ] **Step 3:** Implement `HubApi` over HTTPS reusing the rustls setup style of `core/firebase.rs`; one worker task per job; progress updated at most every 250 ms with an EMA speed like `app.py:289-306`.
- [ ] **Step 4:** Add `hub: Arc<dyn HubApi>` to `CookbookDeps` and `downloads: Arc<DownloadManager>` to `CookbookContext`; `build_cookbook_context` constructs the manager from the store, `deps.hub`, the Ollama client and `NoAutoRegister` (a unit struct whose `register_auto` returns `RegisterError::OllamaUnavailable`, replaced in task 11). `CookbookContext` is `Clone` (every field is an `Arc`); the lifecycle keeps one clone and calls `pub async fn shutdown(&self)` on stop and folder switch (it cancels every running job and waits within the bounded shutdown). Update every existing constructor call (tests, `nexus-core`, the lifecycle runtime) to pass `HttpHub::production()`, or `FakeHub` in tests. Wire `POST /download`, `POST /download/{job_id}/cancel`, `DELETE /downloaded/{*repo_id}` in `routes.rs`. Run tests. Expected: PASS.
- [ ] **Step 5:** Commit `feat(cookbook): resumable verified downloads`.

### Task 11: Ollama registration and Run

**Executor:** DeepSeek.

**Files:**
- Create: `desktop/src-tauri/src/core/cookbook/register.rs`
- Modify: `ollama.rs`, `downloads.rs`, `routes.rs`, `desktop/src-tauri/src/bin/nexus-core.rs`, `desktop/src-tauri/tests/cookbook_routes.rs`, `cookbook_serve.rs`, `cookbook_downloads.rs` (the `StubOllama`/`FakeOllama` gain `show_modelfile`; constructors gain `registrar`), `desktop/src-tauri/src/core/cookbook/mod.rs`, `rust/stage0/model-stub.mjs`, `rust/stage0/model-stub.test.mjs`
- Test: `desktop/src-tauri/tests/cookbook_register.rs`

**Interfaces:**
- `ollama.rs` adds: `fn has_blob(&self, digest: &str) -> BoxFut<'_, Result<bool, OllamaError>>`, `fn push_blob(&self, digest: &str, path: &Path, progress: &(dyn Fn(u64) + Send + Sync), cancelled: &(dyn Fn() -> bool + Send + Sync)) -> BoxFut<'_, Result<(), OllamaError>>` (streams 4 MiB chunks), `fn create(&self, name: &str, files: &[(String, String)], parameters: &Map<String, Value>) -> BoxFut<'_, Result<(), OllamaError>>` (success only on a `success` status line), `fn show_modelfile(&self, name: &str) -> BoxFut<'_, Result<String, OllamaError>>` (`POST /api/show`, returns the `modelfile` text; evidence for adoption is a `FROM` line naming `sha256-<hex>` of the file's SHA-256, never the name alone). The stub gains `POST /api/blobs/…`, `HEAD /api/blobs/…`, `POST /api/create` (records the files map) and `POST /api/show` (returns `FROM /models/blobs/sha256-<hex>` for models created through it), each with a stub test.
- `register.rs`: `pub fn ollama_name(repo_id: &str, gguf_name: &str) -> String` (`app.py:605-613`), `pub fn suffixed_name(base: &str, sha256: &str) -> String` (base truncated so the whole name is at most 60 chars, then `-` and the first 6 hex of the digest), `pub struct Registrar { … }`, `Registrar::new(store: Arc<Store>, ollama: Arc<dyn OllamaApi>) -> Self`, `pub async fn register(&self, repo_id: &str, gguf: &Path, mode: RegisterMode, job: &JobHandle) -> Result<String /*name*/, RegisterError>` where `RegisterMode::{Auto, Explicit}`; `impl AutoRegister for Registrar` calls it with `Auto`. `RegisterError` is the enum from task 10.
- Collision rules: reuse an existing entry only if its `local_sha256` equals the file's SHA-256 and its stored options are kept; if the name exists with different or unknown source weights then `Auto` returns `RegisterError::Collision` (the download stays `done` with `run_note`), and `Explicit` registers under `suffixed_name`; a second collision on the suffixed name is refused. Registry write happens only after `create` succeeds; on Ollama failure the file and registry stay unchanged.
- `POST /serve` (`app.py:866-881`): 400 for bad repo id (case 122), 502 `Ollama not reachable at <url>` when `reachable()` is false, job id `cookbook-run-<8 hex>`; the worker picks the requested file or the largest completed GGUF under the managed folder only.

- [ ] **Step 1:** Write tests with a `FakeOllama`: `name_matches_python_for_known_cases` (`Qwen/Qwen2.5-0.5B-Instruct-GGUF` + `qwen2.5-0.5b-instruct-q4_0.gguf` gives `cb-qwen2.5-0.5b-instruct-q4-0`; `bartowski/arcee-ai_Trinity-Nano-Preview-GGUF` + `…Q4_K_M.gguf` gives `cb-arcee-ai_trinity-nano-preview-q4-k-m`), `suffixed_name_is_at_most_60_chars`, `auto_register_after_download_marks_job_done_with_ollama_name`, `ollama_offline_leaves_download_done_with_retry_note`, `existing_blob_is_not_reuploaded`, `partial_upload_failure_changes_nothing`, `cancel_during_hash_stops_without_registry_write`, `same_digest_reuses_registration_and_options`, `different_digest_same_name_auto_collides`, `explicit_run_with_different_digest_uses_suffix_and_keeps_original_and_active`, `second_collision_is_refused`, `registry_has_local_sha256_after_register`, `create_timeout_then_retry_reconciles_with_tags_first` (the stub's `create` hangs but the model appears in `tags` and `show_modelfile` reports `FROM` a blob `sha256-<our digest>`; the retry adopts it and writes the registry entry once instead of creating again; a model with the same name whose modelfile names a different digest is never adopted), `registry_write_failure_after_create_is_repaired_on_next_run` (Ollama has the model and `show_modelfile` names our digest, the registry has no entry: adopt; digest differs or `show_modelfile` fails: apply the collision rules, never adopt by name alone), `concurrent_runs_for_one_name_serialize` (lock `model:<name>`; same parked-first pattern).
- [ ] **Step 2:** Run. Expected: FAIL.
- [ ] **Step 3:** Implement per the rules; hashing runs in `spawn_blocking` with cancel checks per 8 MiB.
- [ ] **Step 4:** Add `registrar: Arc<Registrar>` to `CookbookContext`; `build_cookbook_context` builds it from the store and the Ollama client and passes it to the `DownloadManager` in place of `NoAutoRegister`; wire `POST /serve` and the explicit Run path. Run tests. Expected: PASS.
- [ ] **Step 5 (controller gate):** Re-run the replay twice with all recordings to prove Half B did not change Half A. Expected: all pass.
- [ ] **Step 6:** Commit `feat(cookbook): Ollama registration with collision safety`.

### Task 12: Third owned service in the lifecycle, gateway and Start flow

**Executor:** DeepSeek.

**Files:**
- Modify: `desktop/src-tauri/src/core/lifecycle.rs`, `desktop/src-tauri/src/services.rs`, `desktop/src-tauri/src/window.rs`, `desktop/src-tauri/src/gateway/mod.rs`, `desktop/src-tauri/src/core/config.rs`, `desktop/src-tauri/examples/fake_docker.rs`, `frontend/scripts/smoke-tauri.mjs` (retire-line assertion near 567), `desktop/src-tauri/tests/services.rs`, `desktop/src-tauri/tests/gateway.rs`
- Test: `desktop/src-tauri/src/core/lifecycle.rs` (unit tests), `desktop/src-tauri/tests/services.rs`, `desktop/src-tauri/tests/gateway.rs`

**Interfaces:**
- Configuration: `core/config.rs` also reads an optional `HF_TOKEN` from `<folder>\backend\services\cookbook\.env` into `CoreConfig.hf_token: Option<Secret>` (Debug redacted, never an error when absent), passed to `CookbookContext`. A token in a download request overrides it.
- Compose diagnostics: text from failed Compose commands is passed through a redactor that replaces the service key and Redis password values (read from the folder's root `.env`) and any `Bearer`/`hf_` token-looking text with `[redacted]` before it reaches the UI or logs.
- `core::lifecycle`: `pub struct Ownership { pub auth: bool, pub chat: bool, pub cookbook: bool }`; `OwnershipSink::set_core_ownership(&self, ownership: Ownership)` replaces the two-boolean form; `CoreHandle::cookbook_state(&self) -> CoreState` (the port state, like `auth_state` and `chat_state`; unrelated to `CookbookContext`, the route state); `Kind::Cookbook` (service name `cookbook`); replace `Kind::api_message` with `Kind::api_body(self) -> serde_json::Value` returning `{"message":"Hello from Auth"}` and `{"message":"Hello from Chat"}` as today and `{"msg":"cookbook"}` for Cookbook (the degraded router at `lifecycle.rs:366` currently hard-codes the `message` key; case 100 records `msg`), so the degraded router and the real router answer `GET /api` identically. Test `degraded_cookbook_health_matches_case_100`; `Slots.cookbook`; `Forwarding.cookbook: (CoreState, u64)`; `CoreHandle::run_bind_loop(self, auth_port: u16, chat_port: u16, cookbook_ports: (u16, u16), checker: Arc<dyn PortHolderChecker>)` (async, takes `self` by value as today); Cookbook has its own bind cycle (independent retry and state) so a taken 8004 or 8006 never stops auth and chat.
- Port-holder logic: 8004 busy with a confirmed Docker `cookbook` loopback mapping (existing `docker_holds("cookbook", 8004)`) is the legacy path and gets forwarding only after the same fresh-observation and retirement rules as auth and chat; any holder of 8006 is foreign (no legacy container ever published it) and fails the Cookbook pair.
- `CoreHandle` needs `CookbookRuntime { deps: CookbookDeps, tls: TlsMaterial }` (probe `WindowsProbe::discover()`, Ollama port 11434, token from the configuration below; `build_cookbook_context` makes the route state), built when the folder configuration loads (the desktop calls `CookbookPaths::for_project(local_app_data, folder)` from task 5 with `%LOCALAPPDATA%` read once in `core/config.rs`; there is no second constructor); an invalid folder clears all three slots as today.
- `gateway/mod.rs`: `CoreOwnership` gains `cookbook: bool` (default true for standalone), `Gateway::set_core_ownership(&self, ownership: Ownership)`, the mount table passes `Kind`-like selectors so `/cookbook` is gated (503 when not allowed) while `/agent` stays ungated.
- `services.rs`: add `COOKBOOK_PORT = 8004`, `COOKBOOK_TLS_PORT = 8006`; `SERVICE_NAMES`/`SERVICE_PORTS` and `Health` addresses shrink to the external `agent` only; `status_with_states` takes the cookbook `CoreState` and keeps precedence gateway, auth, chat, cookbook, then agent; Start runs `compose rm -sf gateway auth chat cookbook` (still tolerating "no such service"), then `up -d`, with `NEXUS_COOKBOOK_CA_FILE` set in the compose child environment to the generated `cert.pem` path (create the material before `up`).

- [ ] **Step 1:** Update the existing tests for the new arity first and add: `cookbook_pair_conflict_does_not_stop_auth_or_chat`, `cookbook_tls_port_held_by_stranger_is_foreign_and_never_forwarded`, `cookbook_docker_holder_gets_forwarding_only_after_fresh_observation`, `retirement_revokes_cookbook_grant_and_stop_revokes_all_three`, `stale_observation_cannot_restore_cookbook_grant`, `forwarding_snapshot_delivers_one_coherent_ownership_struct`, `cookbook_state_details_name_service_and_port`, `folder_switch_changes_tls_material_and_a_client_pinned_to_the_old_cert_fails_closed`, `cookbook_binds_without_ollama_or_hardware_probe_or_atlas` (probe and Ollama fakes panic if called during bind), `folder_switch_cancels_cookbook_workers_and_closes_the_old_store`, `stop_cancels_running_downloads_within_the_bounded_shutdown`; services: `compose_failure_text_redacts_service_key_redis_password_and_tokens`, `start_retires_gateway_auth_chat_and_cookbook` (log line ends `compose|rm|-sf|gateway|auth|chat|cookbook`), `start_creates_tls_material_and_passes_ca_path_to_compose`, `status_precedence_gateway_then_auth_then_chat_then_cookbook_then_agent`, `external_health_probes_only_agent`; gateway: `cookbook_is_gated_when_ownership_unknown_and_agent_is_not`, `unkeyed_direct_cookbook_request_is_refused` (via standalone router).
- [ ] **Step 2:** Run them. Expected: FAIL (compile errors first; fix arity before moving on).
- [ ] **Step 3:** Implement. Keep the single `Forwarding` lock; deliver one `Ownership` snapshot per notification. Update the `fake_docker` retire log line and the smoke assertion.
- [ ] **Step 4:** Check the attendance policy is untouched: `git diff --stat a139b4d..HEAD -- desktop/src-tauri/src/attendance desktop/src-tauri/src/policy.rs` prints nothing. Run `cargo tree --locked | rg "aws-lc|openssl|native-tls"` (no match). Run the whole suite (`cargo test --locked`), fmt and clippy. Expected: all pass; count equals prior tests (368 passing, 2 ignored) plus new tests, with none removed.
- [ ] **Step 5:** Commit `feat(desktop): own Cookbook as a third gated core service`.

### Task 13: Import tool and transition scripts

**Executor:** DeepSeek builds; Haiku reviews the scripts for destructive commands.

**Files:**
- Create: `desktop/src-tauri/src/core/cookbook/import.rs`, `desktop/src-tauri/src/bin/nexus-cookbook-import.rs`, `rust/stage4/transition/export-legacy-cookbook.ps1`, `rust/stage4/transition/export-legacy-cookbook.test.mjs`, `rust/stage4/transition/rollback-to-stage3.md`
- Modify: `desktop/src-tauri/Cargo.toml` (new `[[bin]]`)
- Test: `desktop/src-tauri/tests/cookbook_import.rs`, `rust/stage4/transition/export-legacy-cookbook.test.mjs`

**Interfaces:**
- `import.rs`: `pub struct Pins { pub qwen_repo: &'static str /*"Qwen/Qwen2.5-0.5B-Instruct-GGUF"*/, pub qwen_file: &'static str /*"qwen2.5-0.5b-instruct-q4_0.gguf"*/, pub qwen_len: u64 /*428730208*/, pub qwen_sha256: &'static str /*7671c0c304e6ce5a7fc577bcb12aba01e2c155cc2efd29b2213c95b18edaf6ed*/ }`, `pub struct ImportPlan { … }`, `pub fn plan(export_dir: &Path, state_dir: &Path, free_bytes: u64, floor: u64) -> Result<ImportPlan, ImportError>`, `pub fn apply(plan: ImportPlan) -> Result<ImportReport, ImportError>`; `ImportError` names the reason without echoing file contents.
- Export layout read from `--export-dir`: `serve_registry.json`, `active_model.json`, `download_jobs.json`, `blobs/qwen.gguf`. Tool flags: `--export-dir`, `--runtime-folder <the folder the app is pointed at>` (the tool derives the state directory with `CookbookPaths::for_project(%LOCALAPPDATA%, runtime_folder)` exactly as the app does, so both agree on the project id; it prints the resulting state path and the first 4 characters of the id), `--floor-gib 8`, and for tests only `--state-dir` (mutually exclusive with `--runtime-folder`).
- Behavior: validate JSON; keep known fields; sanitize messages and drop Linux path prefixes; mark nonterminal jobs `error` with the interrupted message; preserve at most 50 rows; Qwen file streamed into `<state>\downloads\Qwen--Qwen2.5-0.5B-Instruct-GGUF\qwen2.5-0.5b-instruct-q4_0.gguf` after length and SHA-256 equal the pins, written to a staging directory first, then published with the manifest `import-manifest.json` (`version`, `pins`, `files`, counts) by atomic rename. Registry entry for `cb-qwen2.5-0.5b-instruct-q4-0` keeps its recorded Ollama `blob_digest` and gains `local_sha256`. Identical completed import: no-op exit 0. Conflicting destination or manifest: exit 3, nothing changed. Free space below floor: exit 4, nothing changed.
- `export-legacy-cookbook.ps1` (parameters `-Container 1cortexai-cookbook-1 -Project 1cortexai -DataVolume 1cortexai_cookbook_data -ModelsVolume 1cortexai_cookbook_models -ExpectedImageId <sha256 id> -OutDir <path> [-AllowStopped] [-RestartOnly] [-Docker <path to docker>]`; the three names default to the constants shown, which task 16 confirms against the live inspect output). Before any copy it proves identity with `docker inspect`: container name, label `com.docker.compose.project` equal to `-Project`, image ID equal to `-ExpectedImageId`, and its mounts are exactly the two named volumes at `/app/data` and `/root/.cache/huggingface`, plus at most one bind mount whose target is `/ollama-models` (the live container carries it); any other mount refuses. While the container is running it proves no download is active with `docker exec <container> python -B -c "…"` that calls `GET http://127.0.0.1:8004/downloads` with the container's own `NEXUS_SERVICE_KEY` (never printed) and prints only the count of non-terminal jobs; any error or a count above 0 refuses (that call may flip orphaned history rows to `error`, the same repair RC3 performs on every `/downloads`). Then `docker stop <container>` (not Compose, so no project or working-directory ambiguity) and `docker cp` of the three JSON files and the pinned cache blob into `OutDir`, verifying the blob length and SHA-256 and printing only names and sizes. A container that is already stopped is exported only with `-AllowStopped` (its workers died with it; import marks leftover rows interrupted). `-RestartOnly` runs the same identity checks and then only `docker start <container>`, so a failed import can put the legacy Cookbook back. The only docker subcommands the script may call are `inspect`, `exec`, `stop`, `start` and `cp`.

- [ ] **Step 1:** Write `cookbook_import.rs`: `imports_registry_active_and_history`, `drops_linux_paths_and_marks_orphans_interrupted`, `rejects_sparse_file_with_wrong_sha`, `imports_verified_qwen_and_keeps_ollama_digest_separate`, `repeat_import_is_a_noop_even_after_user_changes` (change the active model, rerun, active unchanged), `conflicting_manifest_exits_3_untouched`, `low_free_space_exits_4_untouched`, `crash_before_publish_leaves_no_partial_state` (fault injection at the rename), `refuses_symlink_and_junction_in_export_dir`, `history_capped_at_50`, `empty_export_without_blob_still_imports_state` (documented as the fresh-install variant), `pending_stage_is_validated_before_resume` (a leftover staging directory with a wrong length is discarded, a complete one is published), `import_never_touches_ollama_or_the_network` (source-text check on `import.rs` and the binary after stripping `//` comment lines: no `ollama`, `hyper` or `TcpStream` identifiers). Script tests (`export-legacy-cookbook.test.mjs`, a fake `docker.cmd` written to a temp dir that logs every call): `refuses_when_the_image_id_differs`, `refuses_when_a_volume_mount_differs`, `refuses_an_unknown_extra_mount`, `accepts_the_ollama_models_bind`, `refuses_when_a_download_is_active`, `refuses_when_the_activity_check_errors`, `stopped_container_needs_allow_stopped`, `restart_only_runs_identity_checks_then_start`, `only_inspect_exec_stop_start_and_cp_are_called`, `prints_no_environment_values`.
- [ ] **Step 2:** Run. Expected: FAIL.
- [ ] **Step 3:** Implement; write the scripts and the rollback document (exact commands: close the Stage 4 app; restore the runtime folder's `docker-compose.yml` and `docker-compose.override.yml` from the `*.stage3` backups taken in task 16 step 7; `docker compose up -d` with no profile, which recreates the agent with `http://cookbook:8004` and starts the Python Cookbook on its original volumes; start `rollback\stage3\nexus-ai-desktop.exe`; click Start services. The Node gateway profile is not used: Stage 3 serves the gateway itself).
- [ ] **Step 4:** Run tests, then `pwsh -NoProfile -Command "Get-Content rust/stage4/transition/*.ps1 | Select-String -CaseSensitive -Pattern 'docker(\.exe)?\s+(rm|rmi|prune|volume|system|compose)|Remove-Item|-Recurse'"` and confirm no match (parameter names such as `-DataVolume` are allowed; only docker subcommands and file deletions are forbidden).
- [ ] **Step 5:** Commit `feat(cookbook): one-time import tool and transition scripts`.

### Task 14: Windows UI changes

**Executor:** DeepSeek (Haiku reviews copy text).

**Files:**
- Create: `frontend/src/ui/cookbookModels.js`, `frontend/scripts/cookbook-ui.test.mjs`
- Modify: `frontend/src/components/Cookbook.jsx`, `ConfigureModal.jsx`, `DownloadsTab.jsx`, `RunningTab.jsx`, `frontend/package.json` (add `"test:cookbook": "node --test scripts/cookbook-ui.test.mjs"` and include it in the combined test script if one exists)

**Interfaces (pure helpers, tested without React):**
- `visibleBackends(backends: Array<{id:string,label:string,ready?:boolean,note?:string}>, desktop: boolean, selectedId: string): Array<…>` returns only `ollama` on desktop; if `selectedId` is `vllm` or `sglang` on desktop it still returns that entry marked `legacy: true` so a saved preview selection is visible, and saving a change requires an explicit action.
- `downloadRowState(job: object): { canDelete: boolean, badge: "local" | "no-local-copy" | "running" | "failed", showProgress: boolean, note?: string }`: a `done` download with `local_files === false` gets badge `no-local-copy`, `showProgress: false` (the current `pct()` shows 100 for any done row), `note: "No local copy. The history entry can be removed."`, and `canDelete: true` (RC3 deletion of such a row only clears history, so the row can visibly go away). Running rows get `canDelete: false`. The Downloads rows have no Run button, so nothing is disabled there; the only Run is the Scan expansion button (`Cookbook.jsx:621-629`), which stays as is and fails with the server's "download a GGUF build first" message.
- `modelLabel(name: string): string` shows the full tag unchanged; every API path built from a model name or repo id uses `encodeURIComponent` per segment (keep `/` between repo id segments).
- Copy changes: Downloads delete confirm body: "`<repo>` local files and its history entry will be removed. Models registered in Ollama stay installed."; Running remove confirm: "`<exact name>` will be unregistered from Ollama through its API. Downloaded files stay on disk."; the backend buttons, port Select and command preview follow `visibleBackends` (`ConfigureModal.jsx:53-118`; the port Select is hidden when only `ollama` is selectable; fix the stale command by clearing `cfgCmd` on a port change).
- The frontend has no component test infrastructure; existing tests read source text or extract functions (`scripts/agent-error.test.mjs`). Put the logic in `cookbookModels.js` and test it directly; add one source-text assertion per component that it imports the helper.

- [ ] **Step 1:** Write tests: `desktop_shows_only_ollama_unless_a_legacy_selection_exists`, `web_still_shows_all_three`, `done_row_without_local_files_hides_progress_and_stays_deletable`, `running_row_cannot_delete`, `model_names_with_colons_are_encoded_in_paths`, `delete_and_remove_copy_are_exact` (assert the two confirm bodies equal the exact sentences above, so no leftover sentence promises an Ollama cascade), and `components_import_the_helpers` (source-text checks).
- [ ] **Step 2:** Run `node --test scripts/cookbook-ui.test.mjs` in `frontend`. Expected: FAIL.
- [ ] **Step 3:** Implement and wire the components; `isDesktop()` comes from `./ui/desktopBridge` (currently imported only by `App.jsx`). No visual redesign.
- [ ] **Step 4:** Run `npm run build` and `npm run test:cookbook`, `test:errors`, `test:gate`, `test:session` in `frontend`. Expected: PASS.
- [ ] **Step 5:** Commit `feat(frontend): Windows Cookbook UI and safer copy`.

### Task 15: Compose, proof scripts and results documents

**Executor:** DeepSeek for compose and proof scripts; Haiku for document synchronization checks.

**Files:**
- Modify: `docker-compose.yml`, `docker-compose.record.yml`, `frontend/scripts/tauri-proof-gateway.mjs`, `frontend/scripts/tauri-proof-gateway.test.mjs`, `frontend/scripts/verify-desktop-attendance.mjs` (the prerequisite description is the header comment at lines 21-27; the code at 605-610 only calls `runGatewayPrerequisite`), `README.md` or `SETUP.md` (one short section), `docs/superpowers/plans/2026-12-11-rust-migration-roadmap.md` (mark Stage 4 detailed)
- Create: `rust/stage4/RESULTS.md` (skeleton filled in task 16), `rust/stage4/transition/check-compose.mjs`, `rust/stage4/transition/check-compose.test.mjs`
- Leave unchanged: `backend/gateway/index.js` and the `.env.example` files that name `http://localhost:8004` or `cookbook:8004` (legacy rollback only). The Rust gateway already forwards to `127.0.0.1:8004` (`services.rs:592`, `gateway/config.rs:231`).

**Interfaces and decisions:**
- `docker-compose.yml`: `cookbook` gets `profiles: ["legacy-gateway"]` (Node gateway already depends on it inside that profile); agent environment becomes `COOKBOOK_SERVICE_URL=https://host.docker.internal:8006` and `NODE_EXTRA_CA_CERTS=/run/nexus/cookbook-ca.pem`; agent volume `${NEXUS_COOKBOOK_CA_FILE:?Start services in the Nexus app first}:/run/nexus/cookbook-ca.pem:ro`; remove the Cookbook-only host Ollama store mount and GPU reservation from the default path (they stay on the profiled service).
- Rollback uses the saved Stage 3 compose pair, not an override file (Compose cannot remove an inherited list item or a key without `!reset`/`!override`, and `!override` would also drop sibling keys). `rust/stage4/transition/check-compose.mjs` builds a temp project directory with a copy of `docker-compose.yml`, empty `backend/gateway/.env`, `backend/services/{auth,chat,agent,cookbook}/.env` files, and sets dummy `NEXUS_SERVICE_KEY`, `REDIS_PASSWORD` and `NEXUS_COOKBOOK_CA_FILE` in the child environment only, then runs `docker compose --project-directory <tmp> config --services` (no containers, no builds) in default mode (expects exactly `agent`, `chromadb`, `redis`) and with `--profile legacy-gateway` (expects those plus `auth`, `chat`, `cookbook`, `gateway`), and asserts the agent's rendered `COOKBOOK_SERVICE_URL` is the 8006 HTTPS URL.
- `tauri-proof-gateway.mjs`: `TAURI_SERVICES = [{ name: "agent", port: 8003 }]`; the port-free preflight loop covers `[8001, 8002, 8004, 8006, gatewayPort]` on both loopbacks; the post-launch check calls proxied `/cookbook/api` through the gateway; text names Cookbook with auth, chat and the gateway.

- [ ] **Step 1:** Update `tauri-proof-gateway.test.mjs` first: `preflight_needs_only_the_agent`, `listener_on_either_loopback_blocks_each_embedded_port` including 8004 and 8006, `post_launch_checks_proxied_cookbook`, `unavailable_agent_reported_alone`; add `check-compose.mjs` assertions as `node --test rust/stage4/transition/check-compose.test.mjs`.
- [ ] **Step 2:** Run. Expected: FAIL.
- [ ] **Step 3:** Implement compose and script changes; run `node --test "frontend/scripts/*.test.mjs" "rust/stage4/**/*.test.mjs"` (quoted globs; on Node 22 a bare directory is loaded as a module and fails); the compose check sets its own dummies and files in a temp directory.
- [ ] **Step 4:** Copy the plan and design into `D:\AisOS\atlas\agentic-tools\Nexus Ai` (design already there; add `2026-12-19 - Stage 4 Plan - Cookbook.md` with frontmatter, status, commit) and verify bodies match the repo.
- [ ] **Step 5:** Commit `chore(stage4): compose profiles, proof scripts and plan documents`.

### Task 16: Live acceptance, transition and measurements (controller only)

**Executor:** Controller. **Every step marked GATE needs the owner's explicit yes before it runs.** Haiku may run read-only checks. Do not repeat any step already proven.

- [ ] **Step 1:** Run the full suites on the final branch: `cargo test --locked` (Cargo env), `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `npm` frontend tests and build, agent `node --test`, `node --test "rust/stage4/**/*.test.mjs"`. Record counts.
- [ ] **Step 2:** Build release (`cargo tauri build` style used in Stage 3, exact command from `rust/stage3/RESULTS.md`), record SHA-256, verify the preserved Stage 3 release from task 0 is untouched.
- [ ] **Step 3:** Confirm the attendance policy is untouched (`git diff --stat a139b4d..HEAD -- desktop/src-tauri/src/attendance desktop/src-tauri/src/policy.rs` prints nothing). Independent whole-branch review by a fresh DeepSeek `#max` reviewer of `a139b4d..HEAD`; fix Critical and Important findings with RED/GREEN tests; scoped re-review.
- [ ] **Step 4 (isolated):** Run the replay twice more on the final binaries (originals, Stage 3 extras, Stage 4 extras), then the desktop smoke, and the 29-step attendance proof with 12 verifier checks against an isolated desktop environment that does not touch the live runtime folder. Record first failures and reruns.
- [ ] **Step 5 (real hardware, read-only):** Run `cargo run --locked --example cookbook_scan` (no ports, no state, no network); compare RAM and CPU to Windows System Information. Confirm the Radeon 780M is visible and CPU-scored and the top five names look sensible.
- [ ] **Step 6 GATE (owner approves the switch):** Capture the live Cookbook container's image ID and the two volume names (read-only `docker inspect`) and pass them to the export script explicitly (`-Project`, `-DataVolume`, `-ModelsVolume`, `-ExpectedImageId`); a difference from the script's defaults is reported to the owner, not an error. Show a dry-run: the current four containers, the runtime Compose pair, the `docker compose config` hashes, and the exact export, import and Start commands.
- [ ] **Step 7:** After approval: back up the runtime Compose pair as `*.stage3`, record image IDs, run the export script, run `nexus-cookbook-import` into the real state directory, verify the manifest, the Qwen digest and both registrations still listed by Ollama. Nothing is deleted from Docker volumes. If the export or import fails after the container was stopped, run the export script with `-RestartOnly` to put the Python Cookbook back and report; nothing else is changed. After the import succeeds, verify the importer printed the expected state path and that `<state>\runtime-folder.txt` names the runtime folder you will select in the app (the app refuses a state directory whose marker names another folder, so a mismatch fails loudly at Start). Back up the new Compose pair as `*.stage4` in the rollback folder before installing it in step 8, so a return from Stage 3 can restore it.
- [ ] **Step 8 GATE (owner starts the app):** Install the new Compose files, start the Stage 4 app, owner clicks Start services. Verify containers are agent, redis, chromadb; owners of 8001, 8002, 8004, 8005, 8006; keyed and unkeyed responses; agent reaches Cookbook over TLS; Cookbook scan shows real hardware; Downloads shows both history rows with the correct local-copy state; both registrations selectable; chat with the active model works.
- [ ] **Step 9:** Real download test with one very small public GGUF the owner approves (name it in the gate), then cancel/resume once, then register and remove through the Running tab on disposable names only. Real Hugging Face host and redirect targets observed here must be inside the allowlist; if not, fix in a RED/GREEN commit before continuing.
- [ ] **Step 10 GATE (rollback test):** Close the app, follow `rollback-to-stage3.md`, verify the Stage 3 build sees the same session, Cookbook data from Python intact, and agent chat; then return to Stage 4 (close Stage 3, restore the `*.stage4` Compose pair, start the Stage 4 app and click Start services, which retires the legacy containers) and confirm the later native state persists.
- [ ] **Step 11:** Measurements with the Stage 3 method (`rust/stage0/measure.ps1`): app and container memory, Docker and WSL, launch time, gateway latency, scan time, three containers. Do not claim total-RAM savings unless the readings show it.
- [ ] **Step 12:** Fill `rust/stage4/RESULTS.md` (including the still-open WebView2 reload denial and the unbounded attendance output drain at `verify.rs:539-554`, tracked separately and not claimed fixed), update both Obsidian notes, `D:\AisOS\decisions\log.md`, and the roadmap row; commit. Present three integration choices (local merge recommended, push and PR, keep the branch). No merge or push without the owner.
