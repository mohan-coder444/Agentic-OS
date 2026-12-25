// Production-entry-point proof for the desktop attendance build.
//
//   node frontend/scripts/verify-desktop-attendance.mjs
//
// This script launches the REAL Electron application (desktop/main.js) with a
// disposable profile, signs in with a genuine revocable gateway session minted
// by the repository's existing test helper, and drives the Build screen:
//
//   Flow A  save Present (Alex) and Absent (Blair), restart, reopen, confirm
//           the rows, request the Absent view from the pinned local worker,
//           assert the full twelve-check gate and a new active revision, then
//           restart and confirm the revision and rows survived.
//   Flow B  request the Present view. The pinned model is expected to propose
//           `present`, which the isolated verifier rejects (`absent-filter`).
//           After the rejection the active revision and the published snapshot
//           bytes must be identical. If the model proposes `absent` instead,
//           the actual outcome is recorded as inconclusive rather than faked.
//   Flow C  open the same Build screen as a second authorised user and assert
//           the first user's rows are absent.
//
// Prerequisites (all local):
//   - the running Docker stack and Redis from the original checkout;
//   - the environment files at NEXUS_TEST_ROOT (default: process.cwd());
//   - gateway http://localhost:8005, Ollama qwen2.5-coder:3b, and the
//     nexus-attendance-runner:desktop-v1 image.
// Tauri mode (NEXUS_TAURI_EXE set) needs no Redis. Only the external agent
// (8003) runs before launch; auth, chat, cookbook (8004/8006) and the
// gateway (8005) are embedded in the app and must have both loopbacks free.
// Sessions are written into each proof profile's file store, so
// NEXUS_PROOF_PROFILE_ROOT must name an existing absolute directory outside
// the real %LOCALAPPDATA% (not a symlink); the two profiles are created there.
//
// Anything missing is recorded as a precise BLOCKED prerequisite. The script
// never fabricates a session, a prompt result, or a product authentication
// bypass. It prints PASS/FAIL/BLOCKED lines and exits nonzero on a real
// product failure.

