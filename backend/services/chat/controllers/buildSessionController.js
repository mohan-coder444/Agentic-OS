import BuildSession from "../models/BuildSession.js";
import { fail } from "../../../shared/http/errors.mjs";
import {
  buildDetail,
  buildSummary,
  nextBuild,
  BuildVersionError,
} from "../../../shared/buildVersions.mjs";

// Identity comes only from the gateway, which verifies the session and sets
// x-user-id (spec §3). This service is reachable only on the Docker network.
async function getUserFromSession(req) {
  const userId = req.headers["x-user-id"];
  return userId ? { userId: String(userId) } : null;
}

function toPlain(doc) {
  if (!doc) return doc;
  return typeof doc.toObject === "function" ? doc.toObject() : doc;
}

// BuildVersionError carries its own wire shape ({code, message, retryable}
// plus status). The shared error handler only passes through codes it knows
// and BUILD_CONFLICT is build-specific, so handlers answer it here.
function sendBuildError(res, err) {
  if (err instanceof BuildVersionError) {
    return res.status(err.status).json({
      code: err.code,
      message: err.message,
      retryable: err.retryable,
    });
  }
  throw err;
}

// The atomic write guard: owner + expected version in ONE MongoDB filter, so
// a single findOneAndUpdate either applies the whole change or matches
// nothing. A legacy document has no `version` field stored at all, and
// `{version: 1}` does not match a missing field — hence the `$exists: false`
// branch for expectedVersion 1. That branch is race-safe: the winning write
// sets version to 2, after which neither branch can match the loser.
// Exported for tests.
export function buildVersionFilter(id, userId, expectedVersion) {
  if (expectedVersion === 1) {
    return {
      _id: id,
      userId,
      $or: [{ version: 1 }, { version: { $exists: false } }],
    };
  }
  return { _id: id, userId, version: expectedVersion };
}

// One conditional update applying a computed next document: replace the
// latest fields and push the former latest snapshot onto history together.
function conditionalUpdate(candidate) {
  const formerLatest = candidate.history[candidate.history.length - 1];
  return {
    $set: {
      version: candidate.version,
      prompt: candidate.prompt,
      modelUsed: candidate.modelUsed,
      files: candidate.files,
      updatedAt: candidate.updatedAt,
    },
    $push: { history: formerLatest },
  };
}

// Reads the current document, computes the next one with the shared pure
// rules (which enforce the expected version and the size limit before any
// write), then applies it with a single conditional update. Returns the
// updated plain document, or answers the request itself and returns null:
// 404 when the build is missing/foreign, 409 when a concurrent write won.
async function applyVersionChange(req, res, session, change) {
  const id = req.params.id;
  const current = await BuildSession.findOne({ _id: id, userId: session.userId });
  if (!current) {
    fail(res, "NOT_FOUND", "Build session not found");
    return null;
  }

  let candidate;
  try {
    candidate = nextBuild(toPlain(current), change);
  } catch (err) {
    sendBuildError(res, err);
    return null;
  }

  const updated = await BuildSession.findOneAndUpdate(
    buildVersionFilter(id, session.userId, change.expectedVersion),
    conditionalUpdate(candidate),
    { returnDocument: "after" }
  );
  if (!updated) {
    // The filter matched nothing: either the build vanished/is foreign
    // (404) or a concurrent write advanced the version first (409).
    const stillThere = await BuildSession.findOne({ _id: id, userId: session.userId });
    if (!stillThere) {
      fail(res, "NOT_FOUND", "Build session not found");
    } else {
      res.status(409).json({
        code: "BUILD_CONFLICT",
        message: "This build has changed since you loaded it. Reload it before editing again.",
        retryable: false,
      });
    }
    return null;
  }
  return toPlain(updated);
}

function detailOf(doc, version) {
  return buildDetail(toPlain(doc), version);
}

// GET /builds — user's build sessions, most recent first, metadata only.
export const listBuildSessions = async (req, res) => {
  const session = await getUserFromSession(req);
  if (!session) return fail(res, "NOT_AUTHENTICATED");
  // Exclude `files` and `history` in the list view — a session can be
  // 30-50KB of HTML per version and the sidebar only needs id/title/version
  // to render. Version summaries ride along on the detail response instead.
  const builds = await BuildSession.find({ userId: session.userId })
    .select("-files -history")
    .sort({ updatedAt: -1 });
  res.json({ builds: builds.map((doc) => buildSummary(toPlain(doc))) });
};

