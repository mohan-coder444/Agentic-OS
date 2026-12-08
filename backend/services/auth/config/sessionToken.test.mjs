import { test } from "node:test";
import assert from "node:assert/strict";
import jwt from "jsonwebtoken";
import { issueSessionToken, endSession } from "./sessionToken.js";

const SECRET = "test-secret";
const user = { _id: { toString: () => "user-1" }, name: "Test", email: "t@example.com", avatar: "" };

function fakeStore() {
  const sessions = new Map();
  return {
    sessions,
    async create(userId) { const sid = `sid-${sessions.size + 1}`; sessions.set(sid, { userId }); return sid; },
    async get(sid) { return sessions.get(sid) || null; },
    async remove(sid) { return sessions.delete(sid) ? 1 : 0; },
  };
}

test("issueSessionToken records a session and puts its sid in the token", async () => {
  const store = fakeStore();
  const token = await issueSessionToken({ user, store, secret: SECRET });
  const payload = jwt.verify(token, SECRET);
  assert.equal(payload.userId, "user-1");
  assert.equal(payload.email, "t@example.com");
  assert.ok(payload.sid);
  assert.equal((await store.get(payload.sid)).userId, "user-1");
});

test("issueSessionToken fails when the store fails, so no token is issued", async () => {
  const store = { async create() { throw new Error("redis down"); } };
  await assert.rejects(() => issueSessionToken({ user, store, secret: SECRET }), /redis down/);
});

test("endSession removes the session named by a valid token", async () => {
  const store = fakeStore();
  const token = await issueSessionToken({ user, store, secret: SECRET });
  assert.equal(await endSession({ token, store, secret: SECRET }), true);
  assert.equal(store.sessions.size, 0);
});

test("endSession still works for an expired token", async () => {
  const store = fakeStore();
  const sid = await store.create("user-1");
  const expired = jwt.sign({ userId: "user-1", sid, exp: Math.floor(Date.now() / 1000) - 60 }, SECRET);
  assert.equal(await endSession({ token: expired, store, secret: SECRET }), true);
  assert.equal(store.sessions.size, 0);
});

test("endSession ignores a forged token and leaves the session alone", async () => {
  const store = fakeStore();
  const sid = await store.create("victim");
  const forged = jwt.sign({ userId: "attacker", sid }, "wrong-secret");
  assert.equal(await endSession({ token: forged, store, secret: SECRET }), false);
  assert.equal(store.sessions.size, 1);
});

test("endSession with no token or no sid does nothing", async () => {
  const store = fakeStore();
  assert.equal(await endSession({ token: undefined, store, secret: SECRET }), false);
  const noSid = jwt.sign({ userId: "user-1" }, SECRET);
  assert.equal(await endSession({ token: noSid, store, secret: SECRET }), false);
});
