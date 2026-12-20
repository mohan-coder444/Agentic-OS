// The Stage 4 extras template and its builder, without a recorder, Docker,
// Ollama or a real JWT secret: synthetic tokens stand in for the fixed
// recording sessions, and only the pure substitution runs here.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { renderLines } from "./build-extra.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const template = readFileSync(resolve(here, "inputs-extra.jsonl"), "utf8");
const gitignore = readFileSync(resolve(here, ".gitignore"), "utf8");

function cases() {
  return template
    .split(/\r?\n/)
    .filter((line) => line.trim())
    .map((line) => JSON.parse(line));
}

const SYNTHETIC = {
  __TOKEN_A__: "synthetic-session-token-a",
  __TOKEN_B__: "synthetic-session-token-b",
  __TOKEN_LOGOUT__: "synthetic-session-token-logout",
  __TOKEN_NOSID__: "synthetic-session-token-nosid",
};

test("the template is cases 125 to 134 in flow order", () => {
  const names = cases().map((entry) => entry.name);
  assert.equal(names.length, 10);
  assert.deepEqual(
    names.map((name) => name.slice(0, 3)),
    ["125", "126", "127", "128", "129", "130", "131", "132", "133", "134"],
  );
  assert.equal(new Set(names).size, names.length, "names are unique");
  for (const name of names) assert.match(name, /^\d{3}-cookbook-[a-z0-9-]+$/);
});

test("every case is a cookbook call under the signed-in session", () => {
  for (const entry of cases()) {
    assert.ok(entry.path.startsWith("/cookbook/"), entry.name);
    assert.ok(["GET", "POST", "DELETE"].includes(entry.method), entry.name);
    assert.equal(entry.headers.Cookie, "sessionId=__TOKEN_A__", entry.name);
    assert.ok(Number.isInteger(entry.flow.expect_status), entry.name);
    if (entry.body !== undefined) {
      assert.equal(entry.headers["Content-Type"], "application/json", entry.name);
      assert.doesNotThrow(() => JSON.parse(entry.body), `${entry.name} body is JSON`);
    }
  }
});

test("the template uses only the known token placeholders", () => {
  const used = new Set(template.match(/__TOKEN_[A-Z]+__/g) ?? []);
  assert.deepEqual([...used], ["__TOKEN_A__"]);
});

test("the expected statuses pin the recorded outcomes", () => {
  const expected = Object.fromEntries(cases().map((entry) => [entry.name.slice(0, 3), entry.flow.expect_status]));
  assert.deepEqual(expected, {
    125: 200, // active selection stored and echoed
    126: 200, // active selection read back
    127: 200, // config written, unknown option reported
    128: 200, // config read back
    129: 200, // unload keeps the registration
    130: 200, // load keeps the registration
    131: 200, // the loaded model is listed
    132: 200, // Ollama API delete
    133: 200, // command preview, unchanged by this task
    134: 400, // invalid include is refused before any job
  });
});

test("render substitutes the tokens and emits one JSON line per case", () => {
  const out = renderLines(template, SYNTHETIC);
  assert.equal(out.length, 10);
  assert.ok(out.every((line) => !line.includes("__TOKEN_")));
  const parsed = out.map((line) => JSON.parse(line));
  assert.deepEqual(
    parsed.map((entry) => entry.name),
    cases().map((entry) => entry.name),
  );
  for (const entry of parsed) assert.equal(entry.headers.Cookie, "sessionId=synthetic-session-token-a");
  // Substitution changes only the token, never the request itself.
  assert.deepEqual(
    parsed.map(({ name, method, path, body }) => ({ name, method, path, body })),
    cases().map(({ name, method, path, body }) => ({ name, method, path, body })),
  );
});

test("render refuses a leftover placeholder instead of recording it", () => {
  assert.throws(
    () => renderLines('{"name":"x","cookie":"__TOKEN_ZZZ__"}\n', SYNTHETIC),
    /line 1: unknown token placeholder/,
  );
});

test("render refuses a line that is not JSON", () => {
  assert.throws(() => renderLines("not json\n", SYNTHETIC), SyntaxError);
});

test("the built file is gitignored", () => {
  assert.match(gitignore, /^inputs-extra\.built\.jsonl$/m);
});
