import { test } from "node:test";
import assert from "node:assert/strict";
import { decideRoute } from "./router.js";
import * as deciderModule from "./decider.js";
import { summary } from "../config/ledger.js";

const { classifyWithDecider } = deciderModule;

const DECIDER_URL = "https://openrouter.ai/api/alpha/decisions";
const KEY_ENV = { NEXUS_OPENROUTER_CHAT_KEY: "decider-secret" };
const LABELS = ["chat", "search", "coding", "pdf", "ppt", "image"];

function decision(route, confidence = 0.9) {
  return { answers: { route: { type: "choice", choice: route, confidence } } };
}

function mockFetch(t, handler) {
  const calls = [];
  t.mock.method(globalThis, "fetch", async (url, options = {}) => {
    calls.push({ url: String(url), options, body: options.body ? JSON.parse(options.body) : null });
    return handler(String(url), options);
  });
  return calls;
}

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

const fakeLaya = (result, calls = []) => async (prompt, opts) => {
  calls.push({ prompt, opts });
  return result;
};

test("Decider request is prompt-only with the exact Decisions shape", async (t) => {
  const calls = mockFetch(t, () => Response.json(decision("coding", 0.5)));
  const groqCalls = [];
  const d = await decideRoute(
    {
      prompt: "build a calculator",
      agent: "auto",
      workspaceContext: undefined,
      history: [{ role: "user", content: "HISTORY-MARK" }],
      userId: "USER-MARK",
      tools: [{ name: "TOOL-MARK" }],
    },
    { env: KEY_ENV, getGroq: fakeGroq("chat", groqCalls) },
  );
  assert.deepEqual([d.route, d.routing.source], ["coding", "decider"]);
  assert.equal(groqCalls.length, 0);
  assert.equal(calls.length, 1);
  const { url, options, body } = calls[0];
  assert.equal(url, DECIDER_URL);
  assert.equal(options.method, "POST");
  assert.equal(options.redirect, "error");
  assert.equal(options.headers.Authorization, "Bearer decider-secret");
  assert.ok(options.signal instanceof AbortSignal);
  assert.deepEqual(Object.keys(body).sort(), ["model", "questions", "state"]);
  assert.equal(body.model, "perplexity/pplx-decider-v1.3:free");
  assert.equal(body.state, "build a calculator");
  assert.equal(body.questions.route.type, "choice");
  assert.equal(body.questions.route.instructions, "Which Nexus agent should handle this request?");
  assert.deepEqual(Object.keys(body.questions.route.criteria).sort(), [...LABELS].sort());
  for (const text of Object.values(body.questions.route.criteria)) {
    assert.equal(typeof text, "string");
    assert.ok(text.length >= 20, text);
  }
  const sent = JSON.stringify(body);
  for (const mark of ["HISTORY-MARK", "USER-MARK", "TOOL-MARK"]) assert.ok(!sent.includes(mark), mark);
});

for (const route of LABELS) {
  test(`Auto uses a valid Decider ${route} decision`, async (t) => {
    const calls = mockFetch(t, () => Response.json(decision(route, route === "chat" ? 0.5 : 0.9)));
    const groqCalls = [];
    const layaCalls = [];
    const d = await decideRoute(
      { prompt: "anything", agent: "auto" },
      {
        env: { ...KEY_ENV, NEXUS_LAYA_URL: "http://127.0.0.1:8768/classify" },
        classify: fakeLaya({ ok: true, route: "ppt", confidence: 1 }, layaCalls),
        getGroq: fakeGroq("chat", groqCalls),
      },
    );
    assert.equal(d.route, route);
    assert.equal(d.routing.source, "decider");
    assert.equal(d.routing.reason, undefined);
    assert.equal(typeof d.routing.elapsedMs, "number");
    assert.equal(calls.length, 1);
    assert.equal(layaCalls.length + groqCalls.length, 0);
  });
}

test("explicit choice bypasses Decider, Laya and Groq", async (t) => {
  const calls = mockFetch(t, () => Response.json(decision("pdf")));
  const groqCalls = [];
  const layaCalls = [];
  const d = await decideRoute(
    { prompt: "make slides", agent: "coding" },
    { env: { ...KEY_ENV, NEXUS_LAYA_URL: "http://127.0.0.1:8768/classify" }, classify: fakeLaya({ ok: true, route: "pdf", confidence: 1 }, layaCalls), getGroq: fakeGroq("ppt", groqCalls) },
  );
  assert.deepEqual([d.route, d.routing.source], ["coding", "explicit"]);
  assert.equal(calls.length + layaCalls.length + groqCalls.length, 0);
});

