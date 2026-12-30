# Nexus AI Rust migration: roadmap

**Spec:** `docs/superpowers/specs/2026-12-11-rust-migration-design.md`

One plan per stage. Each stage ships on its own and keeps the previous build as the way back.
A stage's detailed plan is written when the stage before it is done, because it depends on what
that stage recorded and measured.

| Stage | Plan | Ships | Docker still needed | Done when |
|---|---|---|---|---|
| 0. Record RC3 | `2026-12-11-stage-0-record-rc3.md` (detailed) | A replayable recording of RC3, plus the model stub | yes | RC3 replays at 100% against its own recording, twice |
| 1. Tauri shell (Stage C) | `2026-12-13-stage-1-tauri-shell.md` (detailed) | Tauri desktop app with the same nine bridge actions | yes | 29-step desktop proof and 12 verifier checks pass on the Tauri build; RAM and start remeasured |
| 2. Gateway in the core | `2026-12-15-stage-2-gateway.md` (detailed) | Rust core serving gateway routes, forwarding to containers | yes | gateway recording replays at 100% through the Rust core |
| 3. Auth, then chat | written after Stage 2 | Auth and chat in the core; sessions in memory | yes (Redis for agent) | auth and chat recordings replay at 100%; access checks pass |
| 4. Cookbook | `2026-12-19-stage-4-cookbook.md` (detailed) | Native scoring, downloads and Ollama registration in the core | yes (agent, Redis, ChromaDB) | Exact replay with pinned hardware, verified import, desktop acceptance and rollback |
| 5. Agent sidecar | [Stage 5 plan](2026-12-24-stage-5-agent.md) | Agent as a bundled Node sidecar; embedded vectors; Redis gone | legacy Compose calls and attendance | agent recording replays at 100%; Chroma export imported; access checks 5a-6b pass. **Live since 2026-12-25.** [Results and rollback exercise](../../../rust/stage5/RESULTS.md) |
| 6. Key server | [Stage 6 plan](2026-12-25-stage-6-key-server.md) | Owner-hosted key server; per-user key choice in the app | no | no key or Atlas credential reachable on a friend's machine; invite and limit checks pass. Deployment requires separate approval. |
| 7. Single installer | [Stage 7 plan](2026-12-28-stage-7-installer.md) · [Design](../specs/2026-12-28-stage-7-installer-design.md) | One Windows installer for the owner | attendance verification only | clean-machine install, full replay, desktop proof, final measurements. **Installed on the owner's PC 2026-12-30, manual test working; not met:** clean-machine check, upgrade, repair, uninstall, replay and most measurements are pending. [Results](../../../rust/stage7/RESULTS.md) |

**Order changed 2026-12-28.** Stage 6 is paused on `rust/stage-6-key-server` at `8aa4ae0`.
Task 9 still needs its report and independent review. Stage 7 starts from the Stage 5 application
on `rust/migration-design`, in `rust/stage-7-installer`. Sharing with friends waits for Stage 6.

## Rules for every stage

- Work on a branch from `rust/migration-design`, in its own worktree.
- Only synthetic records. Recordings go against the test database, never the production one.
- Attendance rules never change: pinned `qwen2.5-coder:3b`, at most two proposals per edit, no
  paid fallback, trusted verification before promotion, unchanged state on rejection.
- A stage is done only when its "done when" check passes and its measurements are written to the
  baseline note in the vault.
- Each stage's plan and results are also copied to `D:\AisOS\atlas\agentic-tools\Nexus Ai`.
