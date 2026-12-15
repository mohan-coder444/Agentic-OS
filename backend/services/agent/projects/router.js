// Project API, mounted by the service at /projects. Identity comes only from
// the gateway's x-user-id header. Every answer is JSON; failures answer
// `{ message, checks? }`.

import express from "express";
import { validateDefinition, validateChange, invalid } from "./definition.js";
import { validateValues } from "./records.js";
import { renderFiles } from "./files.js";
import { runChecks, checksPassed, requiredChecks } from "./checks.js";
import { createStore, newId, ID_PATTERN } from "./store.js";

export const PROJECT_LIMITS = Object.freeze({ projectsPerUser: 50, recordsPerProject: 5000, history: 50, userId: 200 });

function httpError(status, message, extra) {
  const err = new Error(message);
  err.status = status;
  if (extra) Object.assign(err, extra);
  return err;
}

function isPlainObject(value) {
  return value !== null && typeof value === "object" && !Array.isArray(value) && Object.getPrototypeOf(value) === Object.prototype;
}

function body(req, keys) {
  const value = req.body;
  if (!isPlainObject(value)) throw invalid("The request body must be a JSON object.");
  for (const key of Reflect.ownKeys(value)) {
    if (!keys.includes(key)) throw invalid(`Unexpected key "${String(key)}" in the request body.`);
  }
  return value;
}

function revisionOf(value) {
  if (!Number.isSafeInteger(value) || value < 1) throw invalid("revision must be a positive integer.");
  return value;
}

function userOf(req) {
  const userId = req.headers["x-user-id"];
  if (typeof userId !== "string" || !userId.trim() || userId.length > PROJECT_LIMITS.userId) {
    throw httpError(401, "Not authenticated");
  }
  return userId;
}

function toProject(doc) {
  return {
    id: doc.id,
    title: doc.definition.title,
    revision: doc.revision,
    definition: doc.definition,
    history: doc.history,
    checks: doc.checks,
    files: renderFiles(doc.definition),
  };
}

const notFound = () => httpError(404, "That project was not found for your account.");
const stale = () => httpError(409, "This project changed since you opened it. Reload it, then apply your change again.");

function failedChecks(checks) {
  return httpError(422, `Checks failed: ${checks.filter((c) => !c.ok).map((c) => c.name).join(", ")}. The saved version is unchanged.`, { checks });
}

export function createProjectsRouter({ dataDir } = {}) {
  const store = createStore(dataDir);
  const router = express.Router();
  // Skipped when the app already parsed the body; present so parse failures
  // reach this router's error handler in any mount.
  router.use(express.json({ limit: "1mb" }));
  router.use((req, res, next) => {
    req.userId = userOf(req);
    next();
  });

  router.get("/", async (req, res) => {
    const docs = await store.list(req.userId);
    docs.sort((a, b) => (a.updatedAt < b.updatedAt ? 1 : a.updatedAt > b.updatedAt ? -1 : 0));
    res.json({ projects: docs.map((doc) => ({ id: doc.id, title: doc.definition.title, revision: doc.revision })) });
  });

  router.post("/", async (req, res) => {
    const { definition: raw } = body(req, ["definition"]);
    const definition = validateDefinition(raw);
    const checks = runChecks(definition);
    if (!checksPassed(checks, requiredChecks(false))) throw failedChecks(checks);
    const doc = await store.forOwner(req.userId, async () => {
      if ((await store.count(req.userId)) >= PROJECT_LIMITS.projectsPerUser) {
        throw invalid(`You can keep up to ${PROJECT_LIMITS.projectsPerUser} projects.`);
      }
      const now = new Date().toISOString();
      return store.create(req.userId, {
        id: newId(),
        revision: 1,
        definition,
        history: [{ revision: 1, definition }],
        checks,
        records: [],
        createdAt: now,
        updatedAt: now,
      });
    });
    if (!doc) throw httpError(500, "Could not allocate a project id.");
    res.status(201).json({ project: toProject(doc) });
  });

  router.get("/:id", async (req, res) => {
    const doc = await store.get(req.userId, req.params.id);
    if (!doc) throw notFound();
    res.json({ project: toProject(doc) });
  });

  router.put("/:id", async (req, res) => {
    if (!ID_PATTERN.test(req.params.id)) throw notFound();
    const input = body(req, ["definition", "revision"]);
    const revision = revisionOf(input.revision);
    const definition = validateDefinition(input.definition);
    const doc = await store.update(req.userId, req.params.id, (current) => {
      if (current.revision !== revision) throw stale();
      const checks = runChecks(definition, { previous: current.definition, records: current.records });
      if (!checksPassed(checks, requiredChecks(true))) throw failedChecks(checks);
      validateChange(current.definition, definition);
      const next = current.revision + 1;
      return {
        ...current,
        revision: next,
        definition,
        history: [...current.history, { revision: next, definition }].slice(-PROJECT_LIMITS.history),
        checks,
        updatedAt: new Date().toISOString(),
      };
    });
    if (!doc) throw notFound();
    res.json({ project: toProject(doc) });
  });

  router.get("/:id/records", async (req, res) => {
    const doc = await store.get(req.userId, req.params.id);
    if (!doc) throw notFound();
    res.json({ records: doc.records });
  });

  router.post("/:id/records", async (req, res) => {
    if (!ID_PATTERN.test(req.params.id)) throw notFound();
    const input = body(req, ["revision", "values"]);
    const revision = revisionOf(input.revision);
    let record;
    const doc = await store.update(req.userId, req.params.id, (current) => {
      if (current.revision !== revision) throw stale();
      if (current.records.length >= PROJECT_LIMITS.recordsPerProject) {
        throw invalid(`A project can keep up to ${PROJECT_LIMITS.recordsPerProject} records.`);
      }
      record = { id: newId(), values: validateValues(current.definition, input.values) };
      return { ...current, records: [...current.records, record], updatedAt: new Date().toISOString() };
    });
    if (!doc) throw notFound();
    res.status(201).json({ record });
  });

  // No revision check: records belong to the project, not to a definition
  // revision, and removing one can't conflict with a schema change. Adding
  // checks the revision because values are validated against that definition.
  router.delete("/:id/records/:recordId", async (req, res) => {
    if (!ID_PATTERN.test(req.params.id)) throw notFound();
    let found = false;
    const doc = await store.update(req.userId, req.params.id, (current) => {
      const records = current.records.filter((record) => record.id !== req.params.recordId);
      found = records.length !== current.records.length;
      if (!found) throw httpError(404, "That record no longer exists.");
      return { ...current, records, updatedAt: new Date().toISOString() };
    });
    if (!doc) throw notFound();
    res.json({ ok: true });
  });

  // Answers this router's failures in its own documented shape.
  router.use((err, req, res, next) => {
    let status = Number.isInteger(err?.status) && err.status >= 400 && err.status < 600 ? err.status : 500;
    let message = typeof err?.message === "string" ? err.message : "";
    if (err?.type === "entity.parse.failed") message = "Body is not valid JSON.";
    else if (err?.type === "entity.too.large") message = "Request body is too large.";
    if (status >= 500) {
      console.error("[projects]", err);
      status = 500;
      message = "Something went wrong on the server.";
    }
    const payload = { message };
    if (Array.isArray(err?.checks)) payload.checks = err.checks;
    res.status(status).json(payload);
  });

  return router;
}

export default createProjectsRouter();
