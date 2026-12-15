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
const { findModel } = await import("../config/models.js");

const html = `<html><body><main>${"Sample attendance record. ".repeat(12)}</main></body></html>`;

function stubLocalModel(t, completionStatus = 200) {
  const requests = [];
  t.mock.method(globalThis, "fetch", async (url, options) => {
    requests.push({ url, headers: options?.headers, body: options?.body && JSON.parse(options.body) });
    if (url === "http://cookbook.test/serve/active") {
      return Response.json({ name: "cookbook-default" });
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
});

test("Build's generic local selection resolves to the active Cookbook model", async (t) => {
  const requests = stubLocalModel(t);
  const result = await codingAgent({ prompt: "Make an attendance page", model: "local" });
  assert.equal(requests.at(-1)?.body?.model, "cookbook-default");
  assert.equal(result.artifacts[0].modelUsed, "local:cookbook-default");
  assert.equal(requests.filter(({ url }) => url.endsWith("/serve/active")).length, 1);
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
  const requests = stubLocalModel(t, 503);
  await assert.rejects(codingAgent({ prompt: "Make an attendance page", model: "local:attendance:Q4" }),
    { code: "LOCAL_MODEL_NOT_RUNNING" });
  assert.equal(requests.at(-1)?.body?.model, "attendance:Q4");
  assert.equal(requests.filter(({ body }) => body).length, 1);
});