test("selected context bypasses Decider and Groq, using loopback-only Laya then keywords", async (t) => {
  const calls = mockFetch(t, () => Response.json(decision("search")));
  const groqCalls = [];
  const layaCalls = [];
  const workspaceContext = { skills: [{ name: "S", body: "CONTEXT-MARK" }] };
  const d = await decideRoute(
    { prompt: "news on pears", workspaceContext },
    {
      env: { ...KEY_ENV, NEXUS_LAYA_URL: "http://127.0.0.1:8768/classify" },
      classify: fakeLaya({ ok: true, route: "search", confidence: 0.9 }, layaCalls),
      getGroq: fakeGroq("chat", groqCalls),
    },
  );
  assert.deepEqual([d.route, d.routing.source], ["search", "laya"]);
  assert.equal(calls.length, 0, "prompt with selected context must not go to Decider");
  assert.equal(groqCalls.length, 0);
  assert.equal(layaCalls[0].prompt, "news on pears");
  assert.equal(layaCalls[0].opts.localOnly, true);
  assert.ok(!JSON.stringify(layaCalls).includes("CONTEXT-MARK"));

  const kw = await decideRoute(
    { prompt: "make a pdf", workspaceContext },
    { env: KEY_ENV, classify: fakeLaya({ ok: false, reason: "busy" }, layaCalls), getGroq: fakeGroq("chat", groqCalls) },
  );
  // No Laya URL configured here, so classify is not consulted; keywords are final.
  assert.deepEqual([kw.route, kw.routing.source, kw.routing.reason], ["pdf", "keyword", "local_only"]);
  assert.equal(calls.length + groqCalls.length, 0);
});

test("hard local mode bypasses Decider and Groq and blocks remote Laya without sending", async (t) => {
  const calls = mockFetch(t, () => Response.json(decision("chat")));
  const groqCalls = [];
  const d = await decideRoute(
    { prompt: "make a pdf" },
    { env: { ...KEY_ENV, LOCAL_ONLY_MODE: "true", NEXUS_LAYA_URL: "https://laya.example.com/classify" }, getGroq: fakeGroq("chat", groqCalls) },
  );
  assert.deepEqual([d.route, d.routing.source, d.routing.reason], ["pdf", "keyword", "remote_blocked"]);
  assert.equal(calls.length + groqCalls.length, 0);
});

test("Prefer local allows Decider but never Groq", async (t) => {
  let reply = () => Response.json(decision("ppt", 0.95));
  const calls = mockFetch(t, (url, options) => reply(url, options));
  const groqCalls = [];
  const env = { ...KEY_ENV, NEXUS_PREFER_LOCAL: "true" };
  const ok = await decideRoute({ prompt: "slides" }, { env, getGroq: fakeGroq("chat", groqCalls) });
  assert.deepEqual([ok.route, ok.routing.source], ["ppt", "decider"]);

  reply = () => new Response("down decider-secret", { status: 500 });
  const kw = await decideRoute(
    { prompt: "make a pdf" },
    { env, classify: fakeLaya({ ok: false, reason: "timeout" }), getGroq: fakeGroq("coding", groqCalls) },
  );
  assert.deepEqual([kw.route, kw.routing.source, kw.routing.reason], ["pdf", "keyword", "unavailable"]);
  assert.equal(groqCalls.length, 0);
  assert.equal(calls.length, 2);
});

test("no dedicated Decider key keeps the Laya then Groq behaviour, legacy key included", async (t) => {
  const calls = mockFetch(t, () => Response.json(decision("pdf")));
  const groqCalls = [];
  const layaCalls = [];
  const viaLaya = await decideRoute(
    { prompt: "hi" },
    { env: { OPENROUTER_API_KEY: "legacy-secret", NEXUS_LAYA_URL: "http://127.0.0.1:8768/classify" }, classify: fakeLaya({ ok: true, route: "image", confidence: 0.9 }, layaCalls), getGroq: fakeGroq("chat", groqCalls) },
  );
  assert.deepEqual([viaLaya.route, viaLaya.routing.source, viaLaya.routing.reason], ["image", "laya", undefined]);
  const viaGroq = await decideRoute(
    { prompt: "write code" },
    { env: { NEXUS_OPENROUTER_CHAT_KEY: "  ", NEXUS_LAYA_URL: "http://127.0.0.1:8768/classify" }, classify: fakeLaya({ ok: false, reason: "busy" }, layaCalls), getGroq: fakeGroq("coding", groqCalls) },
  );
  assert.deepEqual([viaGroq.route, viaGroq.routing.source, viaGroq.routing.reason], ["coding", "groq", "busy"]);
  assert.equal(calls.length, 0, "only NEXUS_OPENROUTER_CHAT_KEY may reach Decider");
});

