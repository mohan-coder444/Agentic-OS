import { test } from "node:test";
import assert from "node:assert/strict";
import { errorBody, fail } from "./errors.mjs";

test("extras cannot override the public code or retry contract", () => {
  assert.deepEqual(errorBody("NOT_AUTHENTICATED", undefined, { code: "INTERNAL", retryable: true }), {
    message: "Not authenticated", code: "NOT_AUTHENTICATED", retryable: false,
  });
  assert.throws(() => errorBody("constructor"), /unknown error code/);
});

test("fail emits the status belonging to the supplied code", () => {
  const res = {
    status(status) { this.statusCode = status; return this; },
    json(body) { this.body = body; return this; },
  };
  fail(res, "SERVICE_UNAVAILABLE", "Session store unavailable");
  assert.equal(res.statusCode, 503);
  assert.equal(res.body.retryable, true);
});
