# Stage 3 (Task 7): interim RC3 replay through Rust auth and chat

This is interim Task 7 evidence for an in-progress Stage 3. Task 9 extends it.
Task 7 is not closed until review finishes.

Code revisions, binaries and recorded evidence are listed separately below.
Each pass row names the revision it ran at when the record shows one.

## Revisions and binaries

- Starter and replay revision for the final live runs: `cb29cdf`. Run 7h used
  this revision.
- `8590b67` changes only the starter's diagnostic masking and its tests. It was
  checked offline only: 94/94 Node tests pass. No live replay ran at `8590b67`.
- Binaries: `nexus-core` and `nexus-gateway`, debug profile, built from
  `c4f9bd4` into `C:\nexus-target\stage3\debug`.
- Database: `nexus_rust_record` only. The starter refuses any other database
  name before any network use.

## Starter, core and config (7a)

- The standalone `nexus-core` binary prints `ready` only after both listeners
  are up. Auth and chat bind on `127.0.0.1` and `::1`, or neither does. A bind
  failure exits 3. There is no background retry in standalone mode. The desktop
  app's retry belongs to Task 8.
- Indexes are created before `ready`. With Atlas unreachable, the binary exits
  before `ready`, and the starter reports the child's redacted stderr tail.
- Project id order: `--project-id` flag, then the `FIREBASE_PROJECT_ID` process
  environment variable, then `backend/services/auth/.env`, then
  `project_id` in `backend/services/auth/serviceAccountKey.json`. Blank or
  absent values fall through. An unreadable auth env file fails closed without
  printing values.
- Ignored tests: 2 in the Rust suite, `auth` (1) and `verifier` (1). Both were
  ignored before Task 7.
- Last recorded Rust totals (fix round 4, base `607ec45`): `cargo test --locked`
  335 passed, 0 failed, 2 ignored. `cargo fmt --check` and
  `cargo clippy --locked --all-targets -- -D warnings` were clean.
- Node totals grew with each fix round: 82 (round 4), 86 (round 5), 89 (round 6),
  94 (round 7, at `8590b67`). The 94 tests cover Stage 0, the Stage 2 case
  103 checker, and the Stage 3 suites.
- Redaction and lifecycle rules, all tested with synthetic canaries through fake
  children: URI tokens are removed up to the next whitespace; secrets of 8 or more
  characters are removed in exact and `encodeURIComponent` form; split secrets
  are held across chunks; the held line is capped at 8192 characters; the error
  tail is redacted before it is cut; the child's late output is discarded after a
  failure; the compose output runs through the same forwarder.
- Minimal child environments: `nexus-core` receives `MONGO_URI` only through its
  own child environment. `nexus-gateway` never receives `MONGO_URI`.

## Recorded cases

- Originals: 98 cases in `rust/app-cases`, recorded for RC3.
- Extras: 25 cases in `rust/app-cases-stage3`. The first recording had a 3-byte
  `db` effects file per case. The dump guard in `rust/stage0/dump-test-db.mjs`
  failed silently when the stage 0 folder was reached through a junction. So the
  first 25 extras held no stored-document evidence.
- Re-record (7d2, commit `607ec45`): the incomplete Task 1 capture was repaired by
  recording identical inputs through the RC3 Node stack in the isolated
  `nexus-record` / `nexus_rust_record` setup, not production. Only the `.effects`
  files changed. No expectations were derived from Rust or edited to pass, and no
  original or normalizer changed. This record makes no claim of separate owner
  sign-off. The `.toml` files, the `rust-anything.json` files and the normalizers
  did not change.
  `rust/stage3/compare-recordings.mjs` found no non-effects differences across the
  25 cases. The recording used the Node stack, with `--db-reset` and `--db-dump`
  steps. Dump guards in `dump-test-db.mjs` and `model-stub.mjs` now use
  `rust/stage3/is-main.mjs` with a realpath comparison.
- The 7d run (blocked) was superseded by 7d2. The 7g run (partial) was
  superseded by 7g2.

## Replay passes

