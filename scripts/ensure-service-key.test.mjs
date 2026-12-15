import { test } from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const SCRIPT = resolve(dirname(fileURLToPath(import.meta.url)), "ensure-service-key.mjs");
const VALUE_RE = /^NEXUS_SERVICE_KEY=([A-Za-z0-9_-]{43})$/m;

function runEnsure(envPath) {
  const r = spawnSync(process.execPath, [SCRIPT, envPath], { encoding: "utf8" });
  return r;
}

function tempEnv(t, initial) {
  const dir = mkdtempSync(join(tmpdir(), "ensure-service-key-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const file = join(dir, ".env");
  if (initial !== undefined) writeFileSync(file, initial);
  return file;
}

function valueIn(content) {
  const m = VALUE_RE.exec(content);
  return m ? m[1] : null;
}

test("a missing file is created with a 43-char base64url key, and only 'created' is printed", (t) => {
  const file = tempEnv(t);
  const r = runEnsure(file);
  assert.equal(r.status, 0, r.stderr);
  assert.equal(r.stdout.trim(), "created");
  assert.ok(existsSync(file));
  const content = readFileSync(file, "utf8");
  const value = valueIn(content);
  assert.ok(value, `expected a 43-char base64url value, got: ${JSON.stringify(content)}`);
  assert.ok(!r.stdout.includes(value), "the value must never be printed");
  assert.ok(!r.stderr.includes(value), "the value must never be printed");
});

test("running again prints 'present' and leaves the file unchanged", (t) => {
  const file = tempEnv(t, "REDIS_PASSWORD=x\n");
  const first = runEnsure(file);
  assert.equal(first.stdout.trim(), "created");
  const afterFirst = readFileSync(file, "utf8");
  const second = runEnsure(file);
  assert.equal(second.status, 0, second.stderr);
  assert.equal(second.stdout.trim(), "present");
  assert.equal(readFileSync(file, "utf8"), afterFirst);
  assert.ok(!second.stdout.includes(valueIn(afterFirst)));
});

test("an existing non-empty key is kept as-is", (t) => {
  const preset = "A".repeat(43);
  const content = `OTHER=1\nNEXUS_SERVICE_KEY=${preset}\n`;
  const file = tempEnv(t, content);
  const r = runEnsure(file);
  assert.equal(r.stdout.trim(), "present");
  assert.equal(readFileSync(file, "utf8"), content);
});

test("CRLF line endings are preserved", (t) => {
  const file = tempEnv(t, "A=1\r\nB=2\r\n");
  const r = runEnsure(file);
  assert.equal(r.stdout.trim(), "created");
  const content = readFileSync(file, "utf8");
  assert.ok(valueIn(content), "value present");
  assert.ok(!/(?<!\r)\n/.test(content), `bare LF introduced: ${JSON.stringify(content)}`);
  assert.ok(content.includes("\r\n"));
});

test("LF files stay LF (no CRLF introduced)", (t) => {
  const file = tempEnv(t, "A=1\n");
  const r = runEnsure(file);
  assert.equal(r.stdout.trim(), "created");
  const content = readFileSync(file, "utf8");
  assert.ok(valueIn(content));
  assert.ok(!content.includes("\r"), `CR introduced: ${JSON.stringify(content)}`);
});

test("an existing empty key line is filled, not duplicated", (t) => {
  const file = tempEnv(t, "OTHER=1\nNEXUS_SERVICE_KEY=\nTAIL=2\n");
  const r = runEnsure(file);
  assert.equal(r.stdout.trim(), "created");
  const content = readFileSync(file, "utf8");
  assert.equal((content.match(/^NEXUS_SERVICE_KEY=/gm) || []).length, 1);
  assert.ok(valueIn(content));
  assert.ok(content.includes("OTHER=1"));
  assert.ok(content.includes("TAIL=2"));
});

test("a file without a trailing newline gets the key on its own line", (t) => {
  const file = tempEnv(t, "A=1");
  const r = runEnsure(file);
  assert.equal(r.stdout.trim(), "created");
  const content = readFileSync(file, "utf8");
  assert.ok(content.startsWith("A=1\n") || content.startsWith("A=1\r\n"), JSON.stringify(content));
  assert.ok(valueIn(content));
});

test("a missing path argument exits non-zero and prints no key", (t) => {
  const r = spawnSync(process.execPath, [SCRIPT], { encoding: "utf8" });
  assert.notEqual(r.status, 0);
  assert.ok(!/NEXUS_SERVICE_KEY=[A-Za-z0-9_-]{43}/.test(r.stdout + r.stderr));
});
