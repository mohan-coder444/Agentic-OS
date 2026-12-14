import { test } from "node:test";
import assert from "node:assert/strict";
import { routerAgent, decideRoute } from "./router.js";

function fakeGroq(reply, calls = []) {
  return () => ({
    chat: {
      completions: {
        create: async (req) => {
          calls.push(req);
          if (reply instanceof Error) throw reply;
          return { choices: [{ message: { content: reply } }] };
        },
      },
    },
  });
}

const laya = (result, calls = []) => async (prompt, opts) => {
  calls.push({ prompt, opts });
  return result;
};

test("explicit choice bypasses Laya and Groq", async () => {
  const layaCalls = [];
  const groqCalls = [];
  const deps = { env: { NEXUS_LAYA_URL: "http://127.0.0.1:8768/classify" }, classify: laya({ ok: true, route: "pdf", confidence: 1 }, layaCalls), getGroq: fakeGroq("ppt", groqCalls) };
  const d = await decideRoute({ prompt: "make slides", agent: "coding" }, deps);
  assert.equal(d.route, "coding");
  assert.equal(d.routing.source, "explicit");
  assert.equal(await routerAgent({ prompt: "x", agent: "image_gen" }, deps), "image");
  assert.equal(layaCalls.length + groqCalls.length, 0);
});

test("routerAgent still returns a plain string", async () => {
  const r = await routerAgent({ prompt: "hi" }, { env: {}, getGroq: () => null });
  assert.equal(typeof r, "string");
});

for (const route of ["chat", "search", "coding", "pdf", "ppt", "image"]) {
  test(`Auto uses a valid Laya ${route} decision`, async () => {
    const groqCalls = [];
    const layaCalls = [];
    const d = await decideRoute(
      { prompt: "anything", agent: "auto", workspaceContext: "SKILL TEXT" },
      { env: { NEXUS_LAYA_URL: "http://127.0.0.1:8768/classify" }, classify: laya({ ok: true, route, confidence: 0.5, elapsedMs: 12 }, layaCalls), getGroq: fakeGroq("chat", groqCalls) },
    );
    assert.equal(d.route, route);
    assert.equal(d.routing.source, "laya");
    assert.equal(d.routing.reason, undefined);
    assert.equal(typeof d.routing.elapsedMs, "number");
    assert.equal(groqCalls.length, 0);
    assert.equal(layaCalls[0].prompt, "anything");
    assert.equal(layaCalls[0].opts.url, "http://127.0.0.1:8768/classify");
  });
}

for (const reason of ["timeout", "low_confidence", "invalid", "busy", "unavailable", "oversized"]) {
  test(`Laya ${reason} falls back to Groq with the reason`, async () => {
    const d = await decideRoute(
      { prompt: "write code" },
      { env: { NEXUS_LAYA_URL: "http://127.0.0.1:8768/classify" }, classify: laya({ ok: false, reason }), getGroq: fakeGroq("coding") },
    );
    assert.deepEqual({ route: d.route, source: d.routing.source, reason: d.routing.reason }, { route: "coding", source: "groq", reason });
  });
}

test("unset Laya keeps the old Groq path without consulting Laya", async () => {
  const layaCalls = [];
  const d = await decideRoute({ prompt: "hello" }, { env: {}, classify: laya({ ok: true, route: "pdf", confidence: 1 }, layaCalls), getGroq: fakeGroq("search") });
  assert.equal(d.route, "search");
  assert.equal(d.routing.source, "groq");
  assert.equal(d.routing.reason, undefined);
  assert.equal(layaCalls.length, 0);
});

test("keyword fallback when Laya unset and Groq missing", async () => {
  const cases = { "search trending news": "search", "write code for x": "coding", "make a pdf": "pdf", "a powerpoint": "ppt", "draw a picture": "image", "hello": "chat" };
  for (const [prompt, want] of Object.entries(cases)) {
    const d = await decideRoute({ prompt }, { env: {}, getGroq: () => null });
    assert.equal(d.route, want, prompt);
    assert.equal(d.routing.source, "keyword");
    assert.equal(d.routing.reason, "groq_unavailable");
  }
});

test("keyword fallback when Groq fails or answers badly", async () => {
  const failed = await decideRoute({ prompt: "make a pdf" }, { env: {}, getGroq: fakeGroq(new Error("down")) });
  assert.deepEqual([failed.route, failed.routing.source, failed.routing.reason], ["pdf", "keyword", "groq_failed"]);
  const bad = await decideRoute({ prompt: "make a pdf" }, { env: {}, getGroq: fakeGroq("banana") });
  assert.deepEqual([bad.route, bad.routing.source, bad.routing.reason], ["pdf", "keyword", "groq_invalid"]);
});

