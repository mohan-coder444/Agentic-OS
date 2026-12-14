import { test } from "node:test";
import assert from "node:assert/strict";
import { HOSTED_MODELS, availableHostedModels, hostedChat } from "./config/hosted.js";
import { CODING_MODELS, findModel } from "./config/models.js";
import { chatAgent } from "./agents/chat.agent.js";
import { codingAgent } from "./agents/coding.agent.js";
import { createGraph } from "./graph/graph.js";

const GEMINI = "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions";
const MISTRAL = "https://api.mistral.ai/v1/chat/completions";
const html = "<html>" + "a".repeat(220) + "</html>";

function fakeFetch(t, reply = (url) => ({ choices: [{ message: { content: "Hello from " + url } }] })) {
  const calls = [];
  t.mock.method(globalThis, "fetch", async (url, options = {}) => {
    calls.push({ url: String(url), headers: options.headers || {}, redirect: options.redirect, body: options.body ? JSON.parse(options.body) : null });
    const value = reply(String(url));
    return value instanceof Response ? value : Response.json(value);
  });
  return calls;
}

function withEnv(t, values) {
  const saved = { ...process.env };
  t.after(() => { process.env = saved; });
  process.env = { ...saved, LOCAL_ONLY_MODE: "", NEXUS_PREFER_LOCAL: "", ...values };
}

test("NEXUS_MISTRAL_CHAT_KEY enables Mistral Small 4 without enabling the old Mistral fallbacks", async (t) => {
  withEnv(t, { NEXUS_MISTRAL_CHAT_KEY: "chat-only" });
  delete process.env.MISTRAL_API_KEY;
  assert.deepEqual(availableHostedModels().map((m) => m.id), ["mistral-small-4"]);
  const calls = fakeFetch(t);
  await hostedChat("mistral-small-4", [{ role: "user", content: "hi" }]);
  assert.equal(calls[0].headers.Authorization, "Bearer chat-only");
  const { getMistral } = await import("./config/llm.js");
  assert.equal(getMistral(), null, "Build fallback, PDF, slides and image agents stay off");
});

test("hosted models appear only when their provider key is configured", () => {
  const ids = (env) => availableHostedModels(env).map((m) => m.id);
  assert.deepEqual(ids({}), []);
  assert.deepEqual(ids({ GEMINI_API_KEY: "g" }), ["gemini-4-carbon", "gemini-4-neon", "gemini-4-hydrogen"]);
  assert.deepEqual(ids({ MISTRAL_API_KEY: "m" }), ["mistral-small-4"]);
  assert.deepEqual(ids({ GEMINI_API_KEY: " ", MISTRAL_API_KEY: "" }), []);
  for (const model of HOSTED_MODELS) {
    assert.ok(CODING_MODELS.some((m) => m.id === model.id), `${model.id} is selectable in Build`);
    assert.equal(findModel(model.id).provider, model.provider);
    assert.equal(JSON.stringify(model).includes("KEY"), false, "no key names leak into the public list");
  }
});

test("hostedChat sends the documented model id to the provider with the server-side key", async (t) => {
  withEnv(t, { GEMINI_API_KEY: "gem-secret", MISTRAL_API_KEY: "mis-secret" });
  const calls = fakeFetch(t);
  const gemini = await hostedChat("gemini-4-neon", [{ role: "user", content: "hi" }]);
  const mistral = await hostedChat("mistral-small-4", [{ role: "user", content: "hi" }], { maxTokens: 50 });
  assert.equal(gemini.content, "Hello from " + GEMINI);
  assert.equal(mistral.content, "Hello from " + MISTRAL);
  assert.deepEqual(calls.map((c) => [c.url, c.body.model, c.headers.Authorization, c.redirect]), [
    [GEMINI, "gemini-4-neon", "Bearer gem-secret", "error"],
    [MISTRAL, "mistral-small-2603", "Bearer mis-secret", "error"],
  ]);
  assert.equal(calls[1].body.max_tokens, 50);
});

test("hostedChat fails clearly without leaking the key when the provider refuses", async (t) => {
  withEnv(t, { GEMINI_API_KEY: "gem-secret" });
  fakeFetch(t, () => new Response("bad key gem-secret", { status: 401 }));
  await assert.rejects(hostedChat("gemini-4-carbon", [{ role: "user", content: "hi" }]), (error) => {
    assert.equal(error.code, "MODEL_UNAVAILABLE");
    assert.doesNotMatch(error.message, /gem-secret/);
    return true;
  });
  fakeFetch(t, () => new Response("{}", { status: 429 }));
  await assert.rejects(hostedChat("gemini-4-carbon", [{ role: "user", content: "hi" }]), (error) => {
    assert.equal(error.code, "MODEL_UNAVAILABLE");
    assert.match(error.message, /usage limit/i);
    return true;
  });
  delete process.env.MISTRAL_API_KEY;
  await assert.rejects(hostedChat("mistral-small-4", []), { code: "MODEL_UNAVAILABLE" });
  await assert.rejects(hostedChat("not-a-model", []), { code: "INVALID_INPUT" });
});

