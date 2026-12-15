// Durable loopback-preview stand-in for the Chat build routes.
//
// The synthetic preview (workspace-preview.mjs) has no MongoDB, so saved
// websites live as one JSON document per build under
// `<NEXUS_DATA_DIR>/builds/<sha256(owner)>/<id>.json` — the same per-port
// data directory the frontend preview script provisions, and the same
// owner-keyed layout the agent's project store uses. A restart recreates
// the router over the same directory and the saved builds are still there.
//
// The wire behavior mirrors the production Chat service exactly, by
// construction: ids/bodies are validated with the Chat schemas, version
// math comes from the shared buildVersions functions, appends require the
// agent header, and stale writes answer 409 BUILD_CONFLICT. The handlers
// never trust an owner from the payload — identity is the verified
// `x-user-id` header, overwritten by the gateway on the browser path and
// forwarded by the agent on the internal path.

import { createHash, randomBytes } from "node:crypto";
import { mkdir, readFile, readdir, rename, rm, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import path from "node:path";
import express from "express";
import { validate } from "../../shared/http/validate.mjs";
import { fail } from "../../shared/http/errors.mjs";
import { errorHandler } from "../../shared/http/errorHandler.mjs";
import { BuildVersionError, buildDetail, buildSummary, nextBuild } from "../../shared/buildVersions.mjs";
import { chatSchemas } from "../../services/chat/schemas.js";

const ID_PATTERN = /^[0-9a-f]{24}$/i;

// Shared with the production Chat service: builds may be several MB of HTML,
// so this router parses up to the same 5 MB bound (and answers JSON 413
// past it) instead of the preview's smaller generic limits.
const BUILD_JSON_LIMIT = "5mb";

const newId = () => randomBytes(12).toString("hex");
const ownerKey = (userId) => createHash("sha256").update(userId).digest("hex");

// One queue per file: every read-modify-write of a build document runs
// inside it, so two concurrent edits of the same site cannot both read the
// same base version — the loser sees the winner's version and conflicts.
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
  // target open; retry a few times before giving up (as the project store).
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

function createStore(dataDir) {
  const root = path.join(dataDir || process.env.NEXUS_DATA_DIR || path.join(homedir(), ".nexus"), "builds");
  const ownerDir = (userId) => path.join(root, ownerKey(userId));
  // Ids are issued lowercase hex; normalize lookups so an uppercased id
  // still resolves (on disk the filename is case-sensitive).
  const fileFor = (userId, id) => path.join(ownerDir(userId), `${String(id).toLowerCase()}.json`);

  return {
    async list(userId) {
      let names;
      try {
        names = await readdir(ownerDir(userId));
      } catch (error) {
        if (error.code === "ENOENT") return [];
        throw error;
      }
      const docs = [];
      for (const name of names) {
        if (!name.endsWith(".json") || !ID_PATTERN.test(name.slice(0, -5))) continue;
        const doc = await readJson(path.join(ownerDir(userId), name));
        if (doc) docs.push(doc);
      }
      return docs.sort((a, b) => (Date.parse(b.updatedAt) || 0) - (Date.parse(a.updatedAt) || 0));
    },

    get(userId, id) {
      const file = fileFor(userId, id);
      return serialized(file, () => readJson(file));
    },

    // Creates the document unless the id is already taken (null then).
    create(userId, doc) {
      const file = fileFor(userId, doc._id);
      return serialized(file, async () => {
        if (await readJson(file)) return null;
        await atomicWrite(file, JSON.stringify(doc));
        return doc;
      });
    },

    // Reads, changes and writes one document inside its queue. `change`
    // returning a document persists it; throwing (e.g. a version conflict
    // from nextBuild) aborts the write and leaves the file untouched.
    // Answers null when the build does not exist for this owner.
    update(userId, id, change) {
      const file = fileFor(userId, id);
      return serialized(file, async () => {
        const current = await readJson(file);
        if (!current) return null;
        const next = await change(current);
        await atomicWrite(file, JSON.stringify(next));
        return next;
      });
    },

    remove(userId, id) {
      const file = fileFor(userId, id);
      return serialized(file, async () => {
        if (!(await readJson(file))) return false;
        await rm(file);
        return true;
      });
    },
  };
}

// Mirrors the production controller: shared-build errors carry their wire
// shape ({code, message, retryable} + status) and must not fall through to
// the generic handler, which does not know BUILD_CONFLICT.
function sendBuildError(res, err) {
  if (err instanceof BuildVersionError) {
    return res.status(err.status).json({ code: err.code, message: err.message, retryable: err.retryable });
  }
  throw err;
}

const userIdOf = (req) => {
  const userId = req.headers["x-user-id"];
  return userId ? String(userId) : null;
};

export function createPreviewBuildsRouter({ dataDir } = {}) {
  const store = createStore(dataDir);
  const router = express.Router();
  router.use(express.json({ limit: BUILD_JSON_LIMIT }));

  router.get("/", async (req, res) => {
    const userId = userIdOf(req);
    if (!userId) return fail(res, "NOT_AUTHENTICATED");
    const builds = await store.list(userId);
    res.json({ builds: builds.map((doc) => buildSummary(doc)) });
  });

  router.post("/", validate(chatSchemas.createBuild), async (req, res) => {
    const userId = userIdOf(req);
    if (!userId) return fail(res, "NOT_AUTHENTICATED");
    const { prompt, files, modelUsed, title } = req.valid.body;
    const now = new Date();
    const base = {
      userId,
      title: title || prompt.slice(0, 60),
      prompt,
      files: files || [],
      modelUsed: modelUsed || "auto",
      version: 1,
      history: [],
      createdAt: now,
      updatedAt: now,
    };
    let doc = null;
    for (let attempt = 0; attempt < 5 && !doc; attempt += 1) {
      doc = await store.create(userId, { ...base, _id: newId() });
    }
    if (!doc) throw new Error("could not allocate a build id");
    res.status(201).json({ build: buildDetail(doc) });
  });

  router.get("/:id", validate(chatSchemas.conversationId), async (req, res) => {
    const userId = userIdOf(req);
    if (!userId) return fail(res, "NOT_AUTHENTICATED");
    const doc = await store.get(userId, req.valid.params.id);
    if (!doc) return fail(res, "NOT_FOUND", "Build session not found");
    res.json({ build: buildDetail(doc) });
  });

  router.get("/:id/versions/:version", validate(chatSchemas.buildVersionParams), async (req, res) => {
    const userId = userIdOf(req);
    if (!userId) return fail(res, "NOT_AUTHENTICATED");
    const doc = await store.get(userId, req.valid.params.id);
    if (!doc) return fail(res, "NOT_FOUND", "Build session not found");
    try {
      res.json({ build: buildDetail(doc, req.valid.params.version) });
    } catch (err) {
      sendBuildError(res, err);
    }
  });

  // Reads, computes and writes inside the per-file queue. A missing or
  // foreign build answers null from the store (404 here); a stale
  // expectedVersion throws from nextBuild (409) before any write.
  async function applyChange(req, res, change) {
    const userId = userIdOf(req);
    if (!userId) {
      fail(res, "NOT_AUTHENTICATED");
      return null;
    }
    try {
      return await store.update(userId, req.valid.params.id, (doc) =>
        nextBuild(doc, { ...change, updatedAt: new Date() })
      );
    } catch (err) {
      sendBuildError(res, err);
      return null;
    }
  }

  router.post(
    "/:id/versions",
    validate({ params: chatSchemas.conversationId.params, body: chatSchemas.appendBuildVersion.body }),
    async (req, res) => {
      if (!userIdOf(req)) return fail(res, "NOT_AUTHENTICATED");
      // Agent-only, strict check matching production: the gateway strips
      // this header from browser requests, so a browser cannot forge it.
      if (req.headers["x-from-agent"] !== "true") {
        return fail(res, "FORBIDDEN", "Build versions are saved through /agent/run.");
      }
      const updated = await applyChange(req, res, { kind: "append", ...req.valid.body });
      if (!updated) {
        if (!res.writableEnded) fail(res, "NOT_FOUND", "Build session not found");
        return;
      }
      res.status(200).json({ build: buildDetail(updated) });
    }
  );

  router.post(
    "/:id/restore",
    validate({ params: chatSchemas.conversationId.params, body: chatSchemas.restoreBuild.body }),
    async (req, res) => {
      const updated = await applyChange(req, res, { kind: "restore", ...req.valid.body });
      if (!updated) {
        if (!res.writableEnded) fail(res, "NOT_FOUND", "Build session not found");
        return;
      }
      res.status(200).json({ build: buildDetail(updated) });
    }
  );

  router.delete("/:id", validate(chatSchemas.conversationId), async (req, res) => {
    const userId = userIdOf(req);
    if (!userId) return fail(res, "NOT_AUTHENTICATED");
    if (!(await store.remove(userId, req.valid.params.id))) {
      return fail(res, "NOT_FOUND", "Build session not found");
    }
    res.json({ message: "Deleted", buildId: req.valid.params.id });
  });

  // JSON parse / too-large failures from the parser above, and anything a
  // handler threw, answer in the shared preview error shape.
  router.use(errorHandler);
  return router;
}
