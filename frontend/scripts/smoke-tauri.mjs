// Tauri-mode smoke assertions for the desktop application.
//
//   node frontend/scripts/smoke-tauri.mjs
//
// Launches the release executable with a disposable profile and drives its
// real WebView2 over the DevTools protocol. The debugging port is enabled for
// this process only, through WebView2's environment variable; the app has no
// debug switch of its own.
//
// Nothing outside the run is changed. Docker is a fake (the fake_docker
// example, copied as docker.exe in front of PATH) in a throwaway project
// folder. The gateway on 8005 and the embedded auth/chat on 8001/8002 may
// be the app's own (free port: each must answer GET /api) or held by the
// old Docker services (held port: the run asserts the window still opens
// and status() says so, in gateway→auth→chat precedence, and skips the
// steps that need the embedded listener — see the precondition in
// main()). Anything needing the real stack skips explicitly. Nothing real
// is ever stopped or started. Native dialogs are found by window class
// inside the app's own process and answered there; no keystrokes are sent
// anywhere.
//
// The agent on 8003 is the app's own sidecar, started by Start services from
// <exe dir>\sidecar (or NEXUS_SIDECAR_DIR) against a synthetic agent .env, so
// Start must not run `compose up`. The run stops it again with Stop services.
//
// Requires: the release build (cargo build --release in desktop/src-tauri)
// with its sidecar folder beside the exe (node rust/stage5/build-sidecar.mjs),
// the fake_docker example (cargo test or cargo build --example fake_docker)
// and the fake_chrome example (cargo build --example fake_chrome), which
// stands in for Chrome so a sign-in launch never opens a real browser.

