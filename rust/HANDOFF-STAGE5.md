# Handoff: start Stage 5 (agent and embedded vectors)

Written 2026-12-24 at the end of Stage 4. A new session can start from this note alone. Read it, then read `rust/stage4/RESULTS.md` and the migration roadmap and design (`docs/superpowers/plans/2026-12-11-rust-migration-roadmap.md`, `docs/superpowers/specs/2026-12-11-rust-migration-design.md`).

## Goal of Stage 5

Replace ChromaDB with embedded vectors that import the existing embeddings without re-embedding them. Move Redis sessions in the same stage so Redis can go. The agent may stay a Node sidecar where that is necessary. The roadmap's done condition: the agent recording replays at 100%, the Chroma export is imported, and access checks 5a-6b pass. After Stage 5 Docker is needed for attendance only.

## Where things are

| Item | Location |
|---|---|
| Integration worktree | `D:\AisOS-projects\temp-ais\nexus-rust-migration`, branch `rust/migration-design` at `82a709e`. Ahead of `github/main`. Do not pull upstream. Not pushed. |
| Stage 4 worktree | `D:\AisOS-projects\temp-ais\nexus-stage4`, branch `rust/stage-4-cookbook` (same history). Keep it until the owner says to delete it. Its git-ignored ledger workspace `.superpowers/sdd/2026-12-19-stage-4-cookbook/` holds the helper scripts listed below and the full progress ledger. Copy what you need before any cleanup. |
| Live runtime folder | `D:\AisOS-projects\Nexus-Stage2-Runtime` (Compose pair, `.env` links, `*.stage3` backups of the Stage 3 Compose pair, and `rollback\stage3` and `rollback\stage4` folders; the latter holds the Stage 4 pair and release exe) |
| Cargo target | `C:\nexus-target\stage3` (shared by all stages) |
| RC3 | `main` at `4e9dfd3`, original checkout (the `NEXUS_TEST_ROOT` reference checkout), and branch `archive/web-rc3` with tag `web-rc3-archive`. Preserve all three. |
| Atlas | Data is kept. Never write to production collections from tests or replays. |

Create the Stage 5 branch from `rust/migration-design` in its own worktree, as every stage did. Name it `rust/stage-5-agent` unless the owner says otherwise.

## Live state at handoff

- App: `nexus-ai-desktop.exe` SHA-256 `8D9D7484E243EA8EFA991EB7DA7431EC51A174B29BC53DBBC2E88FA8A7D20D5B` (Stage 4, `82a709e`). It owns 8001 (auth), 8002 (chat), 8004 (Cookbook), 8005 (gateway) and 8006 (Cookbook TLS for the agent), on `127.0.0.1` and `::1`. The Python Cookbook is retired.
- Three containers in Compose project `1cortexai`: agent `b0dc333d8c1b` (image `nexus-stage4-local-agent:e9ca168`, port 8003), Redis `04d0a9fb3a0e` (6379), ChromaDB `b2e3776f1e4b` (8100).
- Agent environment includes `CHAT_SERVICE_URL=http://host.docker.internal:8002`, `COOKBOOK_SERVICE_URL=https://host.docker.internal:8006` and `NODE_EXTRA_CA_CERTS=/run/nexus/cookbook-ca.pem`.
- Volumes `1cortexai_cookbook_data` and `1cortexai_models` are kept from the retired Cookbook.
- The Docker data disk is a 50 GB VHDX on C:.

## Build and test environment (mandatory)

Always set, in every shell that runs cargo:

```
CARGO_TARGET_DIR=C:\nexus-target\stage3
CARGO_BUILD_JOBS=2
CARGO_INCREMENTAL=0
CARGO_PROFILE_DEV_DEBUG=0
CARGO_PROFILE_TEST_DEBUG=0
```

- C: floor: stop if C: has under 8 GiB free. The owner allowed 7 GiB once, for one release build. Do not assume that again.
- Never create `desktop/src-tauri/target`. Guard scripts fail if it exists.
- Run full tests with `RUST_TEST_THREADS=2` when RAM is tight (about 2.5 GB free made `services::a_hung_compose_times_out_and_is_killed` fail once on timing; it passed alone).
- Run Rust tests through `isolated-cargo.ps1` (in the ledger workspace). It points `LOCALAPPDATA` at a throwaway profile and fails if a test writes Cookbook state there. Early Stage 4 tests leaked state into the real profile (see open issue 8).
- PowerShell parses a bare `-D` after `--` as a wrapper parameter. Pass cargo arguments as an array to a fresh `pwsh`.
- `final-check.ps1 <revision>` in the ledger workspace runs the guard, fmt, tests, Clippy (`--all-targets -D warnings`), the release build and the hash.
- Build the desktop frontend (both pages, including `desktop-sign-in.html`) before Rust tests. Without it `tests/server.rs:572` fails.

