import assert from "node:assert/strict";
import test from "node:test";

// This file exercises selection without contacting Ollama or any hosted SDK.
for (const key of [
  "GROQ_API_KEY", "MISTRAL_API_KEY", "OPENROUTER_API_KEY", "AWS_BEARER_TOKEN_BEDROCK",
  "AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY", "OPENCODE_ZEN_API_KEY", "OPENCODE_GO_API_KEY",
]) {
  delete process.env[key];
}
process.env.LOCAL_LLM_URL = "http://ollama.test/v1";
process.env.COOKBOOK_SERVICE_URL = "http://cookbook.test";
const SERVICE_KEY = "k".repeat(43);
process.env.NEXUS_SERVICE_KEY = SERVICE_KEY;

const { codingAgent } = await import("./coding.agent.js");
const { localAgent } = await import("./local.agent.js");
const { findModel } = await import("../config/models.js");

const html = `<html><body><main>${"Sample attendance record. ".repeat(12)}</main></body></html>`;

const DEFAULT_TAGS = ["cookbook-default:latest", "attendance:Q4", "qwen2.5-coder:3b"];

function stubLocalModel(t, {
  completionStatus = 200,
  tags = DEFAULT_TAGS,
  tagsStatus = 200,
  activeName = "cookbook-default",
} = {}) {
  const requests = [];
  t.mock.method(globalThis, "fetch", async (url, options) => {
    requests.push({ url, headers: options?.headers, options, body: options?.body && JSON.parse(options.body) });
    if (url === "http://cookbook.test/serve/active") {
      return Response.json({ name: activeName });
    }
    if (url === "http://ollama.test/api/tags") {
      if (tagsStatus !== 200) return new Response("Model list is unavailable", { status: tagsStatus });
      return Response.json({ models: tags.map((name) => ({ name, model: name, digest: `sha256:${name}` })) });
    }
    if (url.startsWith("http://cookbook.test/serve/") && url.endsWith("/config")) {
      return Response.json({ options: {} });
    }
    assert.equal(url, "http://ollama.test/v1/chat/completions", "only the local model may be invoked");
    if (completionStatus !== 200) return new Response("Model is unavailable", { status: completionStatus });
    return Response.json({ choices: [{ message: { content: html } }] });
  });
  return requests;
}

function chats(requests) {
  return requests.filter(({ url }) => url === "http://ollama.test/v1/chat/completions");
}

function tagReads(requests) {
  return requests.filter(({ url }) => url === "http://ollama.test/api/tags");
}

test("explicit model registry entries keep their provider and upstream model ID", () => {
  const expected = [
    ["claude-sonnet-4", "bedrock", "eu.anthropic.claude-sonnet-4-20250514-v1:0"],
    ["claude-3-5-sonnet", "bedrock", "eu.anthropic.claude-3-5-sonnet-20241022-v2:0"],
    ["claude-3-haiku", "bedrock", "eu.anthropic.claude-3-haiku-20240307-v1:0"],
    ["nova-pro", "bedrock", "eu.amazon.nova-pro-v1:0"],
    ["llama-3-3-70b", "bedrock", "eu.meta.llama3-3-70b-instruct-v1:0"],
    ["deepseek", "openrouter", "deepseek/deepseek-chat"],
    ["groq-oss", "groq", "openai/gpt-oss-20b"],
    ["local", "local", "local"],
    ["local:attendance:Q4", "local", "local:attendance:Q4"],
  ];
  for (const [id, provider, modelId] of expected) {
    assert.deepEqual([findModel(id).provider, findModel(id).modelId], [provider, modelId], id);
  }
  assert.equal(findModel("not-a-model").id, "auto");
});

test("Build sends the selected local model to Ollama even when another model is active", async (t) => {
  const requests = stubLocalModel(t);
  const result = await codingAgent({ prompt: "Make an attendance page", model: "local:attendance:Q4" });
  assert.equal(requests.at(-1)?.body?.model, "attendance:Q4");
  assert.equal(result.artifacts[0].modelUsed, "local:attendance:Q4");
  assert.ok(requests.every(({ url }) => !url.endsWith("/serve/active")));
  assert.deepEqual(tagReads(requests), [], "a full tag needs no tag list");
});

test("Build's generic local selection resolves to the active Cookbook model", async (t) => {
  const requests = stubLocalModel(t);
  const result = await codingAgent({ prompt: "Make an attendance page", model: "local" });
  // The active selection is a public short name; inference uses the one live tag.
  assert.equal(requests.at(-1)?.body?.model, "cookbook-default:latest");
  assert.equal(result.artifacts[0].modelUsed, "local:cookbook-default");
  assert.equal(requests.filter(({ url }) => url.endsWith("/serve/active")).length, 1);
  assert.equal(tagReads(requests).length, 1);
  assert.equal(tagReads(requests)[0].headers?.["x-nexus-service-key"], undefined, "the tag list carries no service key");
});

test("calls to Cookbook send the service key", async (t) => {
  const requests = stubLocalModel(t);
  await codingAgent({ prompt: "Make an attendance page", model: "local" });
  const cookbookRequests = requests.filter(({ url }) => url.startsWith("http://cookbook.test"));
  assert.ok(cookbookRequests.length >= 1, "expected at least one Cookbook request");
  for (const { url, headers } of cookbookRequests) {
    assert.equal(headers?.["x-nexus-service-key"], SERVICE_KEY, url);
  }
});

