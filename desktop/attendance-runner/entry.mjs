// Container entry for one bounded attendance verification run.
//
// Runs unprivileged, without network, with a read-only source mount. It copies
// the staged seed snapshot from the read-only mount into the data tmpfs before
// starting the app, starts the candidate, runs the fixed checks, and prints
// exactly one report line. Everything the candidate could reach is
// container-owned.

import { spawn } from "node:child_process";
import { constants as fsConstants } from "node:fs";
import { access, copyFile, readFile, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { once } from "node:events";
import { runAttendanceChecks } from "./attendance.mjs";

const REPORT_PREFIX = "NEXUS_REPORT ";
const SOURCE = "/source";
const SEED_PATH = "/source/seed-records.json";
const DATA_DIR = "/data";
const RECORDS_PATH = "/data/records.json";
const SEED_ACCOUNT = "room-north";
const STATUSES = ["present", "absent"];
const MAX_SEED_RECORDS = 100;
const PORT = 3000;
const ORIGIN = `http://127.0.0.1:${PORT}`;
const READY_TIMEOUT_MS = 10_000;
const CHECK_TIMEOUT_MS = 5_000;
const HARD_LIMIT_MS = 90_000;

const started = Date.now();
const checks = [];
let child = null;
let closed = null;
let blocked = null;

function record(name, ok, detail) {
  checks.push({ name, ok, detail: detail === undefined ? undefined : String(detail).slice(0, 300) });
}

function finish() {
  const report = {
    status: blocked ? "blocked" : checks.every((check) => check.ok) ? "passed" : "failed",
    blocked: blocked ?? undefined,
    durationMs: Date.now() - started,
    checks,
  };
  process.stdout.write(`\n${REPORT_PREFIX}${JSON.stringify(report)}\n`);
  process.exit(0);
}

const watchdog = setTimeout(() => {
  blocked = `run exceeded ${HARD_LIMIT_MS} ms`;
  void stopApp().finally(finish);
}, HARD_LIMIT_MS);
watchdog.unref?.();

// Read and validate the seed snapshot from the read-only mount. Only the
// runner's attendance account is allowed; the host cannot choose another owner.
async function loadSeedRecords() {
  let parsed;
  try {
    parsed = JSON.parse(await readFile(SEED_PATH, "utf8"));
  } catch {
    throw new Error("seed records are unreadable");
  }
  if (!Array.isArray(parsed) || parsed.length > MAX_SEED_RECORDS) {
    throw new Error("seed records are invalid");
  }
  const rows = [];
  for (const entry of parsed) {
    if (entry === null || typeof entry !== "object" || Array.isArray(entry)
        || Object.keys(entry).length !== 3
        || !Object.hasOwn(entry, "owner") || !Object.hasOwn(entry, "student")
        || !Object.hasOwn(entry, "status")
        || entry.owner !== SEED_ACCOUNT
        || typeof entry.student !== "string" || entry.student.length === 0
        || entry.student.length > 80 || !STATUSES.includes(entry.status)) {
      throw new Error("seed records are invalid");
    }
    rows.push({ student: entry.student, status: entry.status });
  }
  return rows;
}

async function installSeed() {
  try {
    await copyFile(SEED_PATH, RECORDS_PATH);
  } catch {
    throw new Error("seed records could not be installed");
  }
}

function appEnv() {
  return {
    PATH: process.env.PATH ?? "/usr/local/bin:/usr/bin:/bin",
    PORT: String(PORT),
    DATA_DIR,
    HOME: process.env.HOME ?? "/tmp",
    NODE_ENV: "production",
    TZ: "UTC",
  };
}

async function waitForReady() {
  const deadline = Date.now() + READY_TIMEOUT_MS;
  for (;;) {
    if (child.exitCode !== null || child.signalCode !== null) {
      throw new Error(`app exited before readiness (${child.exitCode ?? child.signalCode})`);
    }
    try {
      const response = await fetch(`${ORIGIN}/`, { redirect: "manual", signal: AbortSignal.timeout(1_000) });
      if (response.status < 500) return;
    } catch {
      // Not listening yet.
    }
    if (Date.now() > deadline) throw new Error(`app not ready within ${READY_TIMEOUT_MS} ms`);
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
}

async function startApp() {
  child = spawn(process.execPath, [`${SOURCE}/server.mjs`], {
    cwd: SOURCE, env: appEnv(), stdio: ["ignore", "pipe", "pipe"],
  });
  closed = once(child, "exit");
  let stderr = "";
  child.stderr.setEncoding("utf8");
  child.stderr.on("data", (chunk) => { stderr = (stderr + chunk).slice(-1500); });
  child.stdout.resume();
  try {
    await waitForReady();
  } catch (error) {
    await stopApp();
    throw new Error(`${error.message}: ${stderr}`);
  }
}

async function stopApp() {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  child.kill("SIGTERM");
  const timer = setTimeout(() => child?.kill("SIGKILL"), 2_000);
  try {
    await closed;
  } finally {
    clearTimeout(timer);
  }
}

async function restartApp() {
  await stopApp();
  child = null;
  await startApp();
}

async function sandboxChecks() {
  try {
    await fetch("https://example.com/", { signal: AbortSignal.timeout(2_000) });
    record("sandbox-network-blocked", false, "outbound fetch succeeded");
  } catch {
    record("sandbox-network-blocked", true);
  }
  try {
    await writeFile(`${SOURCE}/probe.txt`, "x");
    record("sandbox-source-read-only", false, "source mount is writable");
  } catch (error) {
    record("sandbox-source-read-only", error.code === "EROFS" || error.code === "EACCES" || error.code === "EPERM",
      error.code ?? error.message);
  }
  const leaked = ["DOCKER_HOST", "GH_TOKEN", "GOOGLE_APPLICATION_CREDENTIALS", "AWS_SECRET_ACCESS_KEY"]
    .filter((key) => process.env[key] !== undefined);
  record("sandbox-no-host-env", leaked.length === 0, leaked.join(","));
  try {
    await access(`${SOURCE}/server.mjs`, fsConstants.R_OK);
  } catch {
    throw new Error("candidate is missing /source/server.mjs");
  }
}

async function main() {
  const seedRows = await loadSeedRecords();
  await installSeed();
  await sandboxChecks();
  await startApp();
  const { chromium } = createRequire(import.meta.url)("playwright-core");
  let browser;
  try {
    const launch = {
      timeout: 15_000,
      args: [
        "--no-sandbox", "--disable-dev-shm-usage", "--disable-gpu",
        "--disable-crash-reporter",
        "--disable-background-networking", "--disable-quic", "--no-proxy-server",
        "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
      ],
    };
    if (process.env.CHROME_BIN) launch.executablePath = process.env.CHROME_BIN;
    browser = await chromium.launch(launch);
  } catch (error) {
    blocked = `browser could not launch: ${error.message}`;
    return finish();
  }
  try {
    await runAttendanceChecks({
      browser, origin: ORIGIN, restart: restartApp, timeout: CHECK_TIMEOUT_MS, record, seedRows,
    });
  } catch (error) {
    if (!checks.some((check) => !check.ok)) record("checks-completed", false, error.message);
  } finally {
    await browser.close().catch(() => {});
  }
  finish();
}

main().catch((error) => {
  blocked = error.message;
  finish();
});