## Ports

- Live: 8001 to 8006, 8100 (ChromaDB), 6379 (Redis), and 4321 (held by the app in Stage 3). Services bind both loopbacks and require the service key.
- Replays: the 181xx range. Stage 3 used 18005 (proxy), 18006 (gateway), 18101 (auth) and 18102 (chat). Check `rust/stage4/start-rust-core.mjs` for the Cookbook ports the Stage 4 starter adds. A case manifest pins `http.port` 18005.
- The only database replays may touch is `nexus_rust_record`. The starter refuses any other name. Run `node rust/stage0/reset-test-db.mjs` after every replay, including failed ones.

## How to run replays

Recipe (the script `replay.ps1` in the Stage 4 ledger workspace implements it; `rust/stage3/RESULTS.md` has the earlier version):

1. Preflight: C: at least 8 GiB, no `desktop/src-tauri/target`, `git rev-parse HEAD` equals the revision under test, the live container set is exactly the expected IDs, and no `nexus-record` containers exist. When the agent is recreated, its ID changes, so update the guard.
2. Create a throwaway root under the opencode temp folder with real copies of `rust/stage0`, `rust/stage3`, `rust/stage4`, `frontend/scripts`, `docker-compose.yml`, `docker-compose.record.yml` and `docker-compose.record-cookbook-tls.yml`. Copy the suite's case folder (`rust/app-cases`, `rust/app-cases-stage3` or `rust/app-cases-stage4`) in as `rust/app-cases`. Link `backend` as a junction (it is the Docker build context).
3. Set `RUST_ANYTHING_COMMAND_TIMEOUT=300` and `NEXUS_TEST_ROOT` to the original checkout. Give each run its own `TEMP` and `TMP` inside the throwaway root.
4. From the throwaway root run: `rust-anything app replay . --build "node rust/stage4/start-rust-core.mjs" --json`. Use direct invocation. `Start-Process -ArgumentList` splits the `--build` value. The output JSON may be UTF-16 with a BOM.
5. Expected: originals 98/98, Stage 3 extras 25/25, Stage 4 extras 10/10, zero skipped, zero failures, no fallback. For the originals also run `node rust/stage4/compare-cookbook.mjs <report.json>`.
6. Reset the test database after each run, run each suite twice, then `node rust/stage0/secret-scan.mjs` (expect "N secrets checked, 0 matches in M files").
7. Remove the junction with `cmd /c rmdir <root>\backend` before deleting the root. Never delete the repo's `backend`.

Stage 5 will need a new recorded suite for the agent and vector paths (`rust/app-cases-stage5`), recorded against RC3 in the isolated `nexus-record` setup. Record RC3 behaviour first. Do not derive expectations from the Rust output.

## Gates required per stage

- Plan reviewed, then executed task by task with independent review after each task and a whole-branch review at the end.
- Originals, Stage 3 extras, Stage 4 extras and the new Stage 5 suite pass twice each on the final binaries, with zero skipped. Record the first failure and any rerun separately.
- Full Rust and Node suites, `cargo fmt --check`, strict Clippy, release build and hash, secret scans.
- Attendance proof (29 steps, 12 shared checks) and desktop smoke (at least 55 pass, at most 2 skip, 0 fail) in an isolated proof window. The proof stops the live containers temporarily (owner permission needed) and restarts the same IDs. Use `prepare-proof.ps1`, `proof-stack.ps1` and `proof-window.ps1` from the ledger workspace. Attendance rules never change: pinned `qwen2.5-coder:3b`, at most two proposals per edit, no paid fallback, trusted verification before promotion, unchanged state on rejection.
- Measurements with `rust/stage0/measure.ps1`, two runs, compared with the previous stage.
- Results note in the repo (`rust/stage5/RESULTS.md`) and a copy in the Obsidian Nexus Ai folder, plus an updated roadmap and index.

## Standing rules

