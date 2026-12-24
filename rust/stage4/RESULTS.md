# Stage 4: Windows Cookbook

Status: complete locally on 2026-12-24. The Cookbook (model scoring, Hugging Face downloads, Ollama registration) runs inside the Windows app on port 8004. The Python Cookbook container is retired. The owner switched the real runtime, signed in, and confirmed existing chats and Downloads history. `rust/migration-design` was fast-forwarded from `a139b4d` to `82a709e` (64 commits). Nothing is pushed. The Stage 3 rollback exercise was not authorized and was not run.

## What changed

- The app serves the Cookbook routes on 8004 (both loopbacks, keyed) and a read-only TLS listener on 8006 that the Docker agent calls (`COOKBOOK_SERVICE_URL=https://host.docker.internal:8006`, CA mounted into the agent at `/run/nexus/cookbook-ca.pem`).
- Docker now runs three containers: agent, Redis and ChromaDB. Stage 3 ran four.
- Start services retires the Python Cookbook container and keeps its volumes (`1cortexai_cookbook_data`, `1cortexai_models`).
- Existing Cookbook state (15 jobs, 2 registry entries) and the verified Qwen2.5-0.5B GGUF were imported once by `nexus-cookbook-import`. Ollama's model list was unchanged.

## Final revision and binary

- Revision: `82a709e` on `rust/stage-4-cookbook`.
- Release `nexus-ai-desktop.exe`: 34,042,368 bytes, SHA-256 `8D9D7484E243EA8EFA991EB7DA7431EC51A174B29BC53DBBC2E88FA8A7D20D5B`.
- Live containers after the switch: agent `b0dc333d8c1b` (`nexus-stage4-local-agent:e9ca168`), Redis `04d0a9fb3a0e`, ChromaDB `b2e3776f1e4b`.

## Final gates at `82a709e`

| Gate | Result |
|---|---|
| Originals (`rust/app-cases`, 98 cases) | 98/98 twice, `compare-cookbook` passed on both runs |
| Stage 3 extras (25 cases) | 25/25 twice |
| Stage 4 extras (10 cases, 125-134) | 10/10 twice |
| Skipped or failed cases | 0 |
| Secret scans | 0 matches in 298, 79 and 34 files |
| Rust tests on the merged tree | 747 passed, 0 failed, 3 ignored |
| Case 103 | Passes without an exception on the pinned 6.2 GiB hardware profile and the Python-recorded body |

The replays use a synthetic database (`nexus_rust_record`), the model stub and pinned hardware.

Earlier gates: the scoring pilot passed on eight hardware profiles ([RA-REPORT.md](RA-REPORT.md)). Isolated desktop proof at `e66c452` passed on the third window: smoke 55 pass, 2 skip, 0 fail; attendance 29 passed, 0 failed, 0 blocked, 12 shared checks. Window 1 failed one smoke check (fixed in `e66c452`). Window 2 failed `reload-lease` ("The desktop bridge is not available in this window"), the known intermittent WebView2 denial. Window 3 was an unchanged rerun and passed. A read-only hardware probe on the host (15.3 GiB RAM, 16 logical processors, discrete GPU selected, integrated GPU excluded from VRAM) ranked models for scoring only. Nothing was downloaded.

## Live transition (2026-12-24)

1. Run 1 failed safely. `nexus-cookbook-import.exe` crashed with `STATUS_STACK_OVERFLOW` (0xC00000FD) in `copy_verified`. A 1 MiB array sat on the 1 MiB Windows main-thread stack. Tests passed because test threads have 2 MiB. Nothing was imported, the Python Cookbook restarted with the same container ID, and the `*.stage3` backups were kept. Fix `d8f92b9` moves the buffer to the heap and adds a test that runs the copy on a 256 KiB thread (red, then green).
2. Run 2 succeeded: export OK, import complete (15 jobs, 2 registry entries), Qwen GGUF verified at 428,730,208 bytes, Ollama list unchanged, Stage 4 Compose pair installed, rollback copies stored under the runtime's `rollback\stage4` folder.
3. The owner launched the Stage 4 app and signed in. Gateway `/cookbook/api` answered 200, 8004 `/api` answered 200, an unkeyed `/serve/models` answered 403, and TLS on 8006 verified with the generated certificate.
4. Start then showed "Docker Desktop is not installed" (see findings). After the fix, Start succeeded: Python Cookbook and the old agent were removed, the new agent came up with the TLS settings above, and the agent reached 8006 over trusted TLS.

