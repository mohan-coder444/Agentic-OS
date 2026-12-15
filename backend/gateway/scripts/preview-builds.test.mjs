// Durable loopback preview builds: same wire contract as the production
// Chat service, persisted under NEXUS_DATA_DIR so a preview restart (a new
// router/store over the same directory) reopens the saved site.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import express from "express";
import { createPreviewBuildsRouter } from "./preview-builds.mjs";
import { previewGateway } from "./workspace-preview.mjs";

const USER = "preview-first";
const OTHER = "preview-second";

const files = (heading) => [
  { name: "index.html", content: `<h1>${heading}</h1>` },
  { name: "style.css", content: "body { color: black; }" },
];

async function startServer(t, router, mount = "/builds") {
  const app = express();
  app.use(mount, router);
  const server = app.listen(0, "127.0.0.1");
  await new Promise((resolve) => server.once("listening", resolve));
  t.after(
    () =>
      new Promise((resolve) => {
        server.closeAllConnections?.();
        server.close(() => resolve());
      })
  );
  return `http://127.0.0.1:${server.address().port}${mount}`;
}

async function call(base, { method = "GET", user = USER, headers = {}, body, path: suffix = "" } = {}) {
  const res = await fetch(`${base}${suffix}`, {
    method,
    headers: {
      ...(user ? { "x-user-id": user } : {}),
      ...(body ? { "content-type": "application/json" } : {}),
      ...headers,
    },
    body: body ? JSON.stringify(body) : undefined,
  });
  const text = await res.text();
  return { status: res.status, body: text ? JSON.parse(text) : null };
}

async function createBuild(base, over = {}) {
  const created = await call(base, {
    method: "POST",
    body: { prompt: "make a landing page", files: files("Original"), modelUsed: "auto", ...over },
  });
  assert.equal(created.status, 201, JSON.stringify(created.body));
  assert.equal(created.body.build.version, 1);
  return created.body.build;
}