| Pass | Revision | Result |
| --- | --- | --- |
| Originals, 2 runs (7h) | `cb29cdf` starter, `c4f9bd4` binaries | 97/98 both runs. Only `103-cookbook-models` failed. |
| Case 103 shape check (7h) | same | `103: shape ok` both runs, on UTF-8 copies of the UTF-16 replay JSON. |
| Extras, 2 runs (7h) | same | 25/25 both runs. |
| Originals, 2 runs (7f) | `607ec45` | 97/98 both runs. Only 103 failed. |
| Extras, second pass (7f) | `607ec45` | 25/25. |
| Extras (7b3) | not recorded, post-recapture | 25/25. |
| Originals, 2 runs (7b) | not recorded | 97/98 both runs. Only 103 failed. |
| Extras (7b) | not recorded, before the 413 fix | Stopped at case 216 with 504 instead of 413. Not counted. |
| Storage and ownership comparison (7g2) | `c4f9bd4` binaries | Pass, see below. |
| Offline suite (`8590b67`) | offline | 94/94. No live replay. |

The 7h runs are the primary record. The controller ledger addendum in
`progress.md` covers the controller's review of the four valid 7h JSON reports.
That review is separate from the operator's checker. It ran the unchanged checker
twice with exit 0 and compared 103 bodies after wildcard handling. All four valid
passes skipped zero cases. Normalized `db_dump` effects matched on writes through
the harness. Direct BSON evidence is recorded separately under stored documents.
Outside `models`, both 7h originals match the recording. The `models` list has
five entries, and its values differ.

Two 7h invocation attempts used `Start-Process` with `-ArgumentList`. That split
the multi-word `--build` value. Those outputs are not replay results and are
not counted.

## Ports, topology and key guard (7b, 7e)

- Starter ready on `127.0.0.1:18005` (in-process TCP proxy), `18006` (Rust
  gateway), `18101` (auth) and `18102` (chat). Each `/api` answers 200.
- Auth 18101 and chat 18102 bind `127.0.0.1` and `::1`. The gateway 18006 binds
  both loopbacks. The proxy 18005 binds `127.0.0.1`.
- The agent container reaches `host.docker.internal:18102`. A request from
  inside `nexus-record-agent-1` returned 200 (7b). LAN reachability of 18102 was
  not tested.
- Key guard: unkeyed `GET /conversations` on 18102 returns 403. Unkeyed
  `POST /conversations` on 18102 returns 403 `FORBIDDEN`, and the conversation
  count stayed at 4 (7e).
- The real `1cortexai` stack kept the same six container IDs through every pass
  recorded here: agent `f78354f0993b`, auth `359f2af321ab`, chat `8386078ff03b`,
  chromadb `b2e3776f1e4b`, cookbook `d8894c09acd5`, redis `04d0a9fb3a0e`.
- `node rust/stage0/reset-test-db.mjs` ran after every replay and every
  live check.

## Case 216 (oversize chat body)

Case 216 sends a 5,242,881 byte body to `/chat/builds`. Before `c5fe49e`, the
chat service answered 413 from the declared `Content-Length` without reading
the body. The socket closed with about 5 MB unread, and the gateway mapped the
reset to 504.

`c5fe49e` drains the body before answering. The drain stops at each service limit plus
16 MiB, a 5 s idle wait or a 10 s total deadline (`core/http.rs:137`). A declared
length above that limit gets 413 at once, without a drain.

Live check (7e): a 5,242,881 byte body to `/chat/builds` returned 413 with
`{"message":"Request body is too large","code":"PAYLOAD_TOO_LARGE","retryable":false}`,
with plain and chunked framing. The 7c test used a declared Content-Length. In
7e, the ordinary request's headers were not captured, and the chunked request
used chunked framing. `POST /auth/google` with 65,537 bytes returned
the same 413 body.

The replays confirm case 216 only through the pass result. The replay output
does not log the raw status.

## Case 103 (hardware-bound)

