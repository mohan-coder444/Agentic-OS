# Stage 7 Implementation Plan: Windows installer for the owner

**Goal:** the owner runs `Nexus-AI-Setup.exe`, opens **Nexus AI Desktop**, clicks **Start services**, and Nexus runs with the saved folder, sign-in and data, with no source checkout, Node or Docker (Docker only to verify an attendance build).

**Architecture:** the Tauri app drops Compose from the desktop path and gates every credentialed local hop on ownership by this process. A Node script stages the pinned Node runtime and production agent with a hash inventory, and `tauri bundle` packs the main executable plus that stage with a custom per-user NSIS template.

**Tech Stack:** Rust 2024 (tauri 2.11.6, axum 0.8), Node 22.24.0 ESM with `node --test`, `@tauri-apps/cli` 2.11.4, NSIS 3.11, PowerShell 7.

**Spec:** `docs/superpowers/specs/2026-12-28-stage-7-installer-design.md`. Read it with your task.

Line numbers refer to `cad4660`. Earlier tasks move them, so locate by symbol name.

## Global Constraints

- Root: `D:\AisOS-projects\temp-ais\nexus-stage7`, branch `rust/stage-7-installer`.
- Cargo tests run only through `& .superpowers/sdd/2026-12-28-stage-7-installer/isolated-cargo.ps1 -CargoArgs @(...)`. One Cargo run at a time.
- Keep `CARGO_TARGET_DIR=C:\nexus-target\stage3` for the test wrapper and shell. For release, isolate both `cargo build` and `tauri bundle` child processes under `CARGO_TARGET_DIR=C:\nexus-target\stage3\stage7` and explicit `--target x86_64-pc-windows-msvc`. Cargo also builds host tools outside the target triple. Keep `CARGO_BUILD_JOBS=2`, `CARGO_INCREMENTAL=0`, debug off. Stop under 8 GiB free on C:. Never access `C:\nexus-target\stage3\release` (the Stage 5 executable and sidecar). Never create `desktop/src-tauri/target`.
- Each build uses a fresh directory under `C:\nexus-target\stage7-out`. Never inspect, overwrite or remove the live release or existing output. Keep generated scratch separate. Check paths, including existing ancestors, for links before writes.
- For local builds set `NEXUS_TEST_ROOT` to the absolute path of `L/fixture-root`, the synthetic configuration. Label packages as local test builds. Sign-in requires a separate approved rebuild with the public Firebase web fields and fresh verification. Never read the recording or live project to make a local package.
- Node `v22.24.0`, archive SHA-256 `4263b6f719b291ceec663d4416100e745429f3981e76eb97d362409e635e3366`. Tauri CLI `2.11.4`.
- Names: product, shortcut and registration `Nexus AI Desktop`; install directory `%LOCALAPPDATA%\Programs\Nexus AI Desktop`; identifier stays `com.nexusai.desktop`.
- Ports: gateway 8005, auth 8001, chat 8002, agent 8003, Cookbook 8004 and 8006, vectors 8007. Attendance image `nexus-attendance-runner:desktop-v1`.
- Preserve `%APPDATA%\nexus-ai-desktop\settings.json`, attendance, the WebView2 profile and `%LOCALAPPDATA%\Nexus AI\{Sessions,Vectors,Cookbook,Agent}`. No schema change, no data import.
- Attendance keeps `qwen2.5-coder:3b`, at most two proposals, no paid fallback, trusted verification before promotion. Setup never installs Docker, pulls images or ships a runner image.
- No new bridge action, no start on Windows login, no updater, signing certificate or external publishing.
- No new runtime Rust crate or Node runtime dependency. Do not change Electron (`desktop/*.js` outside `src-tauri` and `build-tauri.mjs`) or the web archive.
- Automated local tests use ephemeral loopback listeners, synthetic fixtures, substitute executables and isolated profiles. Never invoke a real `docker`. Keep the wrapper's filters, log skips and failures, and report unrun gates separately. Real port numbers in test descriptions identify service roles, not host endpoints to probe.
- Never log or commit secrets. No G: drive. No live app, runtime folder, Docker, Ollama, real `.env` or profile files, push or merge.
- Separate owner approval: replays against the recording database, host install, clean machine, rollback exercise, merge, push.

## Review Focus

1. The service key or user data reaches a listener this process does not own (Cookbook rebind, folder change, exit order, redirect, proxy variable). Pinned in Task 3.
2. Start on a clean PC still depends on Compose, Docker or repository files. Pinned in Task 2.
3. Start writes `.env` into an unrelated folder. Pinned in Task 2.
4. The package carries a secret, a helper executable or a file outside the inventory, or the build overwrites Stage 5 output. Pinned in Tasks 1 and 5.
5. Setup kills a running app, deletes user data or unknown files, or an interrupted update leaves no working install. Pinned in Task 6.

## Tasks and order