import { chromium } from "playwright";
import { spawn, spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { request } from "node:http";
import { connect } from "node:net";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import {
  AGENT_PORT,
  START_WAIT_MS,
  checkStart,
  checkStop,
  isAgentHealthy,
  missingSidecarFiles,
  projectCallsFrom,
  syntheticAgentEnv,
  withDeadline,
} from "./smoke-tauri-agent.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const tauriDir = resolve(here, "..", "..", "desktop", "src-tauri");
const targetDir = process.env.CARGO_TARGET_DIR ? resolve(process.env.CARGO_TARGET_DIR) : join(tauriDir, "target");
const EXE = join(targetDir, "release", "nexus-ai-desktop.exe");
const FAKE_DOCKER = ["debug", "release"]
  .map((profile) => join(targetDir, profile, "examples", "fake_docker.exe"))
  .find(existsSync);
const FAKE_CHROME = ["debug", "release"]
  .map((profile) => join(targetDir, profile, "examples", "fake_chrome.exe"))
  .find(existsSync);

const APP_DOCUMENT = "http://localhost:4321/";
const CDP_PORT = 9333;
const BRIDGE_FUNCTIONS =
  "attendanceEdit,attendanceOpen,attendanceSave,cancelSignIn,pickProjectFolder,signIn,startServices,status,stopServices";
const run = join(tmpdir(), `nexus-tauri-smoke-${process.pid}`);
const profile = join(run, "profile");
const bin = join(run, "bin");
const project = join(run, "Nexus AI project");
const fakeLog = join(run, "docker-calls.log");
const saved = join(run, "saved", "nexus smoke.txt");
// The fake Chrome stands in a throwaway LOCALAPPDATA; the two Program Files
// roots point at empty throwaway folders so the real Chrome install, when
// there is one, is never the one the app's trusted list finds first.
const localAppData = join(run, "localappdata");
const pfDir = join(run, "program-files");
const pf86Dir = join(run, "program-files-x86");
const chromeExe = join(localAppData, "Google", "Chrome", "Application", "chrome.exe");
const fakeUrlFile = join(run, "fake-chrome-url.txt");

const steps = [];
function step(name, ok, detail = "") {
  steps.push({ name, ok });
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${detail ? ` - ${detail}` : ""}`);
}
function skip(name, detail = "") {
  steps.push({ name, ok: true, skipped: true });
  console.log(`SKIP  ${name}${detail ? ` - ${detail}` : ""}`);
}

// Safe phase label for the final failure line: which smoke section was
// running when an error was thrown. Labels only — never a lease, token,
// credential or environment value is recorded here.
const smokePhase = { label: "startup", error: null };
function phase(label) {
  smokePhase.label = label;
}

// The exact status() details for a gateway listener that cannot bind 8005
// (services.rs, GatewayState::unavailable_detail).
const OLD_GATEWAY_DETAIL =
  "The old Docker gateway is still running on port 8005. Click Start services to replace it.";
const OTHER_PROGRAM_DETAIL = "Another program is using port 8005.";
// The same details for the embedded core ports (services.rs CoreState).
const OLD_AUTH_DETAIL =
  "The old Docker auth service is still running on port 8001. Click Start services to replace it.";
const OLD_CHAT_DETAIL =
  "The old Docker chat service is still running on port 8002. Click Start services to replace it.";
const OTHER_AUTH_DETAIL = "Another program is using port 8001.";
const OTHER_CHAT_DETAIL = "Another program is using port 8002.";

const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

async function until(label, ms, probe) {
  const deadline = Date.now() + ms;
  for (;;) {
    const value = await probe().catch(() => undefined);
    if (value) return value;
    if (Date.now() > deadline) throw new Error(`${label} did not happen within ${ms}ms`);
    await sleep(200);
  }
}

function fetchHead(path) {
  return new Promise((done) => {
    const req = request({ host: "localhost", port: 4321, path, method: "GET" }, (res) => {
      res.resume();
      res.on("end", () => done({ status: res.statusCode, headers: res.headers }));
    });
    req.on("error", () => done(null));
    req.end();
  });
}

// A GET whose Host header is exactly the one given, so the sign-in page's
// exact-host rule can be exercised from either loopback address.
function fetchWithHost(path, hostHeader) {
  return new Promise((done) => {
    const req = request(
      { host: "127.0.0.1", port: 4321, path, method: "GET", headers: { Host: hostHeader } },
      (res) => {
        res.resume();
        res.on("end", () => done({ status: res.statusCode, headers: res.headers }));
      }
    );
    req.on("error", () => done(null));
    req.end();
  });
}

// GET http://127.0.0.1:<port>/api: whoever holds the port (an embedded
// listener, a Docker service, or nobody). Resolves null when refused.
function fetchPortApi(port) {
  return new Promise((done) => {
    const req = request({ host: "127.0.0.1", port, path: "/api", method: "GET" }, (res) => {
      let body = "";
      res.on("data", (chunk) => (body += chunk));
      res.on("end", () => done({ status: res.statusCode, body }));
    });
    req.on("error", () => done(null));
    req.setTimeout(2000, () => req.destroy());
    req.end();
  });
}
const fetchGatewayApi = () => fetchPortApi(8005);

// True once nothing answers /api on the agent's port, waiting up to 5 s for
// the sidecar's listeners to go.
async function agentPortClosed() {
  const deadline = Date.now() + 5000;
  for (;;) {
    if ((await fetchPortApi(AGENT_PORT)) === null) return true;
    if (Date.now() > deadline) return false;
    await sleep(250);
  }
}

// Is anything listening on the loopback port at all? A refused
// connection proves "free"; a completed connection — or a timeout,
// where the peer may be slow, non-HTTP or filtering — proves "held".
// (An HTTP null alone distinguishes none of those from a dead port.)
function probeHeld(port) {
  return new Promise((done) => {
    const sock = connect({ host: "127.0.0.1", port });
    const finish = (held) => {
      sock.destroy();
      done(held);
    };
    sock.once("connect", () => finish(true));
    sock.once("error", (error) => finish(error.code !== "ECONNREFUSED"));
    sock.setTimeout(1500, () => finish(true));
  });
}

// Who holds a core port, via this script's own (real) docker: "free"
// (nothing listens), "docker-held" (the service's container), or
// "other-held". A hung docker counts as other-held, never free.
async function classifyPortHolder(port, service) {
  if (!(await probeHeld(port))) return { mode: "free", name: "" };
  const ps = spawnSync(
    "docker",
    ["ps", "--filter", `label=com.docker.compose.service=${service}`, "--filter", `publish=${port}`, "--format", "{{.Names}}"],
    { encoding: "utf8", windowsHide: true, timeout: 10000 }
  );
  const names = ps.status === 0 ? ps.stdout.split(/\r?\n/).map((s) => s.trim()).filter(Boolean) : [];
  return names.length ? { mode: "docker-held", name: names[0] } : { mode: "other-held", name: "" };
}

// One synthetic handoff POST, with exactly the headers the real sign-in
// page sends. Resolves with the status code.
function postHandoff(state, idToken) {
  const body = JSON.stringify({ state, idToken });
  return new Promise((resolvePromise, reject) => {
    const req = request(
      {
        host: "127.0.0.1",
        port: 4321,
        path: "/desktop-sign-in/complete",
        method: "POST",
        headers: {
          Host: "localhost:4321",
          Origin: "http://localhost:4321",
          "Content-Type": "application/json",
          "Content-Length": Buffer.byteLength(body),
          Connection: "close",
        },
      },
      (res) => {
        res.resume();
        res.on("end", () => resolvePromise(res.statusCode));
      }
    );
    req.on("error", reject);
    req.end(body);
  });
}

function readLaunchedUrl() {
  try {
    return readFileSync(fakeUrlFile, "utf8").trim() || null;
  } catch {
    return null;
  }
}

// --- Native windows of the app process -------------------------------------
//
// One fixed PowerShell program. Its only inputs are the app's process id and
// paths this script created.
const WIN32 = String.raw`
param([string]$Mode, [int]$ProcessId, [string]$Arg = "")
$ErrorActionPreference = "Stop"
Add-Type @"
using System; using System.Text; using System.Collections.Generic; using System.Runtime.InteropServices;
public static class NexusSmokeWin {
  delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
  [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr p, EnumProc f, IntPtr l);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] static extern IntPtr GetParent(IntPtr h);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern IntPtr SendMessage(IntPtr h, uint m, IntPtr w, StringBuilder l);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern IntPtr SendMessage(IntPtr h, uint m, IntPtr w, string l);
  [DllImport("user32.dll")] static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  static string Cls(IntPtr h) { var s = new StringBuilder(256); GetClassName(h, s, 256); return s.ToString(); }
  static string Title(IntPtr h) { var s = new StringBuilder(512); GetWindowText(h, s, 512); return s.ToString(); }
  static List<IntPtr> Top(uint pid) {
    var all = new List<IntPtr>();
    EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p); if (p == pid && IsWindowVisible(h)) all.Add(h); return true; }, IntPtr.Zero);
    return all;
  }
  public static IntPtr Dialog(uint pid) { foreach (var h in Top(pid)) if (Cls(h) == "#32770") return h; return IntPtr.Zero; }
  public static string DialogTitle(IntPtr h) { return Title(h); }
  static IntPtr FileNameEdit(IntPtr dlg) {
    IntPtr found = IntPtr.Zero;
    EnumChildWindows(dlg, (h, l) => {
      if (Cls(h) == "Edit" && Cls(GetParent(h)) == "ComboBox") { found = h; return false; }
      return true; }, IntPtr.Zero);
    return found;
  }
  public static string FileName(IntPtr dlg) {
    var e = FileNameEdit(dlg); if (e == IntPtr.Zero) return null;
    var s = new StringBuilder(1024); SendMessage(e, 0x000D, (IntPtr)1024, s); return s.ToString();
  }
  public static bool SetFileName(IntPtr dlg, string path) {
    var e = FileNameEdit(dlg); if (e == IntPtr.Zero) return false;
    SendMessage(e, 0x000C, IntPtr.Zero, path); return true;
  }
  public static void Command(IntPtr dlg, int id) { PostMessage(dlg, 0x0111, (IntPtr)id, IntPtr.Zero); }
  public static int CloseMain(uint pid) {
    int n = 0;
    foreach (var h in Top(pid)) if (Title(h) == "Nexus AI" && Cls(h) != "#32770") { PostMessage(h, 0x0010, IntPtr.Zero, IntPtr.Zero); n++; }
    return n;
  }
}
"@
$deadline = (Get-Date).AddSeconds(20)
function Wait-Dialog { while ((Get-Date) -lt $deadline) { $d = [NexusSmokeWin]::Dialog($ProcessId); if ($d -ne [IntPtr]::Zero) { return $d }; Start-Sleep -Milliseconds 200 }; throw "no dialog" }
switch ($Mode) {
  "cancel" { $d = Wait-Dialog; $t = [NexusSmokeWin]::DialogTitle($d); [NexusSmokeWin]::Command($d, 2); @{ title = $t } | ConvertTo-Json -Compress }
  "save" {
    $d = Wait-Dialog; $t = [NexusSmokeWin]::DialogTitle($d); $n = [NexusSmokeWin]::FileName($d)
    if (-not [NexusSmokeWin]::SetFileName($d, $Arg)) { throw "no file name box" }
    [NexusSmokeWin]::Command($d, 1); @{ title = $t; suggested = $n } | ConvertTo-Json -Compress }
  "close" { @{ closed = [NexusSmokeWin]::CloseMain($ProcessId) } | ConvertTo-Json -Compress }
}
`;

const helper = join(run, "win32.ps1");
function win32(mode, pid, arg = "") {
  return new Promise((done) => {
    const child = spawn("pwsh", ["-NoProfile", "-NonInteractive", "-File", helper, mode, String(pid), arg], {
      windowsHide: true,
    });
    let out = "";
    let err = "";
    child.stdout.on("data", (chunk) => (out += chunk));
    child.stderr.on("data", (chunk) => (err += chunk));
    child.on("close", (code) => {
      try {
        done(code === 0 ? JSON.parse(out.trim()) : { error: err.trim() || `exit ${code}` });
      } catch {
        done({ error: out.trim() });
      }
    });
  });
}

// WebView2 processes started for this run's profile, and nothing else.
function profileProcesses() {
  const out = spawnSync(
    "pwsh",
    [
      "-NoProfile",
      "-NonInteractive",
      "-Command",
      "Get-CimInstance Win32_Process -Filter \"Name='msedgewebview2.exe'\" | ForEach-Object { \"$($_.ProcessId)`t$($_.CommandLine)\" }",
    ],
    { encoding: "utf8", windowsHide: true }
  ).stdout;
  return out
    .split(/\r?\n/)
    .filter((line) => line.toLowerCase().includes(profile.toLowerCase()))
    .map((line) => Number(line.split("\t")[0]));
}