`103-cookbook-models` is hardware-bound by owner ruling (2026-12-15, see
`rust/stage2/RESULTS.md`). The cookbook ranks models by free RAM at request
time. Acceptance is that the other 97 cases match exactly, and 103 may differ
only inside `models`.

The 7f addendum listed 14 differing key paths, all under `body.models[]`, and
found the `system` block unchanged. The 7b report said the `system` hardware
fields also differed. That conflicts with the 7f and controller results. The 7b
claim is not confirmed. The 7h report did not repeat the key-path diff. The
controller comparison covered only the 7h bodies.

The cause of the `models` difference is not established by a live comparison.
The ranking explanation comes from the owner ruling and the code path.

## Stored documents and ownership (7e, 7g2)

7e read stored documents after writes through the gateway and chat:

- Conversation keys `_id, userId, title, createdAt, updatedAt, __v`. Types:
  ObjectId, Date, Int32.
- Build session keys `_id, userId, title, prompt, modelUsed, files, createdAt,
  updatedAt, __v`. `files[0]` has `name` and `content` only.
- Message keys `_id, conversationId, role, content, artifacts, createdAt,
  updatedAt, __v`. Artifact keys `id` (Int32), `type`, `files`. An artifact
  without files stores `files: []`.
- Cross-user: `record-b` got 404 on `record-a`'s conversation messages, the
  conversation delete, the build read and the build delete. The `record-a` rows
  were still there afterwards.

The 7e key order is not compared with the recorded dump, because the dump is
alphabetical. The 7e report did not open the `.effects` files, so the match to
them is not verified.

7g2 compared Node and Rust rows directly, through the raw driver with
`promoteValues: false`:

- Key order, BSON types, `__v`, nested keys and defaults matched for a
  conversation, a message, and a build with and without files. Only ids,
  timestamps and marker strings differed.
- Artifact id `2147483648` was stored as a Double with `files: []` on both sides.
- Cross-reads: Node read Rust rows, and Rust read Node rows, in both directions.
- Unauthorized write: `record-b` posted to `record-a`'s Node conversation and got
  404. The message count stayed at 1, and the parent row was unchanged.
- Parent touch: a successful `record-a` agent post returned 201. The parent
  `updatedAt` moved forward. `__v` and title did not change.
- Owner deletes: deleting the conversation returned 200 and removed its two
  messages. Deleting the build returned 200. Unrelated rows stayed intact.
- Defaults nuance: the script printed `false` for the defaults comparison,
  because it compared two different prompt strings. The recorded values match:
  `modelUsed` is `auto` on both sides, and `files` has length 0.
- This comparison does not exercise a real rollback.
- Scope: direct loopback only. No gateway or cookie path and no Redis.

## Ties and ordering

- 7g2: three conversations with the same `updatedAt` came back in the order
  `tie-1, tie-2, tie-3` on both the Mongoose query and the Rust list. This is one
  observation of an unspecified tie break, not a stability guarantee.
- 7e: three conversations created without sleeps had different millisecond
  `updatedAt` values. The list was newest first. A message posted to the oldest
  conversation moved it to the top. This was not an equal-timestamp check.

## Storage spike (Task 2)

Driver `mongodb` 3.10.0 and `bson` 2.15.0, measured with a throwaway
`nexus-spike` binary. The spike binary is not the shipped binary.

- Cold connect, median of 3 fresh runs: 1088 ms (range 1018 to 2185 ms). Gate
  under 3000 ms: pass.
- Working-set increase: 7.8 to 8.0 MiB per run. Gate under 40 MB: pass.

## Secret scans

- Repo originals (7f): `19 secrets checked, 0 matches in 298 files`.
- Stage 3 extras copy (7f addendum): `19 secrets checked, 0 matches in 78 files`.
  The scanner hardcodes `rust/app-cases`, so this scan covers the stage 3 cases
  only.
- The 7h run did not repeat either scan. Its brief treated both as already
  satisfied on identical recordings.

## Reproducing the replays

Setup: set `NEXUS_TEST_ROOT` to the configured reference checkout. This document
does not record private paths. Set `RUST_ANYTHING_COMMAND_TIMEOUT=300`. Rebuild
matching debug binaries under `C:\nexus-target\stage3`.

