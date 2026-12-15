// Fix round 1: standalone request origin checks, fail-closed promotion,
// check edge cases and bounded listing.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, mkdir, writeFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import http from "node:http";
import { spawn } from "node:child_process";
import { renderFiles } from "./files.js";
import { validateDefinition } from "./definition.js";
import { runChecks, requiredChecks, checksPassed } from "./checks.js";
import { createStore, newId } from "./store.js";

const definition = validateDefinition({
  title: "Tracker",
  fields: [
    { id: "name", label: "Name", type: "text" },
    { id: "status", label: "Status", type: "choice", options: ["Open", "Done"] },
  ],
  filterField: "status",
});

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
      if (m) resolve({ port: Number(m[1]), stop: () => new Promise((done) => { child.once("exit", done); child.kill(); }) });
    });
    child.once("exit", (code) => reject(new Error(`server exited ${code}: ${err}`)));
  });
}

// Raw request so Host and Origin can be set freely (fetch forbids both).
function raw(port, { method = "GET", path: p = "/", headers = {}, body } = {}) {
  return new Promise((resolve, reject) => {
    const req = http.request({ host: "127.0.0.1", port, method, path: p, headers, setHost: false }, (res) => {
      let data = "";
      res.on("data", (d) => { data += d; });
      res.on("end", () => resolve({ status: res.statusCode, body: data }));
    });
    req.on("error", reject);
    if (body !== undefined) req.write(body);
    req.end();
  });
}

test("the standalone server refuses non-loopback Host, cross-site Origin and non-JSON writes", async () => {
  const dir = await mkdtemp(path.join(tmpdir(), "nexus-origin-"));
  try {
    for (const file of renderFiles(definition)) {
      const target = path.join(dir, ...file.name.split("/"));
      await mkdir(path.dirname(target), { recursive: true });
      await writeFile(target, file.content);
    }
    const app = await start(dir);
    try {
      const host = `127.0.0.1:${app.port}`;
      const values = JSON.stringify({ values: { name: "x" } });
      const json = { "content-type": "application/json" };

      for (const h of [`evil.example:${app.port}`, "evil.example", `127.0.0.1.evil.example:${app.port}`, ""]) {
        assert.equal((await raw(app.port, { headers: { host: h } })).status, 421, `GET host ${h}`);
        assert.equal((await raw(app.port, { method: "POST", path: "/api/records", headers: { host: h, ...json }, body: values })).status, 421, `POST host ${h}`);
      }
      for (const h of [host, `localhost:${app.port}`, `[::1]:${app.port}`]) {
        assert.equal((await raw(app.port, { headers: { host: h } })).status, 200, `GET host ${h}`);
      }

      for (const origin of ["http://evil.example", "null", `http://127.0.0.1:${app.port + 1}`, `https://127.0.0.1:${app.port}`]) {
        const res = await raw(app.port, { method: "POST", path: "/api/records", headers: { host, origin, ...json }, body: values });
        assert.equal(res.status, 403, origin);
        const del = await raw(app.port, { method: "DELETE", path: `/api/records/${"a".repeat(24)}`, headers: { host, origin } });
        assert.equal(del.status, 403, `DELETE ${origin}`);
      }

      for (const type of [undefined, "text/plain", "application/x-www-form-urlencoded", "multipart/form-data; boundary=x", "application/jsonx"]) {
        const headers = { host };
        if (type) headers["content-type"] = type;
        const res = await raw(app.port, { method: "POST", path: "/api/records", headers, body: values });
        assert.equal(res.status, 415, String(type));
      }

      const ok = await raw(app.port, { method: "POST", path: "/api/records", headers: { host, origin: `http://${host}`, "content-type": "application/json; charset=utf-8" }, body: values });
      assert.equal(ok.status, 201, ok.body);
      const noOrigin = await raw(app.port, { method: "POST", path: "/api/records", headers: { host, ...json }, body: values });
      assert.equal(noOrigin.status, 201, noOrigin.body);
      const list = JSON.parse((await raw(app.port, { path: "/api/records", headers: { host } })).body);
      assert.equal(list.records.length, 2, "refused writes stored nothing");
    } finally {
      await app.stop();
    }
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("promotion fails closed when a required check is missing, duplicated or not ok", () => {
  const create = runChecks(definition);
  assert.equal(checksPassed(create, requiredChecks(false)), true);
  const edit = runChecks(definition, { previous: definition, records: [] });
  assert.equal(checksPassed(edit, requiredChecks(true)), true);
  assert.equal(checksPassed(create, requiredChecks(true)), false, "an edit needs the compatibility checks");
  assert.equal(checksPassed([], requiredChecks(false)), false);
  assert.equal(checksPassed(create.slice(1), requiredChecks(false)), false);
  assert.equal(checksPassed([...create, create[0]], requiredChecks(false)), false);
  assert.equal(checksPassed(create.map((c, i) => (i === 2 ? { ...c, ok: "true" } : c)), requiredChecks(false)), false);
  assert.equal(checksPassed(null, requiredChecks(false)), false);
  // A schema failure stops early: the incomplete set must not pass.
  const broken = runChecks({ title: "", fields: [] });
  assert.equal(broken.length, 1);
  assert.equal(checksPassed(broken, requiredChecks(false)), false);
});

test("checks accept a valid app that uses the id not_a_field", () => {
  const def = validateDefinition({ title: "T", fields: [{ id: "not_a_field", label: "X", type: "text" }, { id: "other", label: "Y", type: "number" }] });
  const checks = runChecks(def);
  assert.ok(checks.every((c) => c.ok), JSON.stringify(checks));
});

test("checks accept choices that look like the generated bad samples", () => {
  const def = validateDefinition({
    title: "T",
    fields: [{ id: "level", label: "Level", type: "choice", options: ["Open", "Open?", "Open??", "x"] }],
    filterField: "level",
  });
  const checks = runChecks(def);
  assert.ok(checks.every((c) => c.ok), JSON.stringify(checks));
});

test("list reads project documents with bounded concurrency", async () => {
  const dir = await mkdtemp(path.join(tmpdir(), "nexus-list-"));
  try {
    const store = createStore(dir);
    for (let i = 0; i < 20; i += 1) {
      await store.create("u", { id: newId(), revision: 1, definition, history: [], checks: [], records: [], updatedAt: String(i) });
    }
    let active = 0;
    let peak = 0;
    const listed = await store.list("u", {
      onRead: async () => {
        active += 1;
        peak = Math.max(peak, active);
        await new Promise((r) => setTimeout(r, 5));
        active -= 1;
      },
    });
    assert.equal(listed.length, 20);
    assert.ok(peak <= 4, `peak concurrency ${peak}`);
    assert.ok(listed.every((p) => p.records === undefined && p.history === undefined), "list returns summaries only");
    assert.ok(listed.every((p) => typeof p.id === "string" && p.definition.title === "Tracker" && p.revision === 1));
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});
