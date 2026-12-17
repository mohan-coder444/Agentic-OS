// Oracle fixture tests (Stage 3, Task 1). The generator runs the real Zod
// schemas through the real validate.mjs / errorHandler.mjs, so this test pins
// the exact messages and parsed shapes the Rust port must reproduce. Expected
// values below were probed from zod 4.6.7 (both services) before the generator
// existed; the fixtures must match them, not the other way round.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { resolve, dirname } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { buildFixtures, serializeFixtures } from "./oracle/gen-fixtures.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const fixturesPath = resolve(here, "oracle", "fixtures.json");

const VALID_ID = "0123456789abcdef01234567";
const files = (n) => Array.from({ length: n }, (_, i) => ({ name: `f${i}.html`, content: "x" }));
const artifacts = (n) => Array.from({ length: n }, () => ({ id: 1, type: "project", files: [] }));
const issue = (path, message) => [{ path, message }];
const badInput = (issues) => ({
  status: 400,
  response: { message: "Invalid input", code: "INVALID_INPUT", retryable: false, issues },
});
const ok = (valid) => ({ status: 200, response: { valid } });
const tooBig = (what, max) => `Too big: expected ${what} to have <=${max}`;
const tooSmall = (what, min) => `Too small: expected ${what} to have >=${min}`;
const wrongType = (expected, received) => `Invalid input: expected ${expected}, received ${received}`;

const PARSE_FAILED = badInput([{ path: "", message: "Body is not valid JSON" }]);
const TOO_LARGE = {
  status: 413,
  response: { message: "Request body is too large", code: "PAYLOAD_TOO_LARGE", retryable: false },
};