1. Originals:
   `rust-anything app replay . --build "node rust/stage3/start-rust-core.mjs" --json`.
2. Case 103: the replay JSON may be UTF-16 with a BOM, and `check-case-103.mjs`
   reads UTF-8 only. If the output has a BOM, decode it to a UTF-8 copy, run
   `node rust/stage2/check-case-103.mjs <copy>`, and keep the original file.
3. Extras: create a throwaway root with real copies of `rust/stage0`,
   `rust/stage3`, `frontend/scripts`, the compose files, and the stage 3 cases.
   Copy `rust/app-cases-stage3` in as `rust/app-cases` under that root. Link
   `backend` as a junction, since it is the Docker build context. Keep the
   manifests intact, and work from the throwaway root. Run the same replay command.
   Remove the junction with `rmdir` before deleting the root.
4. Database reset is already handled by `seed-record-db.mjs`. Run
   `node rust/stage0/reset-test-db.mjs` after every run, including failed runs.

The `--build` value overrides the recorded command. Use direct invocation, not
`Start-Process` with `-ArgumentList`.

## Commits

Ancestry was verified: `git merge-base --is-ancestor c5fe49e c4f9bd4` exits 0.
The rebuilt `c4f9bd4` includes the oversize fix.

| Commit | Change |
| --- | --- |
| `c5fe49e` | Oversize body answers 413 with a bounded drain. |
| `ac4b89b` | Dump and model-stub scripts run through junctions, and a recording comparer is added. |
| `607ec45` | Extra case effects repaired by recording identical inputs through the RC3 Node stack in the isolated setup. |
| `c4f9bd4` | Project id from the auth env, compose output redaction, over-cap URI tokens. |
| `596608e` | Starter settles its children on close, so late stream data is redacted whole. |
| `cb29cdf` | Starter suppresses post-failure stream data and tracks signal exits. |
| `8590b67` | Starter masks long secret prefixes on completed lines. Offline only. |

## Parity limits

These limits come from the Task 5 ledger. The replays do not cover them.

- A raw lone surrogate escape in incoming JSON, such as `\ud83d`, is refused by
  the Rust parser. Node accepts it and replaces the surrogate.
- A lone surrogate that Node stores is stored as U+FFFD. The Rust side matches
  that storage behavior.
- Non-UTF-8 header bytes differ from Node. The ledger records them as differences.
- The `/google` success path has no recording, because Firebase ID tokens cannot be
  recorded. Its user key order was corrected against Mongoose 9.13.1 offline in the
  Stage 3 final-review fix: a created user is serialized in schema order, a found user
  in its stored document's order.

## Not yet covered

- 7e Part C was skipped for time and RAM. The live 500 response and the check that
  no URI appears in stderr were not tested. Per code, standalone `nexus-core` exits
  before listening on an index failure. It checks indexes and creates only missing
  ones. Task 8 must test desktop unavailable 500/503 responses, redaction, retry
  and recovery.
- Task 8 (embedding auth and chat in the app) and Task 9 (live proof) are
  reported below.

## Open items

- Case 103 cause: not established. Its `models` values differ at the recorded
  time, and no live check has confirmed the cause.
- The 7b and 7f reports disagree on whether the 103 `system` block differs.
- Declared lengths above each service limit plus 16 MiB get 413 without a drain,
  so the gateway may still see a reset for such bodies.
- The 103 checker reads UTF-8 only, and the replay output is UTF-16 with a BOM.
- LAN reachability of port 18102 was not tested.
- Free RAM was 1.55 GB at the start of 7f. The margin was thin.
- The stored-document key order was not compared with the Node dump, because
  the dump is alphabetical.

# Stage 3 (Tasks 8-9): auth and chat inside the app, live proof

## Task 8 summary

Auth (8001) and chat (8002) run inside the desktop app on both loopbacks,
next to the in-app gateway (8005). Start services removes the Node gateway,
auth and chat containers. The default Compose project is now four containers:
agent, cookbook, redis and chromadb. The Node services stay behind the
`legacy-gateway` profile as the way back.

