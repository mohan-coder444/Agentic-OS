import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { createAttendanceStore } from "./project.mjs";
import { renderAttendance } from "./template.mjs";
import {
  IMAGE,
  REPORT_PREFIX,
  REQUIRED_CHECKS,
  assessRun,
  dockerArgs,
  verifyAttendance,
} from "./verify.mjs";

const hash = (value) => createHash("sha256").update(value).digest("hex");
const reportLine = (report) => `${REPORT_PREFIX}${JSON.stringify(report)}\n`;
const completeChecks = () => REQUIRED_CHECKS.map((name) => ({ name, ok: true }));
const record = (student, status) => ({ student, status });
const savedRecords = [
  record("Alex Demo", "present"),
  record("Blair Demo", "absent"),
];

test("a complete report with every check ok passes exactly once", () => {
  const result = assessRun({ exitCode: 0, stdout: reportLine({ checks: completeChecks() }) });
  assert.equal(result.status, "passed");
  assert.deepEqual(result.checks.map((check) => check.name), REQUIRED_CHECKS);
  assert.ok(result.checks.every((check) => check.ok));
});

test("a missing required check blocks an otherwise clean report", () => {
  const checks = completeChecks().filter((check) => check.name !== "absent-filter");
  const result = assessRun({ exitCode: 0, stdout: reportLine({ checks }) });
  assert.equal(result.status, "blocked");
  assert.match(result.reason, /missing checks: absent-filter/);
});

test("a duplicate check name blocks an otherwise clean report", () => {
  const checks = [...completeChecks(), { name: "saved-records", ok: true }];
  const result = assessRun({ exitCode: 0, stdout: reportLine({ checks }) });
  assert.equal(result.status, "blocked");
  assert.match(result.reason, /duplicate check saved-records/);
});

test("an unknown check name blocks the report rather than trusting it", () => {
  const checks = [...completeChecks(), { name: "totally-fine", ok: true }];
  const result = assessRun({ exitCode: 0, stdout: reportLine({ checks }) });
  assert.equal(result.status, "blocked");
  assert.match(result.reason, /unexpected check totally-fine/);
});

test("a real check failure is failed even though later checks never ran", () => {
  const checks = [
    ...completeChecks().filter((check) =>
      ["saved-records", "sandbox-network-blocked", "sign-in-required", "record-and-list"].includes(check.name)),
    { name: "absent-filter", ok: false, detail: "Absent showed every row" },
  ];
  const result = assessRun({ exitCode: 0, stdout: reportLine({ checks }) });
  assert.equal(result.status, "failed");
  assert.deepEqual(result.failed, ["absent-filter"]);
});

test("a nonzero container exit blocks a report that claims every check passed", () => {
  const stdout = reportLine({ checks: completeChecks(), status: "passed" });
  const result = assessRun({ exitCode: 1, stdout });
  assert.equal(result.status, "blocked");
  assert.match(result.reason, /container exited 1/);
});

test("malformed, missing, duplicated or unparsable report output blocks", () => {
  const clean = reportLine({ checks: completeChecks() });
  assert.equal(assessRun({ exitCode: 0, stdout: "" }).status, "blocked");
  assert.equal(assessRun({ exitCode: 0, stdout: "no report here" }).status, "blocked");
  assert.equal(assessRun({ exitCode: 0, stdout: `${REPORT_PREFIX}{not json}\n` }).status, "blocked");
  assert.equal(assessRun({ exitCode: 0, stdout: `${clean}${clean}` }).status, "blocked");
  assert.equal(assessRun({ exitCode: 0, stdout: reportLine({ checks: [] }) }).status, "blocked");
  const malformed = reportLine({ checks: completeChecks().map((check, index) =>
    index === 0 ? { name: 7, ok: "yes" } : check) });
  assert.equal(assessRun({ exitCode: 0, stdout: malformed }).status, "blocked");
  assert.equal(
    assessRun({ exitCode: 0, stdout: reportLine({ checks: completeChecks(), blocked: "browser missing" }) }).status,
    "blocked",
  );
});

test("timeout and cancellation block instead of reporting a verdict", () => {
  const stdout = reportLine({ checks: completeChecks() });
  assert.equal(assessRun({ exitCode: null, stdout, timedOut: true }).status, "blocked");
  assert.equal(assessRun({ exitCode: null, stdout, cancelled: true }).status, "blocked");
});