// Every rule in both schemas.js files, plus the two body-parser errors.
// Success fixtures answer status 200 with the parsed `req.valid` split by
// part, exactly as validate.mjs builds it; failures carry the real 400/413 body.
const EXPECTED = {
  // auth schemas.js — googleLogin.body (idToken string 1..8192)
  "auth-google-valid": ok({ body: { idToken: "abc.def.ghi" } }),
  "auth-google-at-max-8192": ok({ body: { idToken: "x".repeat(8192) } }),
  "auth-google-missing-idtoken": badInput(issue("idToken", wrongType("string", "undefined"))),
  "auth-google-idtoken-number": badInput(issue("idToken", wrongType("string", "number"))),
  "auth-google-idtoken-null": badInput(issue("idToken", wrongType("string", "null"))),
  "auth-google-idtoken-empty": badInput(issue("idToken", tooSmall("string", 1) + " characters")),
  "auth-google-idtoken-8193": badInput(issue("idToken", tooBig("string", 8192) + " characters")),
  "auth-google-body-null": badInput(issue("", wrongType("object", "null"))),
  "auth-google-body-array": badInput(issue("", wrongType("object", "array"))),
  "auth-google-body-string": badInput(issue("", wrongType("object", "string"))),
  "auth-google-unknown-field-stripped": ok({ body: { idToken: "tok" } }),
  "auth-google-parse-failed": PARSE_FAILED,
  "auth-google-too-large": TOO_LARGE,

  // chat schemas.js — createConversation.body (title optional, max 200)
  "conv-create-valid": ok({ body: { title: "Hello" } }),
  "conv-create-empty-object": ok({ body: {} }),
  "conv-create-title-empty-string": ok({ body: { title: "" } }),
  "conv-create-title-number": badInput(issue("title", wrongType("string", "number"))),
  "conv-create-title-null": badInput(issue("title", wrongType("string", "null"))),
  "conv-create-title-at-max-200": ok({ body: { title: "x".repeat(200) } }),
  "conv-create-title-201": badInput(issue("title", tooBig("string", 200) + " characters")),
  // 100 emoji + "x" is 201 UTF-16 units but 101 code points: zod 4 counts
  // code points, so this passes. (Recorded live as
  // 209-chat-conversations-create-emoji-title-201-units in
  // rust/app-cases-stage3; that recorded name is kept because recorded case
  // files are immutable for replay — this fixture name states the pin.)
  "conv-create-title-emoji-101-code-points-201-utf16": ok({ body: { title: "😀".repeat(100) + "x" } }),
  "conv-create-title-emoji-201-codepoints": badInput(issue("title", tooBig("string", 200) + " characters")),
  // 101 grapheme clusters, 202 code points: fails, so counting is by code
  // point, not grapheme and not UTF-16 unit.
  "conv-create-title-combining-101": badInput(issue("title", tooBig("string", 200) + " characters")),
  "conv-create-body-null": badInput(issue("", wrongType("object", "null"))),
  "conv-create-body-array": badInput(issue("", wrongType("object", "array"))),
  "conv-create-unknown-field-stripped": ok({ body: { title: "t" } }),

  // chat schemas.js — conversationId.params (id: 24 hex)
  "conv-params-valid": ok({ params: { id: VALID_ID } }),
  "conv-params-valid-uppercase": ok({ params: { id: "ABCDEF0123456789ABCDEF01" } }),
  "conv-params-not-hex-24": badInput(issue("id", "must be a 24-character hex id")),
  "conv-params-short-23": badInput(issue("id", "must be a 24-character hex id")),
  "conv-params-long-25": badInput(issue("id", "must be a 24-character hex id")),
  "conv-params-empty": badInput(issue("id", "must be a 24-character hex id")),
  "conv-params-number": badInput(issue("id", wrongType("string", "number"))),
  "conv-params-missing": badInput(issue("id", wrongType("string", "undefined"))),
  "build-params-bad-id": badInput(issue("id", "must be a 24-character hex id")),

  // chat schemas.js — createBuild.body
  "build-valid-minimal": ok({ body: { prompt: "p" } }),
  "build-valid-full": ok({
    body: { prompt: "build me", files: [{ name: "index.html", content: "<p>x</p>" }], modelUsed: "auto", title: "T" },
  }),
  "build-missing-prompt": badInput(issue("prompt", wrongType("string", "undefined"))),
  "build-prompt-empty": badInput(issue("prompt", tooSmall("string", 1) + " characters")),
  "build-prompt-number": badInput(issue("prompt", wrongType("string", "number"))),
  "build-prompt-at-max-20000": ok({ body: { prompt: "x".repeat(20000) } }),
  "build-prompt-20001": badInput(issue("prompt", tooBig("string", 20000) + " characters")),
  "build-files-empty": ok({ body: { prompt: "p", files: [] } }),
  "build-files-50": ok({ body: { prompt: "p", files: files(50) } }),
  "build-files-51": badInput(issue("files", tooBig("array", 50) + " items")),
  "build-files-not-array": badInput(issue("files", wrongType("array", "string"))),
  "build-file-missing-name": badInput(issue("files.0.name", wrongType("string", "undefined"))),
  "build-file-empty-name": badInput(issue("files.0.name", tooSmall("string", 1) + " characters")),
  "build-file-name-number": badInput(issue("files.0.name", wrongType("string", "number"))),
  "build-file-name-201": badInput(issue("files.0.name", tooBig("string", 200) + " characters")),
  "build-file-missing-content": badInput(issue("files.0.content", wrongType("string", "undefined"))),
  "build-file-content-number": badInput(issue("files.0.content", wrongType("string", "number"))),
  "build-file-content-empty": ok({ body: { prompt: "p", files: [{ name: "a.html", content: "" }] } }),
  "build-file-content-1000001": badInput(issue("files.0.content", tooBig("string", 1000000) + " characters")),
  "build-modelused-number": badInput(issue("modelUsed", wrongType("string", "number"))),
  "build-modelused-201": badInput(issue("modelUsed", tooBig("string", 200) + " characters")),
  "build-title-201": badInput(issue("title", tooBig("string", 200) + " characters")),
  "build-unknown-field-stripped": ok({ body: { prompt: "p", files: [] } }),
  "build-body-null": badInput(issue("", wrongType("object", "null"))),
  "build-body-array": badInput(issue("", wrongType("object", "array"))),
  "build-parse-failed": PARSE_FAILED,
  "build-too-large": TOO_LARGE,

  // chat schemas.js — addMessage.body (+ params, validated body-first)
  "msg-valid": ok({ body: { content: "hello" }, params: { id: VALID_ID } }),
  "msg-missing-content": badInput(issue("content", wrongType("string", "undefined"))),
  "msg-content-empty": badInput(issue("content", tooSmall("string", 1) + " characters")),
  "msg-content-number": badInput(issue("content", wrongType("string", "number"))),
  "msg-content-1000001": badInput(issue("content", tooBig("string", 1000000) + " characters")),
  "msg-artifacts-empty": ok({ body: { content: "c", artifacts: [] }, params: { id: VALID_ID } }),
  "msg-artifact-no-files": ok({
    body: { content: "c", artifacts: [{ id: 1, type: "project" }] },
    params: { id: VALID_ID },
  }),
  "msg-artifacts-10": ok({ body: { content: "c", artifacts: artifacts(10) }, params: { id: VALID_ID } }),
  "msg-artifacts-11": badInput(issue("artifacts", tooBig("array", 10) + " items")),
  "msg-artifacts-not-array": badInput(issue("artifacts", wrongType("array", "string"))),
  "msg-artifact-id-string": badInput(issue("artifacts.0.id", wrongType("number", "string"))),
  "msg-artifact-id-missing": ok({
    body: { content: "c", artifacts: [{ type: "project", files: [] }] },
    params: { id: VALID_ID },
  }),
  "msg-artifact-type-number": badInput(issue("artifacts.0.type", wrongType("string", "number"))),
  "msg-artifact-type-51": badInput(issue("artifacts.0.type", tooBig("string", 50) + " characters")),
  "msg-artifact-files-51": badInput(issue("artifacts.0.files", tooBig("array", 50) + " items")),
  "msg-artifact-file-empty-name": badInput(issue("artifacts.0.files.0.name", tooSmall("string", 1) + " characters")),
  "msg-artifact-file-content-1000001": badInput(
    issue("artifacts.0.files.0.content", tooBig("string", 1000000) + " characters"),
  ),
  "msg-unknown-fields-stripped": ok({
    body: { content: "c", artifacts: [{ id: 1, type: "project", files: [] }] },
    params: { id: VALID_ID },
  }),
  "msg-body-null": badInput(issue("", wrongType("object", "null"))),
  "msg-body-array": badInput(issue("", wrongType("object", "array"))),
  // validate.mjs checks body before params, so the body issue wins.
  "msg-params-bad-body-bad": badInput(issue("content", wrongType("string", "undefined"))),
  "msg-params-bad-body-valid": badInput(issue("id", "must be a 24-character hex id")),
};

