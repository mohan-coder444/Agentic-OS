# Nexus AI Stage 1: Tauri shell Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Run the existing React desktop app in a Windows x64 Tauri release executable, prove RC3 behavior and measure the change in memory and launch time.

**Architecture:** Rust serves the bundled Vite desktop build over both loopback addresses at `http://localhost:4321/`. WebView2 gets the nine `window.nexus` actions before React loads. Keep the seven existing services, gateway `localhost:8005`, Redis, Atlas, local Ollama and the trusted Docker runner. Keep Electron available for rollback.

**Tech Stack:** Tauri 2, Rust MSVC, Tokio, axum, reqwest, serde, WebView2, Node 22, Playwright, PowerShell 7. Lock Cargo dependencies. No Electron or Node host in the Tauri process tree.

**Spec:** `docs/superpowers/specs/2026-12-11-rust-migration-design.md` §§ Constraints, Stages 1, Verification. Base `rust/migration-design` at `c94768e`; branch `rust/stage-1-tauri`.

## Global Constraints

- Windows x64 first. Keep HTTP paths, cookies and response shapes; preserve the desktop UI and web fallback. No new renderer privileges, owner credentials, app-wide shell, filesystem or arbitrary HTTP commands.
- Synthetic records and revocable test sessions only. No production data changes. Use `NEXUS_TEST_ROOT` only for the existing test helpers and public Firebase web configuration. Never print tokens or package `.env`, service accounts, test fixtures or proof profiles.
- Attendance is desktop-only. Only `qwen2.5-coder:3b` on `127.0.0.1:11434` with the full RC3 digest. At most two proposals per edit, no paid fallback. Run candidate code only in the trusted sandbox. Never advance a rejected snapshot.
- Preserve RC3, the original checkout, web archive, unrelated changes and existing service state. No installer replacement, backend migration, shared Git changes or releases here.
- One implementer and independent review per task. Run Rust commands from `desktop/src-tauri` unless a command names a root path. Use `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`, `CARGO_INCREMENTAL=0` and two build jobs given limited disk space. Keep build products ignored.

## Review Focus

1. An occupied IPv6 port must not leave a partial listener or load a foreign document (T1).
2. A sandboxed code preview or stale window must never acquire the bridge, including via direct IPC (T2).
3. A late sign-in after reload, cancellation or replacement cannot deliver a token to a new document (T3).
4. A save, logout or account switch during verification must prevent promotion (T6).
5. A shared WebView2 runtime or another installer must not distort RAM or be terminated by cleanup (T7).

---

### Task 1: Guarded frontend build and loopback server

**Files:** Create `desktop/src-tauri/{Cargo.toml,Cargo.lock,build.rs,tauri.conf.json,src/lib.rs,src/server.rs,tests/server.rs}`, `desktop/build-tauri.mjs`; modify `desktop/.gitignore`.

**Interfaces:** `serve(assets: Assets, callback: Callback) -> Result<Server, Error>` (async). `Assets` is a read-only map of bundled dist paths to bytes. `Callback` accepts validated JSON and returns a boolean. `Server` owns both listeners and shutdown. No window before both binds succeed.

- [ ] Write `tests/server.rs`, using an ephemeral test port and real HTTP: `assert_eq!(get("/").status(), 200); assert_eq!(get("/").headers()["cross-origin-opener-policy"], "same-origin-allow-popups"); assert!(occupied_v6_leaves_ipv4_free());`. Cover malformed paths, traversal, fallback, MIME, HEAD, hashed caching, sign-in aliases and missing dist.
- [ ] Run `cargo test --test server` against the new manifest; expect missing server interface.
- [ ] Build `frontend` in `--mode desktop` with only public Firebase client fields from the configured root. Reuse `desktop/build-guard.js:checkFrontendConfig` and require both entry pages before embedding. Enforce the guard on direct release builds too. Embed only dist; require exact host/path for the sign-in page, copy its CSP/no-referrer, COOP and static headers from `desktop/static-server.js`. Bind `127.0.0.1` and `::1` exclusively, port 4321. Report port conflicts and fail closed. Callback rejects until T3.
- [ ] Run `node desktop/build-tauri.mjs --frontend-only` from root then `cargo test --test server`; require success. Missing Firebase configuration must fail the build in an isolated negative fixture.
- [ ] Commit the named files as `feat(desktop): serve guarded desktop assets on loopback`.

### Task 2: Restricted WebView2 window, service controls and downloads