| Task | Subject | Phase |
|---|---|---|
| 1 | Stage runtime and agent with inventory | A |
| 2 | Desktop without Compose, validate before key | A |
| 3 | Credential ownership both ways | B |
| 4 | Attendance Docker at verify time | B |
| 5 | Installer build and payload inspection | C |
| 6 | Upgrade, repair, uninstall, interruption | C |
| 7 | Clean-machine kit and local checks | D |
| 8 | Regression, measurements, results | E |

Implement in numerical order, one task at a time. Review each task before starting the next. The interfaces below describe required behavior; adapt names and internal structure to the reviewed source when necessary.

`L` below means `.superpowers/sdd/2026-12-28-stage-7-installer`.

## Task 1: Stage the runtime and agent with an inventory

**Files**
- Create: `rust/stage7/stage-payload.mjs`, `rust/stage7/stage-payload.test.mjs`, `rust/stage7/.gitignore` (`node_modules/`).
- Modify: `backend/services/agent/package.json` and `backend/services/agent/package-lock.json` to classify `nodemon` as development-only. Keep versions and package sources unchanged.
- Reuse unchanged: `rust/stage5/build-sidecar.mjs` (`buildSidecar({ out })` at :139 writes `<out>/sidecar`, refuses an existing `out`, checks the Node archive hash, runs `npm ci --omit=dev`; `NODE_VERSION`, `NODE_ARCHIVE_SHA256`).

**Interfaces**
- Produces: `pruneStage(sidecarRoot: string): void`; `buildInventory(root: string): {path,size,sha256}[]` (forward-slash paths relative to `root`, ordinal sort); `stagePayload({ out, build = buildSidecar }): Promise<{ root, inventory }>`; CLI `node rust/stage7/stage-payload.mjs --out <dir>`.
- Output: `<out>/sidecar/**` and `<out>/inventory.json` = `{ node: { version, archiveSha256 }, dependencies: { "<package path>": "<version>" }, nativeModules: string[], files: [...] }` with `files[].path` starting `sidecar/`.

**Steps**
- [ ] Write failing tests on synthetic trees (no network): `inventory_is_sorted_and_hashes_every_file_including_hidden`; `prune_removes_npm_tooling_maps_bins_and_unrelated_files` (removes `node/npm*`, `node/npx*`, `node/corepack*`, `node/node_modules/`, every `*.map`, `node_modules/.bin/`, `agent/services/agent/{Dockerfile,.gitignore}`; keeps `node/node.exe`, `node/LICENSE`, dependency license files); `refuses_links` (a junction fails with `/link/`); `refuses_env_and_key_files` (`.env`, `.npmrc`, `x.pem`, `x.key` fail, named in the error); `requires_node_license_and_entry` (missing `node/node.exe`, `node/LICENSE` or `agent/index.js` fails); `refuses_long_or_non_ascii_paths` (accept 165 characters relative to `sidecar/`, reject 166 or any non-ASCII); `existing_out_is_refused`; `dependencies_and_native_modules_are_recorded`.
- [ ] Reject helper executables anywhere in the sidecar except the expected `node/node.exe`. Prove the generated production install omits `nodemon` and its `windows-kill.exe`. The first staging run found required Mistral modules beyond 150 characters and a maximum relative length of 163, hence the revised 165 limit. Retain the modules and check absolute paths in Task 6.
- [ ] Run `node --test rust/stage7/stage-payload.test.mjs`; expect `ERR_MODULE_NOT_FOUND`.
- [ ] Implement. Refuse existing, unsafe or redirected output before `build`; limit real staging to dedicated Stage 7 output. Test rejected destinations without touching them. `stagePayload` points `npm_config_userconfig` and `npm_config_cache` at a fresh temp directory (restored afterwards), calls `build`, rejects links with `lstat` **before** traversal or pruning, prunes only its new stage, validates and writes the inventory. Test a junction to an outside sentinel. Use the generated lock and installed manifests to list actually shipped packages; retain applicable licenses and notices. Reject private configuration and credential files including service-account JSON. Add behavioral tests for these checks.
- [ ] Re-run; all pass. Also `node --test rust/stage5/build-sidecar.test.mjs` passes.
- [ ] Real staging (network: nodejs.org and npm): `node rust/stage7/stage-payload.mjs --out C:\nexus-target\stage7-out\stage-check-<unique>`. Check C: before and after (8 GiB floor); record file count, bytes, native modules and longest relative path.
- [ ] Commit: `feat(stage7): stage the Node runtime and agent with a file inventory`

## Task 2: Desktop startup without Compose, and validation before key creation

