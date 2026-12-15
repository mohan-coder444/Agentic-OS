import { test } from "node:test";
import assert from "node:assert/strict";
import { runBodySchema } from "./schemas.js";
import {
  runAgent,
  __setControllerDepsForTest,
  __resetControllerDepsForTest,
} from "./controllers/agentController.js";
import { AgentError } from "./utils/agentError.js";

process.env.CHAT_SERVICE_URL ??= "http://chat.test";
const CHAT = process.env.CHAT_SERVICE_URL;
const BUILD_ID = "0123456789abcdef01234567";
const OTHER_ID = "89abcdef0123456701234567";

const baseFiles = [
  { name: "index.html", content: "<!doctype html><html><body><h1>Old title</h1></body></html>" },
  { name: "style.css", content: "h1 { color: red; }" },
];
const editedFiles = [
  { name: "index.html", content: "<!doctype html><html><body><h1>New title</h1></body></html>" },
  { name: "style.css", content: "h1 { color: red; }" },
];

function fakeRes() {
  const res = {
    statusCode: 200,
    body: undefined,
    status(code) { res.statusCode = code; return res; },
    json(payload) { res.body = payload; return res; },
  };
  return res;
}

function editReq(overrides = {}) {
  return {
    headers: { "x-user-id": "u1" },
    valid: {
      body: {
        prompt: "change the hero title",
        agent: "coding",
        buildId: BUILD_ID,
        expectedVersion: 2,
        ...overrides,
      },
    },
  };
}

function httpError(status, message = "Private storage detail for another user") {
  return Object.assign(new Error(message), { response: { status } });
}

// Recording fakes through the controller's dependency seam. `invoke` may be
// a result object or a function of state; `fetchBuild`/`append`/`create`
// are the Chat behaviours for GET /builds/:id, POST .../versions, POST /builds.
function install({ invoke, fetchBuild, append, create } = {}) {
  const events = [];
  const axiosCalls = [];
  let inferenceCalls = 0;
  let seenState;
  __setControllerDepsForTest({
    graph: {
      invoke: async (state) => {
        inferenceCalls += 1;
        events.push("infer");
        seenState = state;
        return typeof invoke === "function" ? invoke(state) : invoke;
      },
    },
    addMessage: async () => {},
    getMemory: async () => [],
    setMemory: async () => {},
    invalidateMemory: async () => {},
    axios: {
      get: async (url, config) => {
        events.push("get");
        axiosCalls.push({ method: "get", url, payload: undefined, config });
        if (fetchBuild) return fetchBuild(url, config);
        return { data: { build: { _id: BUILD_ID, version: 2, files: baseFiles } } };
      },
      post: async (url, payload, config) => {
        events.push("post");
        axiosCalls.push({ method: "post", url, payload, config });
        if (url.endsWith("/versions")) {
          if (append) return append(url, payload, config);
          return { data: { build: { _id: BUILD_ID, version: 3, files: editedFiles } } };
        }
        if (create) return create(url, payload, config);
        return { data: { build: { _id: "build-1" } } };
      },
    },
    checkAgentLimit: async () => ({ count: 1, max: 20, resetIn: 60 }),
  });
  return {
    events,
    axiosCalls,
    get inferenceCalls() { return inferenceCalls; },
    get seenState() { return seenState; },
  };
}

const editResult = () => ({
  aiResponse: "code generated successfully",
  artifacts: [{ id: 1, type: "project", files: editedFiles, modelUsed: "local:qwen2.5-coder:3b" }],
});

// --- schema: paired edit fields -------------------------------------------

const parseOk = (value) => {
  const result = runBodySchema.safeParse(value);
  assert.equal(result.success, true, JSON.stringify(result.error?.issues));
  return result.data;
};
const parseBad = (value) => {
  const result = runBodySchema.safeParse(value);
  assert.equal(result.success, false, `expected ${JSON.stringify(value)} to be rejected`);
  return result.error.issues;
};