## Live findings and fixes

| Finding | Cause | Fix |
|---|---|---|
| Importer crash (run 1) | 1 MiB stack buffer on a 1 MiB main thread | `d8f92b9` heap buffer plus small-stack test |
| No Start button after the switch | The old Stage 3 agent stayed healthy, so the app saw nothing to start. It still pointed at the stopped Python Cookbook. | The controller stopped the old agent by hand. The transition must stop the agent before handover (note for the Stage 7 installer). |
| "Docker Desktop is not installed" on Start | Windows dropped the owner's 3,789-character user PATH for programs started from Explorer, leaving only the 922-character machine PATH. Bare `docker` was not found. Earlier probes inherited a shell PATH. | `94d207c` `resolve_docker()` finds Docker Desktop install folders and prefixes the child PATH (Windows only, 5 unit tests). Owner advice: shorten the user PATH. |
| First real download: "Auto-run failed - press Run to retry" | Not proven. The writer-handle theory was wrong (`download_file` drops the file before `register_auto`). Not reproducible in tests. A transient handle from Defender or the search indexer is suspected. | `82a709e` retries opening the managed file only on Windows sharing and lock violations (OS error 32 and 33, 40 attempts, 250 ms apart). Real pin errors still fail at once. |
| Smoke failure in window 1 | `87ccdee` appended the Cookbook warning to folder-configuration errors | `e66c452` appends only the busy-port detail when a configuration error exists |

## Real download test (owner approved)

Download of `bartowski/SmolLM2-135M-Instruct-GGUF`, Q4_0, through the keyed 8004 API:

- First run: done in 37 s, 91,893,088 bytes, SHA-256 matches Hugging Face. Auto-registration failed. Pressing Run registered `cb-smollm2-135m-instruct-q4-0` in 5 s.
- Retest at `82a709e`: done in 15 s and auto-registered with no run note.
- Removal through Running and through Downloads left `ollama list` identical to the start (names, ids, sizes). The Qwen file and the active model (`cb-qwen2.5-0.5b-instruct-q4-0`) were unchanged.

The owner then confirmed sign-in, existing chats, Downloads history and the downloaded Qwen model.

## Measurements

`pwsh rust/stage0/measure.ps1 -Phase running -Shell Tauri -ExpectedContainers 3` with the runtime folder, two runs about 70 s apart.

| | Stage 4 run 1 | Stage 4 run 2 | Stage 3 run 1 | Stage 3 run 2 |
|---|---|---|---|---|
| App working set, sum (MB) | 428.5 | 432.6 | 425.4 | 420.9 |
| App processes | 7 | 7 | 7 | 7 |
| Time to window (s) | 1.66 (cold) | 0.62 | 7.17 (cold) | 1.03 |
| Gateway median / p90 (ms) | 0.3 / 0.4 | 0.2 / 0.5 | 0.4 / 5.2 | 0.3 / 0.6 |
| Containers (MB) | 140.4 (3) | 140.4 (3) | 258.6 (4) | 258.1 (4) |
| Docker running total (MB) | 1750.7 | 1605.3 | 1343.3 | 1321.4 |
| vmmemWSL (MB) | 1388.1 | 1250.8 | 1023.8 | 1002.0 |
| Free RAM, all running (MB) | 911 | 2357 | 961 | 1016 |
| Ollama warm response (s) | 1.41 | 1.38 | not recorded | not recorded |

Ollama ran at about 79 tokens/s in the warm check.

What this shows:

