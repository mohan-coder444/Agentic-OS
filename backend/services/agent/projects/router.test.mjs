import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, readdir, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { fileURLToPath } from "node:url";
import express from "express";
import projectsRouter, { createProjectsRouter } from "./router.js";
import { errorHandler } from "../../../shared/http/errorHandler.mjs";

const tracker = () => ({
  title: "Reading list",
  fields: [
    { id: "book", label: "Book", type: "text" },
    { id: "pages", label: "Pages", type: "number" },
    { id: "status", label: "Status", type: "choice", options: ["To read", "Done"] },
  ],
  filterField: "status",
});

let dataDir;
let server;
let base;

async function listen(router) {
  const app = express();
  app.use(express.json({ limit: "5mb" }));
  app.use("/projects", router);
  app.use(errorHandler);
  return new Promise((resolve) => {
    const s = app.listen(0, "127.0.0.1", () => resolve(s));
  });
}

function call(method, url, { user = "alice", body, raw, root = base } = {}) {
  const headers = {};
  if (user !== null) headers["x-user-id"] = user;
  if (body !== undefined || raw !== undefined) headers["content-type"] = "application/json";
  return fetch(`${root}/projects${url}`, {
    method,
    headers,
    body: raw !== undefined ? raw : body !== undefined ? JSON.stringify(body) : undefined,
  }).then(async (res) => ({ status: res.status, body: await res.json() }));
}

before(async () => {
  dataDir = await mkdtemp(path.join(tmpdir(), "nexus-projects-"));
  server = await listen(createProjectsRouter({ dataDir }));
  base = `http://127.0.0.1:${server.address().port}`;
});

after(async () => {
  await new Promise((resolve) => server.close(resolve));
  await rm(dataDir, { recursive: true, force: true });
});

test("the default export is an Express router", () => {
  assert.equal(typeof projectsRouter, "function");
  assert.equal(typeof projectsRouter.use, "function");
});

test("every route requires x-user-id", async () => {
  for (const [method, url] of [["GET", "/"], ["POST", "/"], ["GET", "/abc"], ["GET", "/abc/records"]]) {
    const res = await call(method, url, { user: null, body: method === "POST" ? { definition: tracker() } : undefined });
    assert.equal(res.status, 401, `${method} ${url}`);
    assert.equal(typeof res.body.message, "string");
  }
});

test("create returns a verified project with files, history and checks", async () => {
  const res = await call("POST", "/", { body: { definition: tracker() } });
  assert.equal(res.status, 201, JSON.stringify(res.body));
  const { project } = res.body;
  assert.match(project.id, /^[a-f0-9]{24}$/);
  assert.equal(project.title, "Reading list");
  assert.equal(project.revision, 1);
  assert.deepEqual(project.definition, tracker());
  assert.deepEqual(project.history, [{ revision: 1, definition: tracker() }]);
  assert.ok(project.checks.length >= 3);
  for (const check of project.checks) assert.deepEqual(Object.keys(check).sort(), ["name", "ok"]);
  assert.ok(project.checks.every((c) => c.ok));
  const names = project.files.map((f) => f.name);
  for (const name of ["README.md", "package.json", "app.json", "server.js", "public/index.html", "public/styles.css", "public/app.js"]) {
    assert.ok(names.includes(name), name);
  }
  assert.deepEqual(JSON.parse(project.files.find((f) => f.name === "app.json").content), tracker());

  const list = await call("GET", "/");
  assert.equal(list.status, 200);
  assert.deepEqual(list.body.projects.find((p) => p.id === project.id), { id: project.id, title: "Reading list", revision: 1 });
  const one = await call("GET", `/${project.id}`);
  assert.deepEqual(one.body.project, project);
});

test("client-supplied checks or ids are not trusted", async () => {
  const res = await call("POST", "/", { body: { definition: tracker(), checks: [{ name: "x", ok: true }], id: "evil" } });
  assert.equal(res.status, 400);
  const bad = await call("POST", "/", { body: { definition: { ...tracker(), checks: [] } } });
  assert.equal(bad.status, 400);
});

test("malformed bodies and definitions are rejected with a message", async () => {
  const cases = [
    { raw: "{not json" },
    { body: {} },
    { body: { definition: "x" } },
    { body: { definition: { title: "t", fields: [{ id: "../etc", label: "A", type: "text" }] } } },
    { raw: '{"definition":{"title":"t","fields":[{"id":"a","label":"A","type":"text"}],"__proto__":{"admin":true}}}' },
    { body: { definition: { title: "<script>", fields: [{ id: "a", label: "A", type: "text" }] } } },
  ];
  for (const c of cases) {
    const res = await call("POST", "/", c);
    assert.equal(res.status, 400, JSON.stringify(c));
    assert.equal(typeof res.body.message, "string");
  }
});