**Files**
- Modify: `desktop/src-tauri/src/services.rs` (`GatewayState` :135-167; `resolve_docker`/`Compose` :429-500; `PortHolderChecker for Compose` :763; `start_services*` :1440-1616; `stop_services` :1618-1658), `desktop/src-tauri/src/window.rs` (:201-256, :500-515, :542, :615-686), `desktop/src-tauri/src/core/config.rs` (:100-140), `desktop/src-tauri/src/core/lifecycle.rs` (:65-125, :380-390, :1126-1470), `desktop/src-tauri/src/core/mod.rs:24`.
- Modify: `frontend/src/components/ServicesGate.jsx` (:129-132), `frontend/scripts/services-gate.test.mjs`, `frontend/scripts/smoke-tauri.mjs`.
- Tests: `desktop/src-tauri/tests/services.rs`, lifecycle tests in `desktop/src-tauri/src/core/lifecycle.rs` and `desktop/src-tauri/src/core/lifecycle/{ownership,task12,vectors}_tests.rs`.

**Interfaces**
- Produces:
  - `pub fn validate_selection(folder: &Path) -> Result<(), ConfigError>` in `core/config.rs`.
  - `start_services(folder: Option<&Path>, gateway, core, configs, generation) -> Outcome` and `start_services_with_local_app_data(folder, gateway, core, configs, generation, local_app_data) -> Outcome` (no `Compose`).
  - `run_bind_loop(auth_port, chat_port, cookbook_ports)` (no checker); `CoreState::PortBusy` and `GatewayState::PortBusy` become unit variants.
  - `stop_services`, `Compose`, `PortHolderChecker`, `docker_gateway_holds_port` and all legacy (Docker-held) forwarding are deleted. `nexus_stop_services` stops the sidecar and returns `Outcome::succeeded("stopped", "Nexus AI services stopped.")`.
- Keep `resolve_docker` (services.rs:429-461) and its tests; Task 4 moves it. Keep `ensure_service_key`, `try_begin_retirement` (the single-flight Start slot, "already-starting"), generation checks and publication. Do not touch `examples/fake_docker.rs`.

**Steps**
- [ ] Failing tests in `tests/services.rs`: `unrelated_folder_gets_an_error_and_no_env_write` (code `config-invalid`, no `.env` created); `missing_settings_are_named_without_values` (remove `MONGO_URI`: message has `MONGO_URI` and `backend/services/auth/.env`, not the JWT value); `missing_agent_env_blocks_before_key_creation`; `valid_folder_without_key_gets_one_and_publishes` (no root `.env` and keyless root `.env`); `existing_key_is_left_byte_identical`; `start_needs_no_compose_file` (fixture has only the `.env` files; outcome `started`); `second_concurrent_start_is_refused`. In lifecycle tests: `busy_port_is_never_forwarded_and_rebinds_when_free` for auth, chat and the cookbook pair.
- [ ] Run `& L/isolated-cargo.ps1 -CargoArgs @('test','--locked','--test','services')`; expect compile errors for the new signatures.
- [ ] Implement. `validate_selection` checks, without writing: gateway `.env` has `JWT_SECRET`; auth `.env` has `MONGO_URI`; agent `.env` is readable; root and Cookbook `.env`, if present, are readable; `resolve_project_id(None, None, &root_env)` succeeds. Errors name the setting and relative path only. Start order: folder, generation, single-flight, validate, `ensure_service_key`, load, publish. Rename failure code `compose-failed` to `start-failed`. Messages for a busy port are "Another program is using port N." Stop still cancels a pending sidecar start through its ticket (keep those tests). The gate already shows the selected path, Retry and "Choose project folder".
- [ ] Replace obsolete Compose-only scenarios with tests of the new contract. Preserve all ownership, generation, conflict, cancellation and publication guarantees. List retired scenarios in the commit body. Preserve `try_configure` polling without implicit key creation; prevent validation or writes by a stale selection. Cover a missing Firebase ID, the external `project_id` fallback and invalid selected files. Run the fake examples build through the wrapper before focused suites.
- [ ] `ServicesGate.jsx`: when `window.__TAURI_INTERNALS__` exists show "Choose the folder with your Nexus AI configuration, then start services."; otherwise keep the Docker sentence. Add `runCase` "desktop copy does not require Docker" asserting both strings and the marker.
- [ ] `smoke-tauri.mjs`: keep `fake_docker` on PATH as a sentinel and assert that Start, Stop, folder change and exit log no Docker call (attendance steps still use it); delete the `docker-held` modes and Compose steps; a held port means "held by another program"; `NEXUS_SMOKE_EXE` overrides `EXE` and the sidecar check uses that directory. Do not run the smoke test.
- [ ] Pass: `& L/isolated-cargo.ps1 -CargoArgs @('test','--locked')`; `npm run test:gate` in `frontend`; `node --check frontend/scripts/smoke-tauri.mjs`; `rg -n "compose|Compose" desktop/src-tauri/src` shows comments about history only.
- [ ] Commit: `feat(desktop): start services without Compose and validate configuration first`

## Task 3: Credential ownership in both directions

