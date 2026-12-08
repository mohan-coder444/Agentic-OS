import { test, beforeEach } from "node:test";
import assert from "node:assert/strict";
import { addDocuments, similaritySearch, listDocs, __setVectorBackendForTest } from "./vectorStore.js";

let calls;
function fakeCollection() {
  return {
    async add(args) { calls.add.push(args); },
    async query(args) { calls.query.push(args); return { documents: [["doc-a", "doc-b"]] }; },
    async get(args) { calls.get.push(args); return { ids: ["x", "y", "z"] }; },
  };
}

beforeEach(() => {
  calls = { add: [], query: [], get: [] };
  __setVectorBackendForTest({ collection: fakeCollection(), embed: async (texts) => texts.map(() => [0.1, 0.2]) });
});

test("addDocuments refuses a missing owner", async () => {
  await assert.rejects(() => addDocuments([{ content: "hello" }], undefined), /userId/);
  assert.equal(calls.add.length, 0);
});

test("addDocuments writes the owner last, overriding client metadata", async () => {
  await addDocuments([{ content: "hello", metadata: { userId: "attacker", source: "x.pdf" } }], "owner-1");
  const meta = calls.add[0].metadatas[0];
  assert.equal(meta.userId, "owner-1");
  assert.equal(meta.source, "x.pdf");
});

test("addDocuments gives every chunk a unique UUID id", async () => {
  await addDocuments([{ content: "a" }, { content: "b" }], "owner-1");
  const ids = calls.add[0].ids;
  assert.equal(new Set(ids).size, 2);
  for (const id of ids) assert.match(id, /^[0-9a-f-]{36}$/);
});

test("similaritySearch filters by the owner", async () => {
  const text = await similaritySearch("question", 4, "owner-1");
  assert.deepEqual(calls.query[0].where, { userId: "owner-1" });
  assert.equal(calls.query[0].nResults, 4);
  assert.equal(text, "doc-a\n---\ndoc-b");
});

test("similaritySearch without an owner returns nothing and never queries", async () => {
  assert.equal(await similaritySearch("question", 3, undefined), "");
  assert.equal(calls.query.length, 0);
});

test("listDocs counts only the owner's documents", async () => {
  assert.deepEqual(await listDocs("owner-1"), { count: 3 });
  assert.deepEqual(calls.get[0].where, { userId: "owner-1" });
  assert.deepEqual(await listDocs(undefined), { count: 0 });
});