test("an already-aborted signal blocks before any container starts", async () => {
  const controller = new AbortController();
  controller.abort();
  const started = Date.now();
  const result = await verifyAttendance({
    source: renderAttendance(null).source,
    records: savedRecords,
    signal: controller.signal,
  });
  assert.equal(result.status, "blocked");
  assert.match(result.reason, /cancelled/);
  assert.ok(Date.now() - started < 1_000, "aborted verification must not wait on Docker");
});

test("arbitrary source and invalid records are refused before staging", async () => {
  const arbitrary = await verifyAttendance({ source: "process.exit(0)", records: savedRecords });
  assert.equal(arbitrary.status, "blocked");
  assert.match(arbitrary.reason, /source/);

  const invalid = await verifyAttendance({
    source: renderAttendance(null).source,
    records: [{ student: "Mallory", status: "present" }],
  });
  assert.equal(invalid.status, "blocked");
  assert.match(invalid.reason, /records/);
});

test("the container contract has one read-only mount, no network, no ports and hard caps", () => {
  const args = dockerArgs({ staging: "C:\\staging", name: "nexus-attendance-test" });
  const mounts = args.flatMap((arg, index) => (arg === "--mount" ? [args[index + 1]] : []));
  assert.deepEqual(mounts, ["type=bind,source=C:\\staging,target=/source,readonly"]);
  assert.equal(args[args.indexOf("--network") + 1], "none");
  assert.equal(args[args.indexOf("--memory") + 1], "1536m");
  assert.equal(args[args.indexOf("--cpus") + 1], "1");
  assert.equal(args[args.indexOf("--pids-limit") + 1], "512");
  assert.equal(args[args.indexOf("--cap-drop") + 1], "ALL");
  assert.equal(args[args.indexOf("--user") + 1], "1000:1000");
  assert.ok(args.includes("--read-only"));
  assert.ok(!args.includes("-p") && !args.includes("--publish"));
  assert.ok(!args.includes("--env-file"));
  assert.ok(!args.some((arg) => arg.includes("docker.sock")));
  assert.equal(args.at(-1), IMAGE);
});

// Opt-in Docker integration proof. Run from desktop/ with:
//   NEXUS_ATTENDANCE_DOCKER_TEST=1 node --test attendance/verify.test.mjs
const dockerTest = process.env.NEXUS_ATTENDANCE_DOCKER_TEST === "1";

test("saved records drive base, Absent and wrong-present verification without touching the host snapshot",
  { skip: !dockerTest, timeout: 600_000 }, async () => {
    const root = await mkdtemp(join(tmpdir(), "nexus-attendance-host-"));
    const owner = "verify-test-owner";
    try {
      const store = createAttendanceStore(root);
      let snapshot = await store.open(owner);
      for (const row of savedRecords) {
        snapshot = await store.save(owner, snapshot.snapshotId, row);
      }
      assert.deepEqual(snapshot.records, savedRecords);

      const activePath = join(root, "owners", hash(owner), "active.json");
      const activeBefore = await readFile(activePath);
      const recordsHash = hash(JSON.stringify(snapshot.records));

      const base = await verifyAttendance({
        source: renderAttendance(null).source,
        records: snapshot.records,
      });
      assert.equal(base.status, "failed", JSON.stringify(base, null, 2));
      assert.deepEqual(base.failed, ["absent-filter"]);

      const absent = await verifyAttendance({
        source: renderAttendance({ operation: "add-status-filter", status: "absent" }).source,
        records: snapshot.records,
      });
      assert.equal(absent.status, "passed", JSON.stringify(absent, null, 2));
      assert.deepEqual(absent.checks.map((check) => check.name).sort(), [...REQUIRED_CHECKS].sort());
      assert.ok(absent.checks.every((check) => check.ok));

      const present = await verifyAttendance({
        source: renderAttendance({ operation: "add-status-filter", status: "present" }).source,
        records: snapshot.records,
      });
      assert.equal(present.status, "failed", JSON.stringify(present, null, 2));
      assert.deepEqual(present.failed, ["absent-filter"]);

      assert.equal(hash(JSON.stringify(snapshot.records)), recordsHash, "caller records were mutated");
      assert.deepEqual(await readFile(activePath), activeBefore, "host snapshot bytes changed");
      const reopened = await store.open(owner);
      assert.equal(hash(JSON.stringify(reopened.records)), recordsHash, "host records changed after verification");
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });
