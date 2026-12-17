// Validation oracle generator (Stage 3, Task 1).
//
// Runs the real Zod schemas from both services through the real shared
// validation path (backend/shared/http/validate.mjs) and the real error
// handler (errorHandler.mjs) for body-parser failures, with no network and
// no database. The output (fixtures.json, beside this file) is the behavioral
// reference the Rust port's validation tests compare against: exact status,
// exact response body (including Zod message text and issue order), and, for
// accepted inputs, the parsed `req.valid` split by part exactly as
// validate.mjs builds it (unknown fields stripped by Zod are absent).
//
// Fixture shape: { name, service, route, method, request: { body?, params? },
// reachable, status, response }. Routes are the gateway-visible paths.
//
// `reachable` says whether the request body can arrive through Express's
// JSON body parser (express.json defaults to strict mode, which accepts only
// objects and arrays) and then reach Zod. JSON `null` and other primitives
// (a bare string) are refused by the parser itself with an
// entity.parse.failed 400 before Zod runs, so those fixtures pin the schema
// in isolation but are unreachable through the gateway — the live stack
// answers "Body is not valid JSON" instead (recorded cases 203/207). Array
// bodies pass the parser and reach Zod (recorded case 204 proves the live
// answer is the Zod "received array" issue), so they stay reachable. The two
// entity.too.large fixtures summarize the body as
// { "__entityTooLargeBytes__": <byte count> } instead of embedding megabytes;
// the status and body still come from invoking errorHandler.mjs with a
// synthetic { type: "entity.too.large" } error, exactly as body-parser's
// error reaches it in the services.
//
// One probed fact the design did not expect: zod 4.6.7 counts string length
// in Unicode code points, not UTF-16 units and not grapheme clusters (a
// 201-UTF-16-unit emoji title passes max(200); 101 combining clusters fail).
// The emoji/combining fixtures pin this. Controller-side JS (slice/length in
// chatController/buildSessionController) does count UTF-16 units; that is
// pinned by the recorded cases, not here.
//
// Usage: node rust/stage3/oracle/gen-fixtures.mjs
import { writeFileSync } from "node:fs";
import { resolve, dirname } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { authSchemas } from "../../../backend/services/auth/schemas.js";
import { chatSchemas } from "../../../backend/services/chat/schemas.js";
import { validate } from "../../../backend/shared/http/validate.mjs";
import { errorHandler } from "../../../backend/shared/http/errorHandler.mjs";

const VALID_ID = "0123456789abcdef01234567";
const files = (n) => Array.from({ length: n }, (_, i) => ({ name: `f${i}.html`, content: "x" }));
const artifacts = (n) => Array.from({ length: n }, () => ({ id: 1, type: "project", files: [] }));

function mockRes() {
  return {
    statusCode: 200,
    body: undefined,
    status(code) {
      this.statusCode = code;
      return this;
    },
    json(body) {
      this.body = body;
      return this;
    },
  };
}

// Runs one request through validate.mjs with a mock req/res. On success the
// middleware calls next() and sets req.valid; on failure it answers itself.
function runValidate(schemas, req) {
  const res = mockRes();
  let nextCalled = false;
  validate(schemas)(req, res, () => {
    nextCalled = true;
  });
  if (nextCalled) return { status: 200, response: { valid: req.valid } };
  return { status: res.statusCode, response: res.body };
}

// Runs one synthetic body-parser error through errorHandler.mjs.
function runErrorHandler(err) {
  const res = mockRes();
  errorHandler(err, {}, res, () => {});
  return { status: res.statusCode, response: res.body };
}