Task 8 took four review rounds (`e5d211a` to `a099efd`). The fixes covered
coordinated folder configuration, single-flight Start, stale ownership grants
and the retirement handoff race. Final checks: 367 Rust tests passed, 2 ignored
(they need live Google certificates or the attendance runner image); fmt,
Clippy and the release build passed. The fake-profile smoke passed 55/2/0 on
the second of two runs. The first run hit an intermittent WebView2 reload
denial (`bridge.js` null lease). Two diagnostic builds ran 20 plain reloads and
10 reloads with a pending sign-in, and none failed. The cause is not known.

## Runtime folder change

`D:\AisOS-projects\Nexus-Stage2-Runtime` now holds the Stage 3 Compose file and
an override. The old files are kept as `docker-compose.yml.stage2` (SHA-256
`9DED35F6…E4A1F6`) and `docker-compose.override.yml.stage2` (`D6CD8201…D6D0FA`).
The override pins the new agent image `nexus-stage3-local-agent:a099efd`
(`905a50faf176`) and keeps the Stage 2 auth, chat and gateway images for the
rollback profile. The unqualified local `1cortexai-auth` and `1cortexai-chat`
tags point at older builds. The original Firebase key file is linked into the
folder like the `.env` files. Docker's dry run showed only the agent being
recreated.

The new agent image matches all 53 tracked agent and shared files byte for
byte, checked offline in a container with no network. Its 11 layers match the
replay agent image. It differs from the Stage 2 agent image, base layer
included; the cause was not checked.

## Live switch (owner)

The owner clicked Start services in the Stage 3 release
(`839D5AB7…2C716F41`). After the switch:

- four containers; redis, chromadb and cookbook kept their IDs; the agent was
  recreated on the new image;
- 4321, 8001, 8002 and 8005 held by `nexus-ai-desktop` on 127.0.0.1 and ::1;
- `GET /api` answered 200 on 8001-8005, and `/auth/api` and `/chat/api`
  answered 200 through the gateway;
- `/auth/me` without a session answered 401; unkeyed direct `/me`,
  `/conversations` and `/builds` answered 403;
- inside the agent container, `CHAT_SERVICE_URL` was
  `http://host.docker.internal:8002`, `/api` answered 200 and an unkeyed
  `/conversations` answered 403.

The owner's earlier session was restored. The owner then signed out and signed
in with Google again, and conversations and builds loaded.

## Rollback (owner)

With the app closed, `docker compose --profile legacy-gateway up -d` created
only the Node gateway, auth and chat. The other four containers were untouched.
All health and key checks matched the Rust run, and the agent reached the Node
chat. The owner opened a Stage 1 client (`24c2a88`, rebuilt as
`nexus-stage1-rollback.exe`, `7D7425E2…B21F438D4D6`; same frontend files and the
same WebView2 profile). Stage 1 has no embedded services and uses the Docker
gateway. The session created by the Rust auth was accepted by the Node services
without signing in, and conversations and builds loaded. When the owner closed
it, the three Node containers were gone; Docker's events show them stopped and
removed. Nothing else changed, and the app was back on four containers.

## Desktop attendance proof

`NEXUS_TAURI_EXE=<Stage 3 release> NEXUS_TEST_ROOT=<original checkout>
NEXUS_PROJECT_FOLDER=<runtime folder> node frontend/scripts/verify-desktop-attendance.mjs`,
warm `qwen2.5-coder:3b` (digest `f72c60c`).

The proof first needed a fix (`02294c7`). Its Tauri check required auth and chat
on 8001/8002 before launch, which is impossible once the app serves them. It
now requires agent and cookbook before launch, 8001, 8002 and 8005 free on both
loopbacks, and after launch `/auth/me` plus `/auth/api` and `/chat/api` through
the gateway. The 29 step names did not change.

