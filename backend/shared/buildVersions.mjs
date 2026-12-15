// Shared build-version logic for website builds (grouped versions).
//
// Both the production Chat service (Mongoose documents, converted to plain
// objects with `toObject()`) and the loopback preview store (plain JSON
// documents) operate on PLAIN objects shaped like a BuildSession document:
//
//   { _id, userId?, title, version?, prompt, modelUsed, files,
//     history?, createdAt, updatedAt }
//
// Legacy documents predate versioning: they have no `version` field and no
// `history` field, and they read as version 1. Their single snapshot is the
// top-level prompt/files/modelUsed themselves.
//
// Invariants:
// - The latest version's files/prompt/modelUsed live at the top level.
// - `history` holds every earlier version as a full snapshot
//   { version, prompt, modelUsed, files, updatedAt }.
// - Every successful append or restore increments `version` by one and
//   appends the former latest to `history`. Nothing is ever evicted.
// - A write whose serialized document would exceed MAX_BUILD_BYTES is
//   refused (413) and the original document is left untouched.
//
// These functions are pure: they never mutate the document they are given
// and they return fresh objects the caller may mutate freely.

export const MAX_BUILD_BYTES = 8 * 1024 * 1024;

// Typed failure carrying the wire error shape ({ code, message, retryable }
// plus the HTTP status). Callers translate it into a response; do not throw
// it past a route without handling, because the shared error handler only
// passes through codes it knows and BUILD_CONFLICT is specific to builds.
export class BuildVersionError extends Error {
  constructor(status, code, message, retryable = false) {
    super(message);
    this.name = "BuildVersionError";
    this.status = status;
    this.code = code;
    this.retryable = retryable;
  }
}

const conflictError = () =>
  new BuildVersionError(
    409,
    "BUILD_CONFLICT",
    "This build has changed since you loaded it. Reload it before editing again."
  );

const versionNotFoundError = () =>
  new BuildVersionError(404, "NOT_FOUND", "Build version not found");

const tooLargeError = () =>
  new BuildVersionError(
    413,
    "PAYLOAD_TOO_LARGE",
    "This build is too large to save another version. Existing versions are preserved."
  );

const invalidError = (message) => new BuildVersionError(400, "INVALID_INPUT", message);

// The version a document currently is. Missing/invalid counts as the legacy
// version 1, which is how pre-versioning documents are read everywhere.
export function effectiveBuildVersion(doc) {
  const n = Number(doc?.version);
  return Number.isInteger(n) && n >= 1 ? n : 1;
}

function isObjectIdLike(value) {
  return (
    Boolean(value) &&
    typeof value === "object" &&
    value._bsontype === "ObjectId" &&
    typeof value.toHexString === "function"
  );
}

// Deep-clones plain data. Dates stay Dates; ObjectIds (from a Mongoose
// document that was not converted, or from toObject()) become hex strings;
// everything else is rebuilt as plain objects/arrays.
function cloneValue(value) {
  if (value instanceof Date) return new Date(value.getTime());
  if (Array.isArray(value)) return value.map(cloneValue);
  if (value && typeof value === "object") {
    if (isObjectIdLike(value)) return String(value);
    const out = {};
    for (const [key, val] of Object.entries(value)) out[key] = cloneValue(val);
    return out;
  }
  return value;
}

function cloneFiles(files) {
  if (files === undefined || files === null) return [];
  return cloneValue(files);
}

function snapshotOf(doc, version) {
  return {
    version,
    prompt: doc.prompt ?? "",
    modelUsed: doc.modelUsed ?? "auto",
    files: cloneFiles(doc.files),
    updatedAt: cloneValue(doc.updatedAt ?? doc.createdAt ?? new Date()),
  };
}

function historySnapshots(doc) {
  const raw = Array.isArray(doc.history) ? doc.history : [];
  return raw
    .map((entry) => {
      const copy = cloneValue(entry) || {};
      return {
        version: Number(copy.version),
        prompt: copy.prompt ?? "",
        modelUsed: copy.modelUsed ?? "auto",
        files: cloneFiles(copy.files),
        updatedAt: copy.updatedAt ?? cloneValue(doc.createdAt),
      };
    })
    .filter((entry) => Number.isInteger(entry.version) && entry.version >= 1)
    .sort((a, b) => a.version - b.version);
}

function summaryOf(snapshot) {
  return {
    version: snapshot.version,
    prompt: snapshot.prompt,
    modelUsed: snapshot.modelUsed,
    updatedAt: cloneValue(snapshot.updatedAt),
  };
}

function wireId(doc) {
  return doc._id === undefined || doc._id === null ? doc._id : String(doc._id);
}

// Metadata-only row for lists: effective version, no files, no history, no
// version summaries (the detail response carries those).
export function buildSummary(doc) {
  return {
    _id: wireId(doc),
    title: doc.title ?? "Untitled build",
    version: effectiveBuildVersion(doc),
    prompt: doc.prompt ?? "",
    modelUsed: doc.modelUsed ?? "auto",
    updatedAt: cloneValue(doc.updatedAt),
    createdAt: cloneValue(doc.createdAt),
  };
}