test("Build reports an unavailable explicit local model instead of falling back", async (t) => {
  const requests = stubLocalModel(t, { completionStatus: 503 });
  await assert.rejects(codingAgent({ prompt: "Make an attendance page", model: "local:attendance:Q4" }),
    { code: "LOCAL_MODEL_NOT_RUNNING" });
  assert.equal(requests.at(-1)?.body?.model, "attendance:Q4");
  assert.equal(requests.filter(({ body }) => body).length, 1);
});

// Stage 4: the Cookbook stores and resolves the exact model identity, including
// a full `:latest` tag, so the agent must look up options and call Ollama with
// the name it was given — never a stripped one.
async function exactNameReachesOllamaAndOptions(t, model) {
  const requests = stubLocalModel(t);
  const selection = `local:${model}`;
  const result = await codingAgent({ prompt: "Make an attendance page", model: selection });
  assert.equal(requests.at(-1)?.body?.model, model, "Ollama receives the exact name");
  assert.deepEqual(
    requests.filter(({ url }) => url.endsWith("/config")).map(({ url }) => url),
    [`http://cookbook.test/serve/${encodeURIComponent(model)}/config`],
    "the option lookup uses the exact name"
  );
  assert.equal(result.artifacts[0].modelUsed, selection);
  assert.deepEqual(tagReads(requests), [], "a full tag is literal, never resolved");
}

test("option_lookup_uses_the_exact_model_name", async (t) => {
  await exactNameReachesOllamaAndOptions(t, "qwen2.5-coder:7b");
});

test("latest_tag_is_not_stripped", async (t) => {
  await exactNameReachesOllamaAndOptions(t, "qwen2.5-coder:latest");
});

test("attendance_model_name_is_passed_unchanged", async (t) => {
  await exactNameReachesOllamaAndOptions(t, "qwen2.5-coder:3b");
});

// ── Short public selections resolve to the one live tag (Task 9 fix 1) ─────

test("build_short_selection_runs_the_one_live_tag_and_keeps_the_public_name", async (t) => {
  const requests = stubLocalModel(t, { tags: [...DEFAULT_TAGS, "deepseek-r1:8b"] });
  const result = await codingAgent({ prompt: "Make an attendance page", model: "local:deepseek-r1" });
  assert.equal(chats(requests).length, 1);
  assert.equal(chats(requests)[0].body.model, "deepseek-r1:8b", "inference uses the resolved tag");
  assert.deepEqual(
    requests.filter(({ url }) => url.endsWith("/config")).map(({ url }) => url),
    ["http://cookbook.test/serve/deepseek-r1%3A8b/config"],
    "the option lookup uses the resolved tag"
  );
  assert.equal(result.artifacts[0].modelUsed, "local:deepseek-r1", "the public identity is preserved");
});

test("chat_short_selection_runs_the_one_live_tag_and_keeps_the_public_name", async (t) => {
  const requests = stubLocalModel(t, { tags: [...DEFAULT_TAGS, "llama3.2:1b"] });
  const result = await localAgent({ prompt: "hello", model: "local:llama3.2" });
  assert.equal(result.route, "local");
  assert.equal(result.modelUsed, "local:llama3.2");
  assert.equal(chats(requests)[0].body.model, "llama3.2:1b");
  assert.deepEqual(
    requests.filter(({ url }) => url.endsWith("/config")).map(({ url }) => url),
    ["http://cookbook.test/serve/llama3.2%3A1b/config"]
  );
});

test("ambiguous short selection fails without inference or option lookup", async (t) => {
  const requests = stubLocalModel(t, { tags: ["qwen2.5-coder:3b", "qwen2.5-coder:7b"] });
  await assert.rejects(
    codingAgent({ prompt: "Make an attendance page", model: "local:qwen2.5-coder" }),
    { code: "LOCAL_MODEL_NOT_RUNNING" }
  );
  assert.deepEqual(chats(requests), [], "no model is called");
  assert.ok(requests.every(({ url }) => !url.endsWith("/config")), "no option lookup");
});

test("a short selection with no live tag fails locally", async (t) => {
  const requests = stubLocalModel(t, { tags: ["other:1b"] });
  await assert.rejects(
    codingAgent({ prompt: "Make an attendance page", model: "local:qwen2.5-coder" }),
    { code: "LOCAL_MODEL_NOT_RUNNING" }
  );
  assert.deepEqual(chats(requests), []);
});

test("an unreachable tag list fails locally instead of guessing", async (t) => {
  const requests = stubLocalModel(t, { tagsStatus: 500 });
  await assert.rejects(
    codingAgent({ prompt: "Make an attendance page", model: "local:qwen2.5-coder" }),
    { code: "LOCAL_MODEL_NOT_RUNNING" }
  );
  assert.deepEqual(chats(requests), []);
});

test("a legacy active short name that is ambiguous fails before inference", async (t) => {
  const requests = stubLocalModel(t, {
    activeName: "qwen2.5-coder",
    tags: ["qwen2.5-coder:3b", "qwen2.5-coder:7b"],
  });
  await assert.rejects(codingAgent({ prompt: "Make an attendance page", model: "local" }),
    { code: "LOCAL_MODEL_NOT_RUNNING" });
  assert.deepEqual(chats(requests), []);
});

test("a full tag is literal even when the tag list is empty", async (t) => {
  const requests = stubLocalModel(t, { tags: [] });
  const result = await localAgent({ prompt: "hello", model: "local:qwen2.5-coder:3b" });
  assert.equal(result.modelUsed, "local:qwen2.5-coder:3b");
  assert.equal(chats(requests)[0].body.model, "qwen2.5-coder:3b");
  assert.deepEqual(tagReads(requests), []);
});