test("low-confidence Decider answers fall back to Laya, then Groq", async (t) => {
  const calls = mockFetch(t, () => Response.json(decision("coding", 0.49)));
  const groqCalls = [];
  const viaLaya = await decideRoute(
    { prompt: "write code" },
    { env: { ...KEY_ENV, NEXUS_LAYA_URL: "http://127.0.0.1:8768/classify" }, classify: fakeLaya({ ok: true, route: "coding", confidence: 0.9 }), getGroq: fakeGroq("chat", groqCalls) },
  );
  assert.deepEqual([viaLaya.route, viaLaya.routing.source, viaLaya.routing.reason], ["coding", "laya", "low_confidence"]);
  const viaGroq = await decideRoute({ prompt: "write code" }, { env: KEY_ENV, getGroq: fakeGroq("coding", groqCalls) });
  assert.deepEqual([viaGroq.route, viaGroq.routing.source, viaGroq.routing.reason], ["coding", "groq", "low_confidence"]);
  assert.equal(calls.length, 2);
});

test("invalid Decider answers fall back with reason invalid", async (t) => {
  let body = null;
  let raw = null;
  const calls = mockFetch(t, () => raw !== null ? new Response(raw, { status: 200 }) : Response.json(body));
  const invalidBodies = [
    {},
    { answers: {} },
    { answers: { route: "chat" } },
    { answers: { route: { type: "text", choice: "chat", confidence: 0.9 } } },
    { answers: { route: { type: "choice", choice: "image_gen", confidence: 0.9 } } },
    { answers: { route: { type: "choice", choice: "banana", confidence: 0.9 } } },
    { answers: { route: { type: "choice", choice: "CHAT", confidence: 0.9 } } },
    { answers: { route: { type: "choice", choice: "chat", confidence: "0.9" } } },
    { answers: { route: { type: "choice", choice: "chat", confidence: 1.5 } } },
    { answers: { route: { type: "choice", choice: "chat", confidence: -0.1 } } },
    { answers: { route: { type: "choice", choice: "chat" } } },
    { answers: { route: { type: "choice", choice: 7, confidence: 0.9 } } },
    // Strict typed contract: only answers.route.choice is the chosen label.
    { answers: { route: { type: "choice", value: "chat", confidence: 0.9 } } },
    { answers: { route: { type: "choice", answer: "chat", confidence: 0.9 } } },
    { answers: { route: { type: "choice", selected: "chat", confidence: 0.9 } } },
    { answers: { route: { type: "choice", selected_choice: "chat", confidence: 0.9 } } },
  ];
  for (const bad of invalidBodies) {
    body = bad;
    const d = await decideRoute({ prompt: "hi" }, { env: KEY_ENV, getGroq: fakeGroq("search") });
    assert.deepEqual([d.route, d.routing.source, d.routing.reason], ["search", "groq", "invalid"], JSON.stringify(bad));
  }
  raw = "{not-json";
  const malformed = await decideRoute({ prompt: "hi" }, { env: KEY_ENV, getGroq: fakeGroq("search") });
  assert.deepEqual([malformed.route, malformed.routing.source, malformed.routing.reason], ["search", "groq", "invalid"]);
  assert.equal(calls.length, invalidBodies.length + 1);
});

