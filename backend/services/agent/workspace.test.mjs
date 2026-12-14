import { test } from "node:test";
import assert from "node:assert/strict";
import { runBodySchema } from "./schemas.js";
import { localAgent } from "./agents/local.agent.js";
import { codingAgent } from "./agents/coding.agent.js";
import { chatAgent } from "./agents/chat.agent.js";
import { decideRoute } from "./graph/router.js";
import { createGraph } from "./graph/graph.js";

const skill = { name: "Style", body: "Use amber" };
const toolResult = { label: "Stock", text: "14 pears" };
const workspaceContext = { skills: [skill], toolResult };

test("selected context does not change prompt-only routing", async (t) => {
  // Private routing: selected context skips Decider and Groq entirely; only
  // loopback Laya (prompt only) and keywords may classify.
  const calls = [];
  t.mock.method(globalThis, "fetch", async () => { calls.push(1); throw new Error("must not fetch"); });
  let groqCalled = false;
  const layaCalls = [];
  const routed = await decideRoute(
    { prompt: "news on pears", workspaceContext },
    {
      env: { NEXUS_OPENROUTER_CHAT_KEY: "decider-secret", NEXUS_LAYA_URL: "http://127.0.0.1:8768/classify" },
      classify: async (prompt, opts) => {
        layaCalls.push({ prompt, opts });
        assert.doesNotMatch(prompt, /Use amber|14 pears/);
        return { ok: true, route: "search", confidence: 0.9 };
      },
      getGroq: () => { groqCalled = true; return null; },
    },
  );
  assert.deepEqual([routed.route, routed.routing.source], ["search", "laya"]);
  assert.equal(calls.length, 0, "selected context must not reach Decider");
  assert.equal(groqCalled, false, "selected context must not reach Groq");
  assert.equal(layaCalls[0].prompt, "news on pears");
  assert.equal(layaCalls[0].opts.localOnly, true);
});

test("local preference skips hosted classification after a Laya timeout", async () => {
  let hosted = false;
  const local = await decideRoute({ prompt: "hello" }, {
    env: { NEXUS_LAYA_URL: "http://localhost/classify", NEXUS_PREFER_LOCAL: "true" },
    classify: async () => ({ ok: false, reason: "timeout" }),
    getGroq: () => { hosted = true; return null; },
  });
  assert.equal(hosted, false);
  assert.deepEqual([local.routing.source, local.routing.reason], ["keyword", "timeout"]);
});

test("network agents never receive attached context", async () => {
  for (const route of ["image", "pdf", "ppt", "pdf-rag", "image-analyzer"]) {
    const seen = [];
    const graph = createGraph({
      decide: async () => ({ route, routing: { source: "laya" } }), env: {},
      agents: { [route]: async (state) => { seen.push(state); return { aiResponse: "ok" }; } },
    });
    await graph.invoke({ agent: "auto", prompt: "p", workspaceContext });
    assert.equal(seen[0].prompt, "p");
    assert.equal(seen[0].workspaceContext, undefined);
  }
});

test("Auto under local preference refuses network agents", async () => {
  for (const route of ["image", "search", "pdf", "ppt"]) {
    const preview = createGraph({ decide: async () => ({ route, routing: { source: "keyword" } }),
      env: { NEXUS_PREFER_LOCAL: "true" }, agents: { [route]: assert.fail }, searchAgent: assert.fail });
    await assert.rejects(preview.invoke({ agent: "auto" }), { code: "FORBIDDEN" });
  }
});

test("LOCAL_ONLY_MODE refuses network agents even when chosen explicitly", async () => {
  for (const route of ["image", "search", "pdf", "ppt", "pdf-rag", "image-analyzer"]) {
    const graph = createGraph({ decide: async () => ({ route, routing: { source: "explicit" } }),
      env: { LOCAL_ONLY_MODE: "true" }, agents: { [route]: assert.fail }, searchAgent: assert.fail });
    await assert.rejects(graph.invoke({ agent: route }), { code: "FORBIDDEN" });
  }
});

test("under local preference an explicit hosted choice wins; Auto, context and LOCAL_ONLY stay local", async (t) => {
  const requests = [];
  t.mock.method(globalThis, "fetch", async (url, options) => {
    if (!options.body) return Response.json({});
    requests.push(String(url));
    return Response.json({ choices: [{ message: { content: "<html>" + "a".repeat(220) + "</html>" } }] });
  });
  const env = { ...process.env };
  t.after(() => { process.env = env; });
  // No hosted credentials, so nothing leaves the machine: the hosted path ends in MODEL_UNAVAILABLE.
  const hosted = /^(AWS_|GROQ_|MISTRAL_|OPENROUTER_|OPENCODE_ZEN_|BEDROCK_)/;
  process.env = Object.fromEntries(Object.entries(env).filter(([key]) => !hosted.test(key)));
  Object.assign(process.env, { NEXUS_PREFER_LOCAL: "true", LOCAL_ONLY_MODE: "" });
  const local = () => requests.filter((url) => new URL(url).hostname === "host.docker.internal" || /^(127\.|localhost)/.test(new URL(url).hostname));
  await assert.rejects(chatAgent({ agent: "chat", prompt: "hi" }), { code: "MODEL_UNAVAILABLE" });
  await assert.rejects(codingAgent({ agent: "coding", model: "groq-oss", prompt: "site" }), { code: "MODEL_UNAVAILABLE" });
  assert.deepEqual(requests, []);
  await chatAgent({ prompt: "hi" });
  await chatAgent({ agent: "chat", prompt: "hi", workspaceContext });
  await codingAgent({ agent: "coding", model: "auto", prompt: "site" });
  await codingAgent({ agent: "coding", model: "groq-oss", prompt: "site", workspaceContext });
  process.env.LOCAL_ONLY_MODE = "true";
  await chatAgent({ agent: "chat", prompt: "hi" });
  await codingAgent({ agent: "coding", model: "groq-oss", prompt: "site" });
  assert.equal(local().length, 6);
  assert.equal(requests.length, 6);
});

