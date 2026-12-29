import { test } from "node:test";
import assert from "node:assert/strict";
import {
  decideFailure,
  shouldSaveUserMessage,
  runAgent,
  __setControllerDepsForTest,
  __resetControllerDepsForTest,
} from "./agentController.js";
import { AgentError } from "../utils/agentError.js";
import { createRateLimitError } from "../config/agentLimits.js";

// Synthetic service key: the controller must send it on every call to chat.
const SERVICE_KEY = "k".repeat(43);
process.env.NEXUS_SERVICE_KEY = SERVICE_KEY;

// --- fakes ---------------------------------------------------------------
// No MongoDB, no Redis, no network: the controller's collaborators are
// replaced with recording fakes so the save order can be asserted.

// A fake Express response that records the status and the body.
function fakeRes() {
  const res = {
    statusCode: 200,
    body: undefined,
    status(code) {
      res.statusCode = code;
      return res;
    },
    json(payload) {
      res.body = payload;
      return res;
    },
  };
  return res;
}

// A fake request as the validate middleware leaves it: the parsed body on
// `req.valid.body` and the gateway's identity on the headers.
function fakeReq(body = {}) {
  return {
    headers: { "x-user-id": "u1" },
    valid: { body: { prompt: "hi", conversationId: "c1", ...body } },
  };
}

// Installs the fakes and returns the recorders. `invoke` is the fake graph's
// behaviour: it either answers or throws.
function installFakes(invoke, { lookup, write, cached = [] } = {}) {
  const addMessageCalls = [];
  const axiosCalls = [];
  const calls = [];
  const savedMemory = [];
  const invalidatedMemory = [];
  __setControllerDepsForTest({
    graph: {
      invoke: async (state) => {
        calls.push("infer");
        return invoke(state);
      },
    },
    addMessage: async (...args) => {
      addMessageCalls.push(args);
    },
    getMemory: async (conversationId, userId) => {
      calls.push(["cache", conversationId, userId]);
      return cached;
    },
    setMemory: async (...args) => {
      savedMemory.push(args);
    },
    invalidateMemory: async (...args) => {
      invalidatedMemory.push(args);
    },
    axios: {
      post: async (...args) => {
        axiosCalls.push(args);
        calls.push(["post", args[2]?.headers["x-user-id"], args[1]?.content, args[2]?.headers["x-nexus-service-key"]]);
        if (write) return write(...args);
        return { data: {} };
      },
      get: async (url, config) => {
        calls.push(["get", url, config.headers["x-user-id"], config.headers["x-nexus-service-key"]]);
        return lookup ? lookup() : { data: { messages: [] } };
      },
    },
    checkAgentLimit: async () => ({ count: 1, max: 20, resetIn: 60 }),
  });
  return { addMessageCalls, axiosCalls, calls, savedMemory, invalidatedMemory };
}

const posts = (calls) => calls.map(([url, payload]) => ({ url, payload }));
const userMessage = { role: "user", content: "hi" };

// --- the pure helpers ----------------------------------------------------

test("an AgentError keeps its own status, code and retryable flag", () => {
  const err = new AgentError("MODEL_UNAVAILABLE", "no model answered");
  const out = decideFailure(err);
  assert.equal(out.status, 503);
  assert.equal(out.body.code, "MODEL_UNAVAILABLE");
  assert.equal(out.body.retryable, true);
  assert.equal(out.body.message, "no model answered");
});

test("an unknown error becomes a 500 that hides the original message", () => {
  const out = decideFailure(new Error("mongodb://user:password@host/db"));
  assert.equal(out.status, 500);
  assert.equal(out.body.code, "INTERNAL");
  assert.equal(out.body.retryable, false);
  assert.equal(JSON.stringify(out.body).includes("password"), false);
});

test("an error from a dependency is not answered with its own code", () => {
  // A third-party error that happens to carry a status and a code (the
  // openai client does) is not ours to answer: it becomes INTERNAL.
  const err = Object.assign(new Error("upstream said no"), {
    status: 400,
    code: "BAD_REQUEST",
  });
  const out = decideFailure(err);
  assert.equal(out.status, 500);
  assert.equal(out.body.code, "INTERNAL");
  assert.equal(out.body.retryable, false);
  assert.equal(JSON.stringify(out.body).includes("upstream"), false);
});