test("generator is deterministic and fixtures.json is its exact output", () => {
  const first = serializeFixtures(buildFixtures());
  const second = serializeFixtures(buildFixtures());
  assert.equal(first, second);
  assert.equal(readFileSync(fixturesPath, "utf8"), first);
});

// Bodies Express's JSON parser (strict mode: only objects and arrays) refuses
// before Zod ever runs, so these fixtures pin the schema in isolation but
// cannot arrive through the gateway: the live stack answers the
// entity.parse.failed body instead (recorded 203/207 for null). Array bodies
// DO pass the parser and reach Zod (recorded 204 proves it), so they stay
// reachable.
const NOT_REACHABLE = new Set([
  "auth-google-body-null",
  "auth-google-body-string",
  "conv-create-body-null",
  "build-body-null",
  "msg-body-null",
]);

test("fixtures cover every schema rule with probed statuses and messages", () => {
  const fixtures = buildFixtures();
  const byName = new Map();
  for (const fixture of fixtures) {
    assert.deepEqual(Object.keys(fixture), [
      "name",
      "service",
      "route",
      "method",
      "request",
      "reachable",
      "status",
      "response",
    ]);
    assert.equal(fixture.reachable, !NOT_REACHABLE.has(fixture.name), `${fixture.name} reachable`);
    assert.ok(!byName.has(fixture.name), `duplicate fixture ${fixture.name}`);
    byName.set(fixture.name, fixture);
  }
  for (const name of NOT_REACHABLE) assert.ok(byName.has(name), `unreachable fixture ${name} missing`);
  assert.deepEqual([...byName.keys()].sort(), Object.keys(EXPECTED).sort());
  for (const [name, expected] of Object.entries(EXPECTED)) {
    const fixture = byName.get(name);
    assert.equal(fixture.status, expected.status, name);
    assert.deepEqual(fixture.response, expected.response, name);
  }
});

// --- Cross-check against the live recordings -------------------------------
// For every recorded case in rust/app-cases-stage3/http with a matching
// reachable oracle entry (same service, route, method and request body), the
// oracle status and response body must equal the recording. Only failure
// entries are indexed: success fixtures encode the parsed req.valid (200
// convention), not a live HTTP response, so they are not comparable. Error
// bodies carry no volatile values (no ids/dates), so no normalizer masking is
// needed; response headers (etag) are not compared.