// POST /builds — create a new build session at version 1. Called by the
// agent service (server-to-server) after a successful coding generation,
// and directly by the frontend if the user ever wants to save a bare prompt
// without files.
export const createBuildSession = async (req, res) => {
  const session = await getUserFromSession(req);
  if (!session) return fail(res, "NOT_AUTHENTICATED");
  const { prompt, files, modelUsed, title } = req.valid.body;
  const build = await BuildSession.create({
    userId: session.userId,
    prompt,
    files: files || [],
    modelUsed: modelUsed || "auto",
    version: 1,
    history: [],
    // Auto-derive a title from the prompt if the caller didn't supply one.
    // Matches how Conversation titles get filled in.
    title: title || prompt.slice(0, 60),
  });
  res.status(201).json({ build: detailOf(build) });
};

// GET /builds/:id — latest version, full build with files (for the IDE).
export const getBuildSession = async (req, res) => {
  const session = await getUserFromSession(req);
  if (!session) return fail(res, "NOT_AUTHENTICATED");
  const build = await BuildSession.findOne({ _id: req.params.id, userId: session.userId });
  if (!build) return fail(res, "NOT_FOUND", "Build session not found");
  res.json({ build: detailOf(build) });
};

// GET /builds/:id/versions/:version — one earlier snapshot, full files.
export const getBuildVersion = async (req, res) => {
  const session = await getUserFromSession(req);
  if (!session) return fail(res, "NOT_AUTHENTICATED");
  const build = await BuildSession.findOne({ _id: req.params.id, userId: session.userId });
  if (!build) return fail(res, "NOT_FOUND", "Build session not found");
  const version = req.valid?.params?.version ?? req.params.version;
  try {
    res.json({ build: detailOf(build, version) });
  } catch (err) {
    return sendBuildError(res, err);
  }
};

// Only the agent service may append a version. The gateway strips
// `x-from-agent` from every browser request, so a signed-in browser cannot
// forge it; the strict value check matches what the agent sends.
export function isAgentAppend(req) {
  return req.headers["x-from-agent"] === "true";
}

// POST /builds/:id/versions — agent-only save of an edited build. The body
// names the version the edit was based on; a stale base is a 409 and writes
// nothing.
export const appendBuildVersion = async (req, res) => {
  const session = await getUserFromSession(req);
  if (!session) return fail(res, "NOT_AUTHENTICATED");
  if (!isAgentAppend(req)) {
    return fail(res, "FORBIDDEN", "Build versions are saved through /agent/run.");
  }
  const { expectedVersion, prompt, files, modelUsed } = req.valid.body;
  const updated = await applyVersionChange(req, res, session, {
    kind: "append",
    expectedVersion,
    prompt,
    files,
    modelUsed,
  });
  if (!updated) return;
  res.status(200).json({ build: buildDetail(updated) });
};

// POST /builds/:id/restore — copy an earlier snapshot into a new latest
// version. No inference, nothing overwritten: the restored content becomes
// the newest version and every earlier version stays readable.
export const restoreBuildVersion = async (req, res) => {
  const session = await getUserFromSession(req);
  if (!session) return fail(res, "NOT_AUTHENTICATED");
  const { expectedVersion, version } = req.valid.body;
  const updated = await applyVersionChange(req, res, session, {
    kind: "restore",
    expectedVersion,
    version,
  });
  if (!updated) return;
  res.status(200).json({ build: buildDetail(updated) });
};

// DELETE /builds/:id — remove the whole build, all versions. Owner-scoped.
export const deleteBuildSession = async (req, res) => {
  const session = await getUserFromSession(req);
  if (!session) return fail(res, "NOT_AUTHENTICATED");
  const result = await BuildSession.deleteOne({
    _id: req.params.id,
    userId: session.userId,
  });
  if (!result?.deletedCount) return fail(res, "NOT_FOUND", "Build session not found");
  res.json({ message: "Deleted", buildId: req.params.id });
};
