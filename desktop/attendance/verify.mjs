// Trusted attendance verification.
//
// The caller supplies only the rendered attendance server and the saved
// snapshot records. The image, isolation flags, staging layout, timeout and
// report contract are fixed here; nothing about the run is caller-controlled.
// A run is `passed` only when a complete, clean report arrives from a container
// that exited zero. Missing, duplicated or malformed evidence is `blocked`, a
// reported check failure is `failed`.

import { execFile, spawn } from "node:child_process";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import { renderAttendance } from "./template.mjs";

export const IMAGE = "nexus-attendance-runner:desktop-v1";
export const REPORT_PREFIX = "NEXUS_REPORT ";
export const REQUIRED_CHECKS = Object.freeze([
  "saved-records",
  "sandbox-network-blocked",
  "sandbox-source-read-only",
  "sandbox-no-host-env",
  "sign-in-required",
  "record-and-list",
  "restart-persistence",
  "absent-filter",
  "owner-isolation",
  "owner-unaffected",
  "no-external-requests",
  "checks-completed",
]);

const STUDENTS = ["Alex Demo", "Blair Demo"];
const STATUSES = ["present", "absent"];
const MAX_SOURCE_BYTES = 256 * 1024;
const MAX_RECORDS = 100;
const SEED_ACCOUNT = "room-north";
const DEFAULT_TIMEOUT_MS = 120_000;
const execFileAsync = promisify(execFile);

function blocked(reason, checks = []) {
  return { status: "blocked", reason, checks };
}

let trustedSources;
function trustedSourceSet() {
  trustedSources ??= new Set([
    renderAttendance(null).source,
    renderAttendance({ operation: "add-status-filter", status: "absent" }).source,
    renderAttendance({ operation: "add-status-filter", status: "present" }).source,
  ]);
  return trustedSources;
}

function isTrustedSource(source) {
  return typeof source === "string"
    && source.length > 0
    && Buffer.byteLength(source, "utf8") <= MAX_SOURCE_BYTES
    && trustedSourceSet().has(source);
}

function validatedRecords(records) {
  if (!Array.isArray(records) || records.length > MAX_RECORDS) return null;
  const copies = [];
  for (const record of records) {
    if (record === null || typeof record !== "object" || Array.isArray(record)
        || Object.keys(record).length !== 2
        || !Object.hasOwn(record, "student") || !Object.hasOwn(record, "status")
        || !STUDENTS.includes(record.student) || !STATUSES.includes(record.status)) {
      return null;
    }
    copies.push({ student: record.student, status: record.status });
  }
  return copies;
}

// Parse the one report line the container is allowed to emit. The container's
// own status field is never trusted: the host recomputes the verdict from the
// named checks and the exit code.
export function parseReport(stdout) {
  const lines = String(stdout ?? "")
    .split(/\r?\n/)
    .filter((line) => line.startsWith(REPORT_PREFIX));
  if (lines.length !== 1) {
    return blocked(`expected exactly one report line, saw ${lines.length}`);
  }
  let report;
  try {
    report = JSON.parse(lines[0].slice(REPORT_PREFIX.length));
  } catch {
    return blocked("report line is not valid JSON");
  }
  if (report === null || typeof report !== "object" || Array.isArray(report)
      || !Array.isArray(report.checks) || report.checks.length === 0) {
    return blocked("report has no checks");
  }
  const checks = [];
  const seen = new Set();
  for (const check of report.checks) {
    if (check === null || typeof check !== "object" || Array.isArray(check)
        || typeof check.name !== "string" || typeof check.ok !== "boolean") {
      return blocked("report contains a malformed check", checks);
    }
    if (!REQUIRED_CHECKS.includes(check.name)) {
      return blocked(`unexpected check ${check.name}`, checks);
    }
    if (seen.has(check.name)) {
      return blocked(`duplicate check ${check.name}`, checks);
    }
    seen.add(check.name);
    checks.push({
      name: check.name,
      ok: check.ok,
      ...(typeof check.detail === "string" && check.detail
        ? { detail: check.detail.slice(0, 300) }
        : {}),
    });
  }
  if (typeof report.blocked === "string" && report.blocked) {
    return blocked(report.blocked.slice(0, 300), checks);
  }
  const failed = checks.filter((check) => !check.ok).map((check) => check.name);
  if (failed.length > 0) return { status: "failed", failed, checks };
  const missing = REQUIRED_CHECKS.filter((name) => !seen.has(name));
  if (missing.length > 0) {
    return blocked(`missing checks: ${missing.join(",")}`, checks);
  }
  return { status: "passed", checks };
}

