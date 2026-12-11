import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import { createModelStub } from "./model-stub.mjs";

let stub;

before(async () => {
  stub = await createModelStub({ port: 0 });
});

after(async () => {
  await stub.close();
});

async function post(path, body) {
  const res = await fetch(stub.url + path, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  return res.json();
}

function chat(messages) {
  return post("/v1/chat/completions", { model: "qwen2.5-coder:3b", stream: false, messages });
}

function embed(input) {
  return post("/api/embed", { model: "nomic-embed-text", input });
}

test("the same chat request gets the same answer", async () => {
  const a = await chat([{ role: "user", content: "hi" }]);
  const b = await chat([{ role: "user", content: "hi" }]);
  assert.equal(a.choices[0].message.content, b.choices[0].message.content);
  assert.match(a.choices[0].message.content, /^stub:[0-9a-f]{12}$/);
});

test("different requests get different answers", async () => {
  const a = await chat([{ role: "user", content: "hi" }]);
  const b = await chat([{ role: "user", content: "bye" }]);
  assert.notEqual(a.choices[0].message.content, b.choices[0].message.content);
});

test("generate answers from the prompt", async () => {
  const a = await post("/api/generate", { prompt: "hello" });
  const b = await post("/api/generate", { prompt: "hello" });
  const c = await post("/api/generate", { prompt: "other" });
  assert.equal(a.done, true);
  assert.match(a.response, /^stub:[0-9a-f]{12}$/);
  assert.equal(a.response, b.response);
  assert.notEqual(a.response, c.response);
});

test("embeddings are 768 values in [-1, 1] and repeatable", async () => {
  const a = await embed(["alpha", "beta"]);
  const b = await embed(["alpha", "beta"]);
  assert.equal(a.embeddings.length, 2);
  for (const vector of a.embeddings) {
    assert.equal(vector.length, 768);
    assert.ok(vector.every((v) => v >= -1 && v <= 1));
  }
  assert.deepEqual(a, b);
  assert.notDeepEqual(a.embeddings[0], a.embeddings[1]);
  const single = await embed("alpha");
  assert.deepEqual(single.embeddings[0], a.embeddings[0]);
});

test("tags lists the pinned model", async () => {
  const res = await fetch(stub.url + "/api/tags");
  const body = await res.json();
  const names = body.models.map((m) => m.name);
  assert.ok(names.includes("qwen2.5-coder:3b"));
  assert.ok(names.includes("nomic-embed-text:latest"));
});

test("unknown paths are 404 and every request is logged", async () => {
  const res = await fetch(stub.url + "/nope");
  assert.equal(res.status, 404);
  await fetch(stub.url + "/api/tags");
  const log = stub.requests();
  assert.ok(log.some((r) => r.method === "GET" && r.path === "/nope"));
  assert.ok(log.some((r) => r.method === "GET" && r.path === "/api/tags"));
});
