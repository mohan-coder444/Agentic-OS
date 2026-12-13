# Stage 1: Windows desktop measurements

## RC3 preflight — 2026-12-13

Starting point: `c94768e`, Windows x64, WebView2 `158.0.4370.61`, Rust `1.100.1` MSVC, VS 2022 C++ tools, Node `22.21.0`. The RC3 portable executable matched its release SHA-256 manifest. Seven `1cortexai` containers were already running and remained running. No idle reading was taken.

Ran `pwsh rust/stage0/measure.ps1 -Phase running -App D:\NexusAI-Share\Nexus.AI.1.0.1.exe -Gateway http://127.0.0.1:8005` with private temporary TEMP, TMP and APPDATA directories. Confirmed the executable exited and port 4321 was free before removing the disposable profile.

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

The cold flag is a heuristic. A fresh profile and absent launch stamp give no prior timestamps. Startup includes portable extraction and ends at window appearance. The RAM reading is the sum of process working sets 12 seconds later. The VM already includes container memory. Repeat RC3 and Tauri under the same conditions on comparison day.

## Reference checks

- Stage 0 tests: 28 passed. RC3 desktop smoke: 45/45 after building both Vite desktop entries. The release guard rejected the initial unconfigured bundle and passed after supplying the public Firebase client fields.
- RC3 browser handoff 8/8, snapshot store 9/9, edit orchestration 20/20. Verifier 12/12 including the opt-in Docker test (`NEXUS_ATTENDANCE_DOCKER_TEST=1`): only Absent passed the full check set, base and Present failed `absent-filter`, host snapshot unchanged.
- Installed Ollama digest matched the full RC3 pin. Runner image ID starts `2c14c2d584a6`.
- Rust Anything 5.3.0: run `rust-anything analyze desktop --json` separately. The root analysis omits desktop units. Of 14 desktop units, 13 are marked ready and `attendance/` is caution. `main.js` and `preload.cjs` expose no bridgeable exports. Electron has no suggested Rust equivalent; use native Tauri integration and the real desktop proof. First parity scaffold: `windowPolicy.js` (four candidate exports), ahead of stateful Docker control. Keep the sandbox runner in its existing image.

These are RC3 checks. The Tauri executable, 29-step Tauri proof, and paired measurements remain pending.