test("schema accepts paired buildId/expectedVersion on an explicit coding request without a conversation", () => {
  const body = parseOk({ prompt: "change the hero", agent: "coding", buildId: BUILD_ID, expectedVersion: 3 });
  assert.equal(body.buildId, BUILD_ID);
  assert.equal(body.expectedVersion, 3);
});

test("schema rejects buildId without expectedVersion and vice versa", () => {
  assert.ok(parseBad({ prompt: "x", agent: "coding", buildId: BUILD_ID }).length > 0);
  assert.ok(parseBad({ prompt: "x", agent: "coding", expectedVersion: 2 }).length > 0);
});

test("schema rejects edit fields together with a conversationId", () => {
  const issues = parseBad({
    prompt: "x", agent: "coding", conversationId: "6a909b8f7438323b11ae7603",
    buildId: BUILD_ID, expectedVersion: 2,
  });
  assert.ok(issues.length > 0);
});

test("schema rejects edit fields unless the agent is explicitly coding", () => {
  for (const extra of [{ agent: "chat" }, { agent: "auto" }, { agent: "local" }, {}]) {
    assert.ok(parseBad({ prompt: "x", ...extra, buildId: BUILD_ID, expectedVersion: 2 }).length > 0);
  }
});

test("schema rejects a malformed buildId and a non-positive or fractional expectedVersion", () => {
  assert.ok(parseBad({ prompt: "x", agent: "coding", buildId: "not-an-id", expectedVersion: 2 }).length > 0);
  for (const expectedVersion of [0, -1, 1.5, "2"]) {
    assert.ok(parseBad({ prompt: "x", agent: "coding", buildId: BUILD_ID, expectedVersion }).length > 0);
  }
});

test("schema strips client-supplied files/baseFiles so an edit can never carry untrusted source", () => {
  const evil = [{ name: "index.html", content: "attacker controlled" }];
  const body = parseOk({
    prompt: "x", agent: "coding", buildId: BUILD_ID, expectedVersion: 2,
    files: evil, baseFiles: evil, userId: "attacker",
  });
  assert.equal(body.files, undefined);
  assert.equal(body.baseFiles, undefined);
  assert.equal(body.userId, undefined);
});

test("schema still accepts plain coding and conversation requests without edit fields", () => {
  assert.equal(parseOk({ prompt: "x", agent: "coding" }).buildId, undefined);
  assert.equal(parseOk({ prompt: "x", conversationId: "6a909b8f7438323b11ae7603" }).expectedVersion, undefined);
});

// --- controller: edit resolution before inference --------------------------

test("edit fetches the owned build, passes its files as baseFiles, appends with the agent header and returns the saved build", async (t) => {
  t.after(__resetControllerDepsForTest);
  const fake = install({ invoke: editResult() });
  const res = fakeRes();
  // Even a body carrying attacker files must be ignored: only the fetched
  // build's files may reach the graph.
  await runAgent(editReq({ baseFiles: [{ name: "index.html", content: "evil" }], files: "evil" }), res);

  assert.equal(res.statusCode, 200);
  assert.equal(fake.inferenceCalls, 1);
  assert.deepEqual(fake.events, ["get", "infer", "post"]);
  assert.deepEqual(fake.seenState.baseFiles, baseFiles);

  const [get, post] = fake.axiosCalls;
  assert.equal(get.url, `${CHAT}/builds/${BUILD_ID}`);
  assert.equal(get.config.headers["x-user-id"], "u1");
  assert.equal(get.config.timeout, 10_000);

  assert.equal(post.url, `${CHAT}/builds/${BUILD_ID}/versions`);
  assert.equal(post.config.headers["x-user-id"], "u1");
  assert.equal(post.config.headers["x-from-agent"], "true");
  assert.equal(post.config.timeout, 10_000);
  assert.deepEqual(post.payload, {
    expectedVersion: 2,
    prompt: "change the hero title",
    files: editedFiles,
    modelUsed: "local:qwen2.5-coder:3b",
  });

  // Artifacts preserved, saved build identified by id and returned object.
  assert.deepEqual(res.body.artifacts, editResult().artifacts);
  assert.equal(res.body.buildId, BUILD_ID);
  assert.equal(res.body.build.version, 3);
  assert.deepEqual(res.body.build.files, editedFiles);
});