function stableStringify(value) {
  if (Array.isArray(value)) return `[${value.map(stableStringify).join(",")}]`;
  if (value && typeof value === "object") {
    return `{${Object.keys(value)
      .sort()
      .map((k) => `${JSON.stringify(k)}:${stableStringify(value[k])}`)
      .join(",")}}`;
  }
  return JSON.stringify(value);
}

function bodyKey(rawText) {
  try {
    return stableStringify(JSON.parse(rawText));
  } catch {
    return rawText;
  }
}

// Minimal extractor for the recorder's per-case .toml (no TOML dependency):
// request method/path/body (or body_base64) and response status.
function parseRecordedToml(text) {
  const method = /^method = "([^"]+)"/m.exec(text)?.[1];
  const path = /^path = "([^"]+)"/m.exec(text)?.[1];
  const status = Number(/\[response\]\s*\nstatus = (\d+)/.exec(text)?.[1]);
  let bodyText;
  const b64 = /^body_base64 = "([^"]*)"/m.exec(text)?.[1];
  if (b64 !== undefined) {
    bodyText = Buffer.from(b64, "base64").toString("utf8");
  } else {
    const line = text.split(/\r?\n/).find((l) => l.startsWith("body = "));
    if (line !== undefined) {
      const raw = line.slice("body = ".length);
      bodyText = raw.startsWith('"') ? JSON.parse(raw) : raw.slice(1, -1);
    }
  }
  return { method, path, status, bodyText };
}

test("reachable oracle failure entries agree with the live recordings", () => {
  const fixtures = buildFixtures();
  const index = new Map();
  for (const fixture of fixtures) {
    if (!fixture.reachable || fixture.status < 400 || !("body" in fixture.request)) continue;
    // Params join the key so fixtures sharing a body but targeting different
    // ids (msg-missing-content vs msg-params-bad-body-bad) do not collide;
    // recorded requests carry no separate params, hence null on that side.
    const key = [
      fixture.service,
      fixture.method,
      fixture.route,
      stableStringify(fixture.request.body),
      stableStringify(fixture.request.params ?? null),
    ].join("|");
    assert.ok(!index.has(key), `duplicate oracle index key for ${fixture.name}`);
    index.set(key, fixture);
  }

  const httpDir = resolve(here, "..", "app-cases-stage3", "http");
  const matched = [];
  for (const file of readdirSync(httpDir).filter((f) => f.endsWith(".toml")).sort()) {
    const name = file.slice(0, -".toml".length);
    const rec = parseRecordedToml(readFileSync(resolve(httpDir, file), "utf8"));
    const service = rec.path.startsWith("/auth/") ? "auth" : rec.path.startsWith("/chat/") ? "chat" : null;
    if (!service || rec.bodyText === undefined) continue;
    const key = [service, rec.method, rec.path, bodyKey(rec.bodyText), stableStringify(null)].join("|");
    const oracle = index.get(key);
    if (!oracle) continue;
    matched.push(name);
    const recordedBody = JSON.parse(readFileSync(resolve(httpDir, `${name}.body`), "utf8"));
    assert.equal(rec.status, oracle.status, `${name} status vs oracle ${oracle.name}`);
    assert.deepEqual(recordedBody, oracle.response, `${name} body vs oracle ${oracle.name}`);
  }
  assert.deepEqual(matched.sort(), [
    "201-auth-google-idtoken-8193",
    "202-auth-google-idtoken-empty",
    "204-auth-google-array-body",
    "210-chat-conversations-create-title-201",
    "213-chat-builds-create-51-files",
    "215-chat-builds-create-prompt-20001",
  ]);
});