export function buildFixtures() {
  const out = [];
  const add = (name, service, route, method, request, outcome, reachable = true) => {
    out.push({ name, service, route, method, request, reachable, status: outcome.status, response: outcome.response });
  };
  const validated = (name, service, route, method, schemas, req, reachable = true) => {
    // Clone the request parts into the fixture before validation so the
    // recorded input is the raw caller input, not Zod's parsed output.
    const request = {};
    if ("body" in req) request.body = req.body;
    if ("params" in req) request.params = req.params;
    add(name, service, route, method, request, runValidate(schemas, { ...req }), reachable);
  };
  const bodyError = (name, service, route, method, err, body) => {
    add(name, service, route, method, { body }, runErrorHandler(err));
  };

  const GOOGLE = "/auth/google";
  const CONV = "/chat/conversations";
  const MSGS = "/chat/conversations/:id/messages";
  const BUILDS = "/chat/builds";
  const google = (name, body, reachable) =>
    validated(name, "auth", GOOGLE, "POST", authSchemas.googleLogin, { body }, reachable);
  const conv = (name, body, reachable) =>
    validated(name, "chat", CONV, "POST", chatSchemas.createConversation, { body }, reachable);
  const params = (name, id, route = MSGS, method = "GET") =>
    validated(name, "chat", route, method, chatSchemas.conversationId, { params: { id } });
  const build = (name, body, reachable) =>
    validated(name, "chat", BUILDS, "POST", chatSchemas.createBuild, { body }, reachable);
  const msg = (name, body, paramsId = VALID_ID, reachable = true) =>
    validated(
      name,
      "chat",
      MSGS,
      "POST",
      { params: chatSchemas.conversationId.params, body: chatSchemas.addMessage.body },
      {
        body,
        params: { id: paramsId },
      },
      reachable,
    );

  // auth: googleLogin.body
  google("auth-google-valid", { idToken: "abc.def.ghi" });
  google("auth-google-at-max-8192", { idToken: "x".repeat(8192) });
  google("auth-google-missing-idtoken", {});
  google("auth-google-idtoken-number", { idToken: 5 });
  google("auth-google-idtoken-null", { idToken: null });
  google("auth-google-idtoken-empty", { idToken: "" });
  google("auth-google-idtoken-8193", { idToken: "x".repeat(8193) });
  google("auth-google-body-null", null, false);
  google("auth-google-body-array", []);
  google("auth-google-body-string", "hello", false);
  google("auth-google-unknown-field-stripped", { idToken: "tok", userId: "attacker", admin: true });
  bodyError("auth-google-parse-failed", "auth", GOOGLE, "POST", { type: "entity.parse.failed" }, '{"idToken":');
  bodyError("auth-google-too-large", "auth", GOOGLE, "POST", { type: "entity.too.large" }, { __entityTooLargeBytes__: 65537 });

  // chat: createConversation.body
  conv("conv-create-valid", { title: "Hello" });
  conv("conv-create-empty-object", {});
  conv("conv-create-title-empty-string", { title: "" });
  conv("conv-create-title-number", { title: 5 });
  conv("conv-create-title-null", { title: null });
  conv("conv-create-title-at-max-200", { title: "x".repeat(200) });
  conv("conv-create-title-201", { title: "x".repeat(201) });
  // Recorded live as 209-chat-conversations-create-emoji-title-201-units;
  // the recorded case name is kept (recorded files are immutable for replay),
  // this fixture name states the pin: 101 code points, 201 UTF-16 units.
  conv("conv-create-title-emoji-101-code-points-201-utf16", { title: "😀".repeat(100) + "x" });
  conv("conv-create-title-emoji-201-codepoints", { title: "😀".repeat(201) });
  conv("conv-create-title-combining-101", { title: "e\u0301".repeat(101) });
  conv("conv-create-body-null", null, false);
  conv("conv-create-body-array", []);
  conv("conv-create-unknown-field-stripped", { title: "t", userId: "attacker" });

  // chat: conversationId.params
  params("conv-params-valid", VALID_ID);
  params("conv-params-valid-uppercase", "ABCDEF0123456789ABCDEF01");
  params("conv-params-not-hex-24", "g".repeat(24));
  params("conv-params-short-23", "a".repeat(23));
  params("conv-params-long-25", "a".repeat(25));
  params("conv-params-empty", "");
  params("conv-params-number", 5);
  validated("conv-params-missing", "chat", MSGS, "GET", chatSchemas.conversationId, { params: {} });
  params("build-params-bad-id", "abc", "/chat/builds/:id");

  // chat: createBuild.body
  build("build-valid-minimal", { prompt: "p" });
  build("build-valid-full", {
    prompt: "build me",
    files: [{ name: "index.html", content: "<p>x</p>" }],
    modelUsed: "auto",
    title: "T",
  });
  build("build-missing-prompt", {});
  build("build-prompt-empty", { prompt: "" });
  build("build-prompt-number", { prompt: 5 });
  build("build-prompt-at-max-20000", { prompt: "x".repeat(20000) });
  build("build-prompt-20001", { prompt: "x".repeat(20001) });
  build("build-files-empty", { prompt: "p", files: [] });
  build("build-files-50", { prompt: "p", files: files(50) });
  // Prompt matches recorded case 213 exactly so the cross-check test can
  // pair this fixture with that recording by request body.
  build("build-files-51", { prompt: "stage3 fifty one files build", files: files(51) });
  build("build-files-not-array", { prompt: "p", files: "x" });
  build("build-file-missing-name", { prompt: "p", files: [{ content: "x" }] });
  build("build-file-empty-name", { prompt: "p", files: [{ name: "", content: "x" }] });
  build("build-file-name-number", { prompt: "p", files: [{ name: 5, content: "x" }] });
  build("build-file-name-201", { prompt: "p", files: [{ name: "n".repeat(201), content: "x" }] });
  build("build-file-missing-content", { prompt: "p", files: [{ name: "a.html" }] });
  build("build-file-content-number", { prompt: "p", files: [{ name: "a.html", content: 5 }] });
  build("build-file-content-empty", { prompt: "p", files: [{ name: "a.html", content: "" }] });
  build("build-file-content-1000001", { prompt: "p", files: [{ name: "a.html", content: "x".repeat(1000001) }] });
  build("build-modelused-number", { prompt: "p", modelUsed: 5 });
  build("build-modelused-201", { prompt: "p", modelUsed: "m".repeat(201) });
  build("build-title-201", { prompt: "p", title: "t".repeat(201) });
  build("build-unknown-field-stripped", { prompt: "p", userId: "attacker", files: [] });
  build("build-body-null", null, false);
  build("build-body-array", []);
  bodyError("build-parse-failed", "chat", BUILDS, "POST", { type: "entity.parse.failed" }, '{"prompt":');
  bodyError("build-too-large", "chat", BUILDS, "POST", { type: "entity.too.large" }, { __entityTooLargeBytes__: 5242881 });

  // chat: addMessage.body (params always present and checked after body)
  msg("msg-valid", { content: "hello" });
  msg("msg-missing-content", {});
  msg("msg-content-empty", { content: "" });
  msg("msg-content-number", { content: 5 });
  msg("msg-content-1000001", { content: "x".repeat(1000001) });
  msg("msg-artifacts-empty", { content: "c", artifacts: [] });
  msg("msg-artifact-no-files", { content: "c", artifacts: [{ id: 1, type: "project" }] });
  msg("msg-artifacts-10", { content: "c", artifacts: artifacts(10) });
  msg("msg-artifacts-11", { content: "c", artifacts: artifacts(11) });
  msg("msg-artifacts-not-array", { content: "c", artifacts: "x" });
  msg("msg-artifact-id-string", { content: "c", artifacts: [{ id: "1", type: "project", files: [] }] });
  msg("msg-artifact-id-missing", { content: "c", artifacts: [{ type: "project", files: [] }] });
  msg("msg-artifact-type-number", { content: "c", artifacts: [{ type: 5 }] });
  msg("msg-artifact-type-51", { content: "c", artifacts: [{ type: "t".repeat(51) }] });
  msg("msg-artifact-files-51", { content: "c", artifacts: [{ files: files(51) }] });
  msg("msg-artifact-file-empty-name", { content: "c", artifacts: [{ files: [{ name: "", content: "x" }] }] });
  msg("msg-artifact-file-content-1000001", {
    content: "c",
    artifacts: [{ files: [{ name: "a.html", content: "x".repeat(1000001) }] }],
  });
  msg("msg-unknown-fields-stripped", {
    content: "c",
    userId: "attacker",
    artifacts: [{ id: 1, type: "project", files: [], evil: true }],
  });
  msg("msg-body-null", null, VALID_ID, false);
  msg("msg-body-array", []);
  msg("msg-params-bad-body-bad", {}, "abc");
  msg("msg-params-bad-body-valid", { content: "hi" }, "abc");

  return out;
}

export function serializeFixtures(fixtures) {
  return JSON.stringify(fixtures, null, 2) + "\n";
}

const isMain = process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href;
if (isMain) {
  const fixtures = buildFixtures();
  const target = resolve(dirname(fileURLToPath(import.meta.url)), "fixtures.json");
  writeFileSync(target, serializeFixtures(fixtures));
  console.log(`wrote ${fixtures.length} fixtures to ${target}`);
}