test("a stale fetched version answers 409 BUILD_CONFLICT before any inference", async (t) => {
  t.after(__resetControllerDepsForTest);
  const fake = install({
    invoke: editResult(),
    fetchBuild: async () => ({ data: { build: { _id: BUILD_ID, version: 3, files: baseFiles } } }),
  });
  const res = fakeRes();
  await runAgent(editReq(), res);

  assert.equal(res.statusCode, 409);
  assert.equal(res.body.code, "BUILD_CONFLICT");
  assert.equal(res.body.retryable, false);
  assert.equal(fake.inferenceCalls, 0);
  assert.equal(fake.axiosCalls.some((c) => c.method === "post"), false);
});

test("a legacy build with no version field reads as version 1 and can be edited", async (t) => {
  t.after(__resetControllerDepsForTest);
  const fake = install({
    invoke: editResult(),
    fetchBuild: async () => ({ data: { build: { _id: BUILD_ID, files: baseFiles } } }),
    append: async () => ({ data: { build: { _id: BUILD_ID, version: 2, files: editedFiles } } }),
  });
  const res = fakeRes();
  await runAgent(editReq({ expectedVersion: 1 }), res);

  assert.equal(res.statusCode, 200);
  assert.equal(fake.inferenceCalls, 1);
  assert.deepEqual(fake.seenState.baseFiles, baseFiles);
  assert.equal(res.body.build.version, 2);
});

test("a missing or foreign build answers a sanitized 404 before any inference", async (t) => {
  t.after(__resetControllerDepsForTest);
  const fake = install({
    invoke: editResult(),
    fetchBuild: async () => { throw httpError(404); },
  });
  const res = fakeRes();
  await runAgent(editReq(), res);

  assert.equal(res.statusCode, 404);
  assert.equal(res.body.code, "NOT_FOUND");
  assert.equal(res.body.retryable, false);
  assert.doesNotMatch(res.body.message, /Private storage detail|another user/);
  assert.equal(fake.inferenceCalls, 0);
  assert.equal(fake.axiosCalls.some((c) => c.method === "post"), false);
});

test("unavailable Chat storage before inference answers a sanitized 503 and never infers", async (t) => {
  t.after(__resetControllerDepsForTest);
  const fake = install({
    invoke: editResult(),
    fetchBuild: async () => { throw Object.assign(new Error("connect ECONNREFUSED 10.0.0.9 internal"), { code: "ECONNREFUSED" }); },
  });
  const res = fakeRes();
  await runAgent(editReq(), res);

  assert.equal(res.statusCode, 503);
  assert.equal(res.body.code, "SERVICE_UNAVAILABLE");
  assert.equal(res.body.retryable, true);
  assert.doesNotMatch(JSON.stringify(res.body), /ECONNREFUSED|10\.0\.0\.9|internal/);
  assert.equal(fake.inferenceCalls, 0);
});

test("a fetched build with missing files still enters the edit path (baseFiles present) instead of generating anew", async (t) => {
  t.after(__resetControllerDepsForTest);
  // Mimics the coding agent's contract: baseFiles present-but-unusable is an
  // INVALID_INPUT failure, never a full rewrite.
  const fake = install({
    invoke: (state) => {
      if (!Array.isArray(state.baseFiles)) {
        throw new AgentError("INVALID_INPUT", "This website cannot be edited because its files are missing: index.html is required.");
      }
      return editResult();
    },
    fetchBuild: async () => ({ data: { build: { _id: BUILD_ID, version: 2 } } }),
  });
  const res = fakeRes();
  await runAgent(editReq(), res);

  assert.equal(Object.hasOwn(fake.seenState, "baseFiles"), true);
  assert.equal(fake.seenState.baseFiles, null);
  assert.equal(res.statusCode, 400);
  assert.equal(res.body.code, "INVALID_INPUT");
  assert.equal(fake.axiosCalls.some((c) => c.method === "post"), false);
});

