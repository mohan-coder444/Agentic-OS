// Attendance build orchestration for the desktop main process.
//
// The renderer may only name an existing snapshot and either one record or a
// short brief. Everything that decides an outcome comes from a trusted source:
// the owner from the gateway session, the candidate source from the reviewed
// template, the verdict from the isolated verifier, and the guard from the IPC
// sender. Every failure is reported as one of a small, stable set of codes, so
// the renderer never sees an internal error, a path or a prompt.
//
// This module is deliberately free of Electron: `main.js` supplies the store,
// the session lookup, the worker and the verifier.

import { renderAttendance } from "./template.mjs";

const STATUS_FILTER = "add-status-filter";
const STATUSES = ["absent", "present"];
// The store's demo owners. Repeated here so a caller cannot smuggle a record
// for another student past the bridge; the store validates them again.
const STUDENTS = ["Alex Demo", "Blair Demo"];
const MAX_BRIEF_CHARS = 2000;
const MAX_SNAPSHOT_ID_CHARS = 128;
const MAX_PROPOSALS = 2;
// The one identifier this module contributes to the worker feedback: the
// proposal was not one of the two reviewed fields.
const INVALID_OPERATION = "invalid-operation";
const CALLER_CODES = new Set(["stale-snapshot", "not-authenticated", "unsupported-input"]);

function fail(code, checks) {
  const result = { ok: false, code };
  if (Array.isArray(checks)) result.checks = checks;
  return result;
}

function isPlainObject(value) {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return false;
  const prototype = Object.getPrototypeOf(value);
  return prototype === Object.prototype || prototype === null;
}

// Own keys only, no more and no fewer. This is what refuses a spoofed owner, a
// caller-supplied source, or a Docker option smuggled in beside a valid field.
function hasExactKeys(value, keys) {
  if (!isPlainObject(value)) return false;
  const own = Object.keys(value);
  return own.length === keys.length && keys.every((key) => Object.hasOwn(value, key));
}

function isSnapshotId(value) {
  return typeof value === "string" && value.length > 0 && value.length <= MAX_SNAPSHOT_ID_CHARS;
}

function isRecord(value) {
  return hasExactKeys(value, ["student", "status"])
    && STUDENTS.includes(value.student)
    && STATUSES.includes(value.status);
}

// Exactly the two reviewed fields, with the two reviewed values.
function isProposal(value) {
  return hasExactKeys(value, ["operation", "status"])
    && value.operation === STATUS_FILTER
    && STATUSES.includes(value.status);
}

// Only the names of failing checks travel back to the worker — never their
// detail text, never the reason, never the candidate source.
function failedIdentifiers(verdict) {
  const named = Array.isArray(verdict?.failed) ? verdict.failed : [];
  const observed = Array.isArray(verdict?.checks)
    ? verdict.checks.filter((check) => check && check.ok === false).map(({ name }) => name)
    : [];
  const identifiers = [...new Set([...named, ...observed])]
    .filter((name) => typeof name === "string" && /^[a-z][a-z-]{0,63}$/.test(name));
  return identifiers.slice(0, 32);
}

function storeFailure(error) {
  const code = error && typeof error.code === "string" ? error.code : "";
  if (CALLER_CODES.has(code)) return fail(code);
  // A corrupt or unreadable store, or an unexpected storage fault, is an
  // availability problem; it is never reported as the caller's mistake.
  return fail("verification-unavailable");
}

