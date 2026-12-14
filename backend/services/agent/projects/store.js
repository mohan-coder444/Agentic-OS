// File-backed project store. One JSON document per project under
// <dataDir>/projects/<sha256(owner)>/<projectId>.json. Every mutation of a
// document runs in a per-file queue and is written atomically (temp file,
// then rename), so concurrent requests cannot lose an update and a crash
// cannot leave half a file.

import { mkdir, readFile, readdir, rename, rm, writeFile } from "node:fs/promises";
import { createHash, randomBytes } from "node:crypto";
import { homedir } from "node:os";
import path from "node:path";

export const ID_PATTERN = /^[a-f0-9]{24}$/;
const LIST_CONCURRENCY = 4;

export function defaultDataDir() {
  return process.env.NEXUS_DATA_DIR || path.join(homedir(), ".nexus");
}

export function newId() {
  return randomBytes(12).toString("hex");
}

export function ownerKey(userId) {
  return createHash("sha256").update(userId).digest("hex");
}

const queues = new Map();

function serialized(key, task) {
  const previous = queues.get(key) || Promise.resolve();
  const run = previous.then(task, task);
  const settled = run.catch(() => {});
  queues.set(key, settled);
  settled.then(() => {
    if (queues.get(key) === settled) queues.delete(key);
  });
  return run;
}

async function atomicWrite(file, data) {
  await mkdir(path.dirname(file), { recursive: true });
  const temp = `${file}.${randomBytes(6).toString("hex")}.tmp`;
  await writeFile(temp, data);
  // Windows can refuse a rename while another handle briefly holds the
  // target open; retry a few times before giving up.
  for (let attempt = 0; ; attempt += 1) {
    try {
      await rename(temp, file);
      return;
    } catch (error) {
      if (attempt >= 5 || !["EPERM", "EBUSY", "EACCES"].includes(error.code)) {
        await rm(temp, { force: true });
        throw error;
      }
      await new Promise((resolve) => setTimeout(resolve, 20 * (attempt + 1)));
    }
  }
}

async function readJson(file) {
  try {
    return JSON.parse(await readFile(file, "utf8"));
  } catch (error) {
    if (error.code === "ENOENT") return null;
    throw error;
  }
}

export function createStore(dataDir) {
  const root = () => path.join(dataDir || defaultDataDir(), "projects");
  const ownerDir = (userId) => path.join(root(), ownerKey(userId));
  const fileFor = (userId, id) => path.join(ownerDir(userId), `${id}.json`);

  async function projectIds(userId) {
    let names;
    try {
      names = await readdir(ownerDir(userId));
    } catch (error) {
      if (error.code === "ENOENT") return [];
      throw error;
    }
    return names.filter((name) => name.endsWith(".json")).map((name) => name.slice(0, -5)).filter((id) => ID_PATTERN.test(id));
  }

  return {
    async count(userId) {
      return (await projectIds(userId)).length;
    },

    /**
     * Returns `{id, revision, definition, updatedAt}` summaries. Documents are
     * read LIST_CONCURRENCY at a time, and each full document is dropped as
     * soon as its summary is taken. `onRead` is a test hook.
     */
    async list(userId, { onRead } = {}) {
      const ids = await projectIds(userId);
      const summaries = [];
      let next = 0;
      const worker = async () => {
        while (next < ids.length) {
          const file = fileFor(userId, ids[next++]);
          const doc = await serialized(file, async () => {
            if (onRead) await onRead();
            return readJson(file);
          });
          if (doc) summaries.push({ id: doc.id, revision: doc.revision, definition: doc.definition, updatedAt: doc.updatedAt });
        }
      };
      await Promise.all(Array.from({ length: Math.min(LIST_CONCURRENCY, ids.length) }, worker));
      return summaries;
    },

    async get(userId, id) {
      if (!ID_PATTERN.test(id)) return null;
      const file = fileFor(userId, id);
      return serialized(file, () => readJson(file));
    },

    /** Creates a new document. Fails with `null` if the id already exists. */
    async create(userId, doc) {
      const file = fileFor(userId, doc.id);
      return serialized(file, async () => {
        if (await readJson(file)) return null;
        await atomicWrite(file, JSON.stringify(doc));
        return doc;
      });
    },

    /**
     * Reads, changes and writes a document inside its queue. `change` gets
     * the current document and returns the next one, or throws to abort.
     * Answers `null` when the project does not exist.
     */
    async update(userId, id, change) {
      if (!ID_PATTERN.test(id)) return null;
      const file = fileFor(userId, id);
      return serialized(file, async () => {
        const current = await readJson(file);
        if (!current) return null;
        const next = await change(current);
        await atomicWrite(file, JSON.stringify(next));
        return next;
      });
    },

    /** Serializes project creation per owner, so the per-user limit holds. */
    forOwner(userId, task) {
      return serialized(ownerDir(userId), task);
    },
  };
}
