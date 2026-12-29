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
// Every call to chat carries the service key and user data. A redirect or an
// environment proxy would hand both to a listener the app does not own.
const KEYED_REQUEST = { maxRedirects: 0, proxy: false };

async function readChatHistory(url, headers) {
  const response = await deps.axios.get(url, { ...KEYED_REQUEST, headers, timeout: CHAT_TIMEOUT_MS });
  const messages = response.data?.messages;
  if (!Array.isArray(messages)) throw new Error("Chat returned invalid history");
  return messages.slice(-MAX_HISTORY_MESSAGES).map(({ role, content }) => ({ role, content }));
}

export const runAgent = async (req, res) => {
  const user = await getUser(req);
  if (!user) return fail(res, "NOT_AUTHENTICATED");
  const { prompt, conversationId, agent, fileName, fileType, model, extractedText, retry } = req.valid.body;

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
      const headers = { "x-user-id": user.userId, "x-nexus-service-key": process.env.NEXUS_SERVICE_KEY };
      const saveUserMessage = shouldSaveUserMessage({ retry, conversationId });
      try {
        // Chat checks ownership on both routes. A retry uses authoritative
        // history without posting the prompt again or consulting the cache.
        if (saveUserMessage) {
          await deps.axios.post(url, { content: prompt }, {
            ...KEYED_REQUEST,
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
    console.log(`[agent] history len=${history.length} agent=${agent || "auto"} conv ${conversationId} file=${fileName || "-"}`);
    const result = await deps.graph.invoke({ prompt, history, conversationId, agent: agent?.toLowerCase(), fileName, fileType, model, extractedText, userId: user.userId });

    // Auto-save Build sessions. Trigger: coding agent + artifacts produced +
    // NO conversationId (means the request came from the Build view, not the
    // Chat view with the coding pill). Fire-and-forget — if the save fails,
    // the user still gets their generated code, we just don't persist it.
    let savedBuildId = null;
    const isBuildRequest = agent?.toLowerCase() === "coding" && !conversationId;
    if (isBuildRequest && result.artifacts?.[0]?.files?.length) {
      try {
        const saveRes = await deps.axios.post(
          `${process.env.CHAT_SERVICE_URL}/builds`,
          {
            prompt,
            files: result.artifacts[0].files,
            modelUsed: result.artifacts[0].modelUsed || model || "auto",
            title: prompt.slice(0, 60),
          },
          { ...KEYED_REQUEST, headers: { "x-user-id": user.userId, "x-nexus-service-key": process.env.NEXUS_SERVICE_KEY } }
        );
        savedBuildId = saveRes.data.build?._id;
        console.log(`[agent] saved build session ${savedBuildId}`);
      } catch (e) {
        console.warn("save build session failed:", e.message);
      }
    }

    if (conversationId) {
      try {
        await deps.axios.post(
          `${process.env.CHAT_SERVICE_URL}/conversations/${conversationId}/messages`,
          { content: result.aiResponse, artifacts: result.artifacts || [] },
          {
            ...KEYED_REQUEST,
            headers: { "x-user-id": user.userId, "x-from-agent": "true", "x-role": "assistant", "x-nexus-service-key": process.env.NEXUS_SERVICE_KEY },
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
    res.json({ prompt, ...result, userId: user.userId, ...(savedBuildId ? { buildId: savedBuildId } : {}) });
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