// --- controller: edit persistence outcomes ---------------------------------

test("an append conflict answers 409 without reporting the edit as saved", async (t) => {
  t.after(__resetControllerDepsForTest);
  const fake = install({
    invoke: editResult(),
    append: async () => { throw httpError(409); },
  });
  const res = fakeRes();
  await runAgent(editReq(), res);

  assert.equal(res.statusCode, 409);
  assert.equal(res.body.code, "BUILD_CONFLICT");
  assert.equal(res.body.retryable, false);
  assert.doesNotMatch(res.body.message, /Private storage detail/);
  assert.equal(res.body.buildId, undefined);
  assert.equal(res.body.build, undefined);
  assert.equal(fake.inferenceCalls, 1);
});

test("an append timeout answers a safe sanitized 503 instead of claiming success", async (t) => {
  t.after(__resetControllerDepsForTest);
  const fake = install({
    invoke: editResult(),
    append: async () => { throw Object.assign(new Error("socket hang up after write, private detail"), { code: "ECONNABORTED" }); },
  });
  const res = fakeRes();
  await runAgent(editReq(), res);

  assert.equal(res.statusCode, 503);
  assert.equal(res.body.code, "SERVICE_UNAVAILABLE");
  assert.equal(res.body.retryable, true);
  assert.doesNotMatch(JSON.stringify(res.body), /hang up|private detail/);
  assert.equal(res.body.buildId, undefined);
  assert.equal(res.body.build, undefined);
  assert.equal(res.body.artifacts, undefined);
});

test("an append response with the wrong version is not reported as success", async (t) => {
  t.after(__resetControllerDepsForTest);
  const fake = install({
    invoke: editResult(),
    append: async () => ({ data: { build: { _id: BUILD_ID, version: 2, files: editedFiles } } }),
  });
  const res = fakeRes();
  await runAgent(editReq(), res);

  assert.equal(res.statusCode, 503);
  assert.equal(res.body.code, "SERVICE_UNAVAILABLE");
  assert.equal(res.body.buildId, undefined);
});

test("an append response for a different build is not reported as success", async (t) => {
  t.after(__resetControllerDepsForTest);
  install({
    invoke: editResult(),
    append: async () => ({ data: { build: { _id: OTHER_ID, version: 3, files: editedFiles } } }),
  });
  const res = fakeRes();
  await runAgent(editReq(), res);

  assert.equal(res.statusCode, 503);
  assert.equal(res.body.code, "SERVICE_UNAVAILABLE");
  assert.equal(res.body.buildId, undefined);
});

test("a malformed append response is an uncertain outcome (503), not a save", async (t) => {
  t.after(__resetControllerDepsForTest);
  install({
    invoke: editResult(),
    append: async () => ({ data: {} }),
  });
  const res = fakeRes();
  await runAgent(editReq(), res);

  assert.equal(res.statusCode, 503);
  assert.equal(res.body.code, "SERVICE_UNAVAILABLE");
  assert.equal(res.body.buildId, undefined);
});

test("an append refused for size answers a sanitized 413", async (t) => {
  t.after(__resetControllerDepsForTest);
  install({
    invoke: editResult(),
    append: async () => { throw httpError(413); },
  });
  const res = fakeRes();
  await runAgent(editReq(), res);

  assert.equal(res.statusCode, 413);
  assert.equal(res.body.code, "PAYLOAD_TOO_LARGE");
  assert.equal(res.body.retryable, false);
  assert.doesNotMatch(res.body.message, /Private storage detail/);
  assert.equal(res.body.buildId, undefined);
});