test("search sends only the prompt off-machine and keeps context for the final answer", async () => {
  const calls = [];
  const graph = createGraph({
    decide: async () => ({ route: "search", routing: { source: "laya" } }), env: {}, agents: {},
    searchAgent: async (state) => { calls.push(state); return { aiResponse: "found" }; },
    chatAgent: async (state) => { calls.push(state); return { aiResponse: "answer" }; },
  });
  await graph.invoke({ agent: "auto", prompt: "news", workspaceContext });
  assert.equal(calls[0].prompt, "news");
  assert.equal(calls[0].workspaceContext, undefined);
  assert.deepEqual(calls[1], { prompt: "found", workspaceContext });
});

test("local workspace messages stay on the configured machine and reject redirects", async (t) => {
  const calls = [];
  t.mock.method(globalThis, "fetch", async (url, options) => {
    if (!options.body) return Response.json({});
    calls.push({ url, redirect: options.redirect });
    return Response.json({ choices: [{ message: { content: "Answer" } }] });
  });
  const original = process.env.LOCAL_LLM_URL;
  t.after(() => {
    if (original === undefined) delete process.env.LOCAL_LLM_URL;
    else process.env.LOCAL_LLM_URL = original;
  });
  process.env.LOCAL_LLM_URL = "https://external.invalid/v1";
  const remote = await import("./agents/local.agent.js?remote");
  const state = { prompt: "hello", model: "local:test", workspaceContext };
  await assert.rejects(remote.localAgent(state), { code: "LOCAL_MODEL_NOT_RUNNING" });
  await assert.rejects(localAgent({ ...state, model: "local:test:cloud" }), { code: "LOCAL_MODEL_NOT_RUNNING" });
  await localAgent(state);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].redirect, "error");
});

test("only bounded text can enter the workspace", () => {
  const parse = (context) => runBodySchema.safeParse({ prompt: "hi", workspaceContext: context });
  assert.deepEqual(parse(workspaceContext).data.workspaceContext, workspaceContext);
  for (const context of [
    { skills: Array(4).fill(skill) },
    { skills: [{ ...skill, body: "a".repeat(6001) }] },
    { skills: [{ ...skill, name: " " }] },
    { skills: [{ ...skill, script: "run" }] },
    { skills: [], toolResult: { label: "a", text: "a".repeat(8001) } },
    { ...workspaceContext, command: "run" },
  ]) assert.equal(parse(context).success, false);
});

test("local chat and website generation include selected text without changing history", async (t) => {
  const requests = [];
  t.mock.method(globalThis, "fetch", async (_url, options) => {
    if (!options.body) return Response.json({});
    requests.push(JSON.parse(options.body));
    return Response.json({ choices: [{ message: { content: "<html>" + "a".repeat(220) + "</html>" } }] });
  });
  const state = { workspaceContext, model: "local:qwen2.5-coder:3b", prompt: "hello", history: [{ role: "user", content: "hello" }] };
  await localAgent(state);
  await codingAgent(state);
  assert.equal(requests.length, 2);
  for (const { messages } of requests) {
    assert.match(JSON.stringify(messages), /Use amber/);
    assert.match(JSON.stringify(messages), /14 pears/);
    assert.deepEqual(messages.at(-1), { role: "user", content: "hello" });
  }
  assert.deepEqual(state.history, [{ role: "user", content: "hello" }]);
});

test("context-bearing requests cannot select hosted fallback via an empty local model", async (t) => {
  const requests = [];
  t.mock.method(globalThis, "fetch", async (url, options) => {
    if (!options.body) return Response.json({});
    requests.push({ url, ...JSON.parse(options.body) });
    return Response.json({ choices: [{ message: { content: "<html>" + "a".repeat(220) + "</html>" } }] });
  });
  const state = { workspaceContext, model: "local:", prompt: "example" };
  await chatAgent(state);
  await codingAgent(state);
  assert.equal(requests.length, 2);
  for (const request of requests) {
    assert.equal(request.model, "qwen2.5-coder:3b");
    assert.match(request.url, /\/v1\/chat\/completions$/);
  }
});
