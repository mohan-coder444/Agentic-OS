# Nexus AI Rust migration: session rules

This checkout (`rust/migration-design`) holds the Nexus AI migration from
Electron and Docker to a Tauri app with an integrated Rust backend. Stages 0-4
are complete locally. Stage 5 (agent and embedded vectors) is next.

## Before doing anything

1. Read `rust/HANDOFF-STAGE5.md`. It lists the standing rules, decisions,
   paths, ports, build settings, gates, models and open issues.
2. Read the Obsidian notes in `D:\AisOS\atlas\agentic-tools\Nexus Ai`, starting
   with `Nexus Ai.md` and `2026-12-24 - Stage 5 Handoff.md`.
3. For background on a decision, read the stage design and results documents
   under `docs/superpowers/` and `rust/stage*/RESULTS.md`.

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
