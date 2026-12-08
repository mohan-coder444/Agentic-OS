import { test } from "node:test";
import assert from "node:assert/strict";
import jwt from "jsonwebtoken";
import { createRequireSession } from "./requireSession.js";

const SECRET = "test-secret";

function storeWith(sessions) {
  return { async get(sid) { return sessions[sid] || null; } };
}

function run(middleware, { method = "GET", path = "/chat/conversations", cookie } = {}) {
  return new Promise((resolve) => {
    const req = { method, path, cookies: cookie ? { sessionId: cookie } : {} };
    const res = {
      statusCode: 200,
      status(code) { this.statusCode = code; return this; },
      json(body) { resolve({ req, status: this.statusCode, body, nextCalled: false }); return this; },
    };
    middleware(req, res, () => resolve({ req, status: 200, body: null, nextCalled: true }));
  });
}

const make = (sessions = {}, getStore) =>
  createRequireSession({ getStore: getStore || (async () => storeWith(sessions)), secret: SECRET });
const tokenFor = (claims, secret = SECRET) => jwt.sign(claims, secret, { expiresIn: 60 });

test("public routes pass without a cookie", async () => {
  const mw = make();
  for (const [method, path] of [["GET", "/api"], ["POST", "/auth/google"], ["POST", "/auth/logout"], ["GET", "/cookbook/api"]]) {
    assert.equal((await run(mw, { method, path })).nextCalled, true, `${method} ${path}`);
  }
});

test("look-alikes of public routes are not public", async () => {
  const mw = make();
  for (const [method, path] of [["POST", "/auth/googlex"], ["GET", "/auth/google"], ["GET", "/api/"], ["GET", "/cookbook/models"]]) {
    assert.equal((await run(mw, { method, path })).status, 401, `${method} ${path}`);
  }
});

test("OPTIONS always passes", async () => {
  assert.equal((await run(make(), { method: "OPTIONS", path: "/cookbook/models" })).nextCalled, true);
});

test("missing cookie, bad signature, expired token, missing sid are 401", async () => {
  const mw = make({ s1: { userId: "u1" } });
  assert.equal((await run(mw)).status, 401);
  assert.equal((await run(mw, { cookie: tokenFor({ userId: "u1", sid: "s1" }, "wrong") })).status, 401);
  const expired = jwt.sign({ userId: "u1", sid: "s1", exp: Math.floor(Date.now() / 1000) - 10 }, SECRET);
  assert.equal((await run(mw, { cookie: expired })).status, 401);
  assert.equal((await run(mw, { cookie: tokenFor({ userId: "u1" }) })).status, 401);
});

test("a session that is gone, or belongs to someone else, is 401", async () => {
  const mw = make({ s1: { userId: "someone-else" } });
  assert.equal((await run(mw, { cookie: tokenFor({ userId: "u1", sid: "missing" }) })).status, 401);
  assert.equal((await run(mw, { cookie: tokenFor({ userId: "u1", sid: "s1" }) })).status, 401);
});

test("a valid session passes and sets req.user", async () => {
  const result = await run(make({ s1: { userId: "u1" } }), { cookie: tokenFor({ userId: "u1", sid: "s1" }) });
  assert.equal(result.nextCalled, true);
  assert.deepEqual(result.req.user, { userId: "u1" });
});

test("a token signed with another algorithm is 401", async () => {
  const mw = make({ s1: { userId: "u1" } });
  const hs512 = jwt.sign({ userId: "u1", sid: "s1" }, SECRET, { algorithm: "HS512", expiresIn: 60 });
  assert.equal((await run(mw, { cookie: hs512 })).status, 401);
});

test("a store failure is 503, never a pass", async () => {
  const mw = make({}, async () => ({ async get() { throw new Error("redis down"); } }));
  const result = await run(mw, { cookie: tokenFor({ userId: "u1", sid: "s1" }) });
  assert.equal(result.status, 503);
  assert.deepEqual(result.body, { message: "Session store unavailable", code: "SERVICE_UNAVAILABLE", retryable: true });
});

test("a store that cannot even be created is 503, never a pass", async () => {
  const mw = make({}, async () => { throw new Error("REDIS_URL is not set: sessions need Redis"); });
  const result = await run(mw, { cookie: tokenFor({ userId: "u1", sid: "s1" }) });
  assert.equal(result.status, 503);
  assert.deepEqual(result.body, { message: "Session store unavailable", code: "SERVICE_UNAVAILABLE", retryable: true });
});

test("the 401 body includes the non-retryable authentication code", async () => {
  assert.deepEqual((await run(make())).body, { message: "Not authenticated", code: "NOT_AUTHENTICATED", retryable: false });
});

test("creating the middleware without a secret throws", () => {
  assert.throws(() => createRequireSession({ getStore: async () => storeWith({}), secret: "" }), /JWT_SECRET/);
});