test("oversized Decider responses fall back, declared and streamed", async (t) => {
  let mode = "declared";
  mockFetch(t, () => {
    if (mode === "declared") {
      return new Response("{}", { status: 200, headers: { "content-length": "100000" } });
    }
    return new Response(new ReadableStream({
      start(controller) {
        controller.enqueue(new TextEncoder().encode("x".repeat(3000)));
        controller.enqueue(new TextEncoder().encode("x".repeat(3000)));
        controller.close();
      },
    }), { status: 200 });
  });
  const declared = await decideRoute({ prompt: "hi" }, { env: KEY_ENV, getGroq: fakeGroq("chat") });
  assert.deepEqual([declared.routing.source, declared.routing.reason], ["groq", "oversized"]);
  mode = "streamed";
  const streamed = await decideRoute({ prompt: "hi" }, { env: KEY_ENV, getGroq: fakeGroq("chat") });
  assert.deepEqual([streamed.routing.source, streamed.routing.reason], ["groq", "oversized"]);
});

test("429 and provider failures fall back without leaking raw errors", async (t) => {
  let status = 429;
  mockFetch(t, () => new Response("raw provider body decider-secret PROMPT-MARK", { status }));
  const limited = await decideRoute({ prompt: "PROMPT-MARK" }, { env: KEY_ENV, getGroq: fakeGroq("search") });
  assert.deepEqual([limited.route, limited.routing.source, limited.routing.reason], ["search", "groq", "busy"]);
  status = 500;
  const down = await decideRoute({ prompt: "PROMPT-MARK" }, { env: KEY_ENV, getGroq: fakeGroq("search") });
  assert.deepEqual([down.route, down.routing.source, down.routing.reason], ["search", "groq", "unavailable"]);
  const text = JSON.stringify(down.routing);
  assert.ok(!text.includes("PROMPT-MARK") && !text.includes("decider-secret") && !text.includes("raw provider"));
});

test("Decider fetch errors are sanitized in the ledger", async (t) => {
  mockFetch(t, () => { throw new Error("boom with decider-secret and LEDGER-MARK"); });
  const d = await decideRoute({ prompt: "LEDGER-MARK prompt" }, { env: KEY_ENV, getGroq: fakeGroq("chat") });
  assert.deepEqual([d.routing.source, d.routing.reason], ["groq", "unavailable"]);
  const text = JSON.stringify(summary());
  assert.ok(!text.includes("LEDGER-MARK"));
  assert.ok(!text.includes("decider-secret"));
  assert.ok(!text.includes("boom with"));
  const s = summary();
  assert.ok(s.recent.some((e) => e.provider === "openrouter" && e.model === "perplexity/pplx-decider-v1.3:free" && !e.ok && e.error === "unavailable"));
});

test("live Decider usage reaches ledger tokens but not the public result", async (t) => {
  let usage = { prompt_tokens: 184, completion_tokens: 1 };
  mockFetch(t, () => Response.json({ ...decision("chat", 0.9), usage }));
  const deciderTotals = () => summary().totals
    .filter((row) => row.provider === "openrouter" && row.model === "perplexity/pplx-decider-v1.3:free")
    .reduce((a, row) => ({ calls: a.calls + row.calls, inTok: a.inTok + row.inTok, outTok: a.outTok + row.outTok }), { calls: 0, inTok: 0, outTok: 0 });

  const before = deciderTotals();
  const d = await decideRoute({ prompt: "hi" }, { env: KEY_ENV, getGroq: () => null });
  assert.deepEqual([d.route, d.routing.source], ["chat", "decider"]);
  assert.equal(d.usage, undefined);
  assert.deepEqual(Object.keys(d.routing).sort(), ["elapsedMs", "source"]);
  const after = deciderTotals();
  assert.deepEqual(
    { calls: after.calls - before.calls, inTok: after.inTok - before.inTok, outTok: after.outTok - before.outTok },
    { calls: 1, inTok: 184, outTok: 1 },
  );

  // The classifier's own public result strips usage too, and non-numeric
  // usage values are sanitized instead of reaching the ledger.
  usage = { input_tokens: "184", output_tokens: { evil: 1 } };
  const beforeDirect = deciderTotals();
  const direct = await classifyWithDecider("hi", { env: KEY_ENV });
  assert.equal(direct.ok, true);
  assert.equal(direct.usage, undefined);
  assert.deepEqual(Object.keys(direct).sort(), ["confidence", "elapsedMs", "ok", "route"]);
  const afterDirect = deciderTotals();
  assert.deepEqual(
    { calls: afterDirect.calls - beforeDirect.calls, inTok: afterDirect.inTok - beforeDirect.inTok, outTok: afterDirect.outTok - beforeDirect.outTok },
    { calls: 1, inTok: 0, outTok: 0 },
  );
});

