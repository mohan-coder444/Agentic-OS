import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtempSync, rmSync, rmdirSync, symlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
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

// Regression (Task 7d): invoked through a directory junction the old
// string-compare entry-point check was false, so the stub silently exited
// instead of listening. It must start (and say so) through a junction too.
test("invoked through a directory junction, main starts the stub", async (t) => {
  const stage0Dir = dirname(fileURLToPath(import.meta.url));
  const tmp = mkdtempSync(join(tmpdir(), "model-stub-junction-"));
  const linkDir = join(tmp, "link-stage0");
  let child;
  try {
    try {
      symlinkSync(stage0Dir, linkDir, "junction");
    } catch (error) {
      if (["EPERM", "EACCES", "ENOTSUP"].includes(error?.code)) {
        return t.skip(`junctions not permitted: ${error.code}`);
      }
      throw error;
    }
    const viaJunction = join(linkDir, "model-stub.mjs");
    child = spawn(process.execPath, [viaJunction, "--port", "0"], { stdio: ["ignore", "pipe", "pipe"] });
    const heard = await new Promise((resolvePromise) => {
      let out = "";
      const timer = setTimeout(() => resolvePromise(out), 10_000);
      child.stdout.on("data", (chunk) => {
        out += chunk;
        if (out.includes("model stub listening on")) {
          clearTimeout(timer);
          resolvePromise(out);
        }
      });
      child.once("exit", () => {
        clearTimeout(timer);
        resolvePromise(out);
      });
    });
    assert.match(heard, /model stub listening on http:\/\/127\.0\.0\.1:\d+/);
  } finally {
    if (child && child.exitCode === null) {
      child.kill();
      await new Promise((resolvePromise) => child.once("exit", resolvePromise));
    }
    // Remove the junction itself first; never recurse through it.
    try { rmdirSync(linkDir); } catch { /* already gone or skipped */ }
    rmSync(tmp, { recursive: true, force: true });
  }
});

test("unknown paths are 404 and every request is logged", async () => {
  const res = await fetch(stub.url + "/nope");
  assert.equal(res.status, 404);
  await fetch(stub.url + "/api/tags");
  const log = stub.requests();
  assert.ok(log.some((r) => r.method === "GET" && r.path === "/nope"));
  assert.ok(log.some((r) => r.method === "GET" && r.path === "/api/tags"));
});