export function assessRun({ exitCode, stdout, cancelled = false, timedOut = false }) {
  if (cancelled) return blocked("verification cancelled");
  if (timedOut) return blocked("verification timed out");
  if (exitCode !== 0) return blocked(`container exited ${exitCode ?? "without a status"}`);
  return parseReport(stdout);
}

export function dockerArgs({ staging, name }) {
  return [
    "run", "--rm", "--init",
    "--name", name,
    "--network", "none",
    "--read-only",
    "--tmpfs", "/tmp:size=384m,mode=1777",
    "--tmpfs", "/data:size=32m,mode=1777",
    "--shm-size", "256m",
    "--cap-drop", "ALL",
    "--security-opt", "no-new-privileges",
    "--user", "1000:1000",
    "--memory", "1536m",
    "--cpus", "1",
    "--pids-limit", "512",
    "--ulimit", "nofile=1024:1024",
    "--mount", `type=bind,source=${staging},target=/source,readonly`,
    "--env", "PORT=3000",
    "--env", "DATA_DIR=/data",
    "--env", "HOME=/tmp",
    "--env", "NODE_ENV=production",
    "--env", "TZ=UTC",
    "--stop-timeout", "1",
    IMAGE,
  ];
}

function seedFile(records) {
  return JSON.stringify(records.map(({ student, status }) => ({
    owner: SEED_ACCOUNT,
    student,
    status,
  })));
}

// Verify one trusted revision against the host's saved records. Staging holds
// only the rendered server and the seed snapshot; the container gets it
// read-only and copies the seed into tmpfs before the browser runs.
export async function verifyAttendance({ source, records, signal } = {}) {
  const started = Date.now();
  if (signal?.aborted) return blocked("verification cancelled");
  if (!isTrustedSource(source)) return blocked("untrusted attendance source");
  const seedRecords = validatedRecords(records);
  if (!seedRecords) return blocked("invalid attendance records");

  const staging = await mkdtemp(join(tmpdir(), "nexus-attendance-verify-"));
  const name = `nexus-attendance-${process.pid}-${Date.now()}`;
  let child = null;
  let timer = null;
  let cancelled = false;
  let timedOut = false;
  let termination = null;

  const terminate = () => {
    if (!child) return;
    if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
    termination ??= execFileAsync("docker", ["kill", name], { timeout: 10_000, windowsHide: true })
      .then(() => {}, () => {});
  };
  const onAbort = () => {
    cancelled = true;
    terminate();
  };

  signal?.addEventListener("abort", onAbort, { once: true });
  try {
    await writeFile(join(staging, "server.mjs"), source, { encoding: "utf8", flag: "wx", mode: 0o600 });
    await writeFile(join(staging, "seed-records.json"), seedFile(seedRecords), {
      encoding: "utf8", flag: "wx", mode: 0o600,
    });

    let result;
    if (!cancelled) {
      child = spawn("docker", dockerArgs({ staging, name }), {
        stdio: ["ignore", "pipe", "pipe"], windowsHide: true,
      });
      // An abort that landed between the cancelled check and the spawn must
      // still stop the container instead of waiting for the timeout.
      if (cancelled) terminate();
      let stdout = "";
      child.stdout?.setEncoding("utf8");
      child.stderr?.setEncoding("utf8");
      child.stdout?.on("data", (chunk) => { stdout = (stdout + chunk).slice(-40_000); });

      timer = setTimeout(() => {
        timedOut = true;
        terminate();
      }, DEFAULT_TIMEOUT_MS);

      const exit = await new Promise((settle) => {
        child.once("error", (error) => settle({ error }));
        child.once("close", (code) => settle({ code }));
      });

      result = exit.error
        ? blocked("docker could not start")
        : assessRun({ exitCode: exit.code, stdout, cancelled, timedOut });
    } else {
      result = blocked("verification cancelled");
    }
    result.durationMs = Date.now() - started;
    return result;
  } finally {
    if (timer) clearTimeout(timer);
    signal?.removeEventListener("abort", onAbort);
    await termination;
    await rm(staging, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  }
}