test("decider module exposes only the canonical classifier", () => {
  assert.equal(typeof deciderModule.classifyWithDecider, "function");
  assert.equal(deciderModule.decideWithDecider, undefined);
  assert.equal(deciderModule.classifyDecider, undefined);
  assert.equal(deciderModule.default, undefined);
});

test("router uses the canonical classifyDecider dep, passing env only (no duplicate key)", async (t) => {
  const calls = mockFetch(t, () => Response.json(decision("chat")));
  const seen = [];
  const env = { ...KEY_ENV };
  const d = await decideRoute(
    { prompt: "slides" },
    {
      env,
      classifyDecider: async (prompt, opts) => {
        seen.push({ prompt, opts });
        return { ok: true, route: "ppt", confidence: 0.9 };
      },
      getGroq: () => null,
    },
  );
  assert.deepEqual([d.route, d.routing.source], ["ppt", "decider"]);
  assert.equal(calls.length, 0);
  assert.equal(seen.length, 1);
  assert.equal(seen[0].prompt, "slides");
  assert.equal(seen[0].opts.env, env);
  assert.equal(Object.hasOwn(seen[0].opts, "key"), false, "key must not be passed alongside env");
  assert.equal(seen[0].opts.timeoutMs, 1500);
});

test("Decider timeouts fall back to Laya with reason timeout", async (t) => {
  mockFetch(t, (url, options) => new Promise((resolve, reject) => {
    const timer = setTimeout(() => resolve(Response.json(decision("pdf"))), 1000);
    options.signal.addEventListener("abort", () => {
      clearTimeout(timer);
      reject(Object.assign(new Error("aborted decider-secret"), { name: "AbortError" }));
    }, { once: true });
  }));
  const start = Date.now();
  const d = await decideRoute(
    { prompt: "make a pdf" },
    {
      env: { ...KEY_ENV, NEXUS_LAYA_URL: "http://127.0.0.1:8768/classify" },
      deciderTimeoutMs: 50,
      classify: fakeLaya({ ok: true, route: "pdf", confidence: 0.9 }),
      getGroq: fakeGroq("chat"),
    },
  );
  assert.ok(Date.now() - start < 800, "deadline was not enforced");
  assert.deepEqual([d.route, d.routing.source, d.routing.reason], ["pdf", "laya", "timeout"]);
});

test("the Decider deadline also covers a slow response body", async (t) => {
  mockFetch(t, () => new Response(new ReadableStream({
    pull(controller) {
      if (!this.sent) {
        this.sent = true;
        controller.enqueue(new TextEncoder().encode('{"answers":{'));
      }
    },
  }), { status: 200 }));
  const start = Date.now();
  const d = await decideRoute(
    { prompt: "make a pdf" },
    { env: KEY_ENV, deciderTimeoutMs: 50, getGroq: fakeGroq("pdf") },
  );
  assert.ok(Date.now() - start < 800, "body read was not bounded by the deadline");
  assert.deepEqual([d.route, d.routing.source, d.routing.reason], ["pdf", "groq", "timeout"]);
});

test("final keyword fallback after Decider, Laya and Groq fail keeps the first reason", async (t) => {
  mockFetch(t, () => new Response("down", { status: 503 }));
  const d = await decideRoute(
    { prompt: "make a pdf" },
    {
      env: { ...KEY_ENV, NEXUS_LAYA_URL: "http://127.0.0.1:8768/classify" },
      classify: fakeLaya({ ok: false, reason: "busy" }),
      getGroq: () => null,
    },
  );
  assert.deepEqual([d.route, d.routing.source, d.routing.reason], ["pdf", "keyword", "busy"]);
});

test("routing metadata never contains prompt, context, history or the key", async (t) => {
  mockFetch(t, () => Response.json(decision("chat", 0.9)));
  const d = await decideRoute(
    { prompt: "PROMPT-MARK", workspaceContext: undefined, history: [{ role: "user", content: "HISTORY-MARK" }] },
    { env: KEY_ENV, getGroq: () => null },
  );
  const text = JSON.stringify(d.routing);
  for (const mark of ["PROMPT-MARK", "HISTORY-MARK", "decider-secret"]) assert.ok(!text.includes(mark), mark);
  assert.deepEqual(Object.keys(d.routing).sort(), ["elapsedMs", "source"]);
});