test("Chat with an explicit Gemini or Mistral model answers from that provider", async (t) => {
  withEnv(t, { GEMINI_API_KEY: "g", MISTRAL_API_KEY: "m", NEXUS_PREFER_LOCAL: "true" });
  const calls = fakeFetch(t);
  const history = [{ role: "user", content: "earlier" }, { role: "assistant", content: "ok" }];
  const reply = await chatAgent({ agent: "chat", model: "mistral-small-4", prompt: "hi", history });
  assert.equal(reply.aiResponse, "Hello from " + MISTRAL);
  assert.equal(reply.modelUsed, "mistral-small-4");
  assert.deepEqual(calls[0].body.messages.slice(1).map((m) => m.content), ["earlier", "ok", "hi"]);
});

test("Build with an explicit Gemini model returns its page and never falls back to another provider", async (t) => {
  withEnv(t, { GEMINI_API_KEY: "g" });
  const calls = fakeFetch(t, () => ({ choices: [{ message: { content: "```html\n" + html + "\n```" } }] }));
  const built = await codingAgent({ agent: "coding", model: "gemini-4-hydrogen", prompt: "site" });
  assert.equal(built.artifacts[0].files[0].content, html);
  assert.equal(built.artifacts[0].modelUsed, "gemini-4-hydrogen");
  assert.deepEqual(calls.map((c) => c.url), [GEMINI]);

  const failing = fakeFetch(t, () => new Response("down", { status: 503 }));
  await assert.rejects(codingAgent({ agent: "coding", model: "gemini-4-hydrogen", prompt: "site" }), { code: "MODEL_UNAVAILABLE" });
  assert.deepEqual(failing.map((c) => c.url), [GEMINI], "no silent switch to Bedrock, Mistral or Groq");
});

test("selected context and LOCAL_ONLY_MODE keep Gemini and Mistral requests local", async (t) => {
  withEnv(t, { GEMINI_API_KEY: "g", MISTRAL_API_KEY: "m" });
  const calls = fakeFetch(t, () => ({ choices: [{ message: { content: html } }] }));
  const workspaceContext = { skills: [{ name: "S", body: "Use amber" }] };
  await chatAgent({ agent: "chat", model: "gemini-4-carbon", prompt: "hi", workspaceContext });
  await codingAgent({ agent: "coding", model: "mistral-small-4", prompt: "site", workspaceContext });
  process.env.LOCAL_ONLY_MODE = "true";
  await chatAgent({ agent: "chat", model: "gemini-4-carbon", prompt: "hi" });
  // GETs are local Cookbook config lookups; count only model requests.
  const posts = calls.filter((c) => c.body);
  assert.equal(posts.length, 3);
  assert.ok(calls.every((c) => !/googleapis|mistral\.ai/.test(c.url)), calls.map((c) => c.url).join(", "));
});

test("oversized provider responses are cut off, even without a length header", async (t) => {
  withEnv(t, { GEMINI_API_KEY: "g" });
  fakeFetch(t, () => new Response(new ReadableStream({
    pull(controller) { controller.enqueue(new Uint8Array(512 * 1024).fill(32)); },
  })));
  await assert.rejects(hostedChat("gemini-4-neon", [{ role: "user", content: "hi" }]), { code: "MODEL_UNAVAILABLE" });
});

test("a model whose key is not set is refused before any request", async (t) => {
  withEnv(t, {});
  const calls = fakeFetch(t);
  await assert.rejects(chatAgent({ agent: "chat", model: "gemini-4-carbon", prompt: "hi" }), { code: "MODEL_UNAVAILABLE" });
  assert.equal(calls.length, 0);
});

test("graph passes the selected chat model through unchanged", async () => {
  let seen;
  const graph = createGraph({ decide: async () => ({ route: "chat", routing: { source: "explicit" } }), env: {},
    agents: { chat: async (state) => { seen = state; return { aiResponse: "ok" }; } } });
  await graph.invoke({ agent: "chat", model: "gemini-4-neon", prompt: "p" });
  assert.equal(seen.model, "gemini-4-neon");
});
