import { test } from "node:test";
import assert from "node:assert/strict";
import { createGraph } from "./graph.js";

const routing = { source: "laya", elapsedMs: 7 };

test("graph adds routing metadata and preserves the route", async () => {
  const g = createGraph({
    decide: async () => ({ route: "pdf", routing }),
    agents: { pdf: async () => ({ aiResponse: "doc", artifacts: [1] }) },
    chatAgent: async () => ({ aiResponse: "chat" }),
    searchAgent: async () => ({ aiResponse: "unused" }),
  });
  const r = await g.invoke({ prompt: "p" });
  assert.deepEqual(r, { aiResponse: "doc", artifacts: [1], route: "pdf", routing });
});

test("search route keeps search->chat and passes workspace context to the final chat", async () => {
  const chatCalls = [];
  const g = createGraph({
    decide: async () => ({ route: "search", routing: { source: "explicit", elapsedMs: 0 } }),
    agents: {},
    searchAgent: async (s) => ({ aiResponse: `results for ${s.prompt}` }),
    chatAgent: async (s) => { chatCalls.push(s); return { aiResponse: "summary" }; },
  });
  const r = await g.invoke({ prompt: "news", workspaceContext: "CTX", userId: "u1" });
  assert.deepEqual(r, { aiResponse: "summary", route: "search->chat", routing: { source: "explicit", elapsedMs: 0 } });
  assert.equal(chatCalls[0].prompt, "results for news");
  assert.equal(chatCalls[0].workspaceContext, "CTX");
});

test("unknown route falls back to chat agent", async () => {
  const g = createGraph({
    decide: async () => ({ route: "nope", routing: { source: "keyword", reason: "groq_unavailable", elapsedMs: 1 } }),
    agents: {},
    chatAgent: async () => ({ aiResponse: "hi" }),
    searchAgent: async () => ({}),
  });
  const r = await g.invoke({ prompt: "x" });
  assert.equal(r.route, "nope");
  assert.equal(r.routing.reason, "groq_unavailable");
});

test("default graph exports invoke", async () => {
  const { graph } = await import("./graph.js");
  assert.equal(typeof graph.invoke, "function");
});
