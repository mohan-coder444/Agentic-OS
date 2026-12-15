import { graph } from "../graph/graph.js";
import axios from "axios";
import { addMessage, getMemory, invalidateMemory, setMemory, MAX_HISTORY_MESSAGES } from "../config/memory.js";
import { checkAgentLimit } from "../config/agentLimits.js";
import { AgentError, AGENT_ERROR_CODES } from "../utils/agentError.js";
import { fail } from "../../../shared/http/errors.mjs";

// The controller's collaborators. Production wires the real ones; the test
// seam below swaps in fakes so the save order can be asserted without a
// database, Redis or the network. Each call goes through `deps`.
const realDeps = { graph, addMessage, getMemory, invalidateMemory, setMemory, axios, checkAgentLimit };
let deps = { ...realDeps };

// Test-only seam: replaces the collaborators above with fakes. Production
// code never calls these.
export function __setControllerDepsForTest(overrides = {}) {
  deps = { ...realDeps, ...overrides };
}

// Test-only seam: puts the real collaborators back.
export function __resetControllerDepsForTest() {
  deps = { ...realDeps };
}

// The codes the controller may answer with (spec §3.1): the agent's own codes
// plus the rate limit the limiter throws. Anything else is INTERNAL.
const ANSWERABLE_CODES = new Set([...AGENT_ERROR_CODES, "RATE_LIMITED"]);

// The answer for a failure the client cannot act on: a fixed message, no
// detail from the original error.
function internalFailure() {
  return {
    status: 500,
    body: {
      message: "Something went wrong on the server.",
      code: "INTERNAL",
      retryable: false,
    },
  };
}

// The one stale-build answer, matching the Chat service's BUILD_CONFLICT
// wire shape exactly. The message is fixed here, never upstream text, so a
// Chat error body cannot leak storage detail through this service.
function sendBuildConflict(res) {
  return res.status(409).json({
    message: "This build has changed since you loaded it. Reload it before editing again.",
    code: "BUILD_CONFLICT",
    retryable: false,
  });
}

// What may be logged about an upstream Chat failure: a status or a transport
// code only, never the error message or body.
function upstreamLabel(err) {
  return err?.response?.status ?? err?.code ?? "unknown";
}

// Identity comes only from the gateway, which verifies the session and sets
// x-user-id (spec §3). This service is reachable only on the Docker network.
async function getUser(req) {
  const userId = req.headers["x-user-id"];
  return userId ? { userId: String(userId) } : null;
}

// Turns a failure into the HTTP answer. An AgentError keeps its own status,
// code and retryable flag; a rate limit keeps its extra fields; anything
// else becomes a 500 that hides the original message.
//
// Only the spec's own vocabulary (spec §3.1) is passed through. An error from
// a dependency that happens to carry a status and a code is not ours to
// answer, and an AgentError with a code outside the table is our own
// mistake — both become INTERNAL.
export function decideFailure(err) {
  if (err instanceof AgentError || err?.code === "RATE_LIMITED") {
    if (err instanceof AgentError && !ANSWERABLE_CODES.has(err.code)) {
      console.error("agent error:", err);
      return internalFailure();
    }
    const body = {
      message: err.message,
      code: err.code,
      retryable: err.retryable === true,
    };
    if (err.resetIn !== undefined) body.resetIn = err.resetIn;
    if (err.agent !== undefined) body.agent = err.agent;
    if (err.limit !== undefined) body.limit = err.limit;
    return { status: err.status ?? 500, body };
  }
  console.error("agent error:", err);
  return internalFailure();
}

// True when this request must store the user's message. A retry re-sends
// the same prompt after a failure, and the message is already stored.
export function shouldSaveUserMessage({ retry, conversationId }) {
  return Boolean(conversationId) && retry !== true;
}

const CHAT_TIMEOUT_MS = 10_000;

async function readChatHistory(url, headers) {
  const response = await deps.axios.get(url, { headers, timeout: CHAT_TIMEOUT_MS });
  const messages = response.data?.messages;
  if (!Array.isArray(messages)) throw new Error("Chat returned invalid history");
  return messages.slice(-MAX_HISTORY_MESSAGES).map(({ role, content }) => ({ role, content }));
}