**Files:** Create `desktop/src-tauri/src/{main.rs,window.rs,bridge.js,services.rs}`, `desktop/src-tauri/tests/{policy.rs,services.rs}`, `frontend/scripts/smoke-tauri.mjs`; update T1 configuration and entry points.

**Interfaces:** `WindowLease::current() -> bool` binds a call to the main document generation. `status()`, `startServices()`, `stopServices()`, `pickProjectFolder()` return RC3 objects. The remaining five actions are registered in T3/T6. `window.nexus` is defined before `frontend/src/ui/desktopBridge.js` evaluates.

- [ ] Test `assert!(!allows("child", APP_DOCUMENT)); assert!(!allows("main", SIGN_IN_PAGE)); assert!(!allows("main", "http://localhost:4321.evil.example/"));`. Test stale generations and `assert_eq!(start_without_folder().code, "no-project-folder")`. Use fake processes for missing binary, daemon down, timeout, missing folder, success, cancel and paths with spaces.
- [ ] Run `cargo test --test policy --test services` and observe missing APIs. Before porting, read Rust Anything's JS rules and run `rust-anything rules .` at repository root.
- [ ] First pure parity unit: `rust-anything bridge desktop windowPolicy.js --end-state scaffold` from root. Use the emitted crate path for `record`, `build`, `diff`, `shadow`, `gate` in order, implementing `src/port.rs` after recording and exercising shadow on synthetic URLs. Compare RC3 `windowPolicy.js` including origin lookalikes and third-party popups. Keep temporary Node bindings out of the app. If a function is unsupported, document it and test native behavior directly; never force a bridge or claim an unpassed gate.
- [ ] Create `main` at 1440×900, minimum 960×640, title `Nexus AI`, background `#0A0B0D`. Show after page readiness. Only the exact top-level `http://localhost:4321/` in that window gets commands. Restrict Tauri permissions to that document and named commands, no general plugins. Use per-document native validation and a per-navigation secret captured in the top-frame shim; revoke on navigation, close or renderer loss. Reject raw invocations without that lease. Never depend solely on the window URL. Keep preview frames sandboxed. Use the tested policy for popup origin classification, external HTTP(S) only and same-origin navigation. Give child windows no native privileges. Use native Save As for suggested blob filenames.
- [ ] Use native folder selection, RC3 `settings.json` (`projectFolder` or null), `GET http://127.0.0.1:8005/api` with 3 s timeout and 5 s cache. Invalidate on successful service changes. Directly spawn fixed `docker compose up -d` or `docker compose stop` in that folder with 300 s bound; match `desktop/docker.js` codes and messages. No caller-supplied flags or folder.
- [ ] Run both suites and `node frontend/scripts/smoke-tauri.mjs` from root against the built executable. Verify the four actions, denied iframe/direct IPC, blocked navigation, blob save and folder cancellation. Test service changes only with doubles or an isolated disposable project.
- [ ] Commit as `feat(desktop): restrict WebView2 bridge and restore service controls`.

### Task 3: External browser sign-in and session identity

**Files:** Create `desktop/src-tauri/src/{signin.rs,session.rs}`, `desktop/src-tauri/tests/signin.rs`; wire T1 callback, T2 lease, bridge and smoke checks.

**Interfaces:** `signIn()` resolves `{ok:true,idToken}` or `{ok:false,code}`; `cancelSignIn()` resolves `{ok}` for the active owner. `resolve_owner(&WindowLease) -> Option<String>` is async and native only.

- [ ] Test `assert_eq!(complete(old_attempt), false); assert_eq!(complete(valid), true); assert_eq!(complete(replay), false);`. Add expiry, late callback after reload, browser failure, duplicate headers, 8193 bytes, malformed JWT shape and absent HttpOnly cookie cases.
- [ ] Run `cargo test --test signin`; expect failure before wiring.
- [ ] Reproduce `desktop/browser-sign-in.js` and `static-server.js:68–109`: 32 random bytes, 43 base64url characters in fragment, constant-time comparison, one attempt, 180 s, trusted Chrome paths then default browser. Exact POST `/desktop-sign-in/complete`, single Host and Origin, JSON only, no encodings, 1–8192 bytes and 5 s deadline. Only `{state,idToken}`. Return 204 once; expire, supersede or cancel without leaking the token.
- [ ] Let existing React exchange the token. Read only `sessionId` from WebView2's gateway cookies in Rust off the UI thread. No proxy or redirects; 4 s `/auth/me` request; only a 200 with nonempty `user._id` and a current lease authenticates.
- [ ] Run `cargo test --test signin` and smoke tests with synthetic callbacks, real synthetic gateway sessions and cancellation; verify no token persists in logs. Distinguish this from a manual Google login.
- [ ] Commit as `feat(desktop): preserve browser sign-in and gateway identity`.