// The wire `Build` for one version of a document.
//
// Without `version`, returns the latest version (the top-level fields).
// With `version`, returns that snapshot's files/prompt/modelUsed/updatedAt
// under the requested version number; the top-level `createdAt` is always
// the document's own. Throws a typed 404 when the version does not exist.
//
// `versions` is the ascending summary list ({version, prompt, modelUsed,
// updatedAt}) covering every snapshot plus the latest; summaries never
// carry files. The raw `history` and the owner are never exposed.
export function buildDetail(doc, version) {
  if (!doc || typeof doc !== "object") throw versionNotFoundError();
  const current = effectiveBuildVersion(doc);
  const history = historySnapshots(doc);
  const latest = snapshotOf(doc, current);

  let selected = latest;
  if (version !== undefined && version !== null) {
    const wanted = Number(version);
    if (!Number.isInteger(wanted) || wanted < 1) throw versionNotFoundError();
    if (wanted !== current) {
      selected = history.find((entry) => entry.version === wanted) || null;
      if (!selected) throw versionNotFoundError();
    }
  }

  const versions = [...history, latest]
    .sort((a, b) => a.version - b.version)
    .map(summaryOf);

  return {
    _id: wireId(doc),
    title: doc.title ?? "Untitled build",
    version: selected.version,
    prompt: selected.prompt,
    modelUsed: selected.modelUsed,
    files: cloneFiles(selected.files),
    updatedAt: cloneValue(selected.updatedAt),
    createdAt: cloneValue(doc.createdAt),
    versions,
  };
}

function assertUsableFiles(files) {
  if (files === undefined || files === null) return [];
  if (!Array.isArray(files)) throw invalidError("files must be an array");
  for (const file of files) {
    if (!file || typeof file.name !== "string" || typeof file.content !== "string") {
      throw invalidError("each file needs a name and content");
    }
  }
  return cloneFiles(files);
}

// Computes the document after one append or restore, without mutating `doc`.
//
// `change` is the append or restore body:
//   append:  { expectedVersion, prompt, files, modelUsed }
//   restore: { expectedVersion, version }   // version = snapshot to copy
// An explicit `kind: "append" | "restore"` may be supplied; otherwise a
// change carrying `version` and no `files` is treated as a restore.
// `change.updatedAt` (or `change.now`) sets the new latest timestamp.
//
// Throws BuildVersionError: 400 INVALID_INPUT for a malformed change,
// 409 BUILD_CONFLICT when expectedVersion is stale, 404 NOT_FOUND when a
// restore target does not exist, and 413 PAYLOAD_TOO_LARGE when the
// resulting serialized document would exceed MAX_BUILD_BYTES. In every
// failure case the input document is untouched.
export function nextBuild(doc, change) {
  if (!doc || typeof doc !== "object") throw versionNotFoundError();
  if (!change || typeof change !== "object") throw invalidError("A build change is required");

  const expected = Number(change.expectedVersion);
  if (!Number.isInteger(expected) || expected < 1) {
    throw invalidError("expectedVersion must be a positive integer");
  }
  const current = effectiveBuildVersion(doc);
  if (expected !== current) throw conflictError();

  const kind =
    change.kind ??
    (change.version !== undefined && change.files === undefined ? "restore" : "append");

  let prompt;
  let files;
  let modelUsed;
  if (kind === "restore") {
    const targetVersion = Number(change.version ?? change.targetVersion);
    if (!Number.isInteger(targetVersion) || targetVersion < 1) {
      throw invalidError("version must be a positive integer");
    }
    const target =
      targetVersion === current
        ? snapshotOf(doc, current)
        : historySnapshots(doc).find((entry) => entry.version === targetVersion);
    if (!target) throw versionNotFoundError();
    prompt = target.prompt;
    files = cloneFiles(target.files);
    modelUsed = target.modelUsed ?? "auto";
  } else if (kind === "append") {
    if (typeof change.prompt !== "string" || change.prompt.length === 0) {
      throw invalidError("prompt is required");
    }
    prompt = change.prompt;
    files = assertUsableFiles(change.files);
    modelUsed = change.modelUsed ?? doc.modelUsed ?? "auto";
  } else {
    throw invalidError(`unknown build change kind: ${String(kind)}`);
  }

  const candidate = {
    ...cloneValue(doc),
    version: current + 1,
    prompt,
    modelUsed,
    files,
    history: [...historySnapshots(doc), snapshotOf(doc, current)],
    updatedAt: cloneValue(change.updatedAt ?? change.now ?? new Date()),
  };

  const bytes = new TextEncoder().encode(JSON.stringify(candidate)).length;
  if (bytes > MAX_BUILD_BYTES) throw tooLargeError();

  return candidate;
}
