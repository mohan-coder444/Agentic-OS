// Live checks for input validation and honest errors (spec §5).
// Needs the stack running.
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { createTestSession, readEnvValue, redisCommands } from "./test-session.mjs";

const root = resolve(fileURLToPath(new URL(".", import.meta.url)), "..", "..");
const GATEWAY = "http://127.0.0.1:8005";
const steps = [];
const step = (name, ok, detail = "") => {
  steps.push(ok);
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${detail ? ` — ${detail}` : ""}`);
};

// `raw` sends an unparsed string body, but it still needs the JSON content
// type: without it express.json() skips the body entirely and a malformed-JSON
// check would silently take the schema-rejection path instead.
const call = async (path, { cookie, method = "GET", body, headers = {}, raw } = {}) => {
  const res = await fetch(`${GATEWAY}${path}`, {
    method,
    headers: {
      ...(cookie ? { Cookie: `sessionId=${cookie}` } : {}),
      ...(body !== undefined || raw !== undefined ? { "Content-Type": "application/json" } : {}),
      ...headers,
    },
    body: raw !== undefined ? raw : body !== undefined ? JSON.stringify(body) : undefined,
  });
  let json = null;
  try { json = await res.json(); } catch { /* not JSON */ }
  return { status: res.status, json, type: res.headers.get("content-type") || "" };
};

const userId = "input-test-user";
const session = await createTestSession({ root, legacyRedis: true, userId, name: "Input", email: "input@test.local" });
const { token } = session;
let conversationId = null;

try {
  // Malformed JSON must be a JSON 400, not an HTML error page.
  const malformed = await call("/agent/run", { cookie: token, method: "POST", raw: "{bad" });
  step("1. malformed JSON is refused with JSON", malformed.status === 400 && malformed.type.includes("json"), `status ${malformed.status} ${malformed.type}`);
  step("1b. the malformed-JSON body carries the standard code", malformed.json?.code === "INVALID_INPUT", String(malformed.json?.code));

  // A wrong-shaped body.
  const wrongShape = await call("/agent/run", { cookie: token, method: "POST", body: { prompt: 42 } });
  step("2. a non-text prompt is refused", wrongShape.status === 400 && wrongShape.json?.code === "INVALID_INPUT", `status ${wrongShape.status}`);
  step("2b. the refusal names the field", Array.isArray(wrongShape.json?.issues) && wrongShape.json.issues.some((i) => i.path === "prompt"), JSON.stringify(wrongShape.json?.issues));

  // An unknown agent, and an agent that is not even a string.
  const badAgent = await call("/agent/run", { cookie: token, method: "POST", body: { prompt: "hi", agent: "rm -rf" } });
  step("3. an unknown agent is refused", badAgent.status === 400 && badAgent.json?.code === "INVALID_INPUT", `status ${badAgent.status} ${badAgent.json?.code}`);

  const nonStringAgent = await call("/agent/run", { cookie: token, method: "POST", body: { prompt: "hi", agent: 42 } });
  step("3b. a non-string agent is refused", nonStringAgent.status === 400 && nonStringAgent.json?.code === "INVALID_INPUT", `status ${nonStringAgent.status} ${nonStringAgent.json?.code}`);

  // A traversing file name.
  const traversal = await call("/agent/run", { cookie: token, method: "POST", body: { prompt: "hi", agent: "image-analyzer", fileName: "../../etc/passwd" } });
  step("4. a traversing file name is refused", traversal.status === 400 && traversal.json?.code === "INVALID_INPUT", `status ${traversal.status} ${traversal.json?.code}`);

  // A missing file name for the image analyzer.
  const noFile = await call("/agent/run", { cookie: token, method: "POST", body: { prompt: "hi", agent: "image-analyzer" } });
  step("5. image-analyzer without a file name is refused", noFile.status === 400 && noFile.json?.code === "INVALID_INPUT", `status ${noFile.status} ${noFile.json?.code}`);

  // k above the cap.
  const bigK = await call("/agent/vector/search", { cookie: token, method: "POST", body: { query: "x", k: 1000 } });
  step("6. k above 20 is refused", bigK.status === 400 && bigK.json?.code === "INVALID_INPUT", `status ${bigK.status} ${bigK.json?.code}`);

  // A malformed conversation id.
  const badId = await call("/chat/conversations/not-an-id/messages", { cookie: token });
  step("7. a malformed conversation id is refused", badId.status === 400 && badId.json?.code === "INVALID_INPUT", `status ${badId.status} ${badId.json?.code}`);

  // The direct message route is closed to browsers. The forged header proves
  // the gateway strips it: if it arrived, the guard would let the write through.
  const direct = await call("/chat/conversations/6a909b8f7438323b11ae7603/messages", {
    cookie: token,
    method: "POST",
    body: { content: "hello" },
    headers: { "x-from-agent": "true" },
  });
  step("8. posting a message directly is refused", direct.status === 403 && direct.json?.code === "FORBIDDEN", `status ${direct.status} ${direct.json?.code}`);

  // An oversized body is refused as JSON.
  const huge = await call("/agent/run", { cookie: token, method: "POST", body: { prompt: "x".repeat(6 * 1024 * 1024) } });
  step("9. an oversized body is refused with JSON", huge.status === 413 && huge.type.includes("json"), `status ${huge.status} ${huge.type}`);

  // A forced model failure must be a typed 503 and must not create a reply.
  //
  // No "is the model really absent" pre-check is needed: an explicit
  // "local:<name>" short-circuits the Cookbook/env/tags fallbacks
  // (local.agent.js:34-36), so a running model cannot be picked by accident.
  // If one happened to carry this name, the 503 assertion would fail loudly.
  const conversation = await call("/chat/conversations", { cookie: token, method: "POST", body: { title: "input check" } });
  conversationId = conversation.json?.conversation?._id || null;
  step("10. a conversation can be created", conversation.status === 201 && Boolean(conversationId), `status ${conversation.status}`);

  const failed = await call("/agent/run", {
    cookie: token,
    method: "POST",
    body: { prompt: "this will not find a model", conversationId, agent: "local", model: "local:definitely-not-running" },
  });
  step("11. a model failure is a typed 503", failed.status === 503 && failed.json?.code === "LOCAL_MODEL_NOT_RUNNING", `status ${failed.status} ${failed.json?.code}`);
  step("11b. the failure is not retryable, per the contract", failed.json?.retryable === false, String(failed.json?.retryable));

  if (conversationId) {
    const messages = await call(`/chat/conversations/${conversationId}/messages`, { cookie: token });
    const list = messages.json?.messages || [];
    const assistant = list.filter((m) => m.role === "assistant");
    step("12. the transcript is readable", messages.status === 200, `status ${messages.status}`);
    step("12b. a failed turn saves no assistant message", assistant.length === 0, `${assistant.length} assistant message(s)`);
    step("12c. the user's message is still saved", list.some((m) => m.role === "user"), `${list.length} message(s)`);
  }
} finally {
  // Clean up even when a check threw, so a crash leaves no conversation behind.
  if (conversationId) {
    const removed = await call(`/chat/conversations/${conversationId}`, { cookie: token, method: "DELETE" });
    step("13. the check conversation is removed", removed.status < 300, `status ${removed.status}`);
    // The agent also caches this turn in Redis for 24 h. The conversation is
    // gone from Mongo, so drop its cache row too instead of leaving it behind.
    try {
      const password = readEnvValue(resolve(root, ".env"), "REDIS_PASSWORD");
      const scopedKey = `agent:conversation:v2:${JSON.stringify([userId, conversationId.toLowerCase()])}`;
      await redisCommands(password, [["DEL", scopedKey]]);
    } catch { /* the cache row expires on its own */ }
  }
  await session.close();
}

const failed = steps.filter((ok) => !ok).length;
console.log(`\n${steps.length - failed}/${steps.length} checks passed`);
process.exit(failed ? 1 : 0);
