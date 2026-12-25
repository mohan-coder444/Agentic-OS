# Stage 5: agent sidecar and embedded vectors

Status: complete locally on 2026-12-25. The owner switched the real runtime to Stage 5, ran the rollback exercise (passed) and switched forward again. `rust/migration-design` was fast-forwarded from `b07db27` to this branch and pushed to GitHub as a new branch on 2026-12-25; `main` is unchanged. Design: [Stage 5 design](../../docs/superpowers/specs/2026-12-24-stage-5-agent-design.md). Plan: [Stage 5 plan](../../docs/superpowers/plans/2026-12-24-stage-5-agent.md).

## What changed

- Embedded vectors in the Rust core replace ChromaDB. The collection `cortex_docs` lives in `%LOCALAPPDATA%\Nexus AI\Vectors`, and existing embeddings are imported without re-embedding. Search is exact squared L2, filtered by user. The sidecar reaches the store through keyed loopback routes on 8007.
- Auth sessions move from Redis into the core and persist to `%LOCALAPPDATA%\Nexus AI\Sessions\sessions.json` (7-day TTL). Existing Redis sessions are not imported, so the owner signs in once after the transition.
- The agent runs as a bundled Node 22 sidecar that the app starts, watches and stops, on port 8003 on both loopbacks. It runs without `REDIS_URL`, so agent memory and rate limits stay in the process.
- The app no longer starts the `agent`, `redis` or `chromadb` containers. Compose keeps them behind the `legacy` profile. Docker is needed to verify an attendance build.

## Final revision and binary

- Revision: `616c8d6` on `rust/stage-5-agent`, 51 commits after `rust/migration-design` (`b07db27`).
- Release exe: `C:\nexus-target\stage3\release\nexus-ai-desktop.exe`, SHA-256 `46DCFB3803FB4DFF8B147D2B1EB30E96E10E80967842D21E5240741159E5D735`.
- Final check passed: frontend build, fmt, Rust tests 884 passed and 3 ignored, strict Clippy, release build, replay build and sidecar build.
- Node tests run from the repository root at `616c8d6`: 163/163.

## Replays at `616c8d6`

First pass, one run per suite:

| Suite | Result |
|---|---|
| Originals | 92/98. Cases 018-023 failed with `db dump failed: exit code: 1`, so the database state was not compared. |
| Stage 3 extras | The run errored: `flow case 205-chat-conversations-create-urlencoded: expected flow status 201, got 500` |
| Stage 4 extras | 10/10 |
| Stage 5 extras | 22/22 |

Second pass, two consecutive runs per suite:

| Suite | Result |
|---|---|
| Originals (98 cases) | 98/98 twice, plus the Cookbook comparison with all 25 cases passing |
| Stage 3 extras (25 cases) | 25/25 twice |
| Stage 4 extras (10 cases) | 10/10 twice |
| Stage 5 extras (22 cases) | 22/22 twice |

Secret scans: 19 secrets checked, 0 matches.

The cause of the first-pass failures is unconfirmed. The replay script keeps no core logs. A transient outage of the remote record database is suspected, because both failures depend on it, but this is not proven.

## Stage done condition

| Condition | Evidence |
|---|---|
| Agent recording replays at 100% | 22/22 twice at `616c8d6`. The suite was recorded against RC3 (two identical runs). |
| Chroma export imported | 35 records exported from the live ChromaDB (read-only) on 2026-12-24, with Odysseus backups of 3, 0 and 59 records. Imported into an isolated store. The live transition later exported and imported 35 records into the live store. |
| Imported store ranks as Chroma does | 35 queries: 27 strict matches, 8 equivalent, 0 failures with `--verify-equivalence` (owner-approved rule for duplicate text), on the `7803927` binary. Strict mode alone reports 27 identical and fails. |
| Access checks | 15/15, database reset OK, secret scan 0 matches. Step 8 expects the core key guard's 403 (owner decision, `1fa873e`). |

The ledger records no rerun of the access checks after the later fixes. The vector comparison ran again during the live transition (see below).

## Proof windows

The owner approved each window. The live containers were stopped for the proof and restored afterwards.

| Window | Revision | Result |
|---|---|---|
| 1 | `bd7e531` | Aborted before anything was stopped. The script checked port 8003 while the live agent still held it. |
| 2 | `bd7e531` | Failed: smoke PASS 45, SKIP 0, FAIL 3 (agent health timeout and a reload-lease race). Attendance was not run. |
| Pass | `b962536` | Smoke PASS 57, SKIP 2, FAIL 0. Attendance 29 passed, 0 failed, 0 blocked. |
| Final pass | `616c8d6` | Smoke PASS 57, SKIP 2, FAIL 0. Attendance 29 passed, 0 failed, 0 blocked. |

Fixes for the failed window:

