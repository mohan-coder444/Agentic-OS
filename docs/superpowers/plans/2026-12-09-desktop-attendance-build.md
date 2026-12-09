# Desktop Attendance Build Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Save, reopen, change, and locally promote a reviewed attendance project through Nexus Build, with proof that rejected changes preserve the active revision and records.

**Architecture:** The desktop main process owns the project store, model request, isolated browser verification, and compare-and-swap promotion. The signed-in Build view uses a small desktop-only bridge. The existing Chat `BuildSession` API continues to serve static builds.

**Tech Stack:** Electron main/preload, Node 22 modules, React, existing Playwright and Docker runner, local Ollama.

**Spec:** `D:\AisOS\temp-ais\laya-experiment\desktop-attendance-build-design.md` (approved).

## Global Constraints

- Work in `D:\AisOS\temp-ais\nexus-phase2-worktree` on `phase2/isolated-build`. Leave existing router-shadow worktree changes out of attendance commits.
- Only the reviewed attendance template and synthetic records. Main authenticates against `http://localhost:8005/auth/me` using the Electron session; renderer-supplied identities, filesystem paths, source, verdicts, and Docker arguments are never trusted or accepted.
- Use only pinned `qwen2.5-coder:3b`, manifest digest `f72c60cabf6237b07f6e632b2c48d533cef25eda2efbd34bed21c5e9c01e6225`. At most two proposals per edit. No hosted fallback.
- Keep candidate source and saved data read-only on the host side; sandbox app state lives in tmpfs. No outbound networking, app credentials, Docker socket, or published candidate port.
- No new frontend dependencies. No public deployment, estimator or migration, Laya role change, or existing HTML Build behavior change.

## Review Focus

- A save races a slow verification: compare the complete saved snapshot ID, not just the source revision.
- A user logs out, switches account, or reloads during verification: old results never commit or show in the new view.
- Missing or forged-looking partial reports, Docker failure, or timeout cannot promote a candidate.
- Failures after writes inside the candidate cannot alter active files or saved record bytes.
- Browser Builds and existing packaged desktop entry points must continue to load; existing HTML builds retain their normal API paths.

## Task 1: Snapshot storage and trusted operation

**Files:** Create `desktop/attendance/project.mjs`, `desktop/attendance/template.mjs`, `desktop/attendance/project.test.mjs`. Use the reviewed fixture and operation evidence in `D:\AisOS\temp-ais\laya-experiment\scoped-attendance.mjs`.

**Interfaces:**

- `createAttendanceStore(root)` → `{ open(owner), save(owner, expectedSnapshotId, record), promote(owner, expectedSnapshotId, verifiedRevision, isCurrent) }`. `verifiedRevision` is the trusted `{ source, revisionId }` from `renderAttendance`; `isCurrent()` checks the originating session/document just before the active write.
- Snapshot: `{ snapshotId, revisionId, records }`. Record: `{ student: "Alex Demo" | "Blair Demo", status: "present" | "absent" }`. Initial `revisionId` is `"base"`; save upserts by student; every committed write changes `snapshotId`.
- `renderAttendance(operation)` → `{ source, revisionId }`. `null` renders the reviewed All-only base; a valid `{ operation: "add-status-filter", status: "absent" | "present" }` renders the candidate. `revisionId` is the source SHA-256 for a candidate. Reject unknown or extra operation fields.

- [ ] Write `project.test.mjs`: open/save under `"owner-a"` and `"owner-b"` using one temporary root. Recreate the store and assert that only A can reopen A's two saved rows. Assert a concurrent save wins over a later promotion with the old `snapshotId`; assert a false `isCurrent` or a failed pre-commit write retains the original snapshot. Check source outside the reviewed GET handler stays byte-identical.
- [ ] Run `node --test attendance/project.test.mjs` from `desktop/`; observe missing implementation failures.
- [ ] Implement the immutable revision plus atomic active-snapshot write: keyed owner directory uses SHA-256 of authenticated ID; commit in a per-owner serial critical section; publish via same-directory temporary file and atomic rename. Read exposes data and revision IDs, never filesystem paths. Corrupt persisted state fails closed. Base source lives with the trusted renderer and cannot come from the caller.
- [ ] Rerun the tests; all pass. Commit only the three attendance files.

## Task 2: Verify edits against saved records

**Files:** Create `desktop/attendance/verify.mjs`, `desktop/attendance/verify.test.mjs`, and `desktop/attendance-runner/{Dockerfile,entry.mjs,attendance.mjs,package.json}` from the proven runner in `D:\AisOS\temp-ais\nexus-isolated-runner-v1`. Keep the historic experiment intact.

**Interfaces:**

