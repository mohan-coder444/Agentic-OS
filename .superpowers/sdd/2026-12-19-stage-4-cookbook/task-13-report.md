# Task 13 implementation report

## Status

Implemented the basic offline import path, CLI, export transition script, rollback
instructions and focused tests. This is **not full acceptance**: the gaps below
remain and must be resolved before using the tool for a live transition.

## RED / GREEN evidence

- RED: `& ./.superpowers/sdd/2026-12-19-stage-4-cookbook/isolated-cargo.ps1 -CargoArgs @('test','--locked','--test','cookbook_import')`
  failed because `core::cookbook::import` did not exist.
- GREEN: `& ./.superpowers/sdd/2026-12-19-stage-4-cookbook/isolated-cargo.ps1 -CargoArgs @('test','--locked','--all-targets')`
  completed; all active Rust tests passed. Three repository tests were ignored
  because they require live Google cert access, local hardware probing or a
  Docker image.
- `node --test rust/stage4/transition/export-legacy-cookbook.test.mjs`: 4 passed.
- `& ./.superpowers/sdd/2026-12-19-stage-4-cookbook/isolated-cargo.ps1 -CargoArgs @('clippy','--locked','--all-targets','--','-D','warnings')`: passed.
- `& ./.superpowers/sdd/2026-12-19-stage-4-cookbook/isolated-cargo.ps1 -CargoArgs @('fmt','--all','--','--check')`: passed.
- Required PowerShell destructive-command scan: no matches.
- Source scan of importer and binary for `ollama`, `hyper`, `TcpStream` after
  removing `//` comment lines: `False` (no match).

## Decisions

- Shared `project_root_and_marker` derivation is non-writing and now backs both
  `CookbookPaths::for_project` and the CLI path. Runtime imports stage the
  canonical marker with the files.
- Only three empty state documents with empty object/array contents can omit
  the blob. Non-empty legacy data requires the pinned 428,730,208-byte blob and
  full SHA-256 match.
- Import writes JSON and the verified blob to a sibling staging directory, then
  renames it to publish. Existing destination without a matching pinned import
  manifest is refused.
- Export script uses only inspect/exec/stop/start/cp, validates the inspected
  immutable container ID and exact expected mounts, and never prints the
  service-key environment value.

## Limitations / concerns

- Required exhaustive import tests are not all present: no tiny injectable pin
  fixture suite, sparse-file/wrong-digest fixture, import fault injection,
  symlink/junction matrix, 50-row cap fixture, or pending-stage resume test.
  The fixed production Qwen pin prevented a small successful-blob fixture in
  the current external integration test.
- A leftover staging directory is currently removed and rebuilt rather than
  validated/resumed. This does not meet the pending-stage acceptance case.
- Existing matching-manifest no-op checks version and pinned SHA but does not
  fully revalidate manifest fields or imported state files.
- Export-script fake-Docker tests cover image mismatch, mount mismatch,
  restart-only and a source safety scan; they do not yet exercise all required
  active-download, activity-error, stopped-container, bind-mount and call-list
  cases.
- No real Docker, runtime, volumes, Ollama, network, hardware or user profile
  was used.