- `5ce41a8` raises the agent health timeout to 120 s. The likely cause was a slow cold Node start (18-41 s observed against 3.4 s warm, with Defender scanning suspected). It was not reproduced on demand.
- `dd42bd5` keeps the bridge lease claim open for 2 s after page load. The page-load event could close the claim window before the bridge script claimed it (1 of 6 release runs). The race existed before Stage 5.

Final evidence folder: `.superpowers/sdd/2026-12-24-stage-5-agent/proof-a70e056b-1dff-4282-87cf-489e518b5e33`. Live set `b0dc333d8c1b 04d0a9fb3a0e b2e3776f1e4b` restored.

## Measurements

Measured at `b962536`, not at the final revision.

### App, compared with Stage 4

`rust/stage0/measure.ps1`, two runs each. In the Stage 5 runs the three live containers were still up and Start was not clicked, so the sidecar was not running and the container figures describe the old stack.

| | Stage 5 run 1 | Stage 5 run 2 | Stage 4 run 1 | Stage 4 run 2 |
|---|---|---|---|---|
| App working set, sum (MB) | 425.8 | 429.5 | 428.5 | 432.6 |
| App processes | 7 | 7 | 7 | 7 |
| Time to window (s) | 1.49 (cold) | 1.29 | 1.66 (cold) | 0.62 |
| Gateway median / p90 (ms) | 0.6 / 1.2 | 0.3 / 0.3 | 0.3 / 0.4 | 0.2 / 0.5 |
| Containers (MB) | 142.6 (3) | 143.0 (3) | 140.4 (3) | 140.4 (3) |
| Docker running total (MB) | 1480.4 | 1414.3 | 1750.7 | 1605.3 |
| vmmemWSL (MB) | 1096.8 | 1031.8 | 1388.1 | 1250.8 |
| Free RAM, all running (MB) | 527 | 814 | 911 | 2357 |
| Ollama warm response (s) | 1.56 | 1.46 | 1.41 | 1.38 |

The Stage 5 release exe was 34,797,568 bytes at `b962536`. The Stage 4 exe was 34,042,368 bytes.

### Agent: sidecar against the live container

A separate window on the same revision, 30 requests each. The live containers were restored afterwards.

| | Live container | Sidecar run 1 | Sidecar run 2 |
|---|---|---|---|
| Memory (MB) | 128.6 | 131.9 | 130.6 |
| `/api` median / p90 (ms) | 1.3 / 2.0 | 0.5 / 0.8 | 0.5 / 0.7 |
| Start time (s) | not measured | 9.33 | 3.08 |

- The container figure is `docker stats` (cgroup) and the sidecar figure is the Windows working set. They are not the same metric.
- The sidecar was one process, and port 8003 closed after each stop. It had been built 21 minutes before the window, so neither start was from a fresh build.
- The Docker VM memory after the live switch was not measured.

## Live transition and rollback exercise (2026-12-25)

The owner authorized the live transition, the rollback exercise and a local merge into `rust/migration-design`. The owner asked for the push separately, later the same day. Before it, the new commits were scanned for secrets, and `JWT_SECRET` was changed because recorded test sessions were signed with it. All four replay suites then passed once (98/98, 25/25, 10/10, 22/22). `AGENTS.md` gives the replay test setting that follows from the change.

### Before the switch

The final Stage 4 exe (SHA-256 `8D9D7484E243EA8EFA991EB7DA7431EC51A174B29BC53DBBC2E88FA8A7D20D5B`) existed only in the build folder, and Stage 5 builds had overwritten it. The runtime's `rollback\stage4` holds an older build (`4F18080E...`, from before the Docker PATH and download fixes). The final build was rebuilt from `82a709e` source into `C:\nexus-target\stage4-rollback`: 34,042,368 bytes, SHA-256 `1632FE0D5E895EE34E4EB9E081154C376C4C2D484118BA41A67222CDBFF7AADC`.

Lesson for later stages: copy the release exe out of the shared build folder before the next stage builds into it.

### Transition

1. The old agent was stopped, and port 8003 was free.
2. Export into `<runtime>\stage5-export-live`: `cortex_docs: 35; odysseus collections: 3`.
3. Import: 35 records.
4. Comparison: 35 queries, 25 strict matches, 10 equivalent, 0 failures.
5. `<runtime>\rollback\stage5` got the rebuilt Stage 4 exe, the Compose pair and `SHA256.txt`.
6. The branch Compose file was installed, and Redis and ChromaDB were stopped, not removed.
7. The owner started the Stage 5 app and signed in. The owner confirmed that an old chat recalled earlier chats and that asking about an uploaded document worked. PDF uploads in Stage 5 grew the vector store.
8. The app process owned 4321, 8001, 8002 and 8004-8007, and the sidecar's Node process owned 8003. Docker ran only the unrelated n8n container. The Ollama list was unchanged, and `agent.log` had no error lines.

A later check found all 35 imported record ids still present among 67 records. The comparison in step 4 is the direct check of the imported vectors. No app-level retrieval of a pre-switch document was isolated, because only the document search routes query the store.