export function createAttendanceBuild(options = {}) {
  const { store, resolveSession, propose, verify, isCurrent } = options ?? {};

  if (!store || typeof store.open !== "function" || typeof store.save !== "function"
      || typeof store.promote !== "function") {
    throw new TypeError("attendance store required");
  }
  for (const [name, value] of Object.entries({ resolveSession, propose, verify, isCurrent })) {
    if (typeof value !== "function") throw new TypeError(`attendance ${name} required`);
  }

  // Two proposals total. A caller cannot raise the ceiling.
  const proposals = Math.min(
    MAX_PROPOSALS,
    Number.isInteger(options.maxAttempts) ? Math.max(1, options.maxAttempts) : MAX_PROPOSALS,
  );

  // One edit per owner at a time. `busy` is a stable answer; it is not a queue,
  // so a second click cannot silently produce a second revision. main.js builds
  // a fresh orchestrator per IPC call and shares one set in `inFlight`, because
  // the guard belongs to the owner rather than to one call.
  const editing = options.inFlight instanceof Set ? options.inFlight : new Set();

  async function isCurrentDocument() {
    try {
      return (await isCurrent()) === true;
    } catch {
      return false;
    }
  }

  // The only source of identity. A null, a throw, or a non-string is nobody.
  async function resolveOwner() {
    let owner;
    try {
      owner = await resolveSession();
    } catch {
      return null;
    }
    return typeof owner === "string" && owner.length > 0 ? owner : null;
  }

  // The document check comes first and again after the gateway answers: the
  // gateway call is not made on behalf of a document that no longer holds the
  // bridge.
  async function session() {
    if (!(await isCurrentDocument())) return null;
    const owner = await resolveOwner();
    if (!owner || !(await isCurrentDocument())) return null;
    return owner;
  }

  // Re-run inside the store's owner queue, immediately before the active
  // rename: the exact document must still be registered, and the gateway must
  // still name the same owner. Passed to the store, never to the renderer.
  function promotionGuard(owner) {
    return async () => (await isCurrentDocument()) && (await resolveOwner()) === owner;
  }

  async function open(request) {
    if (request !== undefined) return fail("unsupported-input");
    const owner = await session();
    if (!owner) return fail("not-authenticated");
    let snapshot;
    try {
      snapshot = await store.open(owner);
    } catch (error) {
      return storeFailure(error);
    }
    if (!(await isCurrentDocument())) return fail("not-authenticated");
    return { ok: true, snapshot };
  }

  async function save(request) {
    if (!hasExactKeys(request, ["snapshotId", "record"])) return fail("unsupported-input");
    if (!isSnapshotId(request.snapshotId) || !isRecord(request.record)) {
      return fail("unsupported-input");
    }
    const owner = await session();
    if (!owner) return fail("not-authenticated");
    // A fresh pair, so nothing rides along on the caller's object.
    const record = { student: request.record.student, status: request.record.status };
    let snapshot;
    try {
      snapshot = await store.save(owner, request.snapshotId, record);
    } catch (error) {
      return storeFailure(error);
    }
    if (!(await isCurrentDocument())) return fail("not-authenticated");
    return { ok: true, snapshot };
  }

  async function edit(request) {
    if (!hasExactKeys(request, ["snapshotId", "brief"])) return fail("unsupported-input");
    const { snapshotId, brief } = request;
    if (!isSnapshotId(snapshotId)
        || typeof brief !== "string"
        || brief.trim().length === 0
        || brief.length > MAX_BRIEF_CHARS) {
      return fail("unsupported-input");
    }

    const owner = await session();
    if (!owner) return fail("not-authenticated");
    if (editing.has(owner)) return fail("busy");
    editing.add(owner);
    try {
      return await runEdit(owner, snapshotId, brief);
    } finally {
      editing.delete(owner);
    }
  }

  async function runEdit(owner, snapshotId, brief) {
    // The edit is tied to the snapshot the renderer saw. An older one is stale
    // before the worker is even asked.
    let active;
    try {
      active = await store.open(owner);
    } catch (error) {
      return storeFailure(error);
    }
    if (!active || active.snapshotId !== snapshotId) return fail("stale-snapshot");
    if (!(await isCurrentDocument())) return fail("not-authenticated");

    let feedback = null;
    let checks;
    for (let attempt = 0; attempt < proposals; attempt += 1) {
      let proposal;
      try {
        proposal = await propose({ brief, feedback });
      } catch {
        // The pinned worker is unavailable. There is no second provider.
        return fail("verification-unavailable");
      }
      if (!(await isCurrentDocument())) return fail("not-authenticated");
      if (!isProposal(proposal)) {
        feedback = [INVALID_OPERATION];
        continue;
      }

      // The candidate is stamped from the reviewed template only; the proposal
      // merely selects one reviewed operation.
      const candidate = renderAttendance({
        operation: proposal.operation,
        status: proposal.status,
      });

      let verdict;
      try {
        verdict = await verify({ source: candidate.source, records: active.records });
      } catch {
        return fail("verification-unavailable");
      }
      if (!(await isCurrentDocument())) return fail("not-authenticated");

      if (verdict?.status === "blocked") return fail("verification-unavailable", verdict.checks);
      if (verdict?.status !== "passed") {
        checks = verdict?.checks;
        feedback = failedIdentifiers(verdict);
        continue;
      }

      let snapshot;
      try {
        // The store re-checks the snapshot revision and runs the combined
        // guard inside its owner queue, immediately before the active rename.
        snapshot = await store.promote(owner, snapshotId, candidate, promotionGuard(owner));
      } catch (error) {
        return storeFailure(error);
      }
      // A true race after the rename cannot be undone; the queue guard is the
      // authoritative gate. This last read only keeps a page that navigated
      // away during the commit from learning the outcome.
      if (!(await isCurrentDocument())) return fail("not-authenticated");
      return { ok: true, snapshot, checks: verdict.checks };
    }
    return fail("verification-failed", checks);
  }

  return { open, save, edit };
}
