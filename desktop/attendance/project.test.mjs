import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtemp, readFile, readdir, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { createAttendanceStore } from "./project.mjs";
import { BASE_REVISION_ID, renderAttendance } from "./template.mjs";

const ACCEPTED_ABSENT =
  "03d1efa8f79934a54bd9877283754febb232ff0e8d0084bd376102fc518a608c";

const hash = (value) => createHash("sha256").update(value).digest("hex");
const record = (student, status) => ({ student, status });

async function root() {
  return mkdtemp(join(tmpdir(), "nexus-attendance-"));
}

async function ownerDirectory(base, owner) {
  const owners = await readdir(join(base, "owners"));
  const directory = join(base, "owners", hash(owner));
  assert.equal(owners.includes(hash(owner)), true);
  return directory;
}

async function seeded() {
  const base = await root();
  const store = createAttendanceStore(base);
  await store.open("owner-a");
  await store.open("owner-b");
  const a = await store.save("owner-a", (await store.open("owner-a")).snapshotId, record("Alex Demo", "present"));
  const b = await store.save("owner-a", a.snapshotId, record("Blair Demo", "absent"));
  return { base, store, a, b };
}

test("saved rows reopen only for their authenticated owner", async () => {
  const { base, b } = await seeded();
  assert.equal(b.records.length, 2);
  const reopened = createAttendanceStore(base);
  const a = await reopened.open("owner-a");
  assert.deepEqual(a.records.map(({ student, status }) => [student, status]), [
    ["Alex Demo", "present"],
    ["Blair Demo", "absent"],
  ]);
  assert.equal(a.revisionId, BASE_REVISION_ID);
  const other = await reopened.open("owner-b");
  assert.deepEqual(other.records, []);
  assert.notEqual(other.snapshotId, a.snapshotId);
  const serialized = JSON.stringify(a);
  assert.equal(serialized.includes(base), false);
  assert.equal(serialized.includes("owner-a"), false);
});

test("a competing save wins over a promotion holding the old snapshot", async () => {
  const { store } = await seeded();
  const before = await store.open("owner-a");
  const candidate = renderAttendance({ operation: "add-status-filter", status: "absent" });
  const competing = await store.save("owner-a", before.snapshotId, record("Alex Demo", "absent"));
  await assert.rejects(
    store.promote("owner-a", before.snapshotId, candidate, () => true),
    { code: "stale-snapshot" },
  );
  const active = await store.open("owner-a");
  assert.equal(active.revisionId, BASE_REVISION_ID);
  assert.equal(active.snapshotId, competing.snapshotId);
  assert.deepEqual(active.records.map(({ student, status }) => [student, status]), [
    ["Alex Demo", "absent"],
    ["Blair Demo", "absent"],
  ]);
});

test("a session that stopped being current retains the active snapshot", async () => {
  const { store } = await seeded();
  const before = await store.open("owner-a");
  const candidate = renderAttendance({ operation: "add-status-filter", status: "absent" });
  await assert.rejects(
    store.promote("owner-a", before.snapshotId, candidate, () => false),
    { code: "not-authenticated" },
  );
  const active = await store.open("owner-a");
  assert.equal(active.snapshotId, before.snapshotId);
  assert.equal(active.revisionId, BASE_REVISION_ID);
});

test("an unverified revision cannot replace the active source", async () => {
  const { store } = await seeded();
  const before = await store.open("owner-a");
  const forged = { source: "export default 1;\n", revisionId: hash("something else") };
  await assert.rejects(store.promote("owner-a", before.snapshotId, forged, () => true), {
    code: "unsupported-input",
  });
  const active = await store.open("owner-a");
  assert.equal(active.snapshotId, before.snapshotId);
  assert.equal(active.source, before.source);
});

test("a verified change advances exactly once and persists its bytes", async () => {
  const { base, store } = await seeded();
  const before = await store.open("owner-a");
  const candidate = renderAttendance({ operation: "add-status-filter", status: "absent" });
  const advanced = await store.promote("owner-a", before.snapshotId, candidate, () => true);
  assert.equal(advanced.revisionId, candidate.revisionId);
  assert.equal(hash(candidate.source), ACCEPTED_ABSENT);
  assert.notEqual(advanced.snapshotId, before.snapshotId);
  assert.deepEqual(advanced.records, before.records);
  await assert.rejects(
    store.promote("owner-a", before.snapshotId, candidate, () => true),
    { code: "stale-snapshot" },
  );
  const reopened = await createAttendanceStore(base).open("owner-a");
  assert.equal(reopened.revisionId, candidate.revisionId);
  assert.equal(reopened.source, candidate.source);
});

test("records are validated strictly and a refused save changes nothing", async () => {
  const { store } = await seeded();
  const before = await store.open("owner-a");
  for (const invalid of [
    record("Casey Demo", "present"),
    record("Alex Demo", "late"),
    { ...record("Alex Demo", "present"), owner: "owner-b" },
    { student: "Alex Demo" },
  ]) {
    await assert.rejects(store.save("owner-a", before.snapshotId, invalid), {
      code: "unsupported-input",
    });
  }
  await assert.rejects(store.save("", before.snapshotId, record("Alex Demo", "present")), {
    code: "unsupported-input",
  });
  const active = await store.open("owner-a");
  assert.equal(active.snapshotId, before.snapshotId);
  assert.deepEqual(active.records, before.records);
});

test("a corrupt active snapshot fails closed", async () => {
  const { base, store } = await seeded();
  const directory = await ownerDirectory(base, "owner-a");
  const file = join(directory, "active.json");
  await writeFile(file, JSON.stringify({ snapshotId: "snap-x", revisionId: "base" }));
  assert.equal(JSON.parse(await readFile(file, "utf8")).snapshotId, "snap-x");
  await assert.rejects(createAttendanceStore(base).open("owner-a"), { code: "store-corrupt" });
  await assert.rejects(store.open("owner-a"), { code: "store-corrupt" });
});

test("the base is the reviewed source and filtering changes only the GET handler", () => {
  const base = renderAttendance(null);
  assert.equal(base.revisionId, BASE_REVISION_ID);
  assert.equal(hash(base.source), "d2adfe2530993e02827655b528226ca2c21e0302eba920cb3fe4fc55797c375a");
  const absent = renderAttendance({ operation: "add-status-filter", status: "absent" });
  const present = renderAttendance({ operation: "add-status-filter", status: "present" });
  assert.notEqual(absent.source, present.source);
  const start = base.source.indexOf('    if (request.method === "GET") {');
  const end = base.source.indexOf("    const fields = await form(request);", start);
  assert.equal(absent.source.slice(0, start), base.source.slice(0, start));
  assert.equal(absent.source.endsWith(base.source.slice(end)), true);
  assert.equal(present.source.endsWith(base.source.slice(end)), true);
  assert.match(absent.source.slice(start, end), /const filterStatus = "absent";/);
  assert.match(present.source.slice(start, end), /const filterStatus = "present";/);
});

test("operations are restricted to the reviewed schema", () => {
  for (const invalid of [
    undefined,
    {},
    { operation: "add-status-filter" },
    { operation: "add-status-filter", status: "late" },
    { operation: "rewrite-handler", status: "absent" },
    { operation: "add-status-filter", status: "absent", code: "x" },
        { operation: "add-status-filter", status: "absent", source: "x" },
  ]) {
    assert.throws(() => renderAttendance(invalid), (error) => error.code === "unsupported-input");
  }
});