async function withDir(t) {
  const dir = await mkdtemp(path.join(tmpdir(), "nexus-preview-builds-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return dir;
}

test("an appended version survives recreating the store over the same data dir", async (t) => {
  const dir = await withDir(t);
  const first = await startServer(t, createPreviewBuildsRouter({ dataDir: dir }));
  const build = await createBuild(first);

  const appended = await call(first, {
    method: "POST",
    path: `/${build._id}/versions`,
    headers: { "x-from-agent": "true" },
    body: { expectedVersion: 1, prompt: "change the heading", files: files("Edited"), modelUsed: "auto" },
  });
  assert.equal(appended.status, 200, JSON.stringify(appended.body));
  assert.equal(appended.body.build.version, 2);

  // Simulate a preview restart: a brand-new router over the same directory.
  const reopenedBase = await startServer(t, createPreviewBuildsRouter({ dataDir: dir }));
  const { status: reopenedStatus, body: reopened } = await call(reopenedBase, { path: `/${build._id}` });
  assert.equal(reopenedStatus, 200);
  assert.equal(reopened.build.version, 2);
  assert.equal(reopened.build.files[0].content, "<h1>Edited</h1>");
  assert.deepEqual(
    reopened.build.versions.map((v) => v.version),
    [1, 2]
  );
  assert.equal(reopened.build.userId, undefined);
  assert.equal(reopened.build.history, undefined);
});

test("list returns metadata only (no files, history or version snapshots)", async (t) => {
  const dir = await withDir(t);
  const base = await startServer(t, createPreviewBuildsRouter({ dataDir: dir }));
  const build = await createBuild(base);

  const list = await call(base, {});
  assert.equal(list.status, 200);
  assert.equal(list.body.builds.length, 1);
  const [row] = list.body.builds;
  assert.equal(row._id, build._id);
  assert.equal(row.version, 1);
  assert.equal(row.files, undefined);
  assert.equal(row.history, undefined);
  assert.equal(row.versions, undefined);

  // Detail carries version summaries, and summaries never carry files.
  const detail = await call(base, { path: `/${build._id}` });
  assert.ok(Array.isArray(detail.body.build.files));
  assert.deepEqual(
    detail.body.build.versions.map((v) => [v.version, v.files]),
    [[1, undefined]]
  );
  const snapshot = await call(base, { path: `/${build._id}/versions/1` });
  assert.equal(snapshot.status, 200);
  assert.equal(snapshot.body.build.version, 1);
  assert.equal(snapshot.body.build.files[0].content, "<h1>Original</h1>");
  const missing = await call(base, { path: `/${build._id}/versions/9` });
  assert.equal(missing.status, 404);
  assert.equal(missing.body.code, "NOT_FOUND");
});

test("cross-account reads, appends, restores and deletes are 404 and change nothing", async (t) => {
  const dir = await withDir(t);
  const base = await startServer(t, createPreviewBuildsRouter({ dataDir: dir }));
  const build = await createBuild(base);

  for (const attempt of [
    { path: `/${build._id}` },
    { path: `/${build._id}/versions/1` },
    { method: "POST", path: `/${build._id}/versions`, headers: { "x-from-agent": "true" },
      body: { expectedVersion: 1, prompt: "hijack", files: files("Hijacked") } },
    { method: "POST", path: `/${build._id}/restore`, body: { expectedVersion: 1, version: 1 } },
    { method: "DELETE", path: `/${build._id}` },
  ]) {
    const res = await call(base, { ...attempt, user: OTHER });
    assert.equal(res.status, 404, `${attempt.method || "GET"} ${attempt.path}: ${JSON.stringify(res.body)}`);
    assert.equal(res.body.code, "NOT_FOUND");
  }

  const list = await call(base, { user: OTHER });
  assert.deepEqual(list.body.builds, []);

  const stillThere = await call(base, { path: `/${build._id}` });
  assert.equal(stillThere.status, 200);
  assert.equal(stillThere.body.build.version, 1);
  assert.equal(stillThere.body.build.files[0].content, "<h1>Original</h1>");

  // An owner named in the payload is never accepted: a build created while
  // claiming another user still belongs to the verified header identity.
  const claimed = await call(base, {
    method: "POST",
    body: { prompt: "claimed", files: files("Claimed"), userId: OTHER },
  });
  assert.equal(claimed.status, 201, JSON.stringify(claimed.body));
  const foreignRead = await call(base, { user: OTHER, path: `/${claimed.body.build._id}` });
  assert.equal(foreignRead.status, 404);
  const ownerRead = await call(base, { path: `/${claimed.body.build._id}` });
  assert.equal(ownerRead.status, 200);
});

test("appending without the agent header is denied, even with a forged value", async (t) => {
  const dir = await withDir(t);
  const base = await startServer(t, createPreviewBuildsRouter({ dataDir: dir }));
  const build = await createBuild(base);
  const body = { expectedVersion: 1, prompt: "change the heading", files: files("Edited") };

  for (const headers of [{}, { "x-from-agent": "yes" }, { "x-from-agent": "1" }, { "x-from-agent": "TRUE" }]) {
    const res = await call(base, { method: "POST", path: `/${build._id}/versions`, headers, body });
    assert.equal(res.status, 403, JSON.stringify(headers));
    assert.equal(res.body.code, "FORBIDDEN");
  }
  const detail = await call(base, { path: `/${build._id}` });
  assert.equal(detail.body.build.version, 1);

  // Restore is a signed-in action: no agent header needed.
  const restored = await call(base, {
    method: "POST",
    path: `/${build._id}/restore`,
    body: { expectedVersion: 1, version: 1 },
  });
  assert.equal(restored.status, 200, JSON.stringify(restored.body));
  assert.equal(restored.body.build.version, 2);
});

test("a stale expectedVersion conflicts (409 BUILD_CONFLICT) and writes nothing", async (t) => {
  const dir = await withDir(t);
  const base = await startServer(t, createPreviewBuildsRouter({ dataDir: dir }));
  const build = await createBuild(base);

  const advanced = await call(base, {
    method: "POST",
    path: `/${build._id}/versions`,
    headers: { "x-from-agent": "true" },
    body: { expectedVersion: 1, prompt: "first edit", files: files("Once") },
  });
  assert.equal(advanced.status, 200);

  const stale = await call(base, {
    method: "POST",
    path: `/${build._id}/versions`,
    headers: { "x-from-agent": "true" },
    body: { expectedVersion: 1, prompt: "second edit", files: files("Twice") },
  });
  assert.equal(stale.status, 409);
  assert.deepEqual(
    { code: stale.body.code, retryable: stale.body.retryable },
    { code: "BUILD_CONFLICT", retryable: false }
  );

  const staleRestore = await call(base, {
    method: "POST",
    path: `/${build._id}/restore`,
    body: { expectedVersion: 1, version: 1 },
  });
  assert.equal(staleRestore.status, 409);
  assert.equal(staleRestore.body.code, "BUILD_CONFLICT");

  const detail = await call(base, { path: `/${build._id}` });
  assert.equal(detail.body.build.version, 2);
  assert.equal(detail.body.build.files[0].content, "<h1>Once</h1>");
});

test("concurrent appends from the same base: exactly one wins", async (t) => {
  const dir = await withDir(t);
  const base = await startServer(t, createPreviewBuildsRouter({ dataDir: dir }));
  const build = await createBuild(base);
  const attempt = (heading) =>
    call(base, {
      method: "POST",
      path: `/${build._id}/versions`,
      headers: { "x-from-agent": "true" },
      body: { expectedVersion: 1, prompt: `edit to ${heading}`, files: files(heading) },
    });
  const results = await Promise.all([attempt("Alpha"), attempt("Beta")]);
  assert.deepEqual(results.map((r) => r.status).sort(), [200, 409]);
});

test("restore copies an older snapshot into a new latest version, keeping history", async (t) => {
  const dir = await withDir(t);
  const base = await startServer(t, createPreviewBuildsRouter({ dataDir: dir }));
  const build = await createBuild(base);
  await call(base, {
    method: "POST",
    path: `/${build._id}/versions`,
    headers: { "x-from-agent": "true" },
    body: { expectedVersion: 1, prompt: "change the heading", files: files("Edited") },
  });

  const restored = await call(base, {
    method: "POST",
    path: `/${build._id}/restore`,
    body: { expectedVersion: 2, version: 1 },
  });
  assert.equal(restored.status, 200, JSON.stringify(restored.body));
  assert.equal(restored.body.build.version, 3);
  assert.equal(restored.body.build.files[0].content, "<h1>Original</h1>");
  assert.deepEqual(
    restored.body.build.versions.map((v) => v.version),
    [1, 2, 3]
  );
  const v2 = await call(base, { path: `/${build._id}/versions/2` });
  assert.equal(v2.body.build.files[0].content, "<h1>Edited</h1>");
});

test("delete removes the whole build; invalid ids and bodies are 400", async (t) => {
  const dir = await withDir(t);
  const base = await startServer(t, createPreviewBuildsRouter({ dataDir: dir }));
  const build = await createBuild(base);

  const badId = await call(base, { path: "/not-a-build-id" });
  assert.equal(badId.status, 400);
  assert.equal(badId.body.code, "INVALID_INPUT");
  const badBody = await call(base, {
    method: "POST",
    path: `/${build._id}/versions`,
    headers: { "x-from-agent": "true" },
    body: { expectedVersion: "one", prompt: "x" },
  });
  assert.equal(badBody.status, 400);
  assert.equal(badBody.body.code, "INVALID_INPUT");

  const deleted = await call(base, { method: "DELETE", path: `/${build._id}` });
  assert.equal(deleted.status, 200, JSON.stringify(deleted.body));
  assert.deepEqual(deleted.body, { message: "Deleted", buildId: build._id });

  const gone = await call(base, { path: `/${build._id}` });
  assert.equal(gone.status, 404);
  const list = await call(base, {});
  assert.deepEqual(list.body.builds, []);
  const again = await call(base, { method: "DELETE", path: `/${build._id}` });
  assert.equal(again.status, 404);
});

test("the 5 MB Chat JSON bound applies to builds and answers JSON 413", async (t) => {
  const dir = await withDir(t);
  const base = await startServer(t, createPreviewBuildsRouter({ dataDir: dir }));
  const res = await fetch(`${base}`, {
    method: "POST",
    headers: { "x-user-id": USER, "content-type": "application/json" },
    body: JSON.stringify({ prompt: "big", files: [{ name: "index.html", content: "x".repeat(6 * 1024 * 1024) }] }),
  });
  assert.equal(res.status, 413);
  const body = await res.json();
  assert.equal(body.code, "PAYLOAD_TOO_LARGE");

  // No verified identity at all is 401, and malformed JSON on a build route
  // answers the shared 400 JSON shape rather than an HTML error page.
  const unauthenticated = await call(base, { user: null });
  assert.equal(unauthenticated.status, 401);
  assert.equal(unauthenticated.body.code, "NOT_AUTHENTICATED");
  const malformed = await fetch(`${base}`, {
    method: "POST",
    headers: { "x-user-id": USER, "content-type": "application/json" },
    body: "{not json",
  });
  assert.equal(malformed.status, 400);
  assert.equal((await malformed.json()).code, "INVALID_INPUT");
});

test("previewGateway mounts builds on both the internal and signed browser paths", async (t) => {
  const dir = await withDir(t);
  const previousDataDir = process.env.NEXUS_DATA_DIR;
  process.env.NEXUS_DATA_DIR = dir;
  t.after(() => {
    if (previousDataDir === undefined) delete process.env.NEXUS_DATA_DIR;
    else process.env.NEXUS_DATA_DIR = previousDataDir;
  });

  const app = await previewGateway();
  t.after(() => app.closePreview?.());
  const gatewayServer = app.listen(0, "127.0.0.1");
  await new Promise((resolve) => gatewayServer.once("listening", resolve));
  t.after(
    () =>
      new Promise((resolve) => {
        gatewayServer.closeAllConnections?.();
        gatewayServer.close(() => resolve());
      })
  );
  const gatewayBase = `http://127.0.0.1:${gatewayServer.address().port}`;
  const internalBase = process.env.CHAT_SERVICE_URL;
  assert.ok(internalBase, "previewGateway should publish the internal chat URL");

  async function browserCookie(as) {
    const res = await fetch(`${gatewayBase}/?as=${as}`);
    const cookies = res.headers.getSetCookie?.() || [];
    assert.ok(cookies.length, `expected a session cookie for ${as}`);
    return cookies[0].split(";")[0];
  }
  async function browserCall(cookie, { method = "GET", path: suffix, headers = {}, body } = {}) {
    const res = await fetch(`${gatewayBase}/__rc3/chat/builds${suffix}`, {
      method,
      headers: {
        cookie,
        ...(body ? { "content-type": "application/json" } : {}),
        ...headers,
      },
      body: body ? JSON.stringify(body) : undefined,
    });
    const text = await res.text();
    return { status: res.status, body: text ? JSON.parse(text) : null };
  }

  const firstCookie = await browserCookie("first");
  const secondCookie = await browserCookie("second");

  // A build body above the preview's generic 256kb browser parser still
  // saves: the 5 MB builds parser runs first on this path too.
  const largeFile = { name: "index.html", content: `<h1>Large</h1>${"x".repeat(300 * 1024)}` };
  const created = await browserCall(firstCookie, {
    method: "POST",
    path: "",
    body: { prompt: "make a large page", files: [largeFile], modelUsed: "auto" },
  });
  assert.equal(created.status, 201, JSON.stringify(created.body).slice(0, 300));
  const buildId = created.body.build._id;

  // The browser must not be able to append by forging the agent header:
  // the gateway strips it before the router ever sees it.
  const spoofed = await browserCall(firstCookie, {
    method: "POST",
    path: `/${buildId}/versions`,
    headers: { "x-from-agent": "true" },
    body: { expectedVersion: 1, prompt: "spoofed edit", files: files("Spoofed") },
  });
  assert.equal(spoofed.status, 403);
  assert.equal(spoofed.body.code, "FORBIDDEN");

  // The agent's internal path appends for the verified owner...
  const internal = await fetch(`${internalBase}/builds/${buildId}/versions`, {
    method: "POST",
    headers: { "x-user-id": USER, "x-from-agent": "true", "content-type": "application/json" },
    body: JSON.stringify({ expectedVersion: 1, prompt: "change the heading", files: files("Edited") }),
  });
  const internalText = await internal.text();
  assert.equal(internal.status, 200, internalText.slice(0, 200));
  assert.equal(JSON.parse(internalText).build.version, 2);

  // ...and the signed browser path reads the same saved build, while the
  // second synthetic account gets a 404 for it.
  const reopened = await browserCall(firstCookie, { path: `/${buildId}` });
  assert.equal(reopened.status, 200);
  assert.equal(reopened.body.build.version, 2);
  const foreign = await browserCall(secondCookie, { path: `/${buildId}` });
  assert.equal(foreign.status, 404);
  assert.equal(foreign.body.code, "NOT_FOUND");

  // The middleware restructure for the builds parser must not break the
  // other signed browser routes: conversations still parse and answer.
  const conversation = await fetch(`${gatewayBase}/__rc3/chat/conversations`, {
    method: "POST",
    headers: { cookie: firstCookie, "content-type": "application/json" },
    body: JSON.stringify({ title: "New chat" }),
  });
  assert.equal(conversation.status, 200);
  assert.ok((await conversation.json()).conversation._id);
});