### Task 4: Compatible attendance snapshots and reviewed templates

**Files:** Create `desktop/src-tauri/src/attendance/{mod.rs,store.rs,template.rs}`, `desktop/src-tauri/tests/store.rs`, `desktop/attendance/export-reviewed.mjs`; update T1 build and library.

**Interfaces:** `render(Option<Status>) -> Revision`; async `Store::open(owner)`, `save(owner, snapshot_id, record)`, `promote(owner, snapshot_id, revision, guard)` return `Result<Snapshot, StoreError>`.

- [ ] Test `assert_eq!(render(None).id, "base"); assert_eq!(reopen(owner), saved); assert_eq!(other.records.len(), 0);`. Round-trip JS→Rust→JS in temp profiles. Test stale IDs, duplicate revision content, corrupted bytes, invalid records and concurrent owner saves.
- [ ] Run `cargo test --test store`; expect missing store.
- [ ] At build time export the three exact source strings from `desktop/attendance/template.mjs` to `OUT_DIR`, with no execution of candidate code. Verify SHA-256 for base, Absent and Present respectively:
  `d2adfe2530993e02827655b528226ca2c21e0302eba920cb3fe4fc55797c375a`,
  `03d1efa8f79934a54bd9877283754febb232ff0e8d0084bd376102fc518a608c`,
  `dae86c1c53ff0baf93787246cbff47d5888c4790352b39e12d0d6494d305be03`.
- [ ] Reuse RC3's `%APPDATA%\nexus-ai-desktop` data layout, separate WebView2 browser storage. Under `attendance/owners/<sha256(owner)>`, use immutable verified `revisions/<id>.mjs`, version-1 `active.json`, `snap-` plus 32 lowercase hex characters, exact student/status pairs per `project.mjs`. Serialize per owner, validate before mutation and atomically replace via exclusive sibling temp files. Corrupt files fail closed. Never change live data during tests.
- [ ] Require passing store and JS compatibility tests. Commit as `feat(attendance): preserve RC3 revisions and atomic snapshots`.

### Task 5: Trusted Docker verification

**Files:** Create `desktop/src-tauri/src/attendance/verify.rs`, `desktop/src-tauri/tests/verifier.rs`; register module. Preserve `desktop/attendance-runner/`.

**Interfaces:** async `verify(&Revision, &[Record], CancellationToken) -> Verdict`; `assess(exit, stdout, cancelled, timed_out) -> Verdict` yields passed, failed or blocked.

- [ ] Test `assert_eq!(assess(Some(1), good, false, false).status, Blocked);` and invalid, partial, duplicate, unknown, timed out and explicitly blocked reports. Compare args against `desktop/attendance/verify.mjs:139–164`. Test cleanup after cancellation and spawn failure.
- [ ] Run `cargo test --test verifier`; expect missing verifier.
- [ ] Accept only T4 exact sources up to 256 KiB and ≤100 validated records. Stage only `server.mjs` and `seed-records.json` with `room-north`. Preserve fixed `nexus-attendance-runner:desktop-v1` arguments, read-only mount, no network, no ports and all resource limits. Drain pipes, retain RC3's last 40,000 characters, timeout 120 s, kill only own child and uniquely named container, remove staging in every path.
- [ ] Port RC3 report parsing in order: successful process required, exactly one `NEXUS_REPORT `, validate checks, explicit block, failed checks even if later ones missing, then completeness. Only all 12 unique expected names true pass. Run `cargo test --test verifier -- --include-ignored` with Docker; base and Present fail `absent-filter`, Absent passes.
- [ ] Commit as `feat(attendance): verify reviewed revisions in the isolated runner`.

### Task 6: Pinned worker and attendance commands

**Files:** Create `desktop/src-tauri/src/attendance/{worker.rs,edit.rs}`, `desktop/src-tauri/tests/edit.rs`; finish T2 registration and smoke tests.