**Files**
- Modify: `desktop/src-tauri/src/gateway/{mod,proxy}.rs` (gate and forward), `desktop/src-tauri/src/sidecar.rs` (:114-135, :173-231, :305-399, :825-990), `desktop/src-tauri/src/core/lifecycle.rs` (`apply_config` near :960, `publish_cookbook_observation` near :1168), `desktop/src-tauri/src/services.rs`, `desktop/src-tauri/src/window.rs` (:79-91, :201-300, :567-600), `desktop/src-tauri/examples/fake_node.rs`.
- Modify: `backend/services/agent/controllers/agentController.js` (:86, :127, :175, :194), `backend/services/agent/vector/vectorStore.js` (:90-98).
- Tests: `desktop/src-tauri/tests/{gateway,sidecar,services}.rs`, lifecycle tests, `agentController.test.mjs`, `vector/vectorStore.test.mjs`.

**Interfaces**
- Produces:
  - `Gateway::set_agent_gate(&self, gate: Arc<dyn Fn() -> bool + Send + Sync>)`; `/agent` mount passes `Some("agent")`; no gate set means allowed (standalone default).
  - `Sidecar::live_folder(&self) -> Option<PathBuf>`: `Some` only when the running child has not exited and its epoch is current.
  - `require_owned_agent(health: Status, owned: bool) -> Status` in `services.rs`: a reachable status with `owned == false` becomes unreachable with `AGENT_NOT_RUNNING`. `nexus_services_status` (`window.rs` :150-190) applies it before `with_agent_details`, with the same ownership test as the gateway gate.
  - `CoreHandle::agent_dependencies(&self, bound: Duration) -> AgentDependencies` (async); `pub struct AgentDependencies { pub chat: CoreState, pub vectors: CoreState, pub cookbook: bool }`.
  - `agent_env(root_env, agent_env, local_app_data, cookbook: bool)`, `agent_env_for_folder(folder, local_app_data, cookbook)`, `Sidecar::start(ticket, exe_dir, folder, local_app_data, cookbook)`; `SidecarError::Dependency`.
  - `change_selection<E>(sidecar, configs, gateway, core, apply: impl FnOnce() -> Result<(), E>) -> Result<(), E>` and `shutdown_for_exit(sidecar, core, sidecar_bound, core_bound)` (both async, in `services.rs`).

