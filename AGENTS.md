# Nexus AI Rust migration: session rules

This checkout (`rust/migration-design`) holds the Nexus AI migration from
Electron and Docker to a Tauri app with an integrated Rust backend. Stages 0-5
are complete; Stage 5 (agent and embedded vectors) went live on 2026-12-25. The
Stage 7 installer was installed on the owner's PC on 2026-12-30. Its release
gate is not passed, and Stage 5 is the fallback. Stage 6 (key server) is paused
on `rust/stage-6-key-server` at `8aa4ae0`.

## Before doing anything

1. Read `rust/stage7/RESULTS.md` for the current state.
2. Read `rust/HANDOFF-STAGE5.md` for the standing rules, decisions, paths,
   ports, build settings, gates, models and open issues. It was written before
   Stage 5, so its status and live state are out of date.
3. Read the Obsidian notes in `D:\AisOS\atlas\agentic-tools\Nexus Ai`, starting
   with `Nexus Ai.md` and `2026-12-29 - Stage 7 Results - Windows Installer.md`.
4. For background on a decision, read the stage design and results documents
   under `docs/superpowers/` and `rust/stage*/RESULTS.md`.

## Replay tests

Set `NEXUS_TEST_ROOT` to `D:\AisOS-projects\temp-ais\nexus-test-root` before
running any replay suite. The recorded sessions are signed with a retired
`JWT_SECRET` that only that folder holds; the live project folder has a new one.
The folder also holds real keys, so never commit or share it.

## How to work

- Follow the owner's earlier decisions recorded in those documents unless the
  owner changes them in the current conversation.
- The owner is the manager. The assistant plans, decides within approved scope,
  reviews, and delegates implementation and research to subagents, with an
  independent review of each task.
- Tell the owner what you plan to change, and wait for approval, before editing
  files, deleting anything, or touching the live app, its runtime folder,
  Docker or Ollama.
- Live transitions, rollback exercises, merges, pushes and deletions beyond an
  approved list each need separate owner authorization.
- Never use the G: drive (Google Drive) without asking first.
- Store every plan, design and research document intended for review both in
  this repository and in the Obsidian folder above, and keep the copies in sync.