**Interfaces:** `attendanceOpen()`, `attendanceSave({snapshotId,record})`, `attendanceEdit({snapshotId,brief})`. Output only `ok`, optional `code`, `snapshot`, `checks:[{name,ok}]`.

- [ ] Test `assert_eq!(worker.calls(), 2); assert_eq!(active_bytes(), before);` on repeated rejection. Test owner changes, logout, concurrent save, reload during promotion, busy second edit, digest mismatch, spoofed owner, oversized brief and no third call.
- [ ] Run `cargo test --test edit`; expect failure.
- [ ] Enforce `desktop/attendance/build.mjs` exact fields, 1–128 UTF-16 units for snapshot request IDs, nonblank brief ≤2000 units. One in-flight edit per owner. Follow `desktop/main.js:50–179` for `/api/tags` (5 s) and `/api/generate` (60 s), full digest `f72c60cabf6237b07f6e632b2c48d533cef25eda2efbd34bed21c5e9c01e6225`, schema, prompt, seed 842 and generation options. Send only brief and trusted feedback. Model output selects a reviewed operation, never source.
- [ ] Recheck lease, owner and snapshot under the T4 lock before promotion. Blocked verification or unavailable worker stops immediately. Invalid operation or failed checks allow at most one more proposal. Match RC3 error codes; keep diagnostics private. Run edit tests and smoke with `assert.deepEqual(Object.keys(window.nexus).sort(), expectedNine.sort())` against the T2/T3/T6 names; test access denial for every action.
- [ ] Commit as `feat(attendance): gate edits on verified ownership and local proposals`.

### Task 7: Release proof, cleanup and matched measurements

**Files:** Modify `frontend/scripts/verify-desktop-attendance.mjs`, `rust/stage0/measure.ps1`; create `frontend/scripts/tauri-proof.mjs`, `rust/stage1/{measure.test.ps1,RESULTS.md,desktop-proof.json}`. Update the vault baseline and index.

**Interfaces:** `NEXUS_TAURI_EXE` opts the existing proof into the release adapter; unset keeps Electron. `measure.ps1 -Phase running -Shell Electron|Tauri -App <exe> -Gateway http://127.0.0.1:8005` defaults to Electron.

- [ ] Write process-tree fixtures: `if (($ids -join ',') -ne '100,101,102') { throw 'wrong tree' }` for a launcher, child and WebView2 grandchild plus unrelated browser and NSIS processes. Test timeout, failed attachment and profile cleanup. Observe failure before adding the adapter.
- [ ] Build the guarded release with `cargo build --release --locked`. Launch with process-only temporary `APPDATA=<profileDir>`, `WEBVIEW2_USER_DATA_FOLDER=<profileDir>/webview` and ephemeral loopback CDP, verify the endpoint belongs to this run, and attach Playwright `chromium.connectOverCDP`. Verify the actual data root before creating sessions. Reuse profile A across restarts, isolate B; in Tauri mode pass `<profileDir>/nexus-ai-desktop` to `activeSnapshotPath` rather than `<profileDir>`. Preserve all assertions and session revocation. Never enable debugging on normal launches. Fail on orphaned profiles, listeners or processes. Keep proof output separate from Electron.
- [ ] Run `node frontend/scripts/verify-desktop-attendance.mjs` with configured test root and release EXE. Require 29 PASS, zero failures/blocks, all 12 checks, exact rejection bytes, restart and user isolation. Compare step names and check set to `rust/stage0/desktop-baseline.json`. Publish sanitized evidence only.
- [ ] Run `pwsh rust/stage1/measure.test.ps1`. Measure only descendants of the launched PID with creation-time checks, including WebView2; never stop unrelated processes. Run both builds on the same day, same seven containers and warm model, comparable isolated profiles, no CDP. Preserve 12 s settling, 30 warmed gateway requests, uptime and distinct launch stamps. Report time to window separately from readiness; label portable extraction cost. Do not add container RAM to WSL.
- [ ] Require `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked`, `npm --prefix desktop test`, `node --test "rust/stage0/*.test.mjs"` and release smoke. Report actual RAM, startup, latency, binary sizes and deviations. No HTTP backend is being ported; Stage 0 replays alone cannot prove desktop parity.
- [ ] Commit as `test(desktop): prove Tauri parity and measure Windows process trees`. Sync the plan, results and baseline with `D:\AisOS\atlas\agentic-tools\Nexus Ai`. Independent final branch review before integration. Rollback: close Tauri, confirm 4321 released and run preserved RC3.
