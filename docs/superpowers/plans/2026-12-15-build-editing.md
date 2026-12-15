# Website editing implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Reopen a saved website and make reversible, targeted edits without losing working code.

**Architecture:** Keep current files and bounded earlier snapshots together. Use one owner/version-conditional write per edit or restore. Implement identical HTTP behavior for the preview and Mongo; pass only server-resolved files into the coding agent.

**Tech Stack:** Existing Node 22/Express, Mongoose, Zod, React/Redux, Playwright.

**Spec:** `docs/superpowers/specs/2026-12-15-build-editing-design.md`

## Global Constraints

- Work in the existing isolated RC3 checkout. Preserve unrelated files, Chat, desktop Attendance, Data apps, authentication and inference restrictions. No new dependencies, publishing or paid fallback.
- Sessions own sites; keep source out of logs and browser storage. Sandbox untrusted previews. Auto edits local, explicit hosted only where supported. Selected workspace context and local-only force local.
- One sidebar row per website. New build is always separate. Never drop earlier versions to make room.

## Review Focus

- Two first edits of a legacy site with no version field: only one succeeds.
- An edit request times out after saving: check the head before any retry.
- Two possible matches, overlapping targets, or replacement containing `$&`: reject ambiguity, preserve literal content.
- Account change or New build during a delayed response: never steal selection.
- Restore at history capacity: refuse without losing a version.

---

## Shared wire contract

Paths below are relative to Chat (`/chat` at gateway). `Build` is
`{_id,title,version,prompt,modelUsed,files,updatedAt,createdAt,versions:[{version,prompt,modelUsed,updatedAt}]}`.
`version` identifies returned files; summaries include latest. GET `/builds`
returns `{builds}` rows without files or history. POST `/builds` creates v1.
GET `/builds/:id` returns latest, GET `/builds/:id/versions/:version` reads a
snapshot. POST `/builds/:id/versions` (only `x-from-agent: true`) accepts
`{expectedVersion,prompt,files,modelUsed}`. POST `/builds/:id/restore` accepts
`{expectedVersion,version}`. All detail and save successes return `{build}`.
DELETE `/builds/:id` removes all versions. Missing/foreign 404, stale 409
`BUILD_CONFLICT`, capacity 413. Errors carry `code,message,retryable`.

POST `/agent/run` adds optional paired `buildId,expectedVersion` to an explicit
coding request without a conversation. Agent passes `state.baseFiles` to
`codingAgent` for edits only. Preserve existing artifacts, add `buildId,build`
on saves. A failed initial save returns artifacts without an ID; edits must
fail on persistence errors. GET `/agent/models` already includes `chatModels`
for supported hosted choices.

### Task 1: Version storage and production API

Files: `backend/services/chat/{models/BuildSession.js,controllers/buildSessionController.js,routes/chat.js,schemas.js,buildVersions.test.mjs}`, `backend/shared/buildVersions.mjs`.

- [ ] Test `node --test buildVersions.test.mjs` from Chat, first red: `assert.equal(legacy.version,1)` on read; concurrent edits `assert.deepEqual(statuses.sort(),[200,409])`; foreign read/restore/delete 404; spoofed append 403; restore v1 as v3; assert capacity failures leave original unchanged.
- [ ] Implement shared pure `buildDetail(doc, version?)` and `nextBuild(doc, change)` with `history` array and `version` number. `change` is append or restore body. Throw typed errors with status/code/message. Limit serialized document to 8 MiB for writes; list excludes `history,files`. Use atomic Mongoose filter including owner and expected version (missing counts as v1). Preserve legacy reads and existing create.
- [ ] Run `npm test` in Chat; expect zero failures. Commit scoped changes after review.

### Task 2: Durable loopback preview

Files: `backend/gateway/scripts/{workspace-preview.mjs,preview-builds.mjs,preview-builds.test.mjs}`.

- [ ] Run `node --test scripts/preview-builds.test.mjs` in gateway. First red: `assert.equal(reopened.build.version,2)` after recreation; cross-account request 404, spoof denied, metadata only, conflict and delete.
- [ ] Use Task 1 shared functions and Chat schemas, per-port `NEXUS_DATA_DIR`, owner-keyed paths, validated IDs, serialized read-modify-write and atomic rename. Mount routes on internal and signed browser paths. Match 5 MB Chat JSON bound for builds only.
- [ ] Run gateway `npm test`; expect green. Commit scoped changes after review.

### Task 3: Targeted editing engine

Files: `backend/services/agent/agents/{coding.agent.js,websiteEdit.js,websiteEdit.test.mjs,local.agent.js}`.

- [ ] Red: `node --test agents/websiteEdit.test.mjs` in agent. Assert `assert.deepEqual(result.files[1],before[1])` on title change; reject overlaps, ambiguous anchors, no-op, incomplete pages, unsupported files/models, oversized input and truncated JSON. Verify literal replacement, routing and model failure without fallback.
- [ ] Before normal generation, handle `state.baseFiles` with `editWebsite(state)` returning standard project artifact. Require bounded array of `{file,find,replace}` with unique non-overlapping targets on original files. Send files/references as data, no implicit provider fallback. Preserve zero prices. Expose local finish reason if needed.
- [ ] Rerun test and `node --test hosted.test.mjs`; expect green. Commit scoped changes after review.

### Task 4: Resolve and save agent edits

Files: `backend/services/agent/{schemas.js,controllers/agentController.js,buildEdit.test.mjs}`.

- [ ] Red: `node --test buildEdit.test.mjs` from agent. Check `assert.equal(inferenceCalls,0)` on stale or foreign site; verify paired fields only, authenticated internal header, save conflict/timeout, initial unsaved artifact.
- [ ] Implement shared contract through controller dependencies, bounded Chat timeouts and sanitized errors; distinguish edit failures from unsaved creation. Ignore untrusted base files. Verify returned version before reporting success.
- [ ] Run focused test; expect green. Commit scoped changes after review.

### Task 5: Editor state and controls

Files: `frontend/src/{components/BuildView.jsx,components/Chat.jsx,slices/builderSlice.js,websiteBuild.js}`, `frontend/scripts/workspaceBuild.test.mjs`.

- [ ] Red: `node --test scripts/workspaceBuild.test.mjs` in frontend. Check `assert.equal(state.builds.length,1)` after updates, stale selections after switching, account-keyed selection, retry request preservation and conflicting head.
- [ ] Use wire contract for saved sites, history selector, Restore and Update site. Keep preview on errors, show unsaved download/retry, check head before ambiguous retries. Refresh restores selection. Guard navigation and async races. Explain hosted transfer and unsupported choices. Confirm whole-site deletion. Preserve desktop/mobile keyboard operation.
- [ ] Run `npm run test:workspace` and `npm run build`; expect green. Commit scoped changes after review.

### Task 6: Integrated proof and documentation

Files: `frontend/scripts/website-build-smoke.mjs`, `docs/workspace.md`.

- [ ] Drive Chromium against isolated loopback preview and deterministic model responses. Assert `await frame.getByRole('heading',{name:'Changed'}).isVisible()` and unchanged unrelated text after two edits, one sidebar site, refresh, older version, restore, failed edit, New build, deletion and account isolation. Restart with same data directory.
- [ ] Exercise real local and free model paths where available. Run affected service suites, frontend workspace tests and build, inspect diff and independent Muse review. Document behavior and actual limits. Commit scoped changes only.
