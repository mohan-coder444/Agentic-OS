import { test } from "node:test";
import assert from "node:assert/strict";
import { sanitizeProxyHeaders } from "./proxySanitize.js";

const INTERNAL = ["expect", "x-user-id", "x-from-agent", "x-role", "x-nexus-service-key"];
const SERVICE_KEY = "k".repeat(43);

test("client-supplied internal headers are stripped before the session identity is injected", () => {
  const opts = {
    headers: {
      "x-user-id": "attacker",
      "x-from-agent": "1",
      "x-role": "admin",
      "x-nexus-service-key": "attacker-key",
      expect: "100-continue",
      cookie: "sessionId=t",
      "content-type": "application/json",
    },
  };
  const result = sanitizeProxyHeaders(opts, { user: { userId: "u1" } }, INTERNAL, SERVICE_KEY);
  assert.equal(result, opts, "returns the same object so express-http-proxy can use it");
  assert.deepEqual(opts.headers, {
    cookie: "sessionId=t",
    "content-type": "application/json",
    "x-user-id": "u1",
    "x-nexus-service-key": SERVICE_KEY,
  });
});

test("a client-supplied x-user-id is removed even when there is no req.user", () => {
  const opts = { headers: { "x-user-id": "attacker", cookie: "sessionId=t" } };
  sanitizeProxyHeaders(opts, {}, INTERNAL);
  assert.deepEqual(opts.headers, { cookie: "sessionId=t" });
});

test("a client-sent service key is removed and replaced by the configured key", () => {
  const opts = { headers: { "x-nexus-service-key": "attacker", cookie: "sessionId=t" } };
  sanitizeProxyHeaders(opts, { user: { userId: "u1" } }, INTERNAL, SERVICE_KEY);
  assert.equal(opts.headers["x-nexus-service-key"], SERVICE_KEY);
  assert.notEqual(opts.headers["x-nexus-service-key"], "attacker");
});

test("with no configured key the client service key is absent (stripped, not forwarded)", () => {
  const opts = { headers: { "x-nexus-service-key": "attacker", cookie: "sessionId=t" } };
  sanitizeProxyHeaders(opts, { user: { userId: "u1" } }, INTERNAL);
  assert.deepEqual(opts.headers, { cookie: "sessionId=t", "x-user-id": "u1" });
  const opts2 = { headers: { "x-nexus-service-key": "attacker" } };
  sanitizeProxyHeaders(opts2, { user: { userId: "u1" } }, INTERNAL, "");
  assert.equal("x-nexus-service-key" in opts2.headers, false);
});

test("the configured key is set even without a session user (public routes are proxied too)", () => {
  const opts = { headers: { "x-nexus-service-key": "attacker", cookie: "sessionId=t" } };
  sanitizeProxyHeaders(opts, {}, INTERNAL, SERVICE_KEY);
  assert.deepEqual(opts.headers, { cookie: "sessionId=t", "x-nexus-service-key": SERVICE_KEY });
});

test("no srcReq leaves the headers stripped and does not throw", () => {
  const opts = { headers: { "x-user-id": "attacker", "x-from-agent": "1", "x-nexus-service-key": "attacker" } };
  sanitizeProxyHeaders(opts, undefined, INTERNAL);
  assert.deepEqual(opts.headers, {});
});

test("missing proxyReqOpts or headers does not throw", () => {
  assert.equal(sanitizeProxyHeaders(undefined, { user: { userId: "u1" } }, INTERNAL, SERVICE_KEY), undefined);
  const opts = {};
  assert.equal(sanitizeProxyHeaders(opts, { user: { userId: "u1" } }, INTERNAL, SERVICE_KEY), opts);
  assert.deepEqual(opts, {});
});