- The owner is the manager. The controller plans and reviews. Subagents implement.
- Owner authorization is required for: the live transition, any rollback exercise, a merge, a push, and deletions beyond what was approved. Ask before each one. In Stage 4 the owner approved the live switch, the local merge and a real download test, and declined the rollback exercise and the push.
- Never use the G: drive (Google Drive) without asking.
- Preserve RC3, the original checkout and the web archive.
- Laya is shadow-only. Needle and Azure work is paused. The invite-only key server is Stage 6, not Stage 5.
- Use tokens sparingly. Keep reports short and specific.
- Do not clear `C:\nexus-target\stage3` debug or release folders without owner approval. In Stage 4 the owner approved removing only the debug folder once, to recover 4.66 GiB.
- Show only fixed diagnostic labels from agent output. Agent logs can contain user data. Never print or copy secret values, service keys, the Mongo URI or JWTs.

## Models for delegated work

- Implementers and reviewers: `magpie/kiro/claude-sonnet-5.5#high`.
- DeepSeek `magpie/commandcode-plan/deepseek/deepseek-v4.1-flash`: has a weekly limit until 2026-12-26. Use it after that for implementation and larger reviews.
- Haiku `magpie/kiro/claude-haiku-5.5` for small mechanical tasks (read-only mapping, small reviews, sync checks). Use the magpie-routed id, not the direct Kiro one.
- Muse `opencode/muse-ember-1.1-free` for scoped reviews. Its quota ran out more than once. Do not fall back to paid or Astra subagents without owner permission.
- Subagents do not inherit MCP access or the parent conversation. Pass the context they need in the task.

## Open issues carried from Stage 4

1. WebView2 intermittent reload denial ("desktop bridge is not available in this window"). Cause unknown. One unchanged rerun is the accepted handling; a second failure in the same phase is a blocker.
2. The attendance runner drains child output without a time limit (`desktop/src-tauri/src/verify.rs:539-554`).
3. Compose stderr redaction: attached forms of tokens (`HF_TOKEN=hf_...`, `Authorization:Bearer ...`) were flagged in Task 12 and not rechecked in the final review.
4. Cookbook shutdown runs in sequence with no overall bound.
5. `/cached` omits rows from the shared Hugging Face cache.
6. `bytes_freed` is 0 on removal (kept by the approved Task 10 plan). Check parity with RC3.
7. Auto-run after a download failed once on Windows. The retry hardening (`82a709e`) fixed the retest, but the root cause is unproven.
8. Twenty-three stale test state folders dated 2026-12-23 under `%LOCALAPPDATA%\Nexus AI\Cookbook` await the owner's cleanup approval. The ledger workspace also holds many `isolated-profile-*` folders (git-ignored).
9. The Stage 3 rollback exercise on the Stage 4 build was never run. Instructions: `rust/stage4/transition/rollback-to-stage3.md`.
10. Transition lesson for Stage 7: stop the old agent before handing over, and do not depend on the user's PATH (the owner's user PATH is 3,789 characters and Windows dropped it for Explorer-launched programs). The owner was advised to shorten it.
11. Repo ids with an organization ending in `-` or containing `--` are rejected (deliberate narrowing of RC3).

## Stage 5 first steps

1. Read this note, `rust/stage4/RESULTS.md`, the roadmap and the design. Confirm the integration branch is at `82a709e`, C: has 8 GiB free and the three live containers are up. Do not start anything live yet.
2. Write the Stage 5 design with the brainstorming skill: ask the owner the open questions (embedded vector store choice and file format, how existing ChromaDB collections are exported and imported without re-embedding, whether the agent stays a Node sidecar and how the app launches it, where Redis sessions go, rollback path). Save it as `docs/superpowers/specs/<date>-stage-5-agent-design.md`. Get owner approval.
3. Record RC3 behaviour for the agent and Chroma paths: run the RC3 agent in the isolated `nexus-record` stack with synthetic data, and record cases for agent routes, vector add/query/delete, session handling and the access checks 5a-6b. Keep the recordings synthetic and the database `nexus_rust_record`.
4. Write the plan with the writing-plans skill, in tasks with tests first, review gates and owner gates (transition, rollback, merge, push). Have it reviewed before execution.
5. Execute with the subagent-driven-development skill on the Stage 5 branch. Controller reviews each task. Keep the Stage 4 live state untouched until the owner authorizes the Stage 5 transition.
