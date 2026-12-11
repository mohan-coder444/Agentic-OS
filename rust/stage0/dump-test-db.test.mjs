import { test } from "node:test";
import assert from "node:assert/strict";
import { dumpLines, seedListUri } from "./dump-test-db.mjs";
import { loadMongoose } from "./sessions.mjs";

const { Types } = loadMongoose();

test("ids are numbered by first appearance across collections, dates hidden, keys sorted", () => {
  const conv = new Types.ObjectId();
  const msg = new Types.ObjectId();
  const lines = dumpLines({
    conversations: [{ title: "t", _id: conv, userId: "record-a", createdAt: new Date(), updatedAt: new Date() }],
    messages: [{ _id: msg, conversationId: conv, meta: { ref: conv.toHexString(), updatedAt: "x" } }],
  });
  assert.deepEqual(lines, [
    'conversations\t{"_id":"id1","createdAt":"<date>","title":"t","updatedAt":"<date>","userId":"record-a"}',
    'messages\t{"_id":"id2","conversationId":"id1","meta":{"ref":"id1","updatedAt":"<date>"}}',
  ]);
});

test("a plain mongodb:// URI is used unchanged", async () => {
  const uri = "mongodb://h1:27017,h2:27017/nexus_rust_record?replicaSet=rs0";
  assert.equal(await seedListUri(uri), uri);
});

test("an empty database dumps nothing", () => {
  assert.deepEqual(dumpLines({}), []);
});