import { _electron as electron } from "playwright";
import { createRequire } from "node:module";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, lstatSync, readFileSync } from "node:fs";
import { mkdir, mkdtemp, readdir, readFile, rm, stat, writeFile } from "node:fs/promises";
import net from "node:net";
import { tmpdir } from "node:os";
import { isAbsolute, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { isMainScript } from "../../rust/stage3/is-main.mjs";
import { assertIsolatedProfile, createTestSession } from "./test-session.mjs";
import { closeTauri, launchTauri, realProfileVerdict } from "./tauri-proof.mjs";
import {
  resolveProjectFolder,
  runGatewayPrerequisite,
  seedProfileSettings,
  waitForEmbeddedGateway,
} from "./tauri-proof-gateway.mjs";

const here = fileURLToPath(new URL(".", import.meta.url));
const frontendDir = resolve(here, "..");
const repoDir = resolve(frontendDir, "..");
const desktopDir = resolve(repoDir, "desktop");
// NEXUS_TAURI_EXE opts this proof into the Tauri release adapter; unset
// keeps the original Electron behaviour and evidence folder exactly.
const tauriMode = Boolean(process.env.NEXUS_TAURI_EXE);
const artifactsDir = tauriMode
  ? resolve(
      repoDir,
      ".superpowers",
      "sdd",
      "2026-12-13-stage-1-tauri-shell",
      "task-7-artifacts",
    )
  : resolve(
      repoDir,
      ".superpowers",
      "sdd",
      "2026-12-09-desktop-attendance-build",
      "task-4-artifacts",
    );
const resultPath = join(artifactsDir, tauriMode ? "task-7-result.json" : "task-4-result.json");

const APP_PORT = 4321;
const APP_URL = `http://localhost:${APP_PORT}`;
const GATEWAY = "http://localhost:8005";
const WORKER = "http://127.0.0.1:11434";
const RUNNER_IMAGE = "nexus-attendance-runner:desktop-v1";
const PINNED_MODEL = "qwen2.5-coder:3b";
const PINNED_DIGEST_PREFIX = "f72c60c";
const REQUIRED_CHECKS = [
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
];
const ABSENT_BRIEF =
  "Add an Absent view so I can see just the students who missed class. Keep the All view.";
const PRESENT_BRIEF = "Add a Present view instead so I can see only students who are here.";
const VERIFICATION_TIMEOUT_MS = 5 * 60 * 1000;

const steps = [];
const screenshots = [];
const notes = [];
const phases = {};
let blockedReason = "";
let inconclusiveFlowB = false;
let unexpected = null;

const sha256 = (value) => createHash("sha256").update(value).digest("hex");

function record(kind, name, detail = "") {
  const ok = kind === "PASS";
  steps.push({ kind, name, ok, detail });
  const label = kind.padEnd(7, " ");
  console.log(`${label} ${name}${detail ? ` — ${detail}` : ""}`);
  return ok;
}

const pass = (name, detail) => record("PASS", name, detail);
const fail = (name, detail) => record("FAIL", name, detail);
const block = (name, detail) => {
  blockedReason ||= `${name}: ${detail}`;
  return record("BLOCKED", name, detail);
};

function note(text) {
  notes.push(text);
  console.log(`NOTE    ${text}`);
}

function describe(error) {
  const message = error && typeof error.message === "string" ? error.message : String(error);
  // Never let a temporary profile path or an environment value into the report.
  return message.replace(/[A-Za-z]:\\[^\s"']+/g, "<path>").slice(0, 240);
}

async function screenshot(page, name) {
  const file = join(artifactsDir, name);
  await page.screenshot({ path: file }).catch(() => {});
  screenshots.push(name);
  return file;
}

function portFree(port) {
  return new Promise((done) => {
    const server = net.createServer();
    server.once("error", () => done(false));
    server.once("listening", () => server.close(() => done(true)));
    server.listen(port);
  });
}

async function waitForPortFree(port, timeoutMs = 20000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (await portFree(port)) return true;
    await new Promise((done) => setTimeout(done, 250));
  }
  return false;
}

async function newestMtimeMs(dir) {
  let newest = 0;
  const stack = [dir];
  while (stack.length) {
    const current = stack.pop();
    let entries;
    try {
      entries = await readdir(current, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const entry of entries) {
      const path = join(current, entry.name);
      if (entry.isDirectory()) {
        stack.push(path);
      } else {
        try {
          const info = await stat(path);
          if (info.mtimeMs > newest) newest = info.mtimeMs;
        } catch {}
      }
    }
  }
  return newest;
}

async function removeProfileWithRetries(profileDir) {
  for (let attempt = 0; attempt < 5; attempt += 1) {
    await rm(profileDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 500 }).catch(() => {});
    if (!existsSync(profileDir)) return true;
    await new Promise((done) => setTimeout(done, 500));
  }
  return !existsSync(profileDir);
}

// Tauri mode seeds file sessions, and assertIsolatedProfile refuses anything
// inside the real %LOCALAPPDATA% (tmpdir() included), so the proof profiles
// live under an explicit root the operator provides.
export function resolveProofProfileRoot(env = process.env, realLocalAppData = env.LOCALAPPDATA) {
  const raw = env.NEXUS_PROOF_PROFILE_ROOT;
  if (!raw) {
    return { ok: false, detail: "NEXUS_PROOF_PROFILE_ROOT is not set" };
  }
  if (!isAbsolute(raw)) {
    return { ok: false, detail: "NEXUS_PROOF_PROFILE_ROOT must be an absolute path" };
  }
  let isDirectory = false;
  try {
    const info = lstatSync(raw);
    isDirectory = info.isDirectory() && !info.isSymbolicLink();
  } catch {}
  if (!isDirectory) {
    return {
      ok: false,
      detail: "NEXUS_PROOF_PROFILE_ROOT must be an existing directory and not a symlink",
    };
  }
  try {
    assertIsolatedProfile(raw, realLocalAppData);
  } catch {
    return {
      ok: false,
      detail: "NEXUS_PROOF_PROFILE_ROOT must be outside the real %LOCALAPPDATA%",
    };
  }
  return { ok: true, root: raw };
}

// File-mode close() is synchronous and returns undefined; Redis-mode close()
// is async. Neither may throw out of the cleanup block.
export async function closeSessionQuietly(session) {
  try {
    await session?.close();
  } catch {}
}

export async function createProofProfiles(profileRoot) {
  const base = profileRoot || tmpdir();
  const profileA = await mkdtemp(join(base, "nexus-attendance-a-"));
  const profileB = await mkdtemp(join(base, "nexus-attendance-b-"));
  return { profileA, profileB };
}

// Tauri reads <LOCALAPPDATA>/Nexus AI/Sessions/sessions.json once at start,
// and the launched app's LOCALAPPDATA is <profile>/localappdata, so each
// user's session is written into that user's own profile. Electron keeps the
// Redis-backed sessions.
export async function seedProofSessions({
  tauriMode: tauri,
  testRoot,
  profileA,
  profileB,
  ownerA,
  ownerB,
  createSession = createTestSession,
}) {
  const identity = (userId, label) => ({
    userId,
    name: `Attendance Proof ${label}`,
    email: `attendance-proof-${label.toLowerCase()}@example.test`,
  });
  const create = async (profile, userId, label) => {
    const options = { root: testRoot, ...identity(userId, label) };
    if (tauri) {
      options.localAppData = join(profile, "localappdata");
      await mkdir(options.localAppData, { recursive: true });
    } else {
      options.legacyRedis = true;
    }
    return createSession(options);
  };
  const sessionA = await create(profileA, ownerA, "A");
  let sessionB;
  try {
    sessionB = await create(profileB, ownerB, "B");
  } catch (error) {
    await closeSessionQuietly(sessionA);
    throw error;
  }
  return {
    sessionA,
    sessionB,
    detail: tauri
      ? "two distinct users, stored in the profile session files"
      : "two distinct users, stored in Redis",
  };
}

function checkTauriExe() {
  const exe = resolve(process.env.NEXUS_TAURI_EXE || "");
  if (!exe || !existsSync(exe)) return { ok: false, missing: true, detail: "release exe not found" };
  return { ok: true, detail: "release exe present, embeds the guarded desktop build" };
}

function resolveElectronBinary() {
  const desktopRequire = createRequire(resolve(desktopDir, "package.json"));
  return desktopRequire("electron");
}

function readViteEnv(testRoot) {
  // The desktop bundle needs the same Firebase web configuration the real app
  // is built with. The worktree does not carry a frontend/.env (it is
  // gitignored), so the values are read from the configured root and handed to
  // Vite through the build process environment. They are public web-client
  // values, never written to disk here.
  const envFile = resolve(testRoot, "frontend", ".env");
  if (!existsSync(envFile)) return null;
  const values = {};
  for (const line of readFileSync(envFile, "utf8").split(/\r?\n/)) {
    if (!line.startsWith("VITE_")) continue;
    const index = line.indexOf("=");
    if (index === -1) continue;
    values[line.slice(0, index).trim()] = line.slice(index + 1).trim();
  }
  return values;
}

function buildFrontend(testRoot) {
  const npm = process.platform === "win32" ? "npm.cmd" : "npm";
  const viteEnv = readViteEnv(testRoot);
  const result = spawnSync(
    npm,
    ["--prefix", frontendDir, "run", "build", "--", "--mode", "desktop"],
    {
      cwd: repoDir,
      encoding: "utf8",
      shell: process.platform === "win32",
      env: { ...process.env, ...(viteEnv || {}) },
    },
  );
  return {
    ok: result.status === 0,
    detail:
      result.status === 0
        ? "vite build completed"
        : (result.stderr || result.stdout || "build failed").trim().slice(-400),
  };
}

async function checkGateway() {
  try {
    const response = await fetch(`${GATEWAY}/auth/me`, {
      signal: AbortSignal.timeout(4000),
      redirect: "error",
    });
    // A live gateway answers 401 for an anonymous request.
    return response.status === 401 || response.status === 200;
  } catch {
    return false;
  }
}

async function checkWorker() {
  try {
    const response = await fetch(`${WORKER}/api/tags`, {
      signal: AbortSignal.timeout(4000),
      redirect: "error",
    });
    if (!response.ok) return { ok: false, detail: `listing ${response.status}` };
    const payload = await response.json();
    const model = Array.isArray(payload?.models)
      ? payload.models.find((entry) => entry && entry.name === PINNED_MODEL)
      : undefined;
    if (!model) return { ok: false, detail: `${PINNED_MODEL} not installed` };
    const digest = typeof model.digest === "string" ? model.digest : "";
    if (!digest.startsWith(PINNED_DIGEST_PREFIX)) {
      return { ok: false, detail: `${PINNED_MODEL} digest mismatch` };
    }
    return { ok: true, detail: `${PINNED_MODEL} pinned digest` };
  } catch (error) {
    return { ok: false, detail: describe(error) };
  }
}

function checkRunnerImage() {
  const result = spawnSync("docker", ["image", "inspect", RUNNER_IMAGE], {
    encoding: "utf8",
    shell: process.platform === "win32",
  });
  return result.status === 0;
}

async function launchApp(profileDir) {
  if (tauriMode) {
    const handle = await launchTauri(profileDir, { exe: process.env.NEXUS_TAURI_EXE });
    return { app: handle, page: handle.page, context: handle.context, browser: handle.browser };
  }
  const app = await electron.launch({
    args: [".", `--user-data-dir=${profileDir}`],
    cwd: desktopDir,
    executablePath: resolveElectronBinary(),
    timeout: 60000,
  });
  const page = await app.firstWindow({ timeout: 60000 });
  // `firstWindow()` can resolve while the window is still on about:blank, before
  // main.js's loadURL has committed. Reloading at that moment aborts the pending
  // navigation (net::ERR_ABORTED, "frame was detached"), so wait until the app
  // document itself is showing before the caller touches the page.
  await page.waitForURL((url) => url.port === String(APP_PORT) && url.pathname === "/", {
    timeout: 60000,
  });
  await page.waitForLoadState("domcontentloaded").catch(() => {});
  return { app, page };
}

async function closeApp(app) {
  if (!app) return;
  if (tauriMode) {
    await closeTauri(app).catch(() => {});
    await waitForPortFree(APP_PORT).catch(() => {});
    return;
  }
  const child = app.process();
  await app.close().catch(() => {
    try {
      child.kill();
    } catch {
      // Already gone.
    }
  });
  await waitForPortFree(APP_PORT);
}

async function signIn(app, page, session) {
  const cookie = {
    name: "sessionId",
    value: session.token,
    domain: "localhost",
    path: "/",
    httpOnly: true,
    sameSite: "Lax",
    secure: false,
  };
  if (tauriMode) {
    await app.context.addCookies([cookie]);
  } else {
    await app.context().addCookies([cookie]);
  }
  // A reload can still lose a race with a navigation the app starts itself.
  // Re-entering the app document is idempotent, so retry before failing.
  for (let attempt = 1; ; attempt += 1) {
    try {
      await page.goto(APP_URL, { waitUntil: "domcontentloaded", timeout: 60000 });
      break;
    } catch (error) {
      if (attempt >= 3) throw error;
      await page.waitForTimeout(500);
    }
  }
  await page.getByText("New chat", { exact: true }).first().waitFor({ timeout: 90000 });
}

async function openBuild(page) {
  const buildButton = page.getByRole("button", { name: "Build", exact: true }).first();
  await buildButton.waitFor({ state: "visible", timeout: 45000 });
  await buildButton.click();
}

async function openAttendance(page) {
  await openBuild(page);
  const entry = page.getByTestId("attendance-entry");
  await entry.waitFor({ state: "visible", timeout: 45000 });
  await entry.click();
  await page.getByTestId("attendance-workspace").waitFor({ state: "visible", timeout: 30000 });
  await page.waitForFunction(
    () => {
      const value = document.querySelector('[data-testid="attendance-revision"]')?.textContent?.trim();
      return !!value && value !== "—";
    },
    undefined,
    { timeout: 45000 },
  );
}

async function readRevision(page) {
  return (await page.getByTestId("attendance-revision").textContent())?.trim() || "";
}

async function readRows(page) {
  return page.evaluate(() => {
    const result = {};
    for (const slug of ["alex", "blair"]) {
      const element = document.querySelector(`[data-testid="attendance-status-${slug}"]`);
      result[slug] = element?.getAttribute("data-status") || "";
    }
    return result;
  });
}

async function readOutcome(page) {
  return page.evaluate(() => {
    const root = document.querySelector('[data-testid="attendance-outcome"]');
    if (!root) return null;
    const checks = [...root.querySelectorAll('[data-testid="attendance-check"]')].map((item) => ({
      name: item.getAttribute("data-check") || "",
      ok: item.getAttribute("data-ok") === "true",
    }));
    return {
      run: root.getAttribute("data-run") || "",
      pending: root.getAttribute("data-pending") === "true",
      ok: root.getAttribute("data-ok") === "true",
      code: root.querySelector('[data-testid="attendance-code"]')?.textContent?.trim() || "",
      revision:
        document.querySelector('[data-testid="attendance-revision"]')?.textContent?.trim() || "",
      checks,
    };
  });
}

async function saveRecord(page, slug, status) {
  const before = await readRows(page);
  const button = page.getByTestId(`attendance-save-${slug}-${status}`);
  await button.click();
  try {
    await page.waitForFunction(
      ({ slug: student, status: wanted }) =>
        document
          .querySelector(`[data-testid="attendance-status-${student}"]`)
          ?.getAttribute("data-status") === wanted,
      { slug, status },
      { timeout: 45000 },
    );
    return { ok: true, before };
  } catch {
    const errorText = await page
      .getByTestId("attendance-error")
      .textContent()
      .catch(() => "");
    return { ok: false, detail: (errorText || "row did not change").trim().slice(0, 160) };
  }
}

// Read-only, sanitized snapshot of what the page shows when an outcome never
// renders: booleans, fixed attribute values and the pathname only. Never text
// content, tokens, cookies or request bodies.
async function describePageState(page) {
  return page
    .evaluate(() => {
      const outcome = document.querySelector('[data-testid="attendance-outcome"]');
      const text = document.body ? document.body.innerText : "";
      return {
        path: location.pathname || "/",
        outcome: !!outcome,
        run: outcome ? outcome.getAttribute("data-run") || "-" : "-",
        pending: outcome ? outcome.getAttribute("data-pending") || "-" : "-",
        ok: outcome ? outcome.getAttribute("data-ok") || "-" : "-",
        workspace: !!document.querySelector('[data-testid="attendance-workspace"]'),
        entry: !!document.querySelector('[data-testid="attendance-entry"]'),
        gate: text.includes("Services are not running"),
        signIn: text.includes("Welcome back"),
      };
    })
    .catch(() => null);
}

async function submitBrief(page, brief) {
  const previous = await readOutcome(page);
  await page.getByTestId("attendance-brief").fill(brief);
  await page.getByTestId("attendance-submit").click();
  const previousRun = previous?.run || "";
  try {
    await page.waitForFunction(
      (run) => {
        const root = document.querySelector('[data-testid="attendance-outcome"]');
        return (
          root &&
          root.getAttribute("data-pending") === "false" &&
          (root.getAttribute("data-run") || "") !== run
        );
      },
      previousRun,
      { timeout: VERIFICATION_TIMEOUT_MS + 60000 },
    );
  } catch (error) {
    const timedOut =
      error?.name === "TimeoutError" || /timeout/i.test(String(error?.message || ""));
    if (timedOut) {
      const state = await describePageState(page);
      note(
        state
          ? `Flow B timeout: previousRun=${previousRun || "-"} outcome=${state.outcome} ` +
              `run=${state.run} pending=${state.pending} ok=${state.ok} ` +
              `workspace=${state.workspace} entry=${state.entry} ` +
              `servicesGate=${state.gate} signIn=${state.signIn} path=${state.path}`
          : "Flow B timeout: page state unavailable",
      );
      await screenshot(page, "flow-b-timeout.png");
    }
    throw error;
  }
  return readOutcome(page);
}

function checkNames(checks) {
  return (checks || []).map((check) => check.name);
}

function assertFullGate(outcome) {
  const names = checkNames(outcome.checks);
  const unique = new Set(names);
  const missing = REQUIRED_CHECKS.filter((name) => !unique.has(name));
  const extra = names.filter((name) => !REQUIRED_CHECKS.includes(name));
  const failed = outcome.checks.filter((check) => !check.ok).map((check) => check.name);
  return {
    ok:
      names.length === REQUIRED_CHECKS.length &&
      missing.length === 0 &&
      extra.length === 0 &&
      failed.length === 0,
    detail:
      missing.length || extra.length || failed.length
        ? `missing=[${missing.join(",")}] extra=[${extra.join(",")}] failed=[${failed.join(",")}]`
        : `${names.length} checks, all ok`,
  };
}

async function activeSnapshotPath(userDataDir, owner) {
  return join(userDataDir, "attendance", "owners", sha256(owner), "active.json");
}

async function readBytes(path) {
  try {
    return await readFile(path);
  } catch {
    return null;
  }
}

async function main() {
  await mkdir(artifactsDir, { recursive: true });

  const testRoot = process.env.NEXUS_TEST_ROOT || process.cwd();
  const startedAt = new Date().toISOString();
  // Tauri needs a validated profile root; an invalid one is recorded as a
  // BLOCKED prerequisite inside the run, before anything is created or launched.
  const profileRoot = tauriMode ? resolveProofProfileRoot() : { ok: true, root: undefined };
  let profileA = "";
  let profileB = "";
  if (profileRoot.ok) {
    ({ profileA, profileB } = await createProofProfiles(profileRoot.root));
  }
  let sessionA = null;
  let sessionB = null;
  let ownerA = "";
  let ownerB = "";
  let appA = null;
  let appB = null;
  // The real desktop profile must never be touched by a proof run.
  const realUserDataDir = process.env.APPDATA ? join(process.env.APPDATA, "nexus-ai-desktop") : "";
  const realNewestBefore = realUserDataDir ? await newestMtimeMs(realUserDataDir) : 0;

  const summary = {
    status: "running",
    startedAt,
    finishedAt: "",
    prerequisites: {},
    phases,
    steps: [],
    notes,
    screenshots,
    sharedChecks: REQUIRED_CHECKS,
  };

  try {
    /* ── prerequisites ───────────────────────────────────────── */

    summary.prerequisites.proofProfileRoot = profileRoot.ok;
    if (!profileRoot.ok) {
      block("proof profile root", profileRoot.detail);
      throw new Error("blocked-environment");
    }

    if (tauriMode) {
      // A fresh profile has no project folder, so the in-app gateway would
      // never be configured. Seed settings.json once per profile, right
      // after the profile dirs exist and before any launch; the helper
      // leaves an already-correct file untouched on relaunches. The folder
      // is a path, not a secret. Inside the try, so a failure still reaches
      // the profile cleanup in finally.
      const projectFolder = resolveProjectFolder(process.env, testRoot);
      await seedProfileSettings(profileA, projectFolder);
      await seedProfileSettings(profileB, projectFolder);
    }

    const envRootOk =
      existsSync(resolve(testRoot, ".env")) &&
      existsSync(resolve(testRoot, "backend", "services", "auth", ".env"));
    summary.prerequisites.testRootResolved = envRootOk;
    if (!envRootOk) {
      block(
        "test environment files",
        `no .env and backend auth .env under the configured NEXUS_TEST_ROOT (${testRoot === process.cwd() ? "process.cwd()" : "<env>"})`,
      );
      throw new Error("blocked-environment");
    }
    pass("test environment files", "auth + Redis secrets present under NEXUS_TEST_ROOT");

    const viteEnv = readViteEnv(testRoot);
    if (!viteEnv || !viteEnv.VITE_FIREBASE_API_KEY) {
      summary.prerequisites.firebaseWebConfig = false;
      block(
        "firebase web configuration",
        "no frontend/.env with VITE_FIREBASE_API_KEY under NEXUS_TEST_ROOT; the desktop bundle would crash on load",
      );
      throw new Error("blocked-environment");
    }
    summary.prerequisites.firebaseWebConfig = true;
    pass("firebase web configuration", "public desktop build values read from the configured root");

    // Tauri starts auth, chat, cookbook and the gateway itself. Only the
    // agent should already be serving before launch.
    const gatewayResult = await runGatewayPrerequisite({
      tauriMode,
      checkElectronGateway: checkGateway,
    });
    summary.prerequisites.gateway = gatewayResult.ok;
    if (!gatewayResult.ok) {
      block(
        "gateway",
        gatewayResult.mode === "tauri"
          ? gatewayResult.detail
          : `${GATEWAY}/auth/me did not answer`,
      );
      throw new Error("blocked-gateway");
    }
    pass(
      "gateway is reachable",
      gatewayResult.mode === "tauri" ? gatewayResult.detail : "anonymous /auth/me answered",
    );

    const worker = await checkWorker();
    summary.prerequisites.worker = worker.ok;
    if (!worker.ok) {
      block("pinned local worker", worker.detail);
      throw new Error("blocked-worker");
    }
    pass("pinned local worker", worker.detail);

    const imageOk = checkRunnerImage();
    summary.prerequisites.runnerImage = imageOk;
    if (!imageOk) {
      block("runner image", `${RUNNER_IMAGE} is not present`);
      throw new Error("blocked-image");
    }
    pass("runner image present", RUNNER_IMAGE);

    if (!(await portFree(APP_PORT))) {
      block("port 4321", "already in use");
      throw new Error("blocked-port");
    }
    pass("port 4321 is free", "nothing is listening");

    const build = tauriMode ? checkTauriExe() : buildFrontend(testRoot);
    summary.prerequisites.desktopBuild = build.ok;
    if (!build.ok) {
      if (build.missing) {
        block("frontend desktop build", build.detail);
        throw new Error("blocked-build");
      }
      fail("frontend desktop build", build.detail);
      throw new Error("build-failed");
    }
    pass("frontend desktop build", build.detail);

    /* ── genuine sessions ────────────────────────────────────── */

    try {
      ownerA = `attendance-proof-a-${Date.now().toString(36)}`;
      ownerB = `attendance-proof-b-${Date.now().toString(36)}`;
      const seeded = await seedProofSessions({
        tauriMode,
        testRoot,
        profileA,
        profileB,
        ownerA,
        ownerB,
      });
      sessionA = seeded.sessionA;
      sessionB = seeded.sessionB;
      pass("gateway sessions minted", seeded.detail);
    } catch (error) {
      block("gateway sessions", describe(error));
      throw new Error("blocked-session");
    }

    /* ── RED/GREEN: the Build entry ──────────────────────────── */

    let launched = await launchApp(profileA);
    appA = launched.app;
    let page = launched.page;
    if (tauriMode) {
      // The app binds its embedded gateway in the background; wait for it
      // before signing in. Success adds no step; failure aborts like the
      // entry-missing fatal failure below.
      const embeddedUp = await waitForEmbeddedGateway();
      if (!embeddedUp) {
        fail(
          "embedded gateway answers",
          `${GATEWAY} did not answer /auth/me (401 or 200), /auth/api, /chat/api and /cookbook/api (200) within 30 s of launch`,
        );
        throw new Error("embedded-gateway-missing");
      }
    }
    await signIn(appA, page, sessionA);
    await openBuild(page);

    const entry = page.getByTestId("attendance-entry");
    const entryVisible = await entry.isVisible().catch(() => false);
    if (!entryVisible) {
      await screenshot(page, "red-entry-missing.png");
      fail(
        "Build screen shows the Local attendance project entry",
        "entry is absent while the real bridge exposes all three attendance calls",
      );
      phases.entry = { ok: false };
      throw new Error("entry-missing");
    }
    pass("Build screen shows the Local attendance project entry", "desktop bridge present");
    phases.entry = { ok: true };

    await entry.click();
    await page.getByTestId("attendance-workspace").waitFor({ state: "visible", timeout: 30000 });
    await page.waitForFunction(
      () => {
        const value = document.querySelector('[data-testid="attendance-revision"]')?.textContent?.trim();
        return !!value && value !== "—";
      },
      undefined,
      { timeout: 45000 },
    );
    pass("attendance workspace opens the owner snapshot", "revision is visible");
    await screenshot(page, "flow-a-1-workspace.png");

    const emptyRows = await readRows(page);
    pass(
      "new owner starts with an empty project",
      `alex=${emptyRows.alex || "none"}, blair=${emptyRows.blair || "none"}`,
    );

    const saveAlex = await saveRecord(page, "alex", "present");
    if (!saveAlex.ok) fail("save Present for Alex Demo", saveAlex.detail);
    else pass("save Present for Alex Demo", "row reports present");

    const saveBlair = await saveRecord(page, "blair", "absent");
    if (!saveBlair.ok) fail("save Absent for Blair Demo", saveBlair.detail);
    else pass("save Absent for Blair Demo", "row reports absent");

    const savedRows = await readRows(page);
    if (savedRows.alex === "present" && savedRows.blair === "absent") {
      pass("both demo records are listed", "alex=present blair=absent");
    } else {
      fail("both demo records are listed", JSON.stringify(savedRows));
    }
    await screenshot(page, "flow-a-2-rows-saved.png");

    // Re-opening the workspace discards the component and reads the snapshot
    // again from the main process, so the rows have to come back from the
    // bridge rather than from renderer state.
    await page.getByTestId("attendance-close").click();
    await page.getByTestId("attendance-entry").waitFor({ state: "visible", timeout: 30000 });
    await page.getByTestId("attendance-entry").click();
    await page.waitForFunction(
      () => {
        const value = document.querySelector('[data-testid="attendance-revision"]')?.textContent?.trim();
        return !!value && value !== "—";
      },
      undefined,
      { timeout: 45000 },
    );
    const reopenedRows = await readRows(page);
    if (reopenedRows.alex === "present" && reopenedRows.blair === "absent") {
      pass("re-opening reads the saved rows back from the bridge", "alex=present blair=absent");
    } else {
      fail("re-opening reads the saved rows back from the bridge", JSON.stringify(reopenedRows));
    }

    /* ── restart: rows must be read back from the bridge ─────── */

    await closeApp(appA);
    appA = null;
    launched = await launchApp(profileA);
    appA = launched.app;
    page = launched.page;
    await signIn(appA, page, sessionA);
    await openAttendance(page);
    const afterRestartRows = await readRows(page);
    const revisionBeforeEdit = await readRevision(page);
    if (afterRestartRows.alex === "present" && afterRestartRows.blair === "absent") {
      pass("rows survive a restart before any edit", "alex=present blair=absent");
    } else {
      fail("rows survive a restart before any edit", JSON.stringify(afterRestartRows));
    }
    if (revisionBeforeEdit === "base") {
      pass("base revision is active before the edit", "base");
    } else {
      fail("base revision is active before the edit", "revision already advanced");
    }

    /* ── Flow A: request the Absent view ─────────────────────── */

    const absentOutcome = await submitBrief(page, ABSENT_BRIEF);
    if (!absentOutcome) {
      fail("Absent brief returns an outcome", "no outcome rendered");
    } else if (!absentOutcome.ok) {
      const infra = ["verification-unavailable", "not-authenticated", "stale-snapshot", "busy"];
      if (infra.includes(absentOutcome.code)) {
        block("Absent verification", `stable code ${absentOutcome.code}`);
      } else {
        fail("Absent brief promotes a verified revision", `code ${absentOutcome.code}`);
      }
    } else {
      pass("Absent brief is accepted", "change is active");
    }

    if (absentOutcome?.ok) {
      const gate = assertFullGate(absentOutcome);
      if (gate.ok) pass("full twelve-check gate passed", gate.detail);
      else fail("full twelve-check gate passed", gate.detail);

      if (absentOutcome.revision && absentOutcome.revision !== revisionBeforeEdit) {
        pass("a new active revision was published", `length ${absentOutcome.revision.length}`);
      } else {
        fail("a new active revision was published", "revision did not change");
      }
      await screenshot(page, "flow-a-3-absent-verified.png");

      const activeRevision = absentOutcome.revision;
      await closeApp(appA);
      appA = null;
      launched = await launchApp(profileA);
      appA = launched.app;
      page = launched.page;
      await signIn(appA, page, sessionA);
      await openAttendance(page);
      const reopenedRevision = await readRevision(page);
      const reopenedRows = await readRows(page);
      if (reopenedRevision === activeRevision) {
        pass("active revision survives a restart", `length ${reopenedRevision.length}`);
      } else {
        fail("active revision survives a restart", "revision differs after relaunch");
      }
      if (reopenedRows.alex === "present" && reopenedRows.blair === "absent") {
        pass("rows survive the verified edit and restart", "alex=present blair=absent");
      } else {
        fail("rows survive the verified edit and restart", JSON.stringify(reopenedRows));
      }
      await screenshot(page, "flow-a-4-reopened.png");
      phases.flowA = { ok: !!absentOutcome.ok, revisionLength: reopenedRevision.length };
    } else {
      phases.flowA = { ok: false, code: absentOutcome?.code || "none" };
    }

    if (blockedReason) throw new Error("blocked-flow-a");

    /* ── Flow B: a wrong valid change must not publish ───────── */

    const revisionBeforePresent = await readRevision(page);
    const ownerSnapshotPath = await activeSnapshotPath(profileA, ownerA);
    const bytesBeforePresent = await readBytes(ownerSnapshotPath);
    if (tauriMode && !bytesBeforePresent) {
      // Controller ruling: in Tauri mode the data root is the profile
      // itself (NEXUS_USER_DATA), so the snapshot must be under
      // <profile>/attendance/owners/<sha256(owner)>/active.json. Absence
      // here means the app wrote elsewhere: block precisely, do not guess.
      block(
        "Tauri data root verified",
        "active snapshot not found under the profile attendance store after attendanceOpen and a verified edit",
      );
      throw new Error("blocked-data-root");
    }
    if (!bytesBeforePresent) {
      fail("published snapshot is readable before the Present attempt", "active.json not found");
    } else {
      pass("published snapshot is readable before the Present attempt", `${bytesBeforePresent.length} bytes`);
    }

    let presentOutcome = await submitBrief(page, PRESENT_BRIEF);
    if (presentOutcome && !presentOutcome.ok && presentOutcome.code === "verification-unavailable") {
      // A blocked isolated run is retryable infrastructure, not a verdict (the
      // verifier's own contract says so). The first outcome is recorded in the
      // notes; the retry is a second real attempt, never a fabricated result.
      note(
        "First Present attempt returned verification-unavailable (blocked isolated run); retrying once.",
      );
      presentOutcome = await submitBrief(page, PRESENT_BRIEF);
    }
    if (!presentOutcome) {
      fail("Present brief returns an outcome", "no outcome rendered");
    } else if (presentOutcome.ok) {
      inconclusiveFlowB = true;
      note(
        "Flow B inconclusive: the pinned model proposed a proposal the verifier accepted; rejection was not observed.",
      );
    } else if (presentOutcome.code === "verification-failed") {
      const failedChecks = presentOutcome.checks.filter((check) => !check.ok).map((check) => check.name);
      if (failedChecks.includes("absent-filter")) {
        pass("Present brief is rejected with absent-filter", "code verification-failed");
      } else {
        fail("Present brief is rejected with absent-filter", `failed=[${failedChecks.join(",")}]`);
      }
      if (presentOutcome.revision === revisionBeforePresent) {
        pass("rejection keeps the previous active revision", `length ${presentOutcome.revision.length}`);
      } else {
        fail("rejection keeps the previous active revision", "revision changed");
      }
    } else if (["verification-unavailable", "not-authenticated", "stale-snapshot", "busy"].includes(presentOutcome.code)) {
      block("Present verification", `stable code ${presentOutcome.code}`);
    } else {
      fail("Present brief is rejected by the verifier", `code ${presentOutcome.code}`);
    }
    await screenshot(page, "flow-b-1-present-rejected.png");

    await closeApp(appA);
    appA = null;
    launched = await launchApp(profileA);
    appA = launched.app;
    page = launched.page;
    await signIn(appA, page, sessionA);
    await openAttendance(page);
    const revisionAfterPresent = await readRevision(page);
    const bytesAfterPresent = await readBytes(ownerSnapshotPath);

    if (inconclusiveFlowB) {
      note(
        "The Present attempt was accepted by the verifier, so the byte-identity expectation does not apply.",
      );
    }
    if (revisionAfterPresent === revisionBeforePresent) {
      pass("active revision is unchanged after the rejected attempt", `length ${revisionAfterPresent.length}`);
    } else if (inconclusiveFlowB) {
      note("Active revision advanced because the attempt was accepted (inconclusive).");
    } else {
      fail("active revision is unchanged after the rejected attempt", "revision differs");
    }
    if (bytesBeforePresent && bytesAfterPresent && bytesBeforePresent.equals(bytesAfterPresent)) {
      pass("published snapshot bytes are identical after the rejected attempt", `${bytesAfterPresent.length} bytes`);
    } else if (inconclusiveFlowB) {
      note("Published snapshot bytes changed because the attempt was accepted (inconclusive).");
    } else {
      fail("published snapshot bytes are identical after the rejected attempt", "bytes differ");
    }
    await screenshot(page, "flow-b-2-reopened-unchanged.png");
    phases.flowB = {
      ok: !!presentOutcome && !presentOutcome.ok && presentOutcome.code === "verification-failed",
      code: presentOutcome?.code || "none",
      inconclusive: inconclusiveFlowB,
      revisionUnchanged: revisionAfterPresent === revisionBeforePresent,
      bytesIdentical: !!bytesBeforePresent && !!bytesAfterPresent && bytesBeforePresent.equals(bytesAfterPresent),
    };

    if (blockedReason) {
      note("Flow B recorded an infrastructure block; Flow C still runs for isolation evidence.");
    }

    await closeApp(appA);
    appA = null;

    /* ── Flow C: another user sees an empty project ──────────── */

    launched = await launchApp(profileB);
    appB = launched.app;
    page = launched.page;
    await signIn(appB, page, sessionB);
    await openAttendance(page);
    const otherRows = await readRows(page);
    const otherRevision = await readRevision(page);
    const rowCount = await page.locator('[data-testid^="attendance-row-"]').count();
    if (!otherRows.alex && !otherRows.blair && rowCount === 0) {
      pass("second user sees an empty project", "no saved rows from user A");
    } else {
      fail("second user sees an empty project", JSON.stringify(otherRows));
    }
    if (otherRevision === "base") {
      pass("second user starts at the base revision", "base");
    } else {
      fail("second user starts at the base revision", "unexpected revision");
    }
    await screenshot(page, "flow-c-1-second-user.png");
    phases.flowC = { ok: !otherRows.alex && !otherRows.blair && rowCount === 0 };

    await closeApp(appB);
    appB = null;
  } catch (error) {
    if (blockedReason) {
      // Already recorded precisely.
    } else if (!["entry-missing", "embedded-gateway-missing", "blocked-environment", "blocked-gateway", "blocked-worker", "blocked-image", "blocked-port", "blocked-session", "build-failed", "blocked-flow-a", "blocked-flow-b", "blocked-build", "blocked-data-root"].includes(error.message)) {
      unexpected = error;
      fail("verification run completed", describe(error));
    }
  } finally {
    await closeApp(appA).catch(() => {});
    await closeApp(appB).catch(() => {});
    await closeSessionQuietly(sessionA);
    await closeSessionQuietly(sessionB);
    if (profileA && !(await removeProfileWithRetries(profileA))) {
      note(`profile folder survives cleanup: ${profileA}`);
    }
    if (profileB && !(await removeProfileWithRetries(profileB))) {
      note(`profile folder survives cleanup: ${profileB}`);
    }
    if (realUserDataDir) {
      const realNewestAfter = await newestMtimeMs(realUserDataDir);
      const verdict = realProfileVerdict({
        tauri: tauriMode,
        before: realNewestBefore,
        after: realNewestAfter,
      });
      if (verdict === "fail") {
        // Tauri mode must never write to the real profile: a changed
        // timestamp fails the proof through the normal summary logic.
        // Unchanged adds no step, keeping the 29 baseline names intact.
        fail(
          "the real user profile is untouched",
          "newest timestamp under the real profile changed during the run",
        );
      } else if (verdict === "note") {
        note("real nexus-ai-desktop newest timestamp changed during the run");
      }
    }
  }

  const failedSteps = steps.filter((step) => step.kind === "FAIL");
  const blockedSteps = steps.filter((step) => step.kind === "BLOCKED");
  summary.steps = steps;
  summary.finishedAt = new Date().toISOString();
  summary.blockedReason = blockedReason;
  summary.status = failedSteps.length
    ? "failed"
    : blockedSteps.length
      ? "blocked"
      : inconclusiveFlowB
        ? "inconclusive-flow-b"
        : "passed";
  summary.totals = {
    pass: steps.filter((step) => step.kind === "PASS").length,
    fail: failedSteps.length,
    blocked: blockedSteps.length,
  };
  if (unexpected) summary.unexpected = describe(unexpected);

  await writeFile(resultPath, `${JSON.stringify(summary, null, 2)}\n`, "utf8");

  console.log(
    `\n${summary.totals.pass} passed, ${summary.totals.fail} failed, ${summary.totals.blocked} blocked`,
  );
  if (blockedReason) console.log(`BLOCKED: ${blockedReason}`);
  console.log(`result summary: ${resultPath}`);
  console.log(`screenshots: ${screenshots.join(", ")}`);

  if (summary.status === "failed") process.exitCode = 1;
  else if (summary.status === "blocked") process.exitCode = 2;
  else process.exitCode = 0;
}

if (isMainScript(import.meta.url)) {
  await main();
}