### Rollback exercise: passed

- The Compose pair was restored from `rollback\stage5`, and its hashes matched.
- The Stage 4 exe started, and Start services brought up the agent, Redis and ChromaDB.
- The owner signed in, and an old chat opened.
- ChromaDB still held 35 `cortex_docs` records, and the Stage 5 store was untouched.

### Switch forward

The containers were stopped, the branch Compose file restored, the release hash rechecked and the Stage 5 app started. The owner got a chat reply. 8004 `/api` and gateway `/cookbook/api` answered 200.

### Live findings

| Finding | Cause | Fix |
|---|---|---|
| `docker compose up -d` in the rollback steps failed with `required variable NEXUS_COOKBOOK_CA_FILE is missing a value` | Only the app sets that variable | `924dee9` (rollback note) |
| The switch-forward advice (move the store aside and import again) would have lost Stage 5 documents | The advice in the rollback note was wrong | `924dee9` and `ce4cb01` |
| During the rollback the app said "The PDF model is unavailable right now" | The old agent log showed a Mistral HTTP 429 rate limit (code 1300). `pdf.agent.js` and `router.js` are unchanged since Stage 4, so the migration did not cause it. | No fix. Note that Auto routing sends a text-only "explain about the pdf" to the PDF maker, while attaching a file selects document search. |
| While Start services was running, the start screen showed "The agent service is not running. Cookbook forwarding is disabled: The Cookbook service could not start." Cookbook answered 200 afterwards. | The message and the initial failed state also exist in Stage 4 code | Not fixed |
| The start screen still says the agent runs in Docker (`frontend/src/components/ServicesGate.jsx:130`) | The text was not updated for the sidecar | Open. Not changed, because a change needs a new release build. |

## Reviews

Each task was reviewed independently. The main rounds that led to fixes:

| Area | Finding | Fix |
|---|---|---|
| Vector store | Separate store handles and import could overwrite each other | `8823569` |
| Core sessions | Unreadable files, missing profile and failed revocations | `1e69a8f` |
| Agent desktop mode | Bind addresses, startup failure and test stability | `9e604f3`, `d64d799` |
| Sidecar lifecycle | Stop during Start, job ownership, graceful exit, failed-vectors state | `f2e62ba` |
| Export and import | Null fields, dimension checks, empty export, false-positive comparison | `dba7601`, `28e8256`, `9d4aec3` |
| Access checks | Legacy session callers, wrong root, close order | `900ede0`, `37af13a` |
| Transition notes | Sidecar build path, spare-core command, proof restart handling | `1c472d4` |

The whole-branch review at `b962536` found the branch not ready:

| Finding | Fix |
|---|---|
| I1: a missing collection JSON beside its hash read as an empty store | `6122a42`. The re-review found a second fail-open case, fixed in `65c28c9`. |
| I2: an empty embedding could set the dimension to 0 | `cff950a` (400 `INVALID_INPUT`), with import and load covered in `65c28c9` |
| I3: `RESULTS.md` was cited before it existed | This note |
| I4: a legacy agent holding 8003 gave a generic error | `1558426` names the port and the old container. Docs updated in `11aeb32`. |

`616c8d6` makes the legacy Redis path of `frontend/scripts/test-session.mjs` require an explicit opt-in, because a caller that omitted the profile folder could write a live session. The scripts that still opt in are `smoke.mjs`, `capture-paper-figures.mjs`, `verify-input.mjs` and `verify-desktop-attendance.mjs` (Electron mode only).

## Known limitations and accepted risks

The owner accepted these.

- **Rollback vector gap.** The owner's decision of 2026-12-25 reads "accept rollback vector gap". The rollback has no reverse export from the store file to ChromaDB, although the design and plan called for one. Documents added after the transition do not appear in searches after a rollback. See [rollback-to-stage4.md](transition/rollback-to-stage4.md).
- **Vector store can read as empty.** This happens if both the JSON and hash files are lost, or if a power loss undoes the renames. There is no directory fsync on Windows.
- **Claim grace.** A same-origin `replaceState` to `/` within 2 s of page load can claim the bridge lease.
- **ToolHelp feature.** The sidecar starts suspended, joins its Job Object, and is resumed through a ToolHelp thread snapshot, which needs the `Win32_System_Diagnostics_ToolHelp` feature of `windows-sys` (`desktop/src-tauri/Cargo.toml:77`). The Task 6 review raised this feature as its only Important finding, and the owner approved keeping it on 2026-12-24.
- **Minor review leftovers.** There is no explicit null or `""` test for the `test-session` opt-in, the health probe checks only `127.0.0.1`, and there is no hard-kill test for `KILL_ON_JOB_CLOSE`.

## What remains

- Deleting the stopped containers and their volumes, which needs separate approval.
- The Docker VM memory after the switch was not measured.