test("an AgentError with a code outside the table answers 500 INTERNAL", () => {
  const err = new AgentError("NOT_A_CODE", "internal detail nobody may read");
  const out = decideFailure(err);
  assert.equal(out.status, 500);
  assert.equal(out.body.code, "INTERNAL");
  assert.equal(out.body.retryable, false);
  assert.equal(JSON.stringify(out.body).includes("internal detail"), false);
});

test("a rate-limit error keeps its extra fields and gains the code", () => {
  // The real error the limiter throws, so the fixture cannot drift from it.
  const err = createRateLimitError("chat", 20, 42);
  assert.equal(err.retryable, true);
  const out = decideFailure(err);
  assert.equal(out.status, 429);
  assert.equal(out.body.code, "RATE_LIMITED");
  assert.equal(out.body.retryable, true);
  assert.equal(out.body.resetIn, 42);
  assert.equal(out.body.agent, "chat");
  assert.equal(out.body.limit, 20);
});

test("Review Focus: a retry does not store the user's message twice", () => {
  assert.equal(shouldSaveUserMessage({ retry: false, conversationId: "c1" }), true);
  assert.equal(shouldSaveUserMessage({ retry: true, conversationId: "c1" }), false);
  assert.equal(shouldSaveUserMessage({ retry: false, conversationId: undefined }), false);
});

// --- the controller ------------------------------------------------------

test("a failed turn saves no assistant message and no build session", async () => {
  const { addMessageCalls, axiosCalls, savedMemory } = installFakes(async () => {
    throw new AgentError("MODEL_UNAVAILABLE", "no model");
  });
  try {
    const res = fakeRes();
    await runAgent(fakeReq(), res);

    assert.equal(res.statusCode, 503);
    assert.deepEqual(res.body, {
      message: "no model",
      code: "MODEL_UNAVAILABLE",
      retryable: true,
    });

    // Only the user's message is stored. The failed turn adds nothing.
    assert.deepEqual(savedMemory, [["c1", "u1", [userMessage]]]);
    assert.deepEqual(addMessageCalls, []);

    // The chat service received the user's message and nothing else: no
    // assistant message, no build session.
    const sent = posts(axiosCalls);
    assert.equal(sent.length, 1);
    assert.equal(sent.some((p) => p.url.includes("/builds")), false);
    assert.equal(sent.some((p) => p.payload?.content === "hi"), true);
    assert.equal(sent.some((p) => p.payload?.content !== "hi"), false);
  } finally {
    __resetControllerDepsForTest();
  }
});

test("a failed turn without a conversation id saves nothing at all", async () => {
  const { addMessageCalls, axiosCalls, savedMemory } = installFakes(async () => {
    throw new AgentError("MODEL_UNAVAILABLE", "no model");
  });
  try {
    const res = fakeRes();
    await runAgent(fakeReq({ conversationId: undefined, agent: "coding" }), res);

    assert.equal(res.statusCode, 503);
    assert.equal(res.body.code, "MODEL_UNAVAILABLE");

    // No message, no memory entry, no build session.
    assert.equal(addMessageCalls.length, 0);
    assert.equal(savedMemory.length, 0);
    assert.equal(axiosCalls.length, 0);
  } finally {
    __resetControllerDepsForTest();
  }
});

test("a successful turn caches the assistant only after Chat acknowledges the write", async () => {
  let appendsBeforeAcknowledgment;
  const { addMessageCalls, axiosCalls } = installFakes(
    async () => ({ aiResponse: "hello" }),
    {
      write: async (_url, _body, { headers }) => {
        if (headers["x-role"] === "assistant") {
          await Promise.resolve();
          appendsBeforeAcknowledgment = addMessageCalls.length;
        }
        return { data: {} };
      },
    }
  );
  try {
    const res = fakeRes();
    await runAgent(fakeReq(), res);

    assert.equal(res.statusCode, 200);
    assert.equal(res.body.aiResponse, "hello");

    assert.equal(appendsBeforeAcknowledgment, 0);
    assert.deepEqual(addMessageCalls, [["c1", "u1", "assistant", "hello", [userMessage]]]);

    // The reply reached the chat service too.
    assert.equal(posts(axiosCalls).some((p) => p.payload?.content === "hello"), true);
  } finally {
    __resetControllerDepsForTest();
  }
});

