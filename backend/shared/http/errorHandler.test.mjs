import { test } from "node:test";
import assert from "node:assert/strict";
import { errorHandler } from "./errorHandler.mjs";

function run(err) {
  return new Promise((resolvePromise) => {
    const req = { method: "POST", path: "/x" };
    const res = {
      statusCode: 200,
      body: null,
      headersSent: false,
      status(code) { this.statusCode = code; return this; },
      json(payload) { this.body = payload; resolvePromise(this); },
    };
    errorHandler(err, req, res, () => resolvePromise(res));
  });
}

test("a JSON parse failure becomes 400 INVALID_INPUT", async () => {
  const res = await run({ type: "entity.parse.failed", message: "Unexpected token }" });
  assert.equal(res.statusCode, 400);
  assert.equal(res.body.code, "INVALID_INPUT");
  assert.equal(res.body.retryable, false);
  assert.deepEqual(res.body.issues, [{ path: "", message: "Body is not valid JSON" }]);
});

test("a body over the limit becomes 413 PAYLOAD_TOO_LARGE", async () => {
  const res = await run({ type: "entity.too.large", message: "request entity too large" });
  assert.equal(res.statusCode, 413);
  assert.equal(res.body.code, "PAYLOAD_TOO_LARGE");
});

test("an unsupported upload type becomes 400 INVALID_INPUT", async () => {
  const res = await run({ code: "LIMIT_UNEXPECTED_FILE", message: "Unsupported file" });
  assert.equal(res.statusCode, 400);
  assert.equal(res.body.code, "INVALID_INPUT");
  assert.deepEqual(res.body.issues, [{ path: "file", message: "Unsupported file type" }]);
});

test("FILE_NOT_FOUND remains a typed 404", async () => {
  const res = await run({ status: 404, code: "FILE_NOT_FOUND", message: "Upload missing", retryable: false });
  assert.equal(res.statusCode, 404);
  assert.deepEqual(res.body, { message: "Upload missing", code: "FILE_NOT_FOUND", retryable: false });
});

test("unsupported MIME refusals include issues", async () => {
  const res = await run({ status: 400, code: "INVALID_INPUT", message: "Unsupported file type" });
  assert.deepEqual(res.body.issues, [{ path: "file", message: "Unsupported file type" }]);
});

test("an unknown error becomes 500 INTERNAL and hides the original message", async () => {
  const res = await run(new Error("mongodb connection string leaked here"));
  assert.equal(res.statusCode, 500);
  assert.equal(res.body.code, "INTERNAL");
  assert.equal(res.body.retryable, false);
  assert.equal(JSON.stringify(res.body).includes("mongodb connection string"), false);
});

test("a typed INTERNAL error uses the generic 500 envelope", async () => {
  const res = await run({ status: 500, code: "INTERNAL", message: "Synthetic diagnostic", retryable: false });
  assert.equal(res.statusCode, 500);
  assert.deepEqual(res.body, {
    message: "Something went wrong on the server.",
    code: "INTERNAL",
    retryable: false,
  });
});

test("an error that already carries a status and code is passed through", async () => {
  const res = await run({ status: 503, code: "MODEL_UNAVAILABLE", message: "no model answered", retryable: true });
  assert.equal(res.statusCode, 503);
  assert.equal(res.body.code, "MODEL_UNAVAILABLE");
  assert.equal(res.body.retryable, true);
});

test("an error keyed like an Object.prototype member still gets the standard body", async () => {
  const res = await run({ type: "constructor", message: "weird key" });
  assert.equal(res.statusCode, 500);
  assert.equal(res.body.code, "INTERNAL");
  assert.equal(res.body.message, "Something went wrong on the server.");
});

// A rate limit carries three extra fields (spec §3.1). The chat view shows
// "wait N seconds" from resetIn, so dropping them turns a useful answer into
// a bare 429.
test("a rate limit keeps resetIn, agent and limit", async () => {
  const res = await run({
    status: 429,
    code: "RATE_LIMITED",
    message: "Rate limit reached for coding",
    retryable: true,
    resetIn: 42,
    agent: "coding",
    limit: 20,
  });
  assert.equal(res.statusCode, 429);
  assert.equal(res.body.code, "RATE_LIMITED");
  assert.equal(res.body.retryable, true);
  assert.equal(res.body.resetIn, 42);
  assert.equal(res.body.agent, "coding");
  assert.equal(res.body.limit, 20);
});