test("Laya failure reason survives to the keyword fallback", async () => {
  const d = await decideRoute(
    { prompt: "make a pdf" },
    { env: { NEXUS_LAYA_URL: "http://127.0.0.1:8768/classify" }, classify: laya({ ok: false, reason: "timeout" }), getGroq: () => null },
  );
  assert.deepEqual([d.route, d.routing.source, d.routing.reason], ["pdf", "keyword", "timeout"]);
});

test("LOCAL_ONLY_MODE disables cloud routing", async () => {
  const groqCalls = [];
  const d = await decideRoute({ prompt: "make a pdf" }, { env: { LOCAL_ONLY_MODE: "true" }, getGroq: fakeGroq("chat", groqCalls) });
  assert.deepEqual([d.route, d.routing.source, d.routing.reason], ["pdf", "keyword", "local_only"]);
  assert.equal(groqCalls.length, 0);
  const viaLaya = await decideRoute(
    { prompt: "x" },
    { env: { LOCAL_ONLY_MODE: "true", NEXUS_LAYA_URL: "http://127.0.0.1:8768/classify" }, classify: laya({ ok: true, route: "ppt", confidence: 0.9 }), getGroq: fakeGroq("chat", groqCalls) },
  );
  assert.equal(viaLaya.route, "ppt");
  const failed = await decideRoute(
    { prompt: "x" },
    { env: { LOCAL_ONLY_MODE: "true", NEXUS_LAYA_URL: "http://127.0.0.1:8768/classify" }, classify: laya({ ok: false, reason: "busy" }), getGroq: fakeGroq("coding", groqCalls) },
  );
  assert.deepEqual([failed.route, failed.routing.source, failed.routing.reason], ["chat", "keyword", "busy"]);
  assert.equal(groqCalls.length, 0);
});

test("LOCAL_ONLY_MODE passes localOnly so remote Laya URLs are refused", async () => {
  const layaCalls = [];
  await decideRoute(
    { prompt: "x" },
    { env: { LOCAL_ONLY_MODE: "true", NEXUS_LAYA_URL: "https://laya.example.com/classify" }, classify: laya({ ok: false, reason: "remote_blocked" }, layaCalls), getGroq: () => null },
  );
  assert.equal(layaCalls[0].opts.localOnly, true);
  await decideRoute({ prompt: "x" }, { env: { NEXUS_LAYA_URL: "http://127.0.0.1:8768/classify" }, classify: laya({ ok: false, reason: "busy" }, layaCalls), getGroq: () => null });
  assert.equal(layaCalls[1].opts.localOnly, false);
});

test("LOCAL_ONLY_MODE with a real remote URL never sends the prompt", async () => {
  const originalFetch = globalThis.fetch;
  let called = 0;
  globalThis.fetch = async () => { called += 1; throw new Error("must not fetch"); };
  try {
    const d = await decideRoute({ prompt: "make a pdf" }, { env: { LOCAL_ONLY_MODE: "true", NEXUS_LAYA_URL: "https://laya.example.com/classify" }, getGroq: () => null });
    assert.deepEqual([d.route, d.routing.source, d.routing.reason], ["pdf", "keyword", "remote_blocked"]);
    assert.equal(called, 0);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test("blank or invalid NEXUS_LAYA_MIN_CONFIDENCE uses the default floor", async () => {
  for (const value of ["", "  ", "abc", "-1", "2", undefined]) {
    const calls = [];
    await decideRoute({ prompt: "x" }, { env: { NEXUS_LAYA_URL: "http://127.0.0.1:8768/classify", NEXUS_LAYA_MIN_CONFIDENCE: value }, classify: laya({ ok: false, reason: "busy" }, calls), getGroq: () => null });
    assert.equal(calls[0].opts.minConfidence, 0.05, JSON.stringify(value));
  }
  const calls = [];
  await decideRoute({ prompt: "x" }, { env: { NEXUS_LAYA_URL: "http://127.0.0.1:8768/classify", NEXUS_LAYA_MIN_CONFIDENCE: "0.3" }, classify: laya({ ok: false, reason: "busy" }, calls), getGroq: () => null });
  assert.equal(calls[0].opts.minConfidence, 0.3);
});

test("routing metadata never contains prompt or context text", async () => {
  const d = await decideRoute(
    { prompt: "PROMPT-MARK", workspaceContext: "CONTEXT-MARK" },
    { env: { NEXUS_LAYA_URL: "http://127.0.0.1:8768/classify" }, classify: laya({ ok: true, route: "chat", confidence: 0.9 }), getGroq: () => null },
  );
  const text = JSON.stringify(d.routing);
  assert.ok(!text.includes("PROMPT-MARK") && !text.includes("CONTEXT-MARK"));
  assert.deepEqual(Object.keys(d.routing).sort(), ["elapsedMs", "source"]);
});