test("an edit whose model returned no files never appends", async (t) => {
  t.after(__resetControllerDepsForTest);
  const fake = install({ invoke: { aiResponse: "ok", artifacts: [{ files: [] }] } });
  const res = fakeRes();
  await runAgent(editReq(), res);

  assert.equal(res.statusCode, 503);
  assert.equal(res.body.code, "MODEL_UNAVAILABLE");
  assert.equal(fake.axiosCalls.some((c) => c.method === "post"), false);
  assert.equal(res.body.buildId, undefined);
});

test("unpaired or misdirected edit fields are refused by the controller before inference", async (t) => {
  t.after(__resetControllerDepsForTest);
  const cases = [
    { buildId: BUILD_ID, expectedVersion: undefined },
    { buildId: undefined, expectedVersion: 2 },
    { conversationId: "c1" },
    { agent: "chat" },
    { agent: undefined },
    { expectedVersion: 0 },
    { expectedVersion: 1.5 },
  ];
  for (const overrides of cases) {
    const fake = install({ invoke: editResult() });
    const res = fakeRes();
    await runAgent(editReq(overrides), res);
    assert.equal(res.statusCode, 400, JSON.stringify(overrides));
    assert.equal(res.body.code, "INVALID_INPUT");
    assert.equal(fake.inferenceCalls, 0, JSON.stringify(overrides));
    assert.equal(fake.axiosCalls.length, 0, JSON.stringify(overrides));
  }
});

// --- controller: initial creation stays distinguishable --------------------

test("initial creation accepts a save that returns only _id and adds buildId and build", async (t) => {
  t.after(__resetControllerDepsForTest);
  const files = [{ name: "index.html", content: "<html>hi</html>" }];
  const fake = install({
    invoke: { aiResponse: "code generated successfully", artifacts: [{ files, modelUsed: "auto:bedrock" }] },
    create: async () => ({ data: { build: { _id: "build-1" } } }),
  });
  const res = fakeRes();
  await runAgent({
    headers: { "x-user-id": "u1" },
    valid: { body: { prompt: "make a site", agent: "coding" } },
  }, res);

  assert.equal(res.statusCode, 200);
  assert.equal(res.body.buildId, "build-1");
  assert.deepEqual(res.body.build, { _id: "build-1" });
  assert.equal(Object.hasOwn(fake.seenState, "baseFiles"), false);
  const post = fake.axiosCalls.find((c) => c.method === "post");
  assert.equal(post.url, `${CHAT}/builds`);
  assert.equal(post.config.headers["x-user-id"], "u1");
  assert.equal(post.config.timeout, 10_000);
  assert.deepEqual(post.payload.files, files);
});

test("a failed initial save returns the artifacts unsaved (200, no buildId)", async (t) => {
  t.after(__resetControllerDepsForTest);
  const files = [{ name: "index.html", content: "<html>hi</html>" }];
  install({
    invoke: { aiResponse: "code generated successfully", artifacts: [{ files }] },
    create: async () => { throw httpError(503, "Private storage detail"); },
  });
  const res = fakeRes();
  await runAgent({
    headers: { "x-user-id": "u1" },
    valid: { body: { prompt: "make a site", agent: "coding" } },
  }, res);

  assert.equal(res.statusCode, 200);
  assert.deepEqual(res.body.artifacts[0].files, files);
  assert.equal(res.body.buildId, undefined);
  assert.equal(res.body.build, undefined);
});

test("an initial save response without a build id is treated as unsaved, not saved", async (t) => {
  t.after(__resetControllerDepsForTest);
  const files = [{ name: "index.html", content: "<html>hi</html>" }];
  install({
    invoke: { aiResponse: "code generated successfully", artifacts: [{ files }] },
    create: async () => ({ data: {} }),
  });
  const res = fakeRes();
  await runAgent({
    headers: { "x-user-id": "u1" },
    valid: { body: { prompt: "make a site", agent: "coding" } },
  }, res);

  assert.equal(res.statusCode, 200);
  assert.equal(res.body.buildId, undefined);
  assert.equal(res.body.build, undefined);
});