- `verifyAttendance({ source, records, signal })` → `{ status: "passed" | "failed" | "blocked", checks }`.
- Pass requires every required named check exactly once, including `saved-records` in addition to `sandbox-network-blocked`, `sandbox-source-read-only`, `sandbox-no-host-env`, `sign-in-required`, `record-and-list`, `restart-persistence`, `absent-filter`, `owner-isolation`, `owner-unaffected`, `no-external-requests`, `checks-completed`.

- [ ] Write `verify.test.mjs`: missing/duplicate check, nonzero exit, cancellation and malformed output block. Mark the Docker integration test opt-in with `NEXUS_ATTENDANCE_DOCKER_TEST=1`; assert saved rows already exist before any browser writes, survive restart, and the wrong `present` operation fails exactly `absent-filter`. Compare the host record snapshot hash before and after both runs.
- [ ] Run `node --test attendance/verify.test.mjs`; observe missing verification failures.
- [ ] Create an exclusive app-owned staging directory containing only trusted `server.mjs` and a validated snapshot. Adapt the baseline runner’s controls, bounded time and report parsing; copy seed records from the read-only mount into tmpfs **before** launching. Use ordinary test rows in addition to the seed. Verify the seed through the browser and API, then ensure both sets survive restart and remain private to their attendance account. Abort the named container on timeout or cancellation and clean staging files after Docker exits. Build/tag `nexus-attendance-runner:desktop-v1` from the in-tree Dockerfile.
- [ ] Run the opt-in tests with the local image; both candidate outcomes and unchanged snapshot hash must match. Commit only runner and verifier files.

## Task 3: Main-process orchestration and signed-in bridge

**Files:** Create `desktop/attendance/build.mjs`, `desktop/attendance/build.test.mjs`; modify `desktop/main.js`, `desktop/preload.cjs`, `desktop/electron-builder.yml`, and `frontend/scripts/smoke-electron.mjs`.

**Interfaces:** Add `window.nexus.attendanceOpen()`, `.attendanceSave({ snapshotId, record })`, and `.attendanceEdit({ snapshotId, brief })`. Return `{ ok, code?, snapshot?, checks? }`; stable failures include `not-authenticated`, `stale-snapshot`, `unsupported-input`, `verification-failed`, `verification-unavailable`, `busy`. Save and edit require an existing current snapshot.

- [ ] Test owner spoof/extra fields, an invocation outside the registered top-level app document, a failed verification with candidate writes, and logout/reload or a save between verification start and finish. Assert none can advance the active revision. Verify a successful report can advance exactly once, and an unavailable model produces no alternate provider call.
- [ ] Run `node --test attendance/build.test.mjs`; observe missing orchestration failures.
- [ ] Implement `createAttendanceBuild({ store, resolveSession, propose, verify })` for main. Validate requests at the bridge, resolve current identity using Electron session fetch to the fixed local gateway with credentials and redirects disabled, and reuse the sign-in sender guard. Tie an edit to its sender document and session lifetime; revalidate before exposing outcomes and before the store commits. The local worker sees the brief, allowed operation schema, and trusted failure identifiers; it never receives records. Verify digest and limit to two proposals. Stage from the reviewed template, never from renderer content. Add runtime module paths to the desktop package allowlist and update the exact bridge surface in Electron smoke.
- [ ] Run the new tests and `npm --prefix desktop test` from the repository root; all pass. Commit bridge, packaging paths, and orchestration only.

## Task 4: Build screen and production-entry-point proof

**Files:** Create `frontend/src/components/DesktopAttendanceBuild.jsx`, `frontend/scripts/verify-desktop-attendance.mjs`; modify `frontend/src/components/BuildView.jsx`.

**Interfaces:** Render a `Local attendance project` entry only when the desktop bridge supports all three attendance calls. It can open the current snapshot, save the two labelled sample records, submit a brief, and show the current revision and check outcome.

- [ ] Add desktop Playwright coverage using the real app entry point, a disposable Electron profile, and authorized test account sessions. Save Present and Absent demo rows, close/relaunch Electron, reopen Build, and confirm both rows before editing. Request Absent via local Qwen. Assert the complete gate and new active revision. Then request Present; assert rejection and byte-identical published snapshot after reopening. Reopen as a second authorized test user and assert A's rows are absent. Keep mock-auth orchestration coverage explicit; a live two-user proof requires the existing local gateway to authenticate both sessions.
- [ ] Run the desktop test against the existing build and see the missing attendance entry. Implement the view using existing UI primitives and desktop bridge, then rebuild using `npm --prefix frontend run build -- --mode desktop`. Keep no credentials, internals, or prompts in logs. Ignore stale replies after unmount, reload, or account switch.
- [ ] Run `node frontend/scripts/verify-desktop-attendance.mjs` and `npm --prefix frontend run smoke:electron`; verify web and existing static Build remain unchanged with `npm --prefix frontend run smoke` and the frontend error, session, and services tests. Record positive and rejected artifacts and unavailable external prerequisites accurately.
- [ ] Commit the Build view and verification script only. Do not package for distribution, push, or deploy.
