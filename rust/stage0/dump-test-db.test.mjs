import { test } from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, rmdirSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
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

test("other Dates become ISO strings, ObjectIds in arrays are renumbered, null passes through", () => {
  const a = new Types.ObjectId();
  const b = new Types.ObjectId();
  const lines = dumpLines({
    conversations: [{ _id: a, refs: [b, a, { inner: b }], seenAt: new Date("2026-12-11T00:00:00Z"), gone: null }],
  });
  assert.deepEqual(lines, [
    'conversations\t{"_id":"id1","gone":null,"refs":["id2","id1",{"inner":"id2"}],"seenAt":"2026-12-11T00:00:00.000Z"}',
  ]);
});

test("messages.artifacts[].id is masked; other numbers are kept", () => {
  const lines = dumpLines({
    conversations: [{ _id: new Types.ObjectId(), artifacts: [{ id: 1765432100000 }] }],
    messages: [{ _id: new Types.ObjectId(), count: 3, artifacts: [{ id: 1765432100000, title: "x", size: 7 }, { id: 1765432100001 }] }],
  });
  assert.deepEqual(lines, [
    'conversations\t{"_id":"id1","artifacts":[{"id":1765432100000}]}',
    'messages\t{"_id":"id2","artifacts":[{"id":"<artifact-id>","size":7,"title":"x"},{"id":"<artifact-id>"}],"count":3}',
  ]);
});

const HOST = "cluster0.abcde.mongodb.net";
function resolver({ srv = [{ name: "shard-00-00.abcde.mongodb.net", port: 27017 }], txt = [] } = {}) {
  return { resolveSrv: async () => srv, resolveTxt: async () => txt };
}
const srvUri = (query) => `mongodb+srv://u:p@${HOST}/nexus_rust_record${query ? `?${query}` : ""}`;

test("seed list keeps only authSource, replicaSet and loadBalanced from TXT", async () => {
  const txt = [["authSource=admin&replicaSet=atlas-x"], ["loadBalanced=false&retryWrites=false&w=0"]];
  assert.equal(
    await seedListUri(srvUri(""), resolver({ txt })),
    "mongodb://u:p@shard-00-00.abcde.mongodb.net:27017/nexus_rust_record?authSource=admin&replicaSet=atlas-x&loadBalanced=false&tls=true",
  );
});

test("TXT cannot set tls, ssl or tlsInsecure", async () => {
  const txt = [["tls=false&ssl=false&tlsInsecure=true"]];
  assert.equal(
    await seedListUri(srvUri(""), resolver({ txt })),
    "mongodb://u:p@shard-00-00.abcde.mongodb.net:27017/nexus_rust_record?tls=true",
  );
});

test("the URI's own options win over TXT, and its tls setting is kept", async () => {
  const txt = [["authSource=admin"]];
  assert.equal(
    await seedListUri(srvUri("authSource=other&ssl=false"), resolver({ txt })),
    "mongodb://u:p@shard-00-00.abcde.mongodb.net:27017/nexus_rust_record?authSource=other&ssl=false",
  );
});

test("a + in the URI's query survives", async () => {
  const seed = await seedListUri(srvUri("appName=a+b&authMechanismProperties=X:1%2B2"), resolver());
  assert.ok(seed.endsWith("?appName=a+b&authMechanismProperties=X:1%2B2&tls=true"));
});

test("an SRV target outside the parent domain is rejected without naming the URI", async () => {
  const bad = resolver({ srv: [{ name: "evil.example.com", port: 27017 }] });
  await assert.rejects(seedListUri(srvUri(""), bad), (error) => {
    assert.match(error.message, /outside the MongoDB host's parent domain/);
    assert.ok(!error.message.includes(HOST) && !error.message.includes("u:p"));
    return true;
  });
  const lookalike = resolver({ srv: [{ name: "shard.evilabcde.mongodb.net", port: 27017 }] });
  await assert.rejects(seedListUri(srvUri(""), lookalike));
});

test("an empty database dumps nothing", () => {
  assert.deepEqual(dumpLines({}), []);
});

// Regression (Task 7d): through a directory junction the old string-compare
// entry-point check was false, main() never ran, and the script exited 0 in
// silence — that is how the 25 Stage 3 extras were recorded with 3-byte
// `db` effects. The script must run main() through a junction: with an
// invalid MONGO_URI in a fake NEXUS_TEST_ROOT it fails fast, prints its own
// message to stderr and exits non-zero. No database is touched.
test("invoked through a directory junction, main runs and fails loudly on a bad MONGO_URI", (t) => {
  const stage0Dir = dirname(fileURLToPath(import.meta.url));
  const tmp = mkdtempSync(join(tmpdir(), "dump-junction-"));
  const linkDir = join(tmp, "link-stage0");
  try {
    try {
      symlinkSync(stage0Dir, linkDir, "junction");
    } catch (error) {
      if (["EPERM", "EACCES", "ENOTSUP"].includes(error?.code)) {
        return t.skip(`junctions not permitted: ${error.code}`);
      }
      throw error;
    }
    const fakeRoot = join(tmp, "fake-root");
    const authDir = join(fakeRoot, "backend", "services", "auth");
    mkdirSync(authDir, { recursive: true });
    writeFileSync(join(authDir, ".env"), "MONGO_URI=not-a-mongo-uri\n");
    const viaJunction = join(linkDir, "dump-test-db.mjs");
    const result = spawnSync(process.execPath, [viaJunction], {
      encoding: "utf8",
      timeout: 30_000,
      env: { ...process.env, NEXUS_TEST_ROOT: fakeRoot },
    });
    assert.notEqual(result.status, 0, `expected non-zero exit, got ${result.status} (silent no-op?)`);
    assert.equal(result.stdout, "");
    assert.match(result.stderr, /\[dump-test-db\] failed: .*MongoDB URI/);
  } finally {
    // Remove the junction itself first; never recurse through it.
    try { rmdirSync(linkDir); } catch { /* already gone or skipped */ }
    rmSync(tmp, { recursive: true, force: true });
  }
});