test("assistant write timeout returns inference output without caching the unsaved reply", async (t) => {
  t.after(__resetControllerDepsForTest);
  const { addMessageCalls, axiosCalls, savedMemory } = installFakes(
    async () => ({ aiResponse: "hello" }),
    {
      write: async (_url, _body, { headers }) => {
        if (headers["x-role"] === "assistant") {
          throw Object.assign(new Error("Chat did not acknowledge the write"), { code: "ECONNABORTED" });
        }
        return { data: {} };
      },
    }
  );
  const res = fakeRes();
  await runAgent(fakeReq(), res);

  assert.equal(res.statusCode, 200);
  assert.equal(res.body.aiResponse, "hello");
  assert.deepEqual(addMessageCalls, []);
  assert.deepEqual(savedMemory, [["c1", "u1", [userMessage]]]);
  assert.equal(axiosCalls[1][2].timeout, 10_000);
});

test("retry uses Chat history and never replaces cache entries from overlapping turns", async () => {
  const messages = [{ role: "assistant", content: "from Chat" }, userMessage];
  const cached = [{ role: "assistant", content: "stale cache" }];
  let history;
  const { addMessageCalls, axiosCalls, calls, savedMemory, invalidatedMemory } = installFakes(
    async (state) => {
      history = state.history;
      // Another turn's reply reaches the cache after the retry reads Chat.
      cached.push({ role: "assistant", content: "overlapping reply" });
      return { aiResponse: "hello" };
    },
    {
      lookup: async () => ({ data: { messages } }),
      cached,
    }
  );
  try {
    const res = fakeRes();
    await runAgent(fakeReq({ retry: true }), res);

    assert.equal(res.statusCode, 200);
    assert.deepEqual(history, messages);
    assert.deepEqual(calls, [
      ["get", `${process.env.CHAT_SERVICE_URL}/conversations/c1/messages`, "u1", SERVICE_KEY],
      "infer",
      ["post", "u1", "hello", SERVICE_KEY],
    ]);
    assert.deepEqual(savedMemory, []);
    assert.deepEqual(invalidatedMemory, [["c1", "u1"]]);
    assert.deepEqual(addMessageCalls, []);

    // The chat service got the reply, not the prompt again.
    const sent = posts(axiosCalls);
    assert.equal(sent.some((p) => p.payload?.content === "hi"), false);
    assert.equal(sent.some((p) => p.payload?.content === "hello"), true);
  } finally {
    __resetControllerDepsForTest();
  }
});

const rejectedByChat = (status) => Object.assign(new Error("Private storage detail"), {
  response: { status },
});

for (const retry of [false, true]) {
  for (const [name, error, status, code, retryable] of [
    ["missing owner-scoped conversation", rejectedByChat(404), 404, "NOT_FOUND", false],
    ["unavailable chat storage", new Error("Private storage detail"), 503, "SERVICE_UNAVAILABLE", true],
  ]) {
    test(`${retry ? "retry" : "initial turn"} stops for ${name}`, async (t) => {
      t.after(__resetControllerDepsForTest);
      const reject = async () => { throw error; };
      const { calls, savedMemory, addMessageCalls } = installFakes(
        async () => ({ aiResponse: "irrelevant" }),
        { lookup: reject, write: reject }
      );
      const res = fakeRes();
      await runAgent(fakeReq({ retry }), res);

      assert.equal(res.statusCode, status);
      assert.equal(res.body.code, code);
      assert.equal(res.body.retryable, retryable);
      assert.doesNotMatch(res.body.message, /Private storage detail/);
      assert.deepEqual(calls.map((call) => call[0]), [retry ? "get" : "post"]);
      assert.deepEqual(savedMemory, []);
      assert.deepEqual(addMessageCalls, []);
    });
  }
}

test("successful initial write proves ownership before the warm cache is read", async (t) => {
  t.after(__resetControllerDepsForTest);
  const { calls } = installFakes(async () => ({ aiResponse: "hello" }));
  const res = fakeRes();
  await runAgent(fakeReq(), res);

  assert.equal(res.statusCode, 200);
  assert.deepEqual(calls, [
    ["post", "u1", "hi", SERVICE_KEY],
    ["cache", "c1", "u1"],
    "infer",
    ["post", "u1", "hello", SERVICE_KEY],
  ]);
});

