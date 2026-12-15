# Stage 1: Windows desktop measurements

## RC3 preflight — 2026-12-13

Starting point: `c94768e`, Windows x64, WebView2 `158.0.4370.61`, Rust `1.100.1` MSVC, VS 2022 C++ tools, Node `22.21.0`. The RC3 portable executable matched its release SHA-256 manifest. Seven `1cortexai` containers were already running and remained running. No idle reading was taken.

Ran `pwsh rust/stage0/measure.ps1 -Phase running -App D:\NexusAI-Share\Nexus.AI.1.0.1.exe -Gateway http://127.0.0.1:8005` with private temporary TEMP/TMP for the portable unpack; the Chromium user data was the existing real profile (APPDATA redirection does not isolate Electron; see the disclosure paragraph below). The temporary folder was removed after confirming the app exited and port 4321 was free.

```json
{
  "phase": "running",
  "dockerRunningMb": 1267.6,
  "vmmemWslMb": 833.8,
  "containersMb": 360.2,
  "appWorkingSetMb": 423.8,
  "appStartSeconds": 9.51,
  "gatewayMedianMs": 1.7,
  "gatewayP90Ms": 2.8,
  "ollamaWarmSeconds": 1.41,
  "freeMbAllRunning": 1820.0,
  "notes": {
    "measuredAt": "2026-12-13T21:50:22",
    "containerCount": 7,
    "appProcessCount": 5,
    "coldStart": true,
    "uptimeSeconds": 15932.0,
    "secondsSinceLastMeasureLaunch": null,
    "secondsSinceAppUserDataWrite": null,
    "staleUnpackDirsBefore": 0,
    "gatewayRequests": 30,
    "gatewayConnection": "one keep-alive connection, 1 uncounted warm-up",
    "ollamaEvalTokens": 96,
    "ollamaTokensPerSecond": 78.9,
    "ollamaLoadSeconds": 0.17
  }
}
```

The cold flag is a heuristic. An absent launch stamp gives no prior timestamp. Startup includes portable extraction and ends at window appearance. The RAM reading is the sum of process working sets 12 seconds later. The VM already includes container memory. Repeat RC3 and Tauri under the same conditions on comparison day.

## Reference checks

- Stage 0 tests: 28 passed. RC3 desktop smoke: 45/45 after building both Vite desktop entries. The release guard rejected the initial unconfigured bundle and passed after supplying the public Firebase client fields.
- RC3 browser handoff 8/8, snapshot store 9/9, edit orchestration 20/20. Verifier 12/12 including the opt-in Docker test (`NEXUS_ATTENDANCE_DOCKER_TEST=1`): only Absent passed the full check set, base and Present failed `absent-filter`, host snapshot unchanged.
- Installed Ollama digest matched the full RC3 pin. Runner image ID starts `2c14c2d584a6`.
- Rust Anything 5.3.0: run `rust-anything analyze desktop --json` separately. The root analysis omits desktop units. Of 14 desktop units, 13 are marked ready and `attendance/` is caution. `main.js` and `preload.cjs` expose no bridgeable exports. Electron has no suggested Rust equivalent; use native Tauri integration and the real desktop proof. First parity scaffold: `windowPolicy.js` (four candidate exports), ahead of stateful Docker control. Keep the sandbox runner in its existing image.

These are RC3 checks.

## Tauri proof and paired measurements — 2026-12-15

### Proof: 29 PASS / 0 FAIL / 0 BLOCKED

`NEXUS_TAURI_EXE=<release exe> node frontend/scripts/verify-desktop-attendance.mjs` (run 5, 2026-12-15 ~12:17 local, warm `qwen2.5-coder:3b`) passed all 29 steps of RC3's desktop attendance proof against the Tauri release build: Flow A (save rows, restart, Absent brief accepted, full twelve-check gate, new revision published and surviving restart, snapshot 244 bytes under `<profile>/attendance/owners/<sha256(owner)>/active.json`), Flow B (Present brief rejected with `absent-filter`; active revision and published snapshot bytes identical after rejection), Flow C (second user sees an empty project at the base revision). Sanitized evidence: `rust/stage1/desktop-proof.json` (`status: "passed"`, totals 29/0/0, no tokens/owner ids/paths).

Baseline comparison (programmatic): step names and order are **identical** to `rust/stage0/desktop-baseline.json` (29 steps, no differences), and the `sharedChecks` list is identical (the same 12 checks). The "frontend desktop build" step records "release exe present, embeds the guarded desktop build" in Tauri mode.