test("unknown or malformed project ids answer 404", async () => {
  for (const id of ["0123456789abcdef01234567", "..%2F..%2Fetc", "abc", "__proto__"]) {
    assert.equal((await call("GET", `/${id}`)).status, 404, id);
    assert.equal((await call("GET", `/${id}/records`)).status, 404, id);
  }
});

test("a second user cannot see or change the first user's project", async () => {
  const { project } = (await call("POST", "/", { body: { definition: tracker() } })).body;
  await call("POST", `/${project.id}/records`, { body: { revision: 1, values: { book: "Dune" } } });
  assert.equal((await call("GET", `/${project.id}`, { user: "bob" })).status, 404);
  assert.equal((await call("GET", `/${project.id}/records`, { user: "bob" })).status, 404);
  assert.equal((await call("PUT", `/${project.id}`, { user: "bob", body: { definition: tracker(), revision: 1 } })).status, 404);
  assert.equal((await call("POST", `/${project.id}/records`, { user: "bob", body: { revision: 1, values: { book: "x" } } })).status, 404);
  const bobList = await call("GET", "/", { user: "bob" });
  assert.ok(!bobList.body.projects.some((p) => p.id === project.id));
  const records = (await call("GET", `/${project.id}/records`)).body.records;
  assert.equal(records.length, 1);
  assert.equal((await call("DELETE", `/${project.id}/records/${records[0].id}`, { user: "bob" })).status, 404);
  assert.equal((await call("GET", `/${project.id}/records`)).body.records.length, 1);
});

test("the owner id is hashed on disk", async () => {
  await call("POST", "/", { user: "carol@example.com", body: { definition: tracker() } });
  const owners = await readdir(path.join(dataDir, "projects"));
  assert.ok(!owners.some((o) => o.includes("carol")));
  assert.ok(owners.includes(createHash("sha256").update("carol@example.com").digest("hex")));
});

test("record create, list and delete with value validation", async () => {
  const { project } = (await call("POST", "/", { body: { definition: tracker() } })).body;
  const url = `/${project.id}/records`;
  const created = await call("POST", url, { body: { revision: 1, values: { book: "Dune", pages: 412, status: "Done" } } });
  assert.equal(created.status, 201, JSON.stringify(created.body));
  assert.match(created.body.record.id, /^[a-f0-9]{24}$/);
  assert.deepEqual(created.body.record.values, { book: "Dune", pages: 412, status: "Done" });
  for (const values of [{ pages: "412" }, { status: "Maybe" }, { other: "x" }, {}, "x", null]) {
    const res = await call("POST", url, { body: { revision: 1, values } });
    assert.equal(res.status, 400, JSON.stringify(values));
  }
  assert.equal((await call("POST", url, { raw: '{"revision":1,"values":{"pages":1e999}}' })).status, 400);
  assert.equal((await call("POST", url, { body: { values: { book: "x" } } })).status, 400);
  const list = await call("GET", url);
  assert.deepEqual(list.body, { records: [created.body.record] });
  const del = await call("DELETE", `${url}/${created.body.record.id}`);
  assert.deepEqual(del, { status: 200, body: { ok: true } });
  assert.equal((await call("DELETE", `${url}/${created.body.record.id}`)).status, 404);
  assert.deepEqual((await call("GET", url)).body, { records: [] });
});

test("an additive change keeps records and history; stale revisions answer 409", async () => {
  const { project } = (await call("POST", "/", { body: { definition: tracker() } })).body;
  const rec = (await call("POST", `/${project.id}/records`, { body: { revision: 1, values: { book: "Emma", status: "To read" } } })).body.record;
  const next = tracker();
  next.title = "Books";
  next.fields[0].label = "Book title";
  next.fields[2].options.push("Abandoned");
  next.fields.push({ id: "notes", label: "Notes", type: "text" });
  const saved = await call("PUT", `/${project.id}`, { body: { definition: next, revision: 1 } });
  assert.equal(saved.status, 200, JSON.stringify(saved.body));
  assert.equal(saved.body.project.revision, 2);
  assert.equal(saved.body.project.title, "Books");
  assert.deepEqual(saved.body.project.history.map((h) => h.revision), [1, 2]);
  assert.deepEqual(saved.body.project.history[0].definition, tracker());
  assert.ok(saved.body.project.checks.some((c) => c.name === "compatible change" && c.ok));
  assert.deepEqual((await call("GET", `/${project.id}/records`)).body.records, [rec]);

  const stale = await call("PUT", `/${project.id}`, { body: { definition: next, revision: 1 } });
  assert.equal(stale.status, 409);
  assert.match(stale.body.message, /changed/i);
  const staleRecord = await call("POST", `/${project.id}/records`, { body: { revision: 1, values: { book: "x" } } });
  assert.equal(staleRecord.status, 409);
  for (const revision of [0, -1, 2.5, "2", null, 1e20]) {
    const res = await call("PUT", `/${project.id}`, { body: { definition: next, revision } });
    assert.ok([400, 409].includes(res.status), `${revision} -> ${res.status}`);
  }
  assert.equal((await call("GET", `/${project.id}`)).body.project.revision, 2);
});