- Attempt 1: 23 passed, 1 failed. Flow A passed, including the twelve-check
  gate and the restart. Flow B's Present edit ran both proposals (three runner
  containers in total, all exit 0), but no outcome reached the page within
  360 s. A controller check afterwards found no temporary verification
  folders left, which suggests the verification finished (attempt 1 had no
  probe log).
- Attempt 2 (`84f3c0e` adds a page-state note and a screenshot if this happens
  again): **29 passed, 0 failed, 0 blocked.** Step names and the 12 checks are
  identical to `rust/stage1/desktop-proof.json`. The Present edit was rejected
  with `absent-filter`, and the revision and the 244-byte snapshot were
  unchanged.

The attendance code is unchanged from Stage 2. Two causes for attempt 1 remain
possible. The attendance screen drops a reply when it remounts
(`DesktopAttendanceBuild.jsx:111-143`). Or the runner's output drain waits
without a time limit (`verify.rs:553-554`). The missing temporary folders argue
against the second. Neither is proven.

## Measurements (four containers, in-app gateway, auth and chat)

`pwsh rust/stage0/measure.ps1 -Phase running -Shell Tauri -App <release> -Gateway
http://127.0.0.1:8005 -ExpectedContainers 4 -ProjectFolder <runtime folder>`, run
twice 51 s apart. Fresh temp profile, 12 s settle, 30 requests.

| | Stage 3 run 1 | Stage 3 run 2 | Stage 2 run 1 / 2 |
|---|---|---|---|
| App RAM, working-set sum (MB) | 425.4 | 420.9 | 413.1 / 411.7 |
| App processes | 7 | 7 | 7 / 7 |
| Time to window (s) | 7.17 (cold) | 1.03 | 1.90 / 0.60 |
| Gateway median / p90 (ms) | 0.4 / 5.2 | 0.3 / 0.6 | 0.2 / 0.3, 0.2 / 0.2 |
| Containers (MB) | 258.6 | 258.1 | 266.5 / 268.1 |
| Docker running / vmmemWSL (MB) | 1343.3 / 1023.8 | 1321.4 / 1002.0 | 1453.0 / 1224.4, 1446.9 / 1220.6 |
| Free RAM all running (MB) | 961 | 1016 | 2161 / 2245 |
| Containers running | 4 | 4 | 6 |

What this shows:

- Two containers and two Node processes no longer run. The two Node images
  stay on disk because the rollback profile pins them. The app's working set
  grew by 9-12 MB (it now holds auth, chat and a MongoDB pool). That is more
  than the run-to-run spread (4.5 MB), but small.
- Container memory fell only about 9 MB, not by the 80 MB the design estimated.
  One `docker stats` reading taken by the controller after run 2 (recorded in
  the ledger, not in the measurement files) showed the agent at 183 MB,
  cookbook 56, chromadb 11 and redis 9. The agent had run attendance and proof
  work for about 2 hours. Stage 2 has no per-container figures, so the agent's
  growth cannot be separated from the saving.
- The WSL VM reading is about 200 MB lower than Stage 2. Free RAM is about
  1.2 GB lower. The controller read 1.3 GB free of 15.6 GB after the runs. That
  other programs caused the drop is an inference, not a measurement. **These
  readings do not support a claim of lower total RAM, and no such claim is
  made.**
- Run 1 was the first measured launch in 75 h (`coldStart: true`), so its 7.17 s
  is a cold start. Run 2's 1.03 s is comparable to Stage 2. Run 1's gateway p90
  of 5.2 ms is an outlier (run 2: 0.6 ms); its cause was not examined.

## Task 9 limits and open items

- The attendance Flow B hang and the smoke reload denial are intermittent and
  unexplained. Both are listed for the whole-branch review.
- The rollback client was a Stage 1 build. The Stage 3 app keeps the Start
  screen while the Node services hold 8001/8002, by design.
- Who removed the three Node containers after the rollback is not confirmed.
  The removal matches the Stage 3 Start retirement exactly; the Stage 1 client
  only runs `compose stop`.
- Independent review of `02294c7` and `84f3c0e` and the whole-branch review are
  still to do. Stage 3 is not merged or pushed.
