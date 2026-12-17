// Oracle fixture tests (Stage 3, Task 1). The generator runs the real Zod
// schemas through the real validate.mjs / errorHandler.mjs, so this test pins
// the exact messages and parsed shapes the Rust port must reproduce. Expected
// values below were probed from zod 4.6.7 (both services) before the generator
// existed; the fixtures must match them, not the other way round.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";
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
  // code points, so this passes. (Design decision 18 says UTF-16 units for
  // zod max; the oracle says otherwise — see task-1 report.)
  "conv-create-title-emoji-201-utf16-units": ok({ body: { title: "😀".repeat(100) + "x" } }),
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

test("fixtures cover every schema rule with probed statuses and messages", () => {
  const fixtures = buildFixtures();
  const byName = new Map();
  for (const fixture of fixtures) {
    assert.deepEqual(Object.keys(fixture), ["name", "service", "route", "method", "request", "status", "response"]);
    assert.ok(!byName.has(fixture.name), `duplicate fixture ${fixture.name}`);
    byName.set(fixture.name, fixture);
  }
  assert.deepEqual([...byName.keys()].sort(), Object.keys(EXPECTED).sort());
  for (const [name, expected] of Object.entries(EXPECTED)) {
    const fixture = byName.get(name);
    assert.equal(fixture.status, expected.status, name);
    assert.deepEqual(fixture.response, expected.response, name);
  }
});
