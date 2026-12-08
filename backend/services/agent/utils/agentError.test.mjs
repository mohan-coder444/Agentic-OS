import { test } from "node:test";
import assert from "node:assert/strict";
import { AgentError } from "./agentError.js";

test("each code carries its own status and retryable flag", () => {
  const cases = [
    ["MODEL_UNAVAILABLE", 503, true],
    ["LOCAL_MODEL_NOT_RUNNING", 503, false],
    ["FILE_NOT_FOUND", 404, false],
    ["VECTOR_UNAVAILABLE", 503, true],
    ["INVALID_INPUT", 400, false],
    ["FORBIDDEN", 403, false],
  ];
  for (const [code, status, retryable] of cases) {
    const err = new AgentError(code, "boom");
    assert.equal(err.code, code);
    assert.equal(err.status, status);
    assert.equal(err.retryable, retryable);
    assert.ok(err instanceof Error);
    assert.equal(err.message, "boom");
  }
});

test("an unknown code falls back to a 500", () => {
  const err = new AgentError("NOT_A_CODE", "boom");
  assert.equal(err.status, 500);
  assert.equal(err.retryable, false);
});
