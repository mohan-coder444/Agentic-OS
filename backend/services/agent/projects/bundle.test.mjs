// End-to-end test of the downloadable bundle: the generated files are written
// to a temp folder and the standalone server runs as a real subprocess. This
// is test code exercising our own fixed templates; Nexus itself never runs
// generated files.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, mkdir, writeFile, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { spawn } from "node:child_process";
import vm from "node:vm";
import { renderFiles } from "./files.js";
import { validateDefinition } from "./definition.js";

const definition = validateDefinition({
  title: `Books & "notes" <o'k>`.replace(/[<>]/g, ""),
  fields: [
    { id: "book", label: "Book", type: "text" },
    { id: "pages", label: "Pages", type: "number" },
    { id: "status", label: "Status", type: "choice", options: ["To read", "Done"] },
  ],
  filterField: "status",
});

async function writeBundle(dir, files) {
  for (const file of files) {
    const target = path.join(dir, ...file.name.split("/"));
    await mkdir(path.dirname(target), { recursive: true });
    await writeFile(target, file.content);
  }
}

function start(dir) {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, ["server.js"], {
      cwd: dir,
      env: { PATH: process.env.PATH, SystemRoot: process.env.SystemRoot, PORT: "0" },
      stdio: ["ignore", "pipe", "pipe"],
    });
    let out = "";
    let err = "";
    child.stderr.on("data", (d) => { err += d; });
    child.stdout.on("data", (d) => {
      out += d;
      const m = out.match(/http:\/\/127\.0\.0\.1:(\d+)/);
      if (m) resolve({ url: `http://127.0.0.1:${m[1]}`, stop: () => new Promise((done) => { child.once("exit", done); child.kill(); }) });
    });
    child.once("exit", (code) => reject(new Error(`server exited ${code}: ${err}`)));
  });
}

const json = async (res) => ({ status: res.status, body: await res.json() });

test("the bundle has the expected inspectable files and no dependencies", () => {
  const files = renderFiles(definition);
  const names = files.map((f) => f.name).sort();
  assert.deepEqual(names, ["README.md", "app.json", "package.json", "public/app.js", "public/index.html", "public/styles.css", "server.js"]);
  for (const f of files) assert.equal(typeof f.content, "string");
  const pkg = JSON.parse(files.find((f) => f.name === "package.json").content);
  assert.equal(pkg.dependencies, undefined);
  assert.equal(pkg.scripts.start, "node server.js");
  const html = files.find((f) => f.name === "public/index.html").content;
  assert.ok(html.includes("Books &amp; &quot;notes&quot;"));
  assert.ok(!html.includes(`"notes"`));
  assert.deepEqual(renderFiles(definition), files, "rendering is deterministic");
});

