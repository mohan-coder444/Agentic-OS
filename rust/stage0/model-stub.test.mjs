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

// ── Stateful /api/ps and /api/delete (Task 9) ──────────────────────────────
//
// These tests own their stub instances: a delete or a load mutates that
// instance only, so the shared stub above keeps the starting tags every other
// test expects.

async function startStub(t) {
  const own = await createModelStub({ port: 0 });
  t.after(() => own.close());
  return own;
}

async function send(own, method, path, body) {
  const res = await fetch(own.url + path, {
    method,
    headers: body === undefined ? undefined : { "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await res.text();
  return { status: res.status, body: text ? JSON.parse(text) : null };
}

async function tags(own) {
  return (await send(own, "GET", "/api/tags")).body.models.map((m) => m.name);
}

async function ps(own) {
  return (await send(own, "GET", "/api/ps")).body.models;
}

test("a fresh stub has an empty loaded list; keep_alive loads and zero unloads", async (t) => {
  const own = await startStub(t);
  assert.deepEqual(await ps(own), []);

  // The load Ollama performs for `POST /serve/{name}/start`. RC3 sends only
  // model and keep_alive: no prompt, and the answer must still be a 200.
  const loaded = await send(own, "POST", "/api/generate", { model: "qwen2.5-coder:3b", keep_alive: "30m" });
  assert.equal(loaded.status, 200);
  assert.equal(loaded.body.done, true);
  assert.equal(loaded.body.model, "qwen2.5-coder:3b");
  assert.match(loaded.body.response, /^stub:[0-9a-f]{12}$/);
  assert.deepEqual(await ps(own), [
    { model: "qwen2.5-coder:3b", size_vram: 0, size: 0, context_length: 0, expires_at: "" },
  ]);

  // A plain prompt without keep_alive does not change what is loaded.
  const prompted = await send(own, "POST", "/api/generate", { model: "qwen2.5-coder:3b", prompt: "hi" });
  assert.equal(prompted.status, 200);
  assert.equal(prompted.body.done, true);
  assert.match(prompted.body.response, /^stub:[0-9a-f]{12}$/);
  assert.equal((await ps(own)).length, 1);

  // The unload Ollama performs for `POST /serve/{name}/stop`: also promptless,
  // also a 200, and the empty prompt answers deterministically like the load.
  const unloaded = await send(own, "POST", "/api/generate", { model: "qwen2.5-coder:3b", keep_alive: 0 });
  assert.equal(unloaded.status, 200);
  assert.equal(unloaded.body.done, true);
  assert.match(unloaded.body.response, /^stub:[0-9a-f]{12}$/);
  assert.deepEqual(await ps(own), []);
  assert.equal(unloaded.body.response, loaded.body.response, "the empty prompt has one answer");
  assert.notEqual(prompted.body.response, loaded.body.response, "a defined prompt still answers itself");
});

test("a short-name load and a full-tag unload act on the same model", async (t) => {
  const own = await startStub(t);

  // RC3 stops/starts by the path name, which is short; the loaded set keeps
  // the full tag so `/api/ps` reports the same identity in either client.
  const shortLoad = await send(own, "POST", "/api/generate", { model: "qwen2.5-coder", keep_alive: "30m" });
  assert.equal(shortLoad.status, 200);
  assert.equal(shortLoad.body.model, "qwen2.5-coder");
  assert.deepEqual(await ps(own), [
    { model: "qwen2.5-coder:3b", size_vram: 0, size: 0, context_length: 0, expires_at: "" },
  ]);

  // Rust sends the resolved full tag.
  const fullUnload = await send(own, "POST", "/api/generate", { model: "qwen2.5-coder:3b", keep_alive: 0 });
  assert.equal(fullUnload.status, 200);
  assert.deepEqual(await ps(own), []);

  // The reverse direction works too: load by full tag, unload by short name.
  await send(own, "POST", "/api/generate", { model: "qwen2.5-coder:3b", keep_alive: "30m" });
  assert.equal((await ps(own)).length, 1);
  const shortUnload = await send(own, "POST", "/api/generate", { model: "qwen2.5-coder", keep_alive: 0 });
  assert.equal(shortUnload.status, 200);
  assert.deepEqual(await ps(own), []);

  // A load then a delete by the other spelling also sees one model.
  await send(own, "POST", "/api/generate", { model: "qwen2.5-coder", keep_alive: "30m" });
  assert.equal((await ps(own)).length, 1);
  const deleted = await send(own, "DELETE", "/api/delete", { model: "qwen2.5-coder:3b" });
  assert.equal(deleted.status, 200);
  assert.deepEqual(await tags(own), ["nomic-embed-text:latest"]);
  assert.deepEqual(await ps(own), []);
});

test("delete removes a model from the tag list and the loaded list", async (t) => {
  const own = await startStub(t);
  assert.deepEqual(await tags(own), ["qwen2.5-coder:3b", "nomic-embed-text:latest"]);
  await send(own, "POST", "/api/generate", { model: "nomic-embed-text:latest", keep_alive: "30m" });
  assert.equal((await ps(own)).length, 1);

  const deleted = await send(own, "DELETE", "/api/delete", { model: "nomic-embed-text:latest" });
  assert.equal(deleted.status, 200);
  assert.deepEqual(await tags(own), ["qwen2.5-coder:3b"]);
  assert.deepEqual(await ps(own), []);

  // A short name deletes only when it names exactly one tag; an unknown one
  // changes nothing.
  await send(own, "POST", "/api/generate", { model: "qwen2.5-coder:3b", keep_alive: "30m" });
  assert.equal((await send(own, "DELETE", "/api/delete", { model: "qwen2.5-coder" })).status, 200);
  assert.deepEqual(await tags(own), []);

  const missing = await send(own, "DELETE", "/api/delete", { model: "absent" });
  assert.equal(missing.status, 404);
  assert.deepEqual(await tags(own), []);
});

// ── Blob upload, /api/create and /api/show (Task 11 registration) ──────────

test("canonical colon blob digest is normalized once for upload and HEAD", async (t) => {
  const own = await startStub(t);
  const digest = "sha256:aaaa1111";
  const beforeHead = await send(own, "HEAD", `/api/blobs/${digest}`);
  assert.equal(beforeHead.status, 404);
  const posted = await fetch(own.url + `/api/blobs/${digest}`, { method: "POST", body: "gguf-bytes" });
  assert.equal(posted.status, 200);
  const afterHead = await send(own, "HEAD", `/api/blobs/${digest}`);
  assert.equal(afterHead.status, 200);
  assert.equal((await send(own, "HEAD", "/api/blobs/sha256-aaaa1111")).status, 200);
});

test("canonical blob create round-trips through show with faithful parameter evidence", async (t) => {
  const own = await startStub(t);
  const hex = "bbbb2222cccc3333";
  const digest = `sha256:${hex}`;
  const res = await fetch(own.url + "/api/create", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({
      model: "cb-model-q4-0",
      files: { "model.gguf": digest },
      parameters: { temperature: 0.6, num_ctx: 4096 },
    }),
  });
  assert.equal(res.status, 200);
  const lines = (await res.text()).trim().split("\n").map((line) => JSON.parse(line));
  assert.equal(lines.at(-1).status, "success");
  assert.deepEqual(await tags(own), ["qwen2.5-coder:3b", "nomic-embed-text:latest", "cb-model-q4-0:latest"]);
  assert.deepEqual(own.createdModels(), [
    { name: "cb-model-q4-0:latest", files: { "model.gguf": digest }, parameters: { temperature: 0.6, num_ctx: 4096 } },
  ]);
  // The blob the create named is now held.
  assert.equal((await send(own, "HEAD", `/api/blobs/${digest}`)).status, 200);
  assert.equal((await send(own, "HEAD", `/api/blobs/sha256-${hex}`)).status, 200);

  const shown = await send(own, "POST", "/api/show", { model: "cb-model-q4-0:latest" });
  assert.equal(shown.status, 200);
  assert.match(shown.body.modelfile, new RegExp(`FROM /models/blobs/sha256-${hex}`));
  assert.equal(shown.body.parameters, "temperature 0.6\nnum_ctx 4096\n");
  // A bare name resolves to the same created model.
  const shownBare = await send(own, "POST", "/api/show", { model: "cb-model-q4-0" });
  assert.equal(shownBare.status, 200);
  assert.equal(shownBare.body.modelfile, shown.body.modelfile);
  // A model this stub never created has no modelfile evidence.
  assert.equal((await send(own, "POST", "/api/show", { model: "absent" })).status, 404);
});

test("each stub instance starts from the pinned tags", async (t) => {
  const first = await startStub(t);
  const second = await startStub(t);
  await send(first, "DELETE", "/api/delete", { model: "nomic-embed-text:latest" });
  assert.deepEqual(await tags(first), ["qwen2.5-coder:3b"]);
  assert.deepEqual(await tags(second), ["qwen2.5-coder:3b", "nomic-embed-text:latest"]);
});

test("embed answers 500 only when an input carries the failure marker", async (t) => {
  const own = await startStub(t);
  const ok = await send(own, "POST", "/api/embed", { model: "nomic-embed-text", input: ["plain text"] });
  assert.equal(ok.status, 200);
  assert.equal(ok.body.embeddings.length, 1);
  const failed = await send(own, "POST", "/api/embed", { model: "nomic-embed-text", input: ["plain", "x stub-embed-fail y"] });
  assert.equal(failed.status, 500);
  assert.equal(typeof failed.body.error, "string");
  const single = await send(own, "POST", "/api/embed", { model: "nomic-embed-text", input: "stub-embed-fail" });
  assert.equal(single.status, 500);
  // The marker has no effect on any other route.
  const generated = await send(own, "POST", "/api/generate", { model: "qwen2.5-coder:3b", prompt: "stub-embed-fail" });
  assert.equal(generated.status, 200);
});