// --- Run ------------------------------------------------------------------------

async function main() {
  if (!existsSync(EXE)) throw new Error(`missing ${EXE}; run cargo build --release in desktop/src-tauri`);
  if (!FAKE_DOCKER) throw new Error("missing the fake_docker example; run cargo test in desktop/src-tauri");
  if (!FAKE_CHROME) throw new Error("missing the fake_chrome example; run cargo build --example fake_chrome in desktop/src-tauri");
  if (await fetchHead("/")) throw new Error("port 4321 is already in use; close the other Nexus AI app first");
  const sidecarMissing = missingSidecarFiles(dirname(EXE), process.env.NEXUS_SIDECAR_DIR, existsSync);
  if (sidecarMissing.length) {
    throw new Error(`missing the bundled agent (${sidecarMissing.join(", ")}); run node rust/stage5/build-sidecar.mjs --out <exe dir>\\sidecar`);
  }

  phase("precondition");
  // Port 8003: free → Start services must start the bundled agent and it
  // must answer /api; held → Start reports agent-port-in-use (the holder is
  // never touched) and the two steps that need the bundled agent skip.
  const agentMode = (await probeHeld(AGENT_PORT)) ? "held" : "free";
  if (agentMode === "held") console.log(`bundled agent steps skipped: port ${AGENT_PORT} held by another program`);
  // Precondition on 8005. When the real stack is up its old Docker gateway
  // holds the port: the run must not touch it, so the app runs anyway and
  // asserts the new startup behavior instead (window opens, status() names
  // the held port), and the steps needing the in-app gateway skip. When
  // 8005 is free the in-app gateway itself must answer /api. (This script's
  // own PATH still resolves the real docker here; the fake only ever
  // fronts the app child's PATH.)
  let gatewayMode = "free";
  let dockerGatewayName = "";
  if ((await fetchGatewayApi()) || (await probeHeld(8005))) {
    const ps = spawnSync(
      "docker",
      ["ps", "--filter", "label=com.docker.compose.service=gateway", "--filter", "publish=8005", "--format", "{{.Names}}"],
      // A hung docker must not stall the precondition: on timeout status
      // is null and the check below counts it as "not the Docker gateway".
      { encoding: "utf8", windowsHide: true, timeout: 10000 }
    );
    const names = ps.status === 0 ? ps.stdout.split(/\r?\n/).map((s) => s.trim()).filter(Boolean) : [];
    if (names.length) {
      gatewayMode = "docker-held";
      dockerGatewayName = names[0];
      console.log("in-app gateway steps skipped: port 8005 held by the Docker gateway");
    } else {
      gatewayMode = "other-held";
      console.log("in-app gateway steps skipped: port 8005 held by another program");
    }
  }

  // The same precondition per core port: free → the embedded listener
  // must answer /api; held → the window still opens, status() names the
  // holder (gateway, then auth, then chat), and the embedded steps for
  // that port skip. Nothing here touches the holder.
  const authHold = await classifyPortHolder(8001, "auth");
  const chatHold = await classifyPortHolder(8002, "chat");
  const authMode = authHold.mode;
  const chatMode = chatHold.mode;
  if (authMode !== "free") {
    console.log(`embedded auth steps skipped: port 8001 held (${authMode === "docker-held" ? "the old Docker auth service" : "another program"})`);
  }
  if (chatMode !== "free") {
    console.log(`embedded chat steps skipped: port 8002 held (${chatMode === "docker-held" ? "the old Docker chat service" : "another program"})`);
  }

  rmSync(run, { recursive: true, force: true });
  for (const dir of [profile, bin, project, dirname(saved), pfDir, pf86Dir, dirname(chromeExe)]) {
    mkdirSync(dir, { recursive: true });
  }
  copyFileSync(FAKE_DOCKER, join(bin, "docker.exe"));
  copyFileSync(FAKE_CHROME, chromeExe);
  writeFileSync(helper, WIN32);

  // The child's environment, with the three Chrome roots replaced (each at
  // most once, whatever case they arrived in) by this run's own folders.
  const childEnv = {};
  for (const [key, value] of Object.entries(process.env)) {
    // ProgramW6432 goes too: with it in the block, Windows forces the real
  // ProgramFiles back onto the child and the fake Chrome is never reached.
  if (!["programfiles", "programfiles(x86)", "localappdata", "programw6432"].includes(key.toLowerCase())) {
      childEnv[key] = value;
    }
  }
  // The real docker, resolved from this script's own PATH (the child's
  // PATH puts the fake first). The fake passes only `run` invocations —
  // the attendance verifier's isolated runner — through to it, so the
  // optional live edit below executes for real; compose stays faked.
  const realDocker = spawnSync("where.exe", ["docker.exe"], { encoding: "utf8" }).stdout
    ?.split(/\r?\n/)
    .find(Boolean);
  Object.assign(childEnv, {
    NEXUS_USER_DATA: profile,
    PATH: `${bin};${process.env.PATH}`,
    ...(realDocker ? { NEXUS_REAL_DOCKER: realDocker } : {}),
    NEXUS_FAKE_DOCKER: "ok",
    NEXUS_FAKE_DOCKER_LOG: fakeLog,
    // In docker-held mode the app's own `docker ps` (fronted by the fake)
    // must report the held port the way the real check just did.
    ...(gatewayMode === "docker-held" ? { NEXUS_FAKE_DOCKER_PS: dockerGatewayName } : {}),
    ...(authMode === "docker-held" ? { NEXUS_FAKE_DOCKER_PS_AUTH: authHold.name } : {}),
    ...(chatMode === "docker-held" ? { NEXUS_FAKE_DOCKER_PS_CHAT: chatHold.name } : {}),
    ProgramFiles: pfDir,
    "ProgramFiles(x86)": pf86Dir,
    LOCALAPPDATA: localAppData,
    NEXUS_FAKE_CHROME_URL_FILE: fakeUrlFile,
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${CDP_PORT}`,
  });

  const app = spawn(EXE, [], {
    env: childEnv,
    stdio: ["ignore", "pipe", "pipe"],
  });
  // Captured only so the run can prove no token ever reached an output.
  let appOutput = "";
  let appErrors = "";
  app.stdout.on("data", (chunk) => { appOutput = (appOutput + chunk).slice(-1_000_000); });
  app.stderr.on("data", (chunk) => { appErrors = (appErrors + chunk).slice(-1_000_000); });
  let browser = null;
  let liveToken = null;
  try {
    browser = await until("the WebView2 debugging endpoint", 30000, () =>
      chromium.connectOverCDP(`http://127.0.0.1:${CDP_PORT}`)
    );
    const page = await until("the app document", 30000, async () =>
      browser.contexts().flatMap((c) => c.pages()).find((p) => p.url() === APP_DOCUMENT)
    );
    await page.waitForFunction(() => document.readyState === "complete");

    phase("document");
    // The document and the window.
    const head = await fetchHead("/");
    step("served from http://localhost:4321/", page.url() === APP_DOCUMENT, page.url());
    step(
      "document carries COOP same-origin-allow-popups",
      head?.headers["cross-origin-opener-policy"] === "same-origin-allow-popups"
    );
    const shape = await page.evaluate(() => ({
      title: document.title,
      width: window.innerWidth,
      height: window.innerHeight,
      keys: window.nexus ? Object.keys(window.nexus).sort().join(",") : null,
      frozen: Object.isFrozen(window.nexus),
      globalTauri: "__TAURI__" in window,
    }));
    step("window is 1440x900", shape.width === 1440 && shape.height === 900, `${shape.width}x${shape.height}`);
    step("bridge exposes exactly the nine actions", shape.keys === BRIDGE_FUNCTIONS, shape.keys);
    step("bridge is frozen", shape.frozen);
    step("no global Tauri API", !shape.globalTauri);

    phase("initial-status");
    // The four actions. status() depends on who holds 8005/8001/8002
    // (precondition, gateway→auth→chat precedence): all free → the
    // in-app gateway answers /api, and with no folder configured yet
    // the gate fails closed (choose-first detail) even though every
    // /api answers; any held → the window opened anyway and the gate
    // reports the held port (even when the old service answers /api).
    if (gatewayMode === "free" && authMode === "free" && chatMode === "free") {
      const api = await until("the in-app gateway", 15000, async () => {
        const got = await fetchGatewayApi();
        return got?.status === 200 && got.body.trim() === '{"msg":"gateway"}' ? got : undefined;
      });
      step("the in-app gateway answers GET http://localhost:8005/api", true, api.body.trim());
      const status = await page.evaluate(() => window.nexus.status());
      step(
        "status() returns the RC3 shape",
        typeof status.reachable === "boolean" && typeof status.detail === "string" && status.projectFolder === null,
        JSON.stringify(status)
      );
      step(
        "status() fails closed until a project folder is configured",
        status.reachable === false && status.detail === "Choose the Nexus AI project folder first.",
        status.detail
      );
    } else {
      const expected =
        gatewayMode === "docker-held"
          ? OLD_GATEWAY_DETAIL
          : gatewayMode === "other-held"
            ? OTHER_PROGRAM_DETAIL
            : authMode === "docker-held"
              ? OLD_AUTH_DETAIL
              : authMode === "other-held"
                ? OTHER_AUTH_DETAIL
                : chatMode === "docker-held"
                  ? OLD_CHAT_DETAIL
                  : OTHER_CHAT_DETAIL;
      const status = await until("the held-port status", 15000, async () => {
        const got = await page.evaluate(() => window.nexus.status());
        return got.reachable === false && got.detail === expected ? got : undefined;
      });
      step(
        "status() returns the RC3 shape",
        typeof status.reachable === "boolean" && typeof status.detail === "string" && status.projectFolder === null,
        JSON.stringify(status)
      );
      step(
        "the window opens and status() reports the held port",
        true,
        status.detail
      );
    }
    phase("embedded-core");
    // The embedded core listeners, per port: free → each must answer its
    // own /api (the app bound it); held → explicit SKIP (needs the real
    // stack retired first; this run never touches the holder).
    for (const [svc, port, hello, mode] of [
      ["auth", 8001, "Hello from Auth", authMode],
      ["chat", 8002, "Hello from Chat", chatMode],
    ]) {
      if (mode === "free") {
        const api = await until(`the embedded ${svc}`, 15000, async () => {
          const got = await fetchPortApi(port);
          return got?.status === 200 && got.body.includes(hello) ? got : undefined;
        });
        step(`the embedded ${svc} answers GET /api on ${port}`, true, api.body.trim());
      } else {
        skip(
          `the embedded ${svc} answers GET /api on ${port}`,
          `port ${port} held by ${mode === "docker-held" ? `the old Docker ${svc} service` : "another program"} (real stack untouched)`
        );
      }
    }
    phase("start-services");
    const noFolder = await page.evaluate(() => window.nexus.startServices());
    step("startServices() without a folder", noFolder.code === "no-project-folder", noFolder.message);
    const noFolderStop = await page.evaluate(() => window.nexus.stopServices());
    step("stopServices() without a folder", noFolderStop.code === "no-project-folder", noFolderStop.message);

    const pending = page.evaluate(() => window.nexus.pickProjectFolder());
    const dialog = await win32("cancel", app.pid);
    const cancelled = await pending;
    step("pickProjectFolder() opens the native picker", dialog.title === "Select the Nexus AI project folder", dialog.title ?? dialog.error);
    step("cancelling the picker", cancelled.ok === false && cancelled.code === "cancelled", cancelled.message);

    // The temp project gets synthetic gateway and auth envs so
    // startServices can load the gateway's and the core's configs after
    // the (faked) compose runs; the Mongo URI is a synthetic closed
    // loopback endpoint (loading never connects) and the root .env is
    // left absent for the app to create the service key in. The agent's
    // env is synthetic too: the sidecar needs no database, Redis or Chroma.
    mkdirSync(join(project, "backend", "gateway"), { recursive: true });
    writeFileSync(join(project, "backend", "gateway", ".env"), "JWT_SECRET=tauri-smoke-synthetic\n");
    mkdirSync(join(project, "backend", "services", "auth"), { recursive: true });
    writeFileSync(
      join(project, "backend", "services", "auth", ".env"),
      "MONGO_URI=mongodb://127.0.0.1:1/nexus-smoke-test\nFIREBASE_PROJECT_ID=nexus-smoke-project\n"
    );
    mkdirSync(join(project, "backend", "services", "agent"), { recursive: true });
    writeFileSync(join(project, "backend", "services", "agent", ".env"), syntheticAgentEnv());
    writeFileSync(join(profile, "settings.json"), JSON.stringify({ projectFolder: project }, null, 2));
    // Start returns after the agent is healthy, which can take the app's whole
    // 120 s wait on a cold Node start; page.evaluate has no timeout of its own.
    const started = await withDeadline(page.evaluate(() => window.nexus.startServices()), START_WAIT_MS, "startServices()");
    // While started, the bundled agent answers its own /api on 8003.
    const agentUp =
      agentMode === "free" && started.code === "started"
        ? await until("the bundled agent", 15000, async () => {
            const got = await fetchPortApi(AGENT_PORT);
            return isAgentHealthy(got) ? got : undefined;
          }).catch(() => null)
        : null;
    const stopped = await page.evaluate(() => window.nexus.stopServices());
    const agentDown = agentMode === "free" ? await agentPortClosed() : null;
    // Only the calls made in the project folder, in order. (In docker-held
    // mode the app also logs its background `docker ps` retries from its
    // own working folder; those are not service commands.)
    const projectCalls = projectCallsFrom(existsSync(fakeLog) ? readFileSync(fakeLog, "utf8") : "", project);
    const startCheck = checkStart(started, projectCalls, agentMode === "free" ? "started" : "agent-port-in-use");
    step(
      "startServices() retires gateway/auth/chat/cookbook, runs no compose up, and starts the bundled agent",
      startCheck.ok,
      startCheck.detail
    );
    if (agentMode === "free") {
      step("the bundled agent answers GET /api on 8003 while started", isAgentHealthy(agentUp), agentUp ? agentUp.body.trim() : "no answer");
    } else {
      skip("the bundled agent answers GET /api on 8003 while started", `port ${AGENT_PORT} held by another program (left untouched)`);
    }
    const stopCheck = checkStop(stopped, projectCalls);
    step("stopServices() runs compose stop in the folder", stopCheck.ok, stopCheck.detail);
    if (agentMode === "free") {
      step("port 8003 is closed after stopServices()", agentDown === true, agentDown ? "closed" : "still answering");
    } else {
      skip("port 8003 is closed after stopServices()", `port ${AGENT_PORT} held by another program (not this app's to release)`);
    }
    const tempRootEnv = join(project, ".env");
    const keyOK =
      existsSync(tempRootEnv) &&
      /^NEXUS_SERVICE_KEY=[A-Za-z0-9_-]{43}$/m.test(readFileSync(tempRootEnv, "utf8"));
    step("startServices() ensures the service key in the temp project's .env", keyOK, keyOK ? "one 43-char base64url key line" : "no valid key line");
    const afterStatus = await page.evaluate(() => window.nexus.status());
    step("status() reads the configured folder", afterStatus.projectFolder === project, afterStatus.projectFolder);

    phase("bridge-ipc");
    // Direct IPC without the lease.
    const raw = await page.evaluate(async () => {
      const invoke = window.__TAURI_INTERNALS__.invoke;
      const attempt = (cmd, args) => invoke(cmd, args).then((v) => ({ ok: v }), (e) => ({ err: String(e) }));
      return {
        claim: await attempt("nexus_claim", {}),
        noLease: await attempt("nexus_status", {}),
        badLease: await attempt("nexus_status", { lease: "A".repeat(43) }),
        signInNoLease: await attempt("nexus_sign_in", {}),
        signInBadLease: await attempt("nexus_sign_in", { lease: "A".repeat(43) }),
        signInCancelBad: await attempt("nexus_sign_in_cancel", { lease: "A".repeat(43) }),
        attOpenNoLease: await attempt("nexus_attendance_open", {}),
        attOpenBad: await attempt("nexus_attendance_open", { lease: "A".repeat(43) }),
        attSaveBad: await attempt("nexus_attendance_save", {
          lease: "A".repeat(43),
          request: { snapshotId: "snap-00000000000000000000000000000000", record: { student: "Alex Demo", status: "present" } },
        }),
        attEditBad: await attempt("nexus_attendance_edit", {
          lease: "A".repeat(43),
          request: { snapshotId: "snap-00000000000000000000000000000000", brief: "Add an Absent view" },
        }),
        plugin: await attempt("plugin:window|close", { label: "main" }),
      };
    });
    step("a second claim is refused", raw.claim.ok === null, JSON.stringify(raw.claim));
    step("a command without the lease is refused", "err" in raw.noLease, raw.noLease.err);
    step("a command with a wrong lease is refused", "err" in raw.badLease, raw.badLease.err);
    step("core plugins are not granted", "err" in raw.plugin, raw.plugin.err);
    // A missing lease argument is refused by Tauri's own argument check;
    // a wrong one reaches the command and gets RC3's unavailable object.
    // Either way: no token.
    step(
      "attendance IPC without/with a wrong lease is refused",
      "err" in raw.attOpenNoLease &&
        ["attOpenBad", "attSaveBad", "attEditBad"].every(
          (k) => raw[k].ok?.ok === false && raw[k].ok?.code === "not-authenticated" && !("snapshot" in raw[k].ok)
        ),
      JSON.stringify({ noLease: raw.attOpenNoLease, openBad: raw.attOpenBad, saveBad: raw.attSaveBad, editBad: raw.attEditBad })
    );

    step(
      "sign-in IPC without the lease gets no token",
      "err" in raw.signInNoLease &&
        ["signInBadLease", "signInCancelBad"].every(
          (k) => raw[k].ok?.ok === false && raw[k].ok?.code === "unavailable" && !("idToken" in raw[k].ok)
        ),
      JSON.stringify({ noLease: raw.signInNoLease, badLease: raw.signInBadLease, cancelBad: raw.signInCancelBad })
    );

    // A sandboxed preview frame, as BuildView and CodePreview create them.
    await page.evaluate(() => {
      const frame = document.createElement("iframe");
      frame.id = "nexus-smoke-preview";
      frame.setAttribute("sandbox", "allow-scripts allow-forms");
      frame.srcdoc = "<!doctype html><p>preview</p>";
      document.body.appendChild(frame);
    });
    const preview = await until("the preview frame", 10000, async () => {
      const frame = page.frames().find((f) => f !== page.mainFrame() && f.url() === "about:srcdoc");
      if (!frame) return undefined;
      await frame.waitForLoadState();
      return frame;
    });
    const framed = await preview.evaluate(async () => {
      const result = { nexus: typeof window.nexus, origin: window.origin, parent: null, calls: {} };
      try {
        result.parent = typeof window.parent.nexus;
      } catch (e) {
        result.parent = `blocked: ${e.name}`;
      }
      const internals = window.__TAURI_INTERNALS__;
      result.internals = typeof internals;
      // The postMessage transport, which carries the top document's URL.
      result.ipc = typeof window.ipc;
      result.webview = typeof window.chrome?.webview?.postMessage;
      if (internals && typeof internals.invoke === "function") {
        const attempt = (cmd, args) =>
          Promise.race([
            internals.invoke(cmd, args).then((v) => ({ ok: v }), (e) => ({ err: String(e) })),
            new Promise((done) => setTimeout(() => done({ err: "no answer in 5 s" }), 5000)),
          ]);
        result.calls.claim = await attempt("nexus_claim", {});
        result.calls.status = await attempt("nexus_status", { lease: "A".repeat(43) });
        result.calls.pick = await attempt("nexus_pick_project_folder", { lease: "" });
        result.calls.signIn = await attempt("nexus_sign_in", { lease: "A".repeat(43) });
        result.calls.signInCancel = await attempt("nexus_sign_in_cancel", { lease: "A".repeat(43) });
        result.calls.attOpen = await attempt("nexus_attendance_open", { lease: "A".repeat(43) });
        result.calls.attSave = await attempt("nexus_attendance_save", {
          lease: "A".repeat(43),
          request: { snapshotId: "snap-00000000000000000000000000000000", record: { student: "Alex Demo", status: "present" } },
        });
        result.calls.attEdit = await attempt("nexus_attendance_edit", {
          lease: "A".repeat(43),
          request: { snapshotId: "snap-00000000000000000000000000000000", brief: "Add an Absent view" },
        });
      }
      // Force Tauri's own fallback: when fetch rejects, its invoke resends
      // over postMessage with the frame's real invoke key.
      if (internals && typeof internals.invoke === "function") {
        window.fetch = () => Promise.reject(new TypeError("blocked by the smoke"));
        const fallback = (cmd, args) =>
          Promise.race([
            internals.invoke(cmd, args).then((v) => ({ ok: v }), (e) => ({ err: String(e) })),
            new Promise((done) => setTimeout(() => done({ err: "no answer in 5 s" }), 5000)),
          ]);
        result.calls.fallbackClaim = await fallback("nexus_claim", {});
        result.calls.fallbackStatus = await fallback("nexus_status", { lease: "A".repeat(43) });
      }
      // A hand-built message on the postMessage transport. The native side
      // sees the top document's URL for it, so only the lease can stop it.
      if (typeof window.chrome?.webview?.postMessage === "function" && internals) {
        result.calls.forged = await Promise.race([
          new Promise((done) => {
            const ok = internals.transformCallback((v) => done({ ok: v }), true);
            const err = internals.transformCallback((e) => done({ err: String(e) }), true);
            window.chrome.webview.postMessage(
              JSON.stringify({ cmd: "nexus_claim", callback: ok, error: err, payload: {}, __TAURI_INVOKE_KEY__: "guess" })
            );
          }),
          new Promise((done) => setTimeout(() => done({ err: "no answer in 5 s" }), 5000)),
        ]);
      }
      return result;
    });
    step("preview frame has no bridge", framed.nexus === "undefined", JSON.stringify({ nexus: framed.nexus, origin: framed.origin }));
    step("preview frame cannot reach the parent bridge", String(framed.parent).startsWith("blocked"), framed.parent);
    const frameCalls = Object.entries(framed.calls);
    const frameRefused = frameCalls
      .filter(([k]) => !k.startsWith("signIn") && !k.startsWith("att"))
      .every(([, r]) => !("ok" in r) || r.ok === null);
    // The attendance commands answer a leaseless caller with the
    // not-authenticated object rather than a rejection, so there the
    // refusal is: no snapshot, no data.
    const frameAttendanceSafe = ["attOpen", "attSave", "attEdit"].every((k) => {
      const r = framed.calls[k];
      return (
        !r ||
        "err" in r ||
        (r.ok?.ok === false && r.ok?.code === "not-authenticated" && !("snapshot" in r.ok))
      );
    });
    // The sign-in commands answer a leaseless caller with the unavailable
    // object rather than a rejection, so there the refusal is: no token.
    const frameSignInSafe = ["signIn", "signInCancel"].every((k) => {
      const r = framed.calls[k];
      return !r || "err" in r || (r.ok?.ok === false && !("idToken" in r.ok));
    });
    step(
      "preview frame raw IPC is refused",
      frameRefused && frameSignInSafe && frameAttendanceSafe,
      `internals ${framed.internals}, window.ipc ${framed.ipc}, chrome.webview ${framed.webview}; ${frameCalls.map(([k, r]) => `${k}: ${r.err ?? JSON.stringify(r.ok)}`).join("; ")}`
    );
    await page.evaluate(() => document.getElementById("nexus-smoke-preview").remove());
    const stillHeld = await page.evaluate(() =>
      window.nexus.status().then((s) => s.projectFolder, (e) => `rejected: ${e}`)
    );
    step("the app document keeps its lease after the frame's attempts", stillHeld === project, stillHeld);

    phase("sign-in-handoff");
    // Browser sign-in handoff. The trusted-Chrome launch goes to the fake
    // chrome.exe in this run's LOCALAPPDATA, which records the URL it was
    // given; the synthetic token below is then POSTed exactly as the real
    // sign-in page posts it. No real browser ever opens, and no real
    // Google login happens — that needs a human at a browser.
    const signInPage = await fetchWithHost("/desktop-sign-in.html", "localhost:4321");
    step(
      "sign-in page serves on its exact path and host, with its CSP",
      signInPage?.status === 200 &&
        (signInPage.headers["content-security-policy"] || "").includes("default-src 'none'") &&
        signInPage.headers["referrer-policy"] === "no-referrer"
    );
    const signInQuery = await fetchWithHost("/desktop-sign-in.html?x=1", "localhost:4321");
    step("sign-in page with a query is refused", signInQuery?.status === 404, String(signInQuery?.status));
    const signInWrongHost = await fetchWithHost("/desktop-sign-in.html", "127.0.0.1:4321");
    step("sign-in page on another Host is refused", signInWrongHost?.status === 404, String(signInWrongHost?.status));

    const beginSignIn = async () => {
      rmSync(fakeUrlFile, { force: true });
      await page.evaluate(() => {
        window.__smokeSignIn = window.nexus.signIn().then(
          (result) => { window.__smokeSignInResult = result; return result; },
          (error) => { window.__smokeSignInResult = { error: String(error) }; return window.__smokeSignInResult; }
        );
      });
      return new URL(await until("the fake Chrome launch", 10000, async () => readLaunchedUrl()));
    };

    const launched1 = await beginSignIn();
    const state1 = launched1.hash.slice(1);
    step(
      "signIn() launches the trusted Chrome URL with a 43-character fragment",
      launched1.origin === "http://localhost:4321" &&
        launched1.pathname === "/desktop-sign-in.html" &&
        launched1.search === "" &&
        /^[A-Za-z0-9_-]{43}$/.test(state1),
      `${launched1.origin}${launched1.pathname}`
    );
    const accepted = await postHandoff(state1, "aaa.bbb.ccc");
    step("a synthetic handoff POST is accepted once", accepted === 204, String(accepted));
    const signInResult = await page.evaluate(() => window.__smokeSignIn);
    step(
      "signIn() resolves the synthetic token to its own document",
      signInResult?.ok === true && signInResult?.idToken === "aaa.bbb.ccc",
      JSON.stringify(signInResult)
    );
    const replay = await postHandoff(state1, "aaa.bbb.ccc");
    step("replaying the handoff is refused", replay === 400, String(replay));

    const launched2 = await beginSignIn();
    const state2 = launched2.hash.slice(1);
    const cancelResult = await page.evaluate(() => window.nexus.cancelSignIn());
    step("cancelSignIn() while pending answers ok", cancelResult?.ok === true, JSON.stringify(cancelResult));
    const cancelledResult = await page.evaluate(() => window.__smokeSignIn);
    step(
      "a cancelled signIn() resolves cancelled",
      cancelledResult?.ok === false && cancelledResult?.code === "cancelled",
      JSON.stringify(cancelledResult)
    );
    const afterCancel = await postHandoff(state2, "aaa.bbb.ccc");
    step("a handoff after cancellation is refused", afterCancel === 400, String(afterCancel));

    const launched3 = await beginSignIn();
    const state3 = launched3.hash.slice(1);
    phase("reload-lease");
    await page.reload();
    await page.waitForFunction(() => window.nexus && document.readyState === "complete");
    const afterReload = await postHandoff(state3, "aaa.bbb.ccc");
    step("a handoff for a pre-reload attempt is refused", afterReload === 400, String(afterReload));
    const reloadedStatus = await page.evaluate(() => window.nexus.status().then((s) => typeof s.reachable));
    step("the reloaded document can call the bridge again", reloadedStatus === "boolean");

    phase("navigation");
    // Navigation and popups.
    await page.evaluate(() => {
      window.location.href = "https://example.com/";
    });
    await sleep(1500);
    step("foreign navigation is blocked", page.url() === APP_DOCUMENT, page.url());
    const opened = await page.evaluate(() => window.open("file:///C:/Windows/") === null);
    step("non-http popup is denied", opened);
    const popupPage = page.context().waitForEvent("page", { timeout: 10000 }).catch(() => null);
    await page.evaluate(() => {
      window.__smokePopup = window.open("/index.html", "_blank", "width=520,height=640");
    });
    const popup = await popupPage;
    if (popup) {
      await popup.waitForLoadState().catch(() => {});
      const inPopup = await popup.evaluate(() => ({
        nexus: typeof window.nexus,
        internals: typeof window.__TAURI_INTERNALS__,
        opener: window.opener !== null,
      }));
      step("app popup opens with a live opener", inPopup.opener, JSON.stringify(inPopup));
      step("app popup has no bridge or IPC", inPopup.nexus === "undefined" && inPopup.internals === "undefined");
      await page.evaluate(() => window.__smokePopup?.close());
    } else {
      step("app popup opens", false, "no popup target appeared");
    }

    phase("download");
    // Blob download through the native Save As.
    //
    // Playwright takes over downloads when it attaches (it sends
    // Browser.setDownloadBehavior), which hides them from WebView2's own
    // DownloadStarting event and so from the app. Hand them back first.
    const cdp = await browser.newBrowserCDPSession();
    await cdp.send("Browser.setDownloadBehavior", { behavior: "default" });
    await cdp.detach();
    const download = page.evaluate(() => {
      const url = URL.createObjectURL(new Blob(["nexus smoke\n"], { type: "text/plain" }));
      const a = document.createElement("a");
      a.href = url;
      a.download = "nexus smoke.txt";
      document.body.appendChild(a);
      a.click();
      a.remove();
    });
    const save = await win32("save", app.pid, saved);
    await download;
    step("blob download opens Save As with the suggested name", save.title === "Save file" && save.suggested === "nexus smoke.txt", JSON.stringify(save));
    const written = await until("the saved file", 10000, async () => existsSync(saved) && readFileSync(saved, "utf8"));
    step("the file is written where the user chose", written === "nexus smoke\n");

    // A reload replaces the document and its lease.
    await page.reload();
    await page.waitForFunction(() => window.nexus && document.readyState === "complete");
    const reloaded = await page.evaluate(() => window.nexus.status().then((s) => typeof s.reachable));
    step("a reloaded document gets a fresh lease", reloaded === "boolean");

    phase("attendance");
    // Attendance with no session: the not-authenticated answer needs no
    // gateway at all, so it runs in every mode. The store stays under
    // this run's temp NEXUS_USER_DATA profile.
    const signedOut = await page.evaluate(() => window.nexus.attendanceOpen());
    step(
      "signed-out attendanceOpen() is not-authenticated",
      signedOut?.ok === false && signedOut?.code === "not-authenticated",
      JSON.stringify(signedOut)
    );

    // The live-session steps (cookie read under a real session, save,
    // reopen, optional edit) need the in-app gateway on 8005 configured
    // against the session store. In docker-held mode the app's gateway is
    // not listening at all; in free mode it is unconfigured against any
    // real session on this temp profile (no real project folder). Either
    // way they skip here and are covered by the Task 5 proof.
    const liveReason =
      gatewayMode === "docker-held"
        ? "port 8005 held by the Docker gateway; the in-app gateway is not listening"
        : gatewayMode === "other-held"
          ? "port 8005 held by another program; the in-app gateway is not listening"
          : "the in-app gateway is unconfigured against a real session store on this temp profile";
    skip("live cookie read: attendanceOpen() under a live session", liveReason);
    skip("live attendanceSave()/reopen/edit under a live session", liveReason);

    phase("token-scan");
    // The synthetic token must exist only in this script's memory and in
    // the one resolved result above: no run file, no app output.
    let leaked =
      appOutput.includes("aaa.bbb.ccc") ||
      appErrors.includes("aaa.bbb.ccc") ||
      (liveToken && (appOutput.includes(liveToken) || appErrors.includes(liveToken)))
        ? "app output"
        : null;
    if (!leaked) {
      const needles = [Buffer.from("aaa.bbb.ccc"), ...(liveToken ? [Buffer.from(liveToken)] : [])];
      const walk = (dir) => {
        for (const entry of readdirSync(dir, { withFileTypes: true })) {
          const path = join(dir, entry.name);
          if (entry.isDirectory()) walk(path);
          else {
            try {
              const bytes = readFileSync(path);
              if (needles.some((needle) => bytes.includes(needle))) { leaked = path; return; }
            } catch {}
          }
          if (leaked) return;
        }
      };
      walk(run);
    }
    step("the synthetic token appears in no file or output of the run", leaked === null, leaked ?? "");
  } catch (error) {
    // Remember the failing section before teardown relabels anything.
    smokePhase.error = error;
    throw error;
  } finally {
    if (!smokePhase.error) phase("close-main-window");
    await browser?.close().catch(() => {});
    // Register interest in the exit BEFORE posting the close: registering
    // afterwards races a fast-exiting app and would report a spurious hang.
    const appExited = new Promise((done) => {
      if (app.exitCode !== null || app.signalCode !== null) done(true);
      else app.once("exit", () => done(true));
    });
    const closeIssuedAt = Date.now();
    await win32("close", app.pid);
    const exited = await Promise.race([appExited, sleep(15000).then(() => false)]);
    const hostExitedAt = exited ? Date.now() : null;
    if (!exited) app.kill();
    step("app exits when its window closes", exited);
    if (!smokePhase.error) phase("webview2-teardown");
    // WebView2's browser process exits on its own after its host; with the
    // debugging port open it can take several seconds more. The relative
    // timings below are diagnostic only: the wait bound and the
    // assertion are unchanged.
    const waitedFrom = Date.now();
    let left = profileProcesses();
    while (left.length && Date.now() - waitedFrom < 30000) {
      await sleep(500);
      left = profileProcesses();
    }
    const webviewGoneAt = left.length === 0 ? Date.now() : null;
    step(
      "no WebView2 process of this run is left",
      left.length === 0,
      left.length
        ? left.join(",")
        : `host exit ${hostExitedAt === null ? "?" : hostExitedAt - closeIssuedAt} ms after close; webview2 gone ${webviewGoneAt - closeIssuedAt} ms after close`
    );
    // Only processes whose command line names this run's private profile.
    for (const pid of left) {
      try {
        process.kill(pid);
      } catch {}
    }
    let port = await fetchHead("/");
    const portDeadline = Date.now() + 10000;
    while (port !== null && Date.now() < portDeadline) {
      await sleep(250);
      port = await fetchHead("/");
    }
    step("port 4321 is released", port === null);
    // The embedded core ports are released with the app — but only the
    // ones this run bound (free at the precondition). Held ports stay
    // with their real holders, untouched, and skip explicitly.
    for (const [svc, svcPort, mode] of [
      ["auth", 8001, authMode],
      ["chat", 8002, chatMode],
    ]) {
      if (mode !== "free") {
        skip(`port ${svcPort} is released`, `held (${mode}); not this app's to release (real stack untouched)`);
        continue;
      }
      let held = await fetchPortApi(svcPort);
      const releaseDeadline = Date.now() + 10000;
      while (held !== null && Date.now() < releaseDeadline) {
        await sleep(250);
        held = await fetchPortApi(svcPort);
      }
      step(`port ${svcPort} is released`, held === null, svc);
    }
    rmSync(run, { recursive: true, force: true, maxRetries: 5, retryDelay: 500 });
  }
}

try {
  await main();
} catch (error) {
  step("smoke ran to completion", false, `[phase=${smokePhase.label}] ${error.message}`);
}
const failed = steps.filter((s) => !s.ok).length;
const skipped = steps.filter((s) => s.skipped).length;
const passed = steps.length - failed - skipped;
console.log(`\nPASS ${passed}  SKIP ${skipped}  FAIL ${failed}`);
console.log(`${passed}/${steps.length - failed} passed (${skipped} skipped)`);
process.exit(failed ? 1 : 0);