test("the standalone server serves the UI and a persistent record API on loopback", async () => {
  const dir = await mkdtemp(path.join(tmpdir(), "nexus-bundle-"));
  try {
    await writeBundle(dir, renderFiles(definition));
    let app = await start(dir);

    const page = await fetch(`${app.url}/`);
    assert.equal(page.status, 200);
    assert.match(page.headers.get("content-type"), /text\/html/);
    assert.match(page.headers.get("content-security-policy"), /script-src 'self'/);
    const html = await page.text();
    for (const id of ['id="record-form"', 'id="records"', 'id="filter"']) assert.ok(html.includes(id), id);
    assert.equal((await fetch(`${app.url}/app.js`)).status, 200);
    assert.equal((await fetch(`${app.url}/styles.css`)).status, 200);
    assert.equal((await fetch(`${app.url}/../server.js`)).status, 404);
    assert.equal((await fetch(`${app.url}/server.js`)).status, 404);
    assert.equal((await fetch(`${app.url}/app.json`)).status, 404);

    assert.deepEqual((await json(await fetch(`${app.url}/api/definition`))).body, { definition });
    const post = (values) => fetch(`${app.url}/api/records`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ values }) }).then(json);
    const a = await post({ book: "Dune", pages: 412, status: "Done" });
    assert.equal(a.status, 201, JSON.stringify(a.body));
    assert.match(a.body.record.id, /^[a-f0-9]{24}$/);
    const b = await post({ book: "Emma", status: "To read" });
    assert.equal(b.status, 201);
    for (const bad of [{ pages: "1" }, { status: "Maybe" }, { nope: "x" }, {}]) {
      const res = await post(bad);
      assert.equal(res.status, 400, JSON.stringify(bad));
      assert.equal(typeof res.body.message, "string");
    }
    const broken = await fetch(`${app.url}/api/records`, { method: "POST", headers: { "content-type": "application/json" }, body: "{oops" });
    assert.equal(broken.status, 400);

    const all = await json(await fetch(`${app.url}/api/records`));
    assert.deepEqual(all.body.records.map((r) => r.values.book), ["Dune", "Emma"]);
    const done = await json(await fetch(`${app.url}/api/records?q=Done`));
    assert.deepEqual(done.body.records.map((r) => r.values.book), ["Dune"]);

    await app.stop();
    app = await start(dir);
    const after = await json(await fetch(`${app.url}/api/records`));
    assert.equal(after.body.records.length, 2, "records persist across restart");
    const del = await json(await fetch(`${app.url}/api/records/${a.body.record.id}`, { method: "DELETE" }));
    assert.deepEqual(del, { status: 200, body: { ok: true } });
    assert.equal((await fetch(`${app.url}/api/records/${a.body.record.id}`, { method: "DELETE" })).status, 404);
    await app.stop();

    const stored = JSON.parse(await readFile(path.join(dir, "data", "records.json"), "utf8"));
    assert.deepEqual(stored.records.map((r) => r.values.book), ["Emma"]);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("the browser script builds the form, lists records, filters and submits through the API", async () => {
  const source = renderFiles(definition).find((f) => f.name === "public/app.js").content;
  const dom = fakeDom();
  const calls = [];
  const store = [{ id: "a".repeat(24), values: { book: "Dune", pages: 412, status: "Done" } }];
  const fetchStub = async (url, init = {}) => {
    calls.push([init.method || "GET", url, init.body]);
    if (url === "/api/definition") return { ok: true, json: async () => ({ definition }) };
    if (url.startsWith("/api/records") && (init.method || "GET") === "GET") {
      const q = new URL(url, "http://x").searchParams.get("q") || "";
      return { ok: true, json: async () => ({ records: store.filter((r) => !q || r.values.status === q) }) };
    }
    if (init.method === "POST") {
      const record = { id: "b".repeat(24), values: JSON.parse(init.body).values };
      store.push(record);
      return { ok: true, status: 201, json: async () => ({ record }) };
    }
    return { ok: true, json: async () => ({ ok: true }) };
  };
  vm.runInNewContext(source, { document: dom.document, fetch: fetchStub, console, encodeURIComponent, URLSearchParams });
  await dom.settle();

  assert.equal(dom.byId("title").textContent, definition.title);
  const inputs = dom.byId("record-form").descendants().filter((n) => n.tag === "input" || n.tag === "select");
  assert.deepEqual(inputs.map((n) => n.name), ["book", "pages", "status"]);
  assert.equal(dom.byId("records").descendants().filter((n) => n.tag === "li").length, 1);
  assert.ok(dom.byId("records").text().includes("Dune"));

  inputs[0].value = "Emma";
  inputs[1].value = "";
  inputs[2].value = "To read";
  dom.byId("record-form").dispatch("submit");
  await dom.settle();
  const posted = calls.find(([m]) => m === "POST");
  assert.deepEqual(JSON.parse(posted[2]), { values: { book: "Emma", status: "To read" } });
  assert.equal(dom.byId("records").descendants().filter((n) => n.tag === "li").length, 2);

  inputs[1].value = "abc";
  dom.byId("record-form").dispatch("submit");
  await dom.settle();
  assert.match(dom.byId("message").textContent, /Pages must be a number/);

  dom.byId("filter").value = "Done";
  dom.byId("filter").dispatch("input");
  await dom.settle();
  assert.ok(calls.some(([m, url]) => m === "GET" && url === "/api/records?q=Done"));
  assert.equal(dom.byId("records").descendants().filter((n) => n.tag === "li").length, 1);
  assert.ok(!dom.byId("records").html.includes("<"), "values render as text, never markup");
});

// A minimal DOM: enough for the generated script, which uses only
// createElement, textContent, append, replaceChildren, addEventListener and
// value/name/type properties. innerHTML is deliberately absent.
function fakeDom() {
  const nodes = new Map();
  class Node {
    constructor(tag) { this.tag = tag; this.children = []; this.listeners = {}; this._text = ""; this.value = ""; this.attrs = {}; }
    set textContent(v) { this.children = []; this._text = String(v); }
    get textContent() { return this._text + this.children.map((c) => c.textContent).join(""); }
    get html() { return this.textContent; }
    set id(v) { this.attrs.id = v; nodes.set(v, this); }
    get id() { return this.attrs.id; }
    setAttribute(k, v) { this.attrs[k] = String(v); if (k === "id") nodes.set(v, this); }
    append(...kids) { for (const k of kids) this.children.push(typeof k === "string" ? Object.assign(new Node("#text"), { _text: k }) : k); }
    replaceChildren(...kids) { this.children = []; this._text = ""; this.append(...kids); }
    addEventListener(type, fn) { (this.listeners[type] ||= []).push(fn); }
    dispatch(type) { for (const fn of this.listeners[type] || []) fn({ preventDefault() {}, target: this }); }
    descendants() { return this.children.flatMap((c) => [c, ...c.descendants()]); }
    text() { return this.textContent; }
  }
  const document = {
    createElement: (tag) => new Node(tag),
    getElementById: (id) => nodes.get(id) || null,
  };
  for (const id of ["title", "record-form", "records", "filter", "filter-label", "message"]) {
    const n = new Node("div");
    n.id = id;
  }
  return {
    document,
    byId: (id) => nodes.get(id),
    settle: () => new Promise((r) => setTimeout(r, 20)),
  };
}