- Container memory fell about 118 MB (140.4 against 258.1-258.6) because the Python Cookbook container is gone.
- The app's working set is about the same as Stage 3 (+3 to +12 MB, near the run-to-run spread).
- The Docker total and the WSL VM reading are higher than Stage 3 (by about 280 to 400 MB), although there is one container fewer. The cause was not examined.
- Free RAM moved from 911 MB to 2357 MB between two runs 70 s apart. These readings do not support any claim about total RAM, and none is made.
- Run 1 of each stage was a cold start (7.17 s in Stage 3, 1.66 s in Stage 4). Compare the warm runs: 1.03 s and 0.62 s.

## Deliberate differences from RC3

- Repo ids whose folder name would not round-trip (an organization ending in `-` or containing `--`) are rejected with `PathError::Alias`. RC3 mapped `/` to `--` and split at the first `--`, so `a--b/c` and `a/b--c` shared a folder. Such ids are legal on Hugging Face but rare.
- `bytes_freed` is reported as 0 on removal, as the approved Task 10 plan specifies. The UI has no consumer. Parity with RC3's reported value was not rechecked live.

## Parked and open issues

1. The WebView2 reload denial ("desktop bridge is not available in this window", `bridge.js` null lease) is intermittent. It appeared in Stage 3 and in proof window 2. Its cause is unknown.
2. The attendance runner's output drain has no time limit (`desktop/src-tauri/src/verify.rs:539-554`). A verifier timeout test failed once at 10 s (`tests/verifier.rs:518`) for a cause that was not confirmed.
3. Compose stderr redaction. A controller finding during Task 12 recorded that `desktop/src-tauri/src/services.rs` masked only standalone `hf_` words and a standalone Bearer scheme, so attached forms (`HF_TOKEN=hf_...`, JSON-quoted `Authorization`, `Authorization:Bearer ...`) could survive. This note did not recheck whether later rounds closed every form. Recheck before the installer stage.
4. Cookbook shutdown runs in sequence without an overall bound.
5. `/cached` omits rows from the shared Hugging Face cache by design.
6. `bytes_freed` is 0 on removal (see above).
7. The auto-run failure root cause is unproven. Only the retry hardening is in place. If it recurs, add diagnostics for the `RegisterError::Failed` message (`downloads.rs:1148`).
8. Twenty-three stale test state folders dated 2026-12-23 sit under `%LOCALAPPDATA%\Nexus AI\Cookbook`. They came from tests that wrote into the real profile and hold synthetic keys only. Tests now run with an isolated `LOCALAPPDATA`. Cleanup awaits the owner's approval.
9. Repeated direct bridge Start calls can cancel active downloads. The normal UI exposes Start only on the services gate, before any download.
10. The Stage 3 rollback exercise on the Stage 4 build was not authorized and not run. Written instructions: [transition/rollback-to-stage3.md](transition/rollback-to-stage3.md). The runtime's `rollback\stage4` folder holds the Stage 4 Compose pair and executable copies, and `*.stage3` files hold the Stage 3 pair.
11. Transition scripts should stop the old agent before handover and should not depend on the user PATH.
12. Case 103 passes only against pinned hardware. Unpinned, its model list depends on free RAM at request time (owner ruling from Stage 2).

## Commits after the plan's last task

| Commit | Change |
|---|---|
| `e66c452` | Keep the exact folder prompt when a configuration error and a Starting Cookbook coincide |
| `d8f92b9` | Heap copy buffer in the importer |
| `94d207c` | Find Docker Desktop when PATH omits it |
| `82a709e` | Retry opening the managed file after a download on sharing violations |

## Evidence from individual tasks

| Check | Evidence | Scope |
|---|---|---|
| [Scoring pilot](RA-REPORT.md) | Eight hardware profiles | Python oracle and Rust comparisons |
| Replay at `600b6bf` | 98/98 originals, 25/25 Stage 3 extras and 10/10 Stage 4 extras, twice each | Synthetic database, model stub and pinned hardware |
| Import and export through `56d8edd` | 9 importer unit tests, 6 CLI tests, 20 export tests | Synthetic fixtures and fake Docker |
| Windows UI at `87fc57c` | 16/16 Cookbook tests and frontend build | Pure helpers and extracted request handlers |
