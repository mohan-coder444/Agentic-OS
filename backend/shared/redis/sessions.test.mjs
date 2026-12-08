import { test } from "node:test";
import assert from "node:assert/strict";
import { createSessionStore, SESSION_TTL_SECONDS } from "./sessions.js";

function fakeClient() {
  const data = new Map();
  const ttls = new Map();
  return {
    data,
    ttls,
    async set(key, value, mode, ttl) {
      data.set(key, value);
      ttls.set(key, { mode, ttl });
      return "OK";
    },
    async get(key) {
      return data.has(key) ? data.get(key) : null;
    },
    async del(key) {
      return data.delete(key) ? 1 : 0;
    },
  };
}

test("create writes session:<sid> with the user and a 7-day TTL", async () => {
  const client = fakeClient();
  const store = createSessionStore(client);
  const sid = await store.create("user-1");
  assert.match(sid, /^[0-9a-f-]{36}$/);
  const raw = client.data.get(`session:${sid}`);
  assert.equal(JSON.parse(raw).userId, "user-1");
  assert.deepEqual(client.ttls.get(`session:${sid}`), { mode: "EX", ttl: SESSION_TTL_SECONDS });
  assert.equal(SESSION_TTL_SECONDS, 604800);
});

test("create refuses a missing userId", async () => {
  const store = createSessionStore(fakeClient());
  await assert.rejects(() => store.create(""), /userId/);
});

test("get returns the record, or null for an unknown or empty sid", async () => {
  const store = createSessionStore(fakeClient());
  const sid = await store.create("user-2");
  assert.equal((await store.get(sid)).userId, "user-2");
  assert.equal(await store.get("no-such-sid"), null);
  assert.equal(await store.get(""), null);
});

test("remove deletes the session", async () => {
  const store = createSessionStore(fakeClient());
  const sid = await store.create("user-3");
  assert.equal(await store.remove(sid), 1);
  assert.equal(await store.get(sid), null);
});

test("store errors propagate instead of falling back", async () => {
  const broken = { set: async () => { throw new Error("redis down"); }, get: async () => { throw new Error("redis down"); }, del: async () => 0 };
  const store = createSessionStore(broken);
  await assert.rejects(() => store.create("u"), /redis down/);
  await assert.rejects(() => store.get("sid"), /redis down/);
});