**Steps**
- [ ] Failing Rust tests (port 0 or free ports, `fake_node`): `agent_route_is_refused_without_a_live_agent` (gate false: 503 and the test upstream receives 0 requests); `agent_gate_is_checked_per_request`; `healthy_foreign_agent_is_not_ready` (a 200 listener on the probed address with `owned=false` stays unreachable); `live_folder_clears_on_stop_invalidate_and_crash` (`exit-after-ms=`); `health_without_the_start_line_is_not_ownership` (new mode `no-marker`: start fails `Unhealthy`); `foreign_listener_on_8003_role_gets_nothing` (held port: `PortInUse`, 0 bytes received, listener still up); `held_chat_or_vector_port_means_no_launch` (8002 and 8007 held in turn: no child, 0 bytes on the held listener, then launch after release); `cookbook_url_is_empty_unless_owned` (`cookbook=false` gives `COOKBOOK_SERVICE_URL=""` even when the agent `.env` sets one); `agent_dependencies_wait_for_this_generation` (not `cookbook: true` from the previous selection; false when either Cookbook port is held); `change_selection_stops_agent_before_apply` (inside `apply`, `live_folder()` is `None`; an agent started with the old folder during the change is stopped after); `exit_stops_agent_before_releasing_listeners` (when chat first refuses a connection, the child has exited).
- [ ] Test that release lookup ignores `NEXUS_SIDECAR_DIR` even if it points to a different valid tree, and never searches PATH. Keep override support only for debug development. Verify a stale/slow request, repeated Start, changed selection, child crash, shutdown timeout and loss/rebind of each dependency cannot send credentials or user data to a replacement listener. Check both sides with ephemeral listeners, including the Cookbook pair and an ordinary chat request during a Cookbook conflict. Exercise authorization at dispatch, not just a Boolean state helper.
- [ ] Failing Node tests: `keyed_chat_requests_refuse_redirects_and_proxies` (each of the four axios calls has `maxRedirects: 0`, `proxy: false`); `vector_requests_refuse_redirects` (`redirect: "error"`; a 307 test server's target receives 0 requests).
- [ ] Run `& L/isolated-cargo.ps1 -CargoArgs @('test','--locked','--test','sidecar','--test','gateway')` (compile errors) and, in `backend/services/agent` after `npm ci`, `node --test` (new assertions fail). Do not commit `node_modules`.
- [ ] Implement:
   - Desktop sets the gate before the listeners spawn. Require a live owned child for the loaded folder and current generation. Prevent stale gateway snapshots and in-flight sends crossing ownership changes. For guarded desktop requests capture an ownership epoch, connect without pooling, then revalidate ownership, generation and child liveness on that connection before sending any headers or body. Refuse stale connections; never retry them on a fresh socket. Revoke the epoch before closing child stdin or releasing a listener. Test loss between initial check and send with zero bytes reaching a replacement. Keep standalone replay behavior.
  - Healthy now needs the child's stdout line `agent started at <port>` (printed by `backend/services/agent/index.js` only after both loopback listeners bind) and the 200. `fake_node` prints it.
  - `start_sidecar` calls `agent_dependencies(10s)`; chat or vectors not `Listening` means no launch, with the busy-port detail in the Start outcome. `cookbook` is true only for `Listening` published for the current generation; `apply_config` marks a selection with no Cookbook as settled. A Cookbook that frees up later reaches the agent on the next Start (the env differs, so it restarts).
   - Serialize selection, Start and publication at the transition boundary. `nexus_pick_project_folder` uses `change_selection`: revoke, cancel starts and confirm old child exit before commit. A second invalidation alone cannot close the race. Include same-folder reconfiguration, pending work, and loss of ownership within a generation. Fail closed on timeout.
   - Before **every** desktop `apply_config` or `clear` that can release a dependency, including repeated Start, `publish`, `fail_publish`, polling and same-folder changes, revoke and confirm agent exit or retain all its listeners unchanged. Test a foreign listener taking the Cookbook port during a restart or failed publication: no key, body or other user data reaches it. Never reuse a child across a rebind.
   - `RunEvent::Exit`: revoke forwarding, then `shutdown_for_exit` (sidecar stop first; only after confirmed exit release core listeners), then the servers. Preserve bounded termination via the Job Object. Test ordering with a slow child. Explain that Start after a Cookbook conflict restores the agent's Cookbook client once both ports are owned.
- [ ] Re-check every sender: `rg -n "x-nexus-service-key" backend/services/agent backend/shared -g "!node_modules"`. `utils/cookbookClient.js:42` already has `redirect: "error"`. Any new outbound sender gets the same guard.
- [ ] Pass: full isolated `test --locked`; `node --test` in `backend/services/agent`.
- [ ] Commit: `fix(desktop): send keyed traffic only to listeners this app owns`

## Task 4: Resolve Docker only when attendance verifies

**Files**
- Modify: `desktop/src-tauri/src/attendance/verify.rs` (`assess` :211-228, `docker_args` :231-282, `command` :380-388, `verify` :458-469), `desktop/src-tauri/src/services.rs` (move `resolve_docker` out), `desktop/src-tauri/examples/fake_docker.rs`.
- Tests: `desktop/src-tauri/tests/verifier.rs` (:293-371 pins the full argument list), move the `resolve_docker` unit tests from `desktop/src-tauri/src/services.rs`.

**Interfaces**
- Produces in `verify.rs`: `pub fn docker_program(path: Option<&OsStr>, program_files: Option<&OsStr>, local_app_data: Option<&OsStr>) -> Option<PathBuf>`: the first `docker.exe` on an absolute PATH entry, else `%ProgramFiles%\Docker\Docker\resources\bin\docker.exe`, else `%LOCALAPPDATA%\Programs\DockerDesktop\resources\bin\docker.exe`, else `None` (block with the existing startup failure; no implicit search of the working directory).
- `verify()` resolves once and passes that program to `verify_with` (signature unchanged), which already uses it for `run` and for `kill` of its own container.
- `command(program)` prepends the program's parent directory to the child's PATH when `program` is absolute.

**Steps**
- [ ] Failing tests with substitute executables in a temp directory: `path_docker_wins_and_is_absolute`; `finds_docker_desktop_outside_path` (both locations, spaces in the path); `absent_docker_blocks_with_docker_could_not_start`; `run_and_kill_use_the_same_executable` (fake logs its own path for both on cancel); `missing_image_blocks` (new fake mode `NEXUS_FAKE_DOCKER=missing-image` exits 125: `Blocked`, reason `container exited 125` from the unchanged `assess`, staging removed, last accepted project kept). Add `"--pull=never"` after `"--rm"` in the expected argument list.
- [ ] Run `& L/isolated-cargo.ps1 -CargoArgs @('test','--locked','--test','verifier')`; expect compile errors and the argument mismatch.
- [ ] Implement. All other sandbox arguments, the shared checks and `IMAGE` stay unchanged; no pull, build or install call anywhere. No test may invoke a real docker (leave the `#[ignore]` test ignored).
- [ ] Pass: full isolated `test --locked`.
- [ ] Commit: `fix(attendance): resolve Docker at verify time and never pull`

## Task 5: Build and inspect the installer

**Files**
- Create in `rust/stage7/`: `package.json` + `package-lock.json` (`"@tauri-apps/cli": "2.11.4"` exact), `tauri.stage7.conf.json`, `nsis/installer.nsi`, `nsis/UPSTREAM.md`, `build-installer.mjs`, `verify-payload.mjs`, `installer.test.mjs`.
- Modify: `desktop/build-tauri.mjs` (`buildFrontend`).
- Upstream template: `https://raw.githubusercontent.com/tauri-apps/tauri/tauri-cli-v2.11.4/crates/tauri-bundler/src/bundle/windows/nsis/installer.nsi` (record tag, URL and SHA-256 in `UPSTREAM.md`; commit the unmodified copy first so the diff is reviewable).

**Interfaces**
- Consumes: Task 1 `stagePayload({ out })` and `inventory.json`.
- Produces: `node rust/stage7/build-installer.mjs [--version X.Y.Z] [--out <dir>]` (default `C:\nexus-target\stage7-out`) writing `Nexus-AI-Setup.exe`, `payload-inventory.json`, `SHA256SUMS`, `build-record.json` (commit, versions, sizes).
- `checkBuildGuards(env, freeBytes, outDir): void`; `verifyPayload(extractedDir, inventory): { missing, unexpected, changed }`; `scanSecrets(dir, knownValues): { file, rule }[]` (never returns or prints a value).
- Payload: `nexus-ai-desktop.exe`, `sidecar/**`, `install-manifest.txt` (ASCII, one relative file path per line, sorted, including itself and `nexus-ai-desktop.exe`), then `uninstall.exe` written by NSIS.

**Steps**
- [ ] Failing tests in `installer.test.mjs`: `overlay_pins_names_and_nsis` (productName `Nexus AI Desktop`; no `identifier` key; targets `nsis`; `installMode` `currentUser`; custom `template`; `webviewInstallMode` `embedBootstrapper`; `useLocalToolsDir` true); `template_installs_no_helper_binaries` (no `{{#each binaries}}`); `template_has_fixed_directory_and_no_launch` (`$LOCALAPPDATA\Programs\Nexus AI Desktop`; no `RunMainBinary`, no directory page, `/D=` ignored); `guards_refuse_stage5_output_low_disk_and_local_target` (refuses `stage3\release` as output or target, under 8 GiB, existing `desktop/src-tauri/target`, `NEXUS_TEST_ROOT` unset); `verify_payload_reports_drift`; `scan_finds_known_values_and_private_keys`; `frontend_build_rejects_env_files_and_drops_vite_vars`.
- [ ] Run `node --test rust/stage7/installer.test.mjs`; expect module not found.
- [ ] Template edits, smallest possible: fixed `$INSTDIR` in `.onInit` and `un.onInit`; delete the directory page, binaries loops (install and uninstall), finish-page run and `.onInstSuccess` relaunch. Excluding binaries here avoids any Cargo feature change (tag `crates/tauri-cli/src/interface/rust.rs:952-1036` selects every `[[bin]]`).
- [ ] `build-tauri.mjs`: drop every inherited `VITE_*` variable; fail if a `frontend/.env*` file exists other than the tracked `.env.example` and `.env.desktop`, or if `.env.desktop` (read by `--mode desktop`) defines any key but `VITE_SERVER_URL`. `$NEXUS_TEST_ROOT/frontend/.env` stays the only source of the public `VITE_FIREBASE_*` values. Allowlist the specific public names consumed by the desktop frontend. Test that an extra synthetic `VITE_FIREBASE_*` secret in that source cannot reach the build environment, logs or dist.
- [ ] `build-installer.mjs`: guards; frontend `--frontend-only`; `cargo build --release --locked --target x86_64-pc-windows-msvc --message-format=json-render-diagnostics` with `CARGO_TARGET_DIR=C:\nexus-target\stage3\stage7`, jobs 2, incremental 0, debug off, `RUSTFLAGS=-C target-feature=+crt-static`; stage payload into a fresh directory; take `icon.ico` from the build script's `out_dir`; run the pinned `tauri bundle -b nsis --target x86_64-pc-windows-msvc -c <overlay+resources>` with that same isolated target from `desktop/src-tauri`. Guard-test both child environments and reject inherited target or build-dir overrides, redirected ancestors and any output outside the approved trees. Compare generated NSIS instructions and 7-Zip extraction to the inventory. Scan inputs, dist, payload, artifact and logs for private material with synthetic canaries; allow only the public Firebase web fields for sign-in. Never read private envs to seed scans. Record tool versions and hashes. On drift or a match exit non-zero and withhold output. Test guard, extraction and scanner behavior with synthetic inputs.
- [ ] Inventory hash of the main executable: the bundler patches `__TAURI_BUNDLE_TYPE_VAR_UNK` to `__TAURI_BUNDLE_TYPE_VAR_NSS` while packaging (`crates/tauri-bundler/src/bundle.rs`, `patch_binary`); compute the expected hash with that replacement.
- [ ] Check that no `*.exe` or `*.node` in the payload imports `vcruntime140*.dll` or `msvcp140.dll`. Verify the bootstrapper's Authenticode signature (Microsoft) and record its SHA-256.
- [ ] Pass: tests above, then (network for first-run NSIS 3.11 and bootstrapper downloads) `npm ci --prefix rust/stage7` and `node rust/stage7/build-installer.mjs --out <fresh-dir>`. Verify isolation from the command arguments and actual output paths; do not access the Stage 5 release. Do not run Setup.
- [ ] Commit: `feat(stage7): build and inspect the per-user installer`

## Task 6: Upgrade, repair, uninstall and interrupted installs

**Files**
- Modify: `rust/stage7/nsis/installer.nsi`, `rust/stage7/installer.test.mjs`.
- Create: `rust/stage7/nsis/safety.nsh` (included by the template; pass its absolute path through `build-installer.mjs`, one added define).

**Interfaces**
- Consumes: Task 5 `install-manifest.txt` in the payload and the template.
- Produces: exit codes `2` Nexus is running, `3` downgrade, or the directory is not an owned install or has unknown content, `4` update failed and the previous payload was kept. NSIS functions `RefuseIfRunning`, `RecoverInterrupted`, `CheckOwnedInstall`, `SwapPayload`, `RemoveByManifest` (with `un.` copies).

**Steps**
- [ ] Failing static tests: `never_kills_or_offers_data_deletion` (no `KillProcess`, `CheckIfAppIsRunning`, `taskkill`, `RmDir /r`, `$APPDATA\${BUNDLEID}`, `$LOCALAPPDATA\${BUNDLEID}`, `DeleteAppData` in template or `safety.nsh`); `running_check_precedes_any_write` (install and uninstall); `no_reinstall_page_runs_the_old_uninstaller`; `payload_is_extracted_beside_then_swapped`; `downgrade_is_refused`; `silent_mode_never_prompts` (every `MessageBox` has `/SD`); `uninstall_removes_only_manifest_entries`.
- [ ] Run `node --test rust/stage7/installer.test.mjs`; expect these to fail.
- [ ] Treat installed manifests as untrusted. Validate ownership and every entry before mutation: only unique, bounded, canonical relative paths within the expected tree; reject traversal, aliases, streams, malformed or duplicate entries, reparse points and unexpected directories. Enumerate actual paths, not just counts. Apply the same rules to `.new`, `.old`, uninstall and recovery. Never overwrite a foreign registration or shortcut. Use an explicit transaction marker and recovery rules for every interruption point, including partial extraction before manifest completion and failure after the second rename. Test these cases in the kit.
- [ ] Check actual expanded install, `.new` and `.old` path lengths before any mutation, including the longest sidecar path and directory creation limits. Refuse unsupported destinations cleanly. Include a long-profile test.
- [ ] Implement, in this order in the install section:
  1. Refuse (2) if `nexus-ai-desktop.exe` runs for this user (`nsis_tauri_utils::FindProcessCurrentUser`). Never stop it.
   2. Recover before normal validation. Record owned transaction paths, intended version, phase and an installer-generated expected file list before extraction. Remove authenticated partial `.new` files by that list even if the new manifest was never written. If the old tree was moved and `$INSTDIR` is missing, restore validated `.old`. If a complete replacement or first install is in place before registration, verify the transaction and finish registration and shortcuts, then retire validated `.old` by its own manifest. If the replacement failed, restore the valid prior version. Retry interrupted cleanup of a committed `.old` before reuse. Keep recovery metadata through cleanup. Refuse ambiguous or foreign trees untouched. Include each state in the kit and check that a second run succeeds.
   3. If `$INSTDIR` exists: require the `Nexus AI Desktop` uninstall registration pointing at it and its valid manifest; check every actual path against the inventory. Manifest-listed application files may be missing (repair). Refuse (3) on foreign content. The agent's uploads and temp files already go to `%LOCALAPPDATA%\Nexus AI\Agent` (`sidecar.rs` `agent_env`).
  4. Extract the whole payload and `uninstall.exe` into `$INSTDIR.new`; on any error remove it by manifest and exit 4.
  5. Rename `$INSTDIR` to `.old`, then `.new` to `$INSTDIR`; if the second rename fails, rename `.old` back and exit 4. A file held open makes the first rename fail safely.
  6. Write registration and shortcuts, then remove `.old` by its own manifest and non-recursive `RMDir`.
- [ ] Uninstall: refuse if running; delete manifest files, then empty directories, `uninstall.exe`, registration and only shortcuts that target this install. Unknown files stay.
- [ ] Pass: tests; `node rust/stage7/build-installer.mjs --out <fresh-dir>` compiles with makensis and passes inspection. Running any setup file needs owner approval; behavior remains unverified until the clean-machine checks pass.
- [ ] Commit: `feat(stage7): recoverable upgrade and manifest-only removal`

## Task 7: Clean-machine test kit and local checks

**Files**
- Create: `rust/stage7/testkit/{make-kit.mjs,check-install.ps1,CHECKLIST.md}`, `rust/stage7/testkit.test.mjs`, `rust/stage7/SETUP.md`.
- Modify: `rust/stage7/build-installer.mjs` (add `--extra-file <name>`: one synthetic text file added to the payload, inventory and manifest, for test packages only).

**Interfaces**
- Consumes: Task 5 `build-installer.mjs` and its outputs in `C:\nexus-target\stage7-out` (app version `1.0.1`), Task 6 exit codes.
- Produces: `node rust/stage7/testkit/make-kit.mjs --out <dir>` copying both setups, inventories, the script, checklist and a synthetic project folder; `check-install.ps1 -Inventory <json> -Snapshot <name>` (installed hashes against inventory, shortcuts, registration, seeded-data hashes, `node`/`docker` absent from PATH, listening ports) writing one result file.

**Steps**
- [ ] Failing tests: `kit_config_is_synthetic_and_offline` (Mongo URI `mongodb://127.0.0.1:9/nexus_kit`, fake JWT, agent and Firebase values, no provider key); `kit_has_no_real_secret_or_env_from_the_repo` (uses `scanSecrets`); `check_script_parses` (PowerShell parser, no errors); `checklist_covers` asserts headings for: offline first run, Start/Stop/exit, agent health, database-unavailable, spaces and Unicode folder, port conflict per port, repair, upgrade with a removed file, running-app refusal (normal and `/S`), interruption during copy and between renames, uninstall, reinstall, data comparison, missing WebView2 (separate machine or snapshot, online).
- [ ] Run `node --test rust/stage7/testkit.test.mjs`; expect failure.
- [ ] Implement. Build an earlier test package with `--version 1.0.0 --extra-file removed-later.txt --out C:\nexus-target\stage7-out\earlier-test`. Upgrading from it to the release setup must remove that file, and running it over the release must be refused as a downgrade. The kit includes it. `SETUP.md` lists setting names and relative paths with synthetic examples, the external runner preparation from `desktop/attendance-runner` (`nexus-attendance-runner:desktop-v1`), Ollama, the SmartScreen warning, and the way back to Stage 5 (exit, check ports are free, run the preserved Stage 5 executable and sidecar with the same folder).
- [ ] Restrict the earlier package's extra file to a single safe synthetic basename and isolated output. Include a comparison of installed hashes and seeded data before and after setup operations, separate from normal app writes. Cover stale modules, tampered manifests, foreign files and shortcuts, reparse points and transaction recovery. Document the agent settings file (can be empty) and Start after clearing a Cookbook port conflict.
- [ ] Pass: tests; build the kit; run `verify-payload.mjs` on both extracted packages (no install).
- [ ] Owner gate: a disposable clean Windows x64 VM or spare PC, signed out, no real credentials. Release and daily installation stay blocked until it passes.
- [ ] Commit: `test(stage7): clean-machine kit and setup guide`

## Task 8: Regression, measurements and results

**Files**
- Create: `rust/stage7/RESULTS.md`.
- Modify: `docs/superpowers/specs/2026-12-11-rust-migration-baseline.md`, `docs/superpowers/plans/2026-12-11-rust-migration-roadmap.md`; copy changed documents to `D:\AisOS\atlas\agentic-tools\Nexus Ai` (controller).

**Interfaces**
- Consumes: all earlier tasks at one final revision; `rust/stage0/measure.ps1`; `rust/HANDOFF-STAGE5.md` gates.

**Steps**
- [ ] No approval needed: isolated `cargo fmt --check`, `clippy --all-targets --locked -- -D warnings`, `test --locked`; `node --test` for `backend/services/agent`, `rust/stage5/*.test.mjs`, `rust/stage7/*.test.mjs`; frontend `npm run test:gate`; rebuild the installer from the final commit; secret scan of repo diff, artifacts and logs; record hashes and sizes.
- [ ] **Owner approval, final personal build:** only with explicit approval to read the original checkout's `D:\MY PROJECTS\CLG projects\Multi Agentic platform\1.cortexAI\frontend\.env`, use the required public `VITE_FIREBASE_*` web fields from that file via `NEXUS_TEST_ROOT` for this build alone. Allowlist the public names used by the frontend and never print their values. No private fields or other project files. Build `Nexus-AI-Setup.exe` in a new output directory. Repeat instruction and payload inspection, signatures, secret and dependency checks, and record new SHA-256 hashes. Regenerate the kit and repeat the signed-out clean-machine check and all installed checks below on those exact bytes, each with its own approval. Keep the signed-in proof separate. A synthetic build cannot satisfy any final package gate.
- [ ] Owner approval, recording database: set `NEXUS_TEST_ROOT=D:\AisOS-projects\temp-ais\nexus-test-root`, use only `nexus_rust_record`, replay all four suites twice with zero skips (98, 25, 10, 22 requests), reset after every attempt, `npm run verify:access` in `frontend`; authenticated chat and upload on the installed payload with `frontend/scripts/test-session.mjs` and provider substitutes. Record failures and reruns separately.
- [ ] Owner approval, host install and Docker: smoke against the installed executable (`NEXUS_SMOKE_EXE`) with at least 55 passed, at most 2 skipped, 0 failed; 29 attendance steps and 12 shared checks; measure twice against the baseline: installer and installed size, cold and warm window time (target under 3 s), agent readiness, RAM, latency.
- [ ] Verify the preserved RC3 web build before relying on the archive.
- [ ] Record the clean-machine result, or mark release blocked with the unrun items. Rollback exercise, merge and push each need their own approval.
- [ ] Commit: `docs(stage7): results, baseline and roadmap`