test("an incompatible change is blocked with failing checks and the saved version stays", async () => {
  const { project } = (await call("POST", "/", { body: { definition: tracker() } })).body;
  const cases = [
    (d) => d.fields.splice(1, 1),
    (d) => { d.fields[1].type = "text"; },
    (d) => { d.fields[2].options = ["Done"]; },
  ];
  for (const change of cases) {
    const next = tracker();
    change(next);
    const res = await call("PUT", `/${project.id}`, { body: { definition: next, revision: 1 } });
    assert.equal(res.status, 422, JSON.stringify(res.body));
    assert.equal(typeof res.body.message, "string");
    assert.ok(res.body.checks.some((c) => c.name === "compatible change" && c.ok === false));
  }
  const current = (await call("GET", `/${project.id}`)).body.project;
  assert.equal(current.revision, 1);
  assert.deepEqual(current.definition, tracker());
});

test("records survive a restart of a separate server process", async () => {
  const dir = await mkdtemp(path.join(tmpdir(), "nexus-projects-restart-"));
  try {
    let host = await startHost(dir);
    const { project } = (await call("POST", "/", { root: host.url, body: { definition: tracker() } })).body;
    await call("POST", `/${project.id}/records`, { root: host.url, body: { revision: 1, values: { book: "Dune", pages: 1 } } });
    await host.stop();
    host = await startHost(dir);
    const again = await call("GET", `/${project.id}`, { root: host.url });
    assert.equal(again.status, 200);
    assert.equal(again.body.project.revision, 1);
    const records = await call("GET", `/${project.id}/records`, { root: host.url });
    assert.deepEqual(records.body.records.map((r) => r.values), [{ book: "Dune", pages: 1 }]);
    await host.stop();
    const files = await readdir(path.join(dir, "projects"), { recursive: true });
    assert.ok(!files.some((f) => f.endsWith(".tmp")), files.join());
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("concurrent mutations are serialized and none are lost", async () => {
  const { project } = (await call("POST", "/", { body: { definition: tracker() } })).body;
  const results = await Promise.all(
    Array.from({ length: 25 }, (_, i) => call("POST", `/${project.id}/records`, { body: { revision: 1, values: { pages: i } } })),
  );
  assert.ok(results.every((r) => r.status === 201));
  const records = (await call("GET", `/${project.id}/records`)).body.records;
  assert.equal(records.length, 25);
  assert.equal(new Set(records.map((r) => r.id)).size, 25);
  const doc = JSON.parse(
    await readFile(path.join(dataDir, "projects", createHash("sha256").update("alice").digest("hex"), `${project.id}.json`), "utf8"),
  );
  assert.equal(doc.records.length, 25);
});

const HOST_SOURCE = `
import express from "express";
import { createProjectsRouter } from ${JSON.stringify(new URL("./router.js", import.meta.url).href)};
const app = express();
app.use("/projects", createProjectsRouter());
const s = app.listen(0, "127.0.0.1", () => console.log("PORT " + s.address().port));
`;

function startHost(dir) {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, ["--input-type=module", "-e", HOST_SOURCE], {
      cwd: path.dirname(fileURLToPath(import.meta.url)),
      env: { ...process.env, NEXUS_DATA_DIR: dir },
      stdio: ["ignore", "pipe", "pipe"],
    });
    let out = "";
    let err = "";
    child.stderr.on("data", (d) => { err += d; });
    child.stdout.on("data", (d) => {
      out += d;
      const m = out.match(/PORT (\d+)/);
      if (m) {
        resolve({
          url: `http://127.0.0.1:${m[1]}`,
          stop: () => new Promise((done) => { child.once("exit", done); child.kill(); }),
        });
      }
    });
    child.once("exit", (code) => reject(new Error(`host exited ${code}: ${err}`)));
  });
}
