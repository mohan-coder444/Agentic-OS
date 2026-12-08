import { test } from "node:test";
import assert from "node:assert/strict";
import { sanitizeProxyHeaders } from "./proxySanitize.js";

const INTERNAL = ["expect", "x-user-id", "x-from-agent", "x-role"];

test("client-supplied internal headers are stripped before the session identity is injected", () => {
  const opts = {
    headers: {
      "x-user-id": "attacker",
      "x-from-agent": "1",
      "x-role": "admin",
      expect: "100-continue",
      cookie: "sessionId=t",
      "content-type": "application/json",
    },
  };
  const result = sanitizeProxyHeaders(opts, { user: { userId: "u1" } }, INTERNAL);
  assert.equal(result, opts, "returns the same object so express-http-proxy can use it");
  assert.deepEqual(opts.headers, {
    cookie: "sessionId=t",
    "content-type": "application/json",
    "x-user-id": "u1",
  });
});

test("a client-supplied x-user-id is removed even when there is no req.user", () => {
  const opts = { headers: { "x-user-id": "attacker", cookie: "sessionId=t" } };
  sanitizeProxyHeaders(opts, {}, INTERNAL);
  assert.deepEqual(opts.headers, { cookie: "sessionId=t" });
});

test("no srcReq leaves the headers stripped and does not throw", () => {
  const opts = { headers: { "x-user-id": "attacker", "x-from-agent": "1" } };
  sanitizeProxyHeaders(opts, undefined, INTERNAL);
  assert.deepEqual(opts.headers, {});
});

test("missing proxyReqOpts or headers does not throw", () => {
  assert.equal(sanitizeProxyHeaders(undefined, { user: { userId: "u1" } }, INTERNAL), undefined);
  const opts = {};
  assert.equal(sanitizeProxyHeaders(opts, { user: { userId: "u1" } }, INTERNAL), opts);
  assert.deepEqual(opts, {});
});