Disclosure — four earlier attempts on 2026-12-15, none of them an app assertion failure:

1. Run 1 (00:04, pre-reboot): 23/1/0 — page closed during Flow B (`Target page, context or browser has been closed`); no matching crash event. Flow A had fully passed.

The machine rebooted at 07:23:55 local. Docker Desktop did not autostart; it returned by itself at 07:53 and the seven containers self-restored via restart policy (this task never started/stopped containers). Ollama autostarted.

2. Run 2: 15/1 — CDP endpoint not confirmed within 30 s at a restart relaunch under post-reboot load. Adapter hardened (separate `/json/version` and profile-CIM phases; close waits for this run's WebView2 to disappear).
3. Run 3: 27/0/1 — Flow B blocked twice with `verification-unavailable` while another tenant's Ollama model was loaded (free RAM 640 MB). The real-Docker verifier test for base/absent/present passed directly (29.8 s).
4. Run 4: 8/1 — endpoint timeout at first launch during a 135 s model-swap warm-up.

Run 5 passed once the machine had settled (free RAM 3.65 GB, model warm in 7 s). All runs used revocable test sessions, `close()`d in `finally`; proof profiles were removed and the real `%APPDATA%\nexus-ai-desktop` newest timestamp was unchanged by every proof run (verified 2026-12-15 morning and by the proof's own finally-check).

### Paired measurements (same day, Electron / Tauri / Electron / Tauri)

Same machine, same seven running `1cortexai` containers, warm model, no CDP. Electron's portable unpack ran under a private TEMP/TMP per run (removed afterwards, app exited and 4321 free confirmed first) but its Chromium user data was the existing real profile (see the isolation disclosure below); Tauri used a fresh temp profile per launch (`NEXUS_USER_DATA`) and wrote nothing to the real profile. Launches were ≥60 s apart (stamp differences 226 s, 108 s, 110 s). 12 s settle, 30 gateway requests on one keep-alive connection after 1 warm-up, in every reading.

| | Electron 1 | Electron 2 | Tauri 1 | Tauri 2 |
|---|---|---|---|---|
| App RAM, working-set sum (MB) | 436.3 | 433.7 | 420.1 | 416.6 |
| App processes | 5 (Nexus AI ×4 + launcher ×1) | 5 | 7 (app ×1 + WebView2 ×6) | 7 |
| Time to window (s) | 10.39 | 8.90 | 1.63 | 0.55 |
| Gateway median / p90 (ms) | 1.2 / 2.1 | 1.2 / 1.7 | 1.8 / 3.3 | 1.5 / 2.4 |
| Containers (MB) | 302.3 | 309.7 | 308.3 | 309.4 |
| Docker running / vmmemWSL (MB) | 1708.9 / 1278.9 | 1538.9 / 1106.5 | 1592.0 / 1162.8 | 1510.0 / 1075.3 |
| Free RAM all running (MB) | 2136 | 2340 | 2848 | 3010 |
| Exe size (bytes) | 111,701,120 | 111,701,120 | 18,152,448 | 18,152,448 |

Averages: Electron 435.0 MB and 9.65 s; Tauri 418.4 MB and 1.09 s. The app-RAM change is −16.6 MB (−3.8%) by the working-set-sum method (shared pages are counted in each process); the launch change is −8.56 s. Container memory is not added to the WSL number, and Docker/WSL readings drift with VM state across the sequence.

Labels: Electron's time includes portable self-extraction (it unpacks on every launch). The readings are **not profile-matched**: Tauri launched with a fresh temp profile per launch (`NEXUS_USER_DATA`, empty profile, nothing written to the real profile), while Electron launched with its existing real Chromium profile (warm; portable unpack in a private TEMP — see the isolation disclosure below). That asymmetry likely biases the comparison in Electron's favour on time-to-window (a warm profile avoids first-run setup) and can raise Electron's RAM via caches, while Tauri's empty profile makes it do first-run setup (raising its time and RAM somewhat); the numbers stand as measured. Both ran on a machine with ~5 h uptime (including suspend time after a morning reboot), not cold boots, and both binaries had already run that day (Tauri's 0.55 s reading is warm-cache). The `coldStart` heuristic reads false for readings 2–4 solely because the paired launches share one stamp file. One stale `ns*.tmp` unpack dir was present in the real TEMP during the Tauri runs (pre-existing; the Electron runs' private TEMPs had none).

Disclosure on the Electron isolation method: setting `APPDATA` for the measuring process (the controller's 2026-12-13 preflight method, prescribed again for this task) redirected the portable unpack (private TEMP) but **not** Electron's Chromium user-data, which Electron resolves via the RoamingAppData known folder. The two Electron launches therefore refreshed cache/storage files inside the real `%APPDATA%\nexus-ai-desktop` (ShaderCache, Network/Cookies, IndexedDB for `http://localhost:4321`, Preferences — 33 files across the two launches at 12:21 and 12:26), exactly as any normal RC3 launch does. Verified untouched: the real `attendance/` store (newest 2026-12-09) and settings (no `settings.json` in the real profile). The Tauri runs and all proof runs were fully isolated (`NEXUS_USER_DATA` honoured) and wrote nothing there. The Electron readings remain comparable to the Stage 0/preflight method, which used the same isolation.

Future measurements: `APPDATA` redirection does not isolate Electron, because Electron resolves its user data through the RoamingAppData known folder, ignoring the process environment. Future Electron readings must either (a) run in a sacrificial Windows user or VM, or (b) snapshot the real `%APPDATA%\nexus-ai-desktop` before and restore it after, while hashing `attendance/` and `settings.json` before and after, or (c) for RAM-only readings, launch the unpacked `Nexus AI.exe` with `--user-data-dir=<temp>`. The method used for the readings above must not be described as fresh-profile isolation.

### What Stage 1 does and does not change

Stage 1 replaces only the desktop shell. The seven backend containers, Docker Desktop, Redis, the gateway and Ollama are unchanged, and Docker/WSL (~1.5–1.7 GB in these readings) plus the model remain. Against the design estimate (RAM excluding Ollama ~3.9 GB after Stage C, from ~4.1 GB today), Stage 1's measured app-only change is small (−17 MB working-set sum, −93,548,672 exe bytes, ~9× faster to window): most of the remaining footprint is Docker and the model, which later stages address. No HTTP backend was ported in Stage 1, so Stage 0 replays alone cannot prove desktop parity — the 29-step proof above is the parity evidence. RC3 and Tauri exclude each other only because both bind port 4321 exclusively; if either ever moves off that port, the shared attendance store needs a real file lock.

### Not yet exercised (manual checks before testers)

These need a human and were not run by automation:

- (a) a launch on the real default profile (no `NEXUS_USER_DATA`), shared with RC3, after backing up `%APPDATA%\nexus-ai-desktop\attendance`;
- (b) a real Google sign-in through Chrome, including the no-Chrome default-browser fallback;
- (c) one Save As download from the Build view (the Save As dialog runs inside WebView2's DownloadStarting handler; if it misbehaves, move to a deferral design).

### Deviations

- Data root: the Tauri app keeps its data under `NEXUS_USER_DATA=<profileDir>` (attendance at `<profileDir>/attendance/...`, WebView2 under `<profileDir>/webview2`), with `APPDATA`/`LOCALAPPDATA` also inside the profile as a guard — per controller ruling, superseding the plan brief's `APPDATA`-nested wording. `activeSnapshotPath(profileDir, owner)` is unchanged from Electron.
- The proof needed five attempts on 2026-12-15 (above), all disclosed; the morning reboot and a concurrent Ollama tenant delayed runs 1–4. Measurements therefore ran on 2026-12-15, not 2026-12-14.
- Tauri proof artefacts live in `task-7-artifacts/` (`task-7-result.json`), separate from the Electron evidence.

### Checks (2026-12-15)

- `cargo build --release --locked`: pass (exe 18,152,448 bytes). `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`: pass. `cargo test --locked`: 152 passed, 1 ignored (real-Docker verifier; run separately with `--include-ignored`: pass).
- `npm --prefix desktop test`: pass (45/45 + 8 + 9 + 11 of 12 with 1 skipped + 20).
- `node --test "rust/stage0/*.test.mjs"`: 28/28. `node --test frontend/scripts/tauri-proof.test.mjs`: 5/5. `pwsh rust/stage1/measure.test.ps1`: ALL PASS.
- `node frontend/scripts/smoke-tauri.mjs`: 53/53 (one post-reboot flake at the fake-Chrome launch preceded it, while Docker was down).