export const runAgent = async (req, res) => {
  const user = await getUser(req);
  if (!user) return fail(res, "NOT_AUTHENTICATED");
  const { prompt, conversationId, agent, fileName, fileType, model, extractedText, retry, buildId, expectedVersion } = req.valid.body;

  // A saved-website edit is a paired buildId + expectedVersion on an explicit
  // coding request without a conversation (the schema enforces this too;
  // checked here again so a direct call can't slip an unpaired or
  // misdirected edit through to inference). Files are never read from the
  // body: the current saved files are fetched from Chat below.
  const hasBuildId = buildId !== undefined && buildId !== null && buildId !== "";
  const hasExpectedVersion = expectedVersion !== undefined && expectedVersion !== null;
  const isEdit = hasBuildId || hasExpectedVersion;
  if (isEdit) {
    if (hasBuildId !== hasExpectedVersion) {
      return fail(res, "INVALID_INPUT", "buildId and expectedVersion must be sent together to edit a saved website.");
    }
    if (typeof buildId !== "string" || !Number.isInteger(expectedVersion) || expectedVersion < 1) {
      return fail(res, "INVALID_INPUT", "buildId and a positive whole-number expectedVersion are required to edit a saved website.");
    }
    if (conversationId) {
      return fail(res, "INVALID_INPUT", "A saved website edit cannot be part of a conversation. Remove the conversation, or start a new build.");
    }
    if (agent?.toLowerCase() !== "coding") {
      return fail(res, "INVALID_INPUT", "Editing a saved website needs the coding agent. Choose Coding, then send the edit again.");
    }
  }

  // Rate limit on the requested agent. "auto" falls into the chat bucket —
  // generous (20/min) and avoids charging users for routing decisions.
  try {
    const limitAgent = agent && agent !== "auto" ? agent.toLowerCase() : "chat";
    await deps.checkAgentLimit(limitAgent, user.userId);
  } catch (err) {
    if (err.status === 429) {
      return res.status(429).json({
        message: err.message,
        code: "RATE_LIMITED",
        retryable: true,
        resetIn: err.resetIn,
        agent: err.agent,
        limit: err.limit,
      });
    }
    console.warn("[agent] rate limit check failed, allowing request:", err.message);
  }

  try {
    let history = [];
    let cacheHistory = false;
    if (conversationId) {
      const url = `${process.env.CHAT_SERVICE_URL}/conversations/${conversationId}/messages`;
      const headers = { "x-user-id": user.userId };
      const saveUserMessage = shouldSaveUserMessage({ retry, conversationId });
      try {
        // Chat checks ownership on both routes. A retry uses authoritative
        // history without posting the prompt again or consulting the cache.
        if (saveUserMessage) {
          await deps.axios.post(url, { content: prompt }, {
            headers: { ...headers, "x-from-agent": "true" },
            timeout: CHAT_TIMEOUT_MS,
          });
        } else {
          history = await readChatHistory(url, headers);
        }
      } catch (err) {
        if (err.response?.status === 404) return fail(res, "NOT_FOUND", "Conversation not found");
        console.warn("[agent] chat storage unavailable:", err.response?.status ?? err.code ?? "unknown");
        return fail(res, "SERVICE_UNAVAILABLE");
      }

      if (saveUserMessage) {
        const cached = await deps.getMemory(conversationId, user.userId);
        const userMessage = { role: "user", content: prompt };
        cacheHistory = true;
        if (cached !== null) {
          history = [...cached, userMessage].slice(-MAX_HISTORY_MESSAGES);
        } else {
          try {
            // On an initial cold turn, chat already included the saved prompt.
            history = await readChatHistory(url, headers);
          } catch (err) {
            if (err.response?.status === 404) return fail(res, "NOT_FOUND", "Conversation not found");
            // The prompt is already saved. Keep going without caching partial
            // context or returning a pre-save 503 that would repeat the write.
            cacheHistory = false;
            history = [userMessage];
            console.warn("[agent] chat history unavailable after saving prompt");
          }
        }
        if (cacheHistory) {
          await deps.setMemory(conversationId, user.userId, history);
        }
      }
    }
    // Resolve the edit's base site before any inference. Chat answers the
    // owner-scoped GET with the gateway-verified x-user-id, so a foreign or
    // missing build is a 404 and a version that has moved on is a 409 —
    // either way the model is never called for a site we cannot edit.
    // A legacy build carries no version field and reads as version 1, the
    // same rule the Chat service applies when it serves the detail.
    let baseFilesForEdit;
    if (isEdit) {
      let fetched;
      try {
        const response = await deps.axios.get(`${process.env.CHAT_SERVICE_URL}/builds/${encodeURIComponent(buildId)}`, {
          headers: { "x-user-id": user.userId },
          timeout: CHAT_TIMEOUT_MS,
        });
        fetched = response.data?.build;
      } catch (err) {
        if (err.response?.status === 404) return fail(res, "NOT_FOUND", "Build session not found");
        console.warn("[agent] build lookup unavailable:", upstreamLabel(err));
        return fail(res, "SERVICE_UNAVAILABLE");
      }
      if (!fetched || typeof fetched !== "object" || Array.isArray(fetched)) {
        console.warn("[agent] build lookup returned no build");
        return fail(res, "SERVICE_UNAVAILABLE");
      }
      if (fetched._id !== undefined && fetched._id !== null && String(fetched._id) !== String(buildId)) {
        console.warn("[agent] build lookup returned a different build");
        return fail(res, "SERVICE_UNAVAILABLE");
      }
      const currentVersion = fetched.version === undefined || fetched.version === null ? 1 : fetched.version;
      if (Number(currentVersion) !== expectedVersion) {
        return sendBuildConflict(res);
      }
      // Passed to the graph even when missing (null), so the coding agent
      // takes its edit path and refuses unusable files instead of falling
      // back to a full generation. Never omitted on an edit.
      baseFilesForEdit = fetched.files ?? null;
    }
    console.log(`[agent] history len=${history.length} agent=${agent || "auto"} conv ${conversationId} file=${fileName || "-"}`);
    const result = await deps.graph.invoke({
      prompt, history, conversationId, agent: agent?.toLowerCase(), fileName,
      fileType, model, extractedText, userId: user.userId, workspaceContext: req.valid.body.workspaceContext,
      ...(isEdit ? { baseFiles: baseFilesForEdit } : {}),
    });

    // Saving a Build result. Trigger: coding agent + artifacts produced +
    // NO conversationId (means the request came from the Build view, not the
    // Chat view with the coding pill). The two cases differ on failure:
    // an initial creation is fire-and-forget — the user still gets their
    // generated code, just unsaved — while an edit of a saved site must
    // fail the turn on any persistence error, never report success.
    let savedBuildId = null;
    let savedBuild = null;
    const isBuildRequest = agent?.toLowerCase() === "coding" && !conversationId;
    if (isEdit) {
      const editedFiles = result.artifacts?.[0]?.files;
      if (!Array.isArray(editedFiles) || editedFiles.length === 0) {
        throw new AgentError("MODEL_UNAVAILABLE", "The model did not return an edited website to save.");
      }
      let saved;
      try {
        const saveRes = await deps.axios.post(
          `${process.env.CHAT_SERVICE_URL}/builds/${encodeURIComponent(buildId)}/versions`,
          {
            expectedVersion,
            prompt,
            files: editedFiles,
            modelUsed: result.artifacts[0].modelUsed || model || "auto",
          },
          {
            headers: { "x-user-id": user.userId, "x-from-agent": "true" },
            timeout: CHAT_TIMEOUT_MS,
          }
        );
        saved = saveRes.data?.build;
      } catch (e) {
        const status = e.response?.status;
        console.warn("[agent] build edit save failed:", upstreamLabel(e));
        if (status === 404) return fail(res, "NOT_FOUND", "Build session not found");
        if (status === 409) return sendBuildConflict(res);
        if (status === 413) {
          return fail(res, "PAYLOAD_TOO_LARGE", "This build is too large to save another version. Existing versions are preserved.");
        }
        if (status === 400) return fail(res, "INVALID_INPUT", "The edited website could not be saved.");
        // Timeout or any other failure: the write may or may not have
        // landed, so the outcome is uncertain. Answer a safe 503 and let
        // the caller re-check the saved version before any retry.
        return fail(res, "SERVICE_UNAVAILABLE");
      }
      // The version Chat returns is authoritative: only report the edit as
      // saved when it is this build at exactly the next version.
      const returnedVersion = saved && typeof saved === "object" && !Array.isArray(saved)
        ? Number(saved.version)
        : NaN;
      const returnedIdOk = saved?._id === undefined || saved?._id === null ||
        String(saved._id) === String(buildId);
      if (returnedVersion !== expectedVersion + 1 || !returnedIdOk) {
        console.warn("[agent] build edit save returned an unverifiable build");
        return fail(res, "SERVICE_UNAVAILABLE");
      }
      savedBuild = saved;
      savedBuildId = saved._id !== undefined && saved._id !== null ? saved._id : buildId;
      console.log(`[agent] saved build session ${savedBuildId} v${returnedVersion}`);
    } else if (isBuildRequest && result.artifacts?.[0]?.files?.length) {
      try {
        const saveRes = await deps.axios.post(
          `${process.env.CHAT_SERVICE_URL}/builds`,
          {
            prompt,
            files: result.artifacts[0].files,
            modelUsed: result.artifacts[0].modelUsed || model || "auto",
            title: prompt.slice(0, 60),
          },
          { headers: { "x-user-id": user.userId }, timeout: CHAT_TIMEOUT_MS }
        );
        // Compatible with a save that returns only an id: the build object
        // is passed through as returned, and anything without an id is an
        // unsaved creation (artifacts still reach the user, without an ID).
        const created = saveRes.data?.build;
        if (created && typeof created === "object" && !Array.isArray(created) && created._id) {
          savedBuild = created;
          savedBuildId = created._id;
          console.log(`[agent] saved build session ${savedBuildId}`);
        } else {
          console.warn("[agent] build creation returned no build id; artifacts unsaved");
        }
      } catch (e) {
        console.warn("[agent] save build session failed:", upstreamLabel(e));
      }
    }

    if (conversationId) {
      try {
        await deps.axios.post(
          `${process.env.CHAT_SERVICE_URL}/conversations/${conversationId}/messages`,
          { content: result.aiResponse, artifacts: result.artifacts || [] },
          {
            headers: { "x-user-id": user.userId, "x-from-agent": "true", "x-role": "assistant" },
            timeout: CHAT_TIMEOUT_MS,
            signal: AbortSignal.timeout(CHAT_TIMEOUT_MS),
          }
        );
        console.log("[agent] saved assistant to chat DB with", (result.artifacts?.[0]?.files?.length || 0), "files");
        if (retry === true) {
          // The retry's history predates inference. A concurrent turn may
          // have landed since, so let the next cache miss read Chat again.
          await deps.invalidateMemory(conversationId, user.userId);
        } else if (cacheHistory) {
          await deps.addMessage(conversationId, user.userId, "assistant", result.aiResponse, history);
        }
      } catch (e) {
        console.warn("save assistant to chat failed:", e.message);
      }
    }
    res.json({
      prompt, ...result, userId: user.userId,
      ...(savedBuildId ? { buildId: savedBuildId } : {}),
      ...(savedBuild ? { build: savedBuild } : {}),
    });
  } catch (err) {
    // A graph failure can leave a saved prompt, but no assistant or build output.
    const { status, body } = decideFailure(err);
    return res.status(status).json(body);
  }
};

export const listAgents = (req, res) => {
  res.json({
    agents: ["chat", "search", "coding", "pdf", "ppt", "image"],
    router: "keyword-based stub (replace with LLM)",
  });
};
