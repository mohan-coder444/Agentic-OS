import { test } from "node:test";
import assert from "node:assert/strict";
import redis from "../../../shared/redis/redis.js";
import { addMessage, getMemory, setMemory } from "./memory.js";

function fakeCache(t, entries = []) {
  const cache = new Map(entries);
  const reads = t.mock.method(redis, "getSession", async (key) => cache.get(key) ?? null);
  const writes = t.mock.method(redis, "setSession", async (key, value) => {
    cache.set(key, structuredClone(value));
  });
  return { reads, writes, cache };
}

test("unknown-provenance legacy cache is not read or copied", async (t) => {
  const legacyKey = "conversation:conversation-1";
  const { reads, writes } = fakeCache(t, [
    [legacyKey, [{ role: "assistant", content: "legacy entry" }]],
  ]);
  assert.equal(await getMemory("conversation-1", "owner-1"), null);
  assert.equal(reads.mock.calls.some(({ arguments: [key] }) => key === legacyKey), false);
  assert.equal(writes.mock.callCount(), 0);
});

test("owner-specific caches retain independent, capped histories", async (t) => {
  const { cache } = fakeCache(t);
  const first = Array.from({ length: 25 }, (_, i) => ({ role: "user", content: `note ${i}` }));
  const second = [{ role: "user", content: "other notes" }];
  await setMemory("conversation-1", "owner-1", first);
  await setMemory("conversation-1", "owner-2", second);

  assert.deepEqual(await getMemory("conversation-1", "owner-1"), first.slice(5));
  assert.deepEqual(await getMemory("conversation-1", "owner-2"), second);
  const [firstKey] = cache.keys();
  cache.set(firstKey, JSON.stringify(first));
  assert.deepEqual(await getMemory("conversation-1", "owner-1"), first.slice(5));

  await addMessage("conversation-1", "owner-1", "assistant", "new reply", []);
  assert.deepEqual(await getMemory("conversation-1", "owner-1"), [
    ...first.slice(6),
    { role: "assistant", content: "new reply" },
  ]);
  assert.deepEqual(await getMemory("conversation-1", "owner-2"), second);
});

test("memory skips the cache without authenticated owner scope", async (t) => {
  const { reads, writes } = fakeCache(t);
  assert.equal(await getMemory("conversation-1"), null);
  await setMemory("conversation-1", undefined, []);
  await addMessage("conversation-1", undefined, "user", "note", []);
  assert.equal(reads.mock.callCount(), 0);
  assert.equal(writes.mock.callCount(), 0);
});
