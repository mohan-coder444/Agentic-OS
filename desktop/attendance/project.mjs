import { createHash, randomBytes } from "node:crypto";
import { mkdir, readFile, rename, unlink, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { BASE_REVISION_ID, BASE_SHA256, renderAttendance } from "./template.mjs";

const STORE_VERSION = 1;
const STUDENTS = ["Alex Demo", "Blair Demo"];
const STATUSES = ["present", "absent"];
const MAX_SOURCE_BYTES = 256 * 1024;

function failure(code, message) {
  const error = new Error(message);
  error.code = code;
  return error;
}

const sha256 = (value) => createHash("sha256").update(value).digest("hex");
const newSnapshotId = () => `snap-${randomBytes(16).toString("hex")}`;

function isOwner(owner) {
  return typeof owner === "string" && owner.length > 0 && owner.length <= 512;
}

function isRecord(record) {
  return record !== null && typeof record === "object" && !Array.isArray(record)
    && Object.keys(record).length === 2
    && Object.hasOwn(record, "student") && Object.hasOwn(record, "status")
    && STUDENTS.includes(record.student) && STATUSES.includes(record.status);
}

function isSnapshotId(value) {
  return typeof value === "string" && /^snap-[0-9a-f]{32}$/.test(value);
}

function checkOwner(owner) {
  if (!isOwner(owner)) throw failure("unsupported-input", "invalid attendance owner");
}

function checkRecord(record) {
  if (!isRecord(record)) throw failure("unsupported-input", "invalid attendance record");
}

function checkSnapshotId(snapshotId) {
  if (!isSnapshotId(snapshotId)) throw failure("unsupported-input", "invalid snapshot id");
}

// Source bytes come from the trusted renderer only. The store still checks the
// candidate against its own content hash so a caller cannot smuggle arbitrary
// code into the active project.
function checkRevision(revision) {
  if (revision === null || typeof revision !== "object" || Array.isArray(revision)
      || Object.keys(revision).length !== 2
      || !Object.hasOwn(revision, "source") || !Object.hasOwn(revision, "revisionId")
      || typeof revision.source !== "string" || revision.source.length === 0
      || Buffer.byteLength(revision.source) > MAX_SOURCE_BYTES
      || typeof revision.revisionId !== "string"
      || !/^(base|[0-9a-f]{64})$/.test(revision.revisionId)) {
    throw failure("unsupported-input", "invalid attendance revision");
  }
  const expected = revision.revisionId === BASE_REVISION_ID ? BASE_SHA256 : revision.revisionId;
  if (sha256(revision.source) !== expected) {
    throw failure("unsupported-input", "attendance revision does not match its source");
  }
}

function persistedRecords(value) {
  if (!Array.isArray(value) || !value.every(isRecord)) {
    throw failure("store-corrupt", "attendance records are invalid");
  }
  return value.map(({ student, status }) => ({ student, status }));
}

function copySnapshot({ snapshotId, revisionId, records, source }) {
  return {
    snapshotId,
    revisionId,
    records: records.map(({ student, status }) => ({ student, status })),
    source,
  };
}

// Owner-scoped attendance project store. Every owner gets an opaque directory
// under the app root; writes are serialized per owner and published by writing
// a temporary file in the same directory and renaming it over the active file.
export function createAttendanceStore(root) {
  if (typeof root !== "string" || root.length === 0) throw new TypeError("attendance store root required");
  const base = resolve(root);
  const locks = new Map();

  function ownerPaths(owner) {
    const directory = join(base, "owners", sha256(owner));
    return {
      directory,
      active: join(directory, "active.json"),
      revision: (revisionId) => join(directory, "revisions", `${revisionId}.mjs`),
    };
  }

  function serial(owner, work) {
    const key = sha256(owner);
    const previous = locks.get(key) ?? Promise.resolve();
    const result = previous.then(work, work);
    locks.set(key, result.then(() => {}, () => {}));
    return result;
  }

  async function publish(path, data) {
    const temporary = `${path}.${randomBytes(8).toString("hex")}.tmp`;
    await writeFile(temporary, data, { encoding: "utf8", flag: "wx" });
    try {
      await rename(temporary, path);
    } catch (error) {
      await unlink(temporary).catch(() => {});
      throw error;
    }
  }

  async function readSource(paths, revisionId) {
    if (typeof revisionId !== "string" || !/^(base|[0-9a-f]{64})$/.test(revisionId)) {
      throw failure("store-corrupt", "attendance revision id is invalid");
    }
    let source;
    try {
      source = await readFile(paths.revision(revisionId), "utf8");
    } catch (error) {
      if (error.code === "ENOENT") throw failure("store-corrupt", "attendance revision is missing");
      throw error;
    }
    const expected = revisionId === BASE_REVISION_ID ? BASE_SHA256 : revisionId;
    if (sha256(source) !== expected) throw failure("store-corrupt", "attendance revision is corrupt");
    return source;
  }

  // Write-once revision storage. Re-publishing identical bytes is allowed; a
  // different payload under the same id means persisted state cannot be trusted.
  async function keepRevision(paths, revision) {
    const target = paths.revision(revision.revisionId);
    try {
      await writeFile(target, revision.source, { encoding: "utf8", flag: "wx" });
    } catch (error) {
      if (error.code !== "EEXIST") throw error;
      const existing = await readFile(target, "utf8").catch(() => {
        throw failure("store-corrupt", "attendance revision cannot be read");
      });
      if (existing !== revision.source) throw failure("store-corrupt", "attendance revision changed");
    }
  }

  async function readActive(paths) {
    let raw;
    try {
      raw = await readFile(paths.active, "utf8");
    } catch (error) {
      if (error.code === "ENOENT") return null;
      throw error;
    }
    let parsed;
    try {
      parsed = JSON.parse(raw);
    } catch {
      throw failure("store-corrupt", "attendance snapshot is not valid JSON");
    }
    if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)
        || parsed.version !== STORE_VERSION
        || !Object.hasOwn(parsed, "snapshotId") || !Object.hasOwn(parsed, "revisionId")
        || !Object.hasOwn(parsed, "records")
        || !isSnapshotId(parsed.snapshotId) || typeof parsed.revisionId !== "string") {
      throw failure("store-corrupt", "attendance snapshot is invalid");
    }
    const records = persistedRecords(parsed.records);
    const source = await readSource(paths, parsed.revisionId);
    return { snapshotId: parsed.snapshotId, revisionId: parsed.revisionId, records, source };
  }

  async function writeActive(paths, snapshot) {
    await publish(paths.active, JSON.stringify({
      version: STORE_VERSION,
      snapshotId: snapshot.snapshotId,
      revisionId: snapshot.revisionId,
      records: snapshot.records,
    }));
  }

  async function loadOrCreate(paths) {
    const existing = await readActive(paths);
    if (existing) return existing;
    const initial = renderAttendance(null);
    if (initial.revisionId !== BASE_REVISION_ID || sha256(initial.source) !== BASE_SHA256) {
      throw failure("store-corrupt", "reviewed attendance base is unavailable");
    }
    await mkdir(join(paths.directory, "revisions"), { recursive: true });
    await keepRevision(paths, initial);
    const created = {
      snapshotId: newSnapshotId(),
      revisionId: BASE_REVISION_ID,
      records: [],
      source: initial.source,
    };
    await writeActive(paths, created);
    return created;
  }

  return {
    async open(owner) {
      checkOwner(owner);
      return serial(owner, async () => {
        const paths = ownerPaths(owner);
        await mkdir(join(paths.directory, "revisions"), { recursive: true });
        return copySnapshot(await loadOrCreate(paths));
      });
    },

    async save(owner, expectedSnapshotId, record) {
      checkOwner(owner);
      checkSnapshotId(expectedSnapshotId);
      checkRecord(record);
      return serial(owner, async () => {
        const paths = ownerPaths(owner);
        await mkdir(join(paths.directory, "revisions"), { recursive: true });
        const active = await loadOrCreate(paths);
        if (active.snapshotId !== expectedSnapshotId) {
          throw failure("stale-snapshot", "attendance snapshot changed before save");
        }
        const records = active.records.map(({ student, status }) => ({ student, status }));
        const index = records.findIndex(({ student }) => student === record.student);
        if (index === -1) records.push({ student: record.student, status: record.status });
        else records[index] = { student: record.student, status: record.status };
        const next = {
          snapshotId: newSnapshotId(),
          revisionId: active.revisionId,
          records,
          source: active.source,
        };
        await writeActive(paths, next);
        return copySnapshot(next);
      });
    },

    async promote(owner, expectedSnapshotId, verifiedRevision, isCurrent) {
      checkOwner(owner);
      checkSnapshotId(expectedSnapshotId);
      checkRevision(verifiedRevision);
      if (typeof isCurrent !== "function") throw failure("unsupported-input", "invalid attendance guard");
      return serial(owner, async () => {
        const paths = ownerPaths(owner);
        await mkdir(join(paths.directory, "revisions"), { recursive: true });
        const active = await loadOrCreate(paths);
        if (active.snapshotId !== expectedSnapshotId) {
          throw failure("stale-snapshot", "attendance snapshot changed before promotion");
        }
        const current = isCurrent();
        if (current && typeof current.then === "function" ? !(await current) : !current) {
          throw failure("not-authenticated", "attendance session is no longer current");
        }
        await keepRevision(paths, verifiedRevision);
        const next = {
          snapshotId: newSnapshotId(),
          revisionId: verifiedRevision.revisionId,
          records: active.records,
          source: verifiedRevision.source,
        };
        await writeActive(paths, next);
        return copySnapshot(next);
      });
    },
  };
}