test("retry caps the history from its single owner-scoped GET", async (t) => {
  t.after(__resetControllerDepsForTest);
  const messages = [
    ...Array.from({ length: 22 }, (_, i) => ({ role: "assistant", content: `reply ${i}` })),
    { ...userMessage, _id: "unused" },
  ];
  let history;
  const { calls } = installFakes(async (state) => {
    history = state.history;
    return { aiResponse: "hello" };
  }, { lookup: async () => ({ data: { messages } }), cached: null });
  const res = fakeRes();
  await runAgent(fakeReq({ retry: true }), res);

  assert.equal(res.statusCode, 200);
  assert.deepEqual(calls, [
    ["get", `${process.env.CHAT_SERVICE_URL}/conversations/c1/messages`, "u1", SERVICE_KEY],
    "infer",
    ["post", "u1", "hello", SERVICE_KEY],
  ]);
  assert.deepEqual(history, [...messages.slice(3, -1), userMessage]);
});

test("initial cold cache uses stored context without adding the persisted prompt twice", async (t) => {
  t.after(__resetControllerDepsForTest);
  const earlier = { role: "assistant", content: "earlier" };
  let history;
  const { axiosCalls } = installFakes(async (state) => {
    history = state.history;
    return { aiResponse: "hello" };
  }, { lookup: async () => ({ data: { messages: [earlier, userMessage] } }), cached: null });
  const res = fakeRes();
  await runAgent(fakeReq(), res);

  assert.equal(res.statusCode, 200);
  assert.deepEqual(history, [earlier, userMessage]);
  assert.deepEqual(posts(axiosCalls).map((post) => post.payload.content), ["hi", "hello"]);
});

test("initial turn remains usable if history lookup fails after the prompt was saved", async (t) => {
  t.after(__resetControllerDepsForTest);
  let history;
  const { savedMemory, addMessageCalls } = installFakes(async (state) => {
    history = state.history;
    return { aiResponse: "hello" };
  }, { lookup: async () => { throw rejectedByChat(503); }, cached: null });
  const res = fakeRes();
  await runAgent(fakeReq(), res);

  assert.equal(res.statusCode, 200);
  assert.deepEqual(history, [userMessage]);
  assert.deepEqual(savedMemory, []);
  assert.deepEqual(addMessageCalls, []);
});

test("Build without a conversation still saves artifacts without conversation lookup", async (t) => {
  t.after(__resetControllerDepsForTest);
  const files = [{ name: "hello.txt", content: "hello" }];
  const { calls, axiosCalls } = installFakes(async () => ({
    aiResponse: "hello",
    artifacts: [{ files }],
  }), { write: async () => ({ data: { build: { _id: "build-1" } } }) });
  const res = fakeRes();
  await runAgent(fakeReq({ conversationId: undefined, agent: "coding" }), res);

  assert.equal(res.statusCode, 200);
  assert.equal(res.body.buildId, "build-1");
  assert.deepEqual(calls, ["infer", ["post", "u1", undefined, SERVICE_KEY]]);
  assert.equal(axiosCalls[0][0], `${process.env.CHAT_SERVICE_URL}/builds`);
  assert.deepEqual(axiosCalls[0][1].files, files);
});

// --- keyed traffic ---------------------------------------------------------

test("keyed_chat_requests_refuse_redirects_and_proxies", async (t) => {
  t.after(() => __resetControllerDepsForTest());
  const configs = [];
  const record = (kind, url, config) => configs.push({ kind, url, config });
  const answer = async () => ({
    aiResponse: "answer",
    artifacts: [{ files: [{ name: "a.js", content: "x" }] }],
  });
  // A first turn in a conversation: store the prompt, read the history
  // (cold cache), store the answer.
  const gets = [];
  __setControllerDepsForTest({
    graph: { invoke: answer },
    addMessage: async () => {},
    getMemory: async () => null,
    setMemory: async () => {},
    invalidateMemory: async () => {},
    checkAgentLimit: async () => {},
    axios: {
      post: async (url, _body, config) => {
        record("post", url, config);
        return { data: {} };
      },
      get: async (url, config) => {
        record("get", url, config);
        gets.push(url);
        return { data: { messages: [] } };
      },
    },
  });
  await runAgent(fakeReq(), fakeRes());

  // A Build request saves the session.
  await runAgent(fakeReq({ agent: "coding", conversationId: undefined }), fakeRes());

  assert.equal(gets.length, 1);
  assert.equal(configs.length, 4, "all four keyed calls ran");
  for (const { kind, url, config } of configs) {
    assert.equal(config.maxRedirects, 0, `${kind} ${url} follows redirects`);
    assert.equal(config.proxy, false, `${kind} ${url} uses an environment proxy`);
    assert.equal(config.headers["x-nexus-service-key"], SERVICE_KEY);
  }
});