// Preload that stubs node:child_process / node:net / node:tls via module
// customization hooks: every relevant export records a BLOCKED marker on
// stderr and throws. Hooks, not export mutation: mutating the default export
// does not intercept named imports (verified: { spawnSync } still bound the
// original), and the seed script imports spawnSync by name.
function blockedPreload() {
  const loaderCode = [
    'const TABLE = { "node:child_process": ["spawn", "spawnSync", "exec", "execFile", "fork"], "node:net": ["connect", "createConnection"], "node:tls": ["connect"] };',
    "export async function load(url, context, nextLoad) {",
    "  if (!(url in TABLE)) return nextLoad(url, context);",
    "  const names = TABLE[url];",
    '  const lines = [\'const blocked = (name) => () => { process.stderr.write("BLOCKED:" + name + "\\\\n"); throw new Error("blocked:" + name); };\'];',
    '  for (const n of names) lines.push(`export const ${n} = blocked(${JSON.stringify(url + "." + n)});`);',
    '  lines.push(`const def = { ${names.join(", ")} };`);',
    '  lines.push("export default def;");',
    '  return { format: "module", source: lines.join("\\n"), shortCircuit: true };',
    "}",
  ].join("\n");
  const preload = [
    'import { register } from "node:module";',
    `register("data:text/javascript,${encodeURIComponent(loaderCode)}");`,
    'process.stderr.write("PRELOAD-READY\\n");',
  ].join("\n");
  return `data:text/javascript,${encodeURIComponent(preload)}`;
}

test("importing seed-record-db.mjs spawns nothing and connects nowhere", () => {
  // The import runs in a separate node child under blockedPreload(). If
  // importing the module spawns a child or opens a connection, the marker
  // appears and/or the child exits nonzero. A refused database name is
  // belt-and-braces: the Stage 0 reset exits before any side effect even if
  // a block were missed.
  const preloadArg = blockedPreload();
  const seedUrl = pathToFileURL(resolve(here, "seed-record-db.mjs")).href;
  const result = spawnSync(
    process.execPath,
    ["--import", preloadArg, "--input-type=module", "-e", `await import(${JSON.stringify(seedUrl)})`],
    {
      encoding: "utf8",
      timeout: 60_000,
      env: { ...process.env, NEXUS_RECORD_MONGO_URI: "mongodb://invalid.invalid/wrong_database" },
    },
  );
  assert.ok(result.stderr.includes("PRELOAD-READY"), `preload did not run: ${result.stderr}`);
  assert.equal(result.status, 0, `import child failed: ${result.stderr}`);
  assert.ok(!result.stderr.includes("BLOCKED:"), `import attempted a spawn/connect: ${result.stderr}`);
});

test("preload blocks a named spawnSync and a named connect (hook self-check)", () => {
  // Self-check for the test above: if Node stopped applying the loader to
  // these builtins, the import test would pass vacuously. Each probe child
  // uses a named builtin import and must be blocked (marker + nonzero exit).
  const probes = [
    {
      label: "child_process.spawnSync",
      code: 'import { spawnSync } from "node:child_process"; spawnSync("node", ["-v"]);',
      marker: "BLOCKED:node:child_process.spawnSync",
    },
    {
      label: "net.connect",
      code: 'import { connect } from "node:net"; connect(9, "127.0.0.1");',
      marker: "BLOCKED:node:net.connect",
    },
  ];
  for (const probe of probes) {
    const result = spawnSync(
      process.execPath,
      ["--import", blockedPreload(), "--input-type=module", "-e", probe.code],
      { encoding: "utf8", timeout: 60_000 },
    );
    assert.ok(result.stderr.includes("PRELOAD-READY"), `${probe.label}: preload did not run: ${result.stderr}`);
    assert.ok(result.stderr.includes(probe.marker), `${probe.label}: BLOCKED marker missing: ${result.stderr}`);
    assert.notEqual(result.status, 0, `${probe.label}: child should exit nonzero`);
  }
});

test("seed-record-db direct run reaches main() (dry run, no side effects)", () => {
  const script = resolve(here, "seed-record-db.mjs");
  const variants = [script];
  if (process.platform === "win32") {
    // A lowercase drive letter must not defeat the isMain guard (the old
    // string compare silently no-opped the recorder's db-reset shape).
    variants.push(script[0].toLowerCase() + script.slice(1));
  }
  for (const entry of variants) {
    const result = spawnSync(process.execPath, [entry], {
      encoding: "utf8",
      timeout: 60_000,
      env: {
        ...process.env,
        NEXUS_SEED_DRY_RUN: "1",
        // Even if the dry-run branch regressed, the reset refuses fast here.
        NEXUS_RECORD_MONGO_URI: "mongodb://invalid.invalid/wrong_database",
      },
    });
    assert.equal(result.status, 0, `${entry}: ${result.stdout} ${result.stderr}`);
    assert.ok(result.stdout.includes("seed: dry run"), `${entry}: ${result.stdout} ${result.stderr}`);
  }
});
