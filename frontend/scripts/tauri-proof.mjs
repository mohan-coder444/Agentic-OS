// Tauri adapter for the desktop attendance proof.
//
// Launches the release executable with a disposable profile, attaches
// Playwright over CDP (enabled for this child only, through WebView2's
// environment variable), and closes only what this run started.
//
// Data location (controller ruling): the child gets
//   NEXUS_USER_DATA=<profileDir>
//   APPDATA=<profileDir>/appdata
//   LOCALAPPDATA=<profileDir>/localappdata
// so settings, the attendance store (<profileDir>/attendance/...) and
// WebView2 storage (<profileDir>/webview2) all stay inside the profile.

import { chromium } from "playwright";
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import net from "node:net";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";

const APP_PORT = 4321;
const APP_DOCUMENT = "http://localhost:4321/";

const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

export function buildChildEnv(profileDir, cdpPort, baseEnv = process.env) {
  const overrides = new Map([
    ["nexus_user_data", profileDir],
    ["appdata", join(profileDir, "appdata")],
    ["localappdata", join(profileDir, "localappdata")],
    ["webview2_additional_browser_arguments", `--remote-debugging-port=${cdpPort}`],
  ]);
  const env = {};
  for (const [key, value] of Object.entries(baseEnv || {})) {
    if (overrides.has(key.toLowerCase())) continue;
    if (value !== undefined) env[key] = String(value);
  }
  env.NEXUS_USER_DATA = profileDir;
  env.APPDATA = join(profileDir, "appdata");
  env.LOCALAPPDATA = join(profileDir, "localappdata");
  env.WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = `--remote-debugging-port=${cdpPort}`;
  return env;
}

export function selectProfileProcessIds(entries, profileDir) {
  if (!entries || !profileDir) return [];
  const needle = String(profileDir).toLowerCase();
  const seen = new Set();
  const result = [];
  const consider = (pid, text) => {
    const id = Number(pid);
    if (!Number.isInteger(id) || id <= 0) return;
    if (!String(text || "").toLowerCase().includes(needle)) return;
    if (seen.has(id)) return;
    seen.add(id);
    result.push(id);
  };
  for (const entry of entries) {
    if (typeof entry === "string") {
      const match = entry.match(/^\s*(\d+)\s*\t/);
      if (match) consider(match[1], entry);
    } else if (entry && typeof entry === "object") {
      const text = entry.commandLine ?? entry.CommandLine ?? entry.cmdline ?? entry.Commandline ?? "";
      consider(entry.pid ?? entry.ProcessId ?? entry.id, text);
    }
  }
  return result;
}

let lastPort = null;
export async function pickFreePort() {
  for (let attempt = 0; attempt < 10; attempt += 1) {
    const port = await new Promise((done, reject) => {
      const server = net.createServer();
      server.once("error", reject);
      server.listen(0, "127.0.0.1", () => {
        const address = server.address();
        const picked = address && typeof address === "object" ? address.port : 0;
        server.close(() => done(picked));
      });
    });
    if (port && port !== lastPort) {
      lastPort = port;
      return port;
    }
    lastPort = port;
  }
  return lastPort;
}

// Decision for the real-profile timestamp check in the proof's finally:
// Tauri mode must FAIL when the real profile changed; Electron mode uses
// the real profile by design, so it stays a note. Unchanged is "ok" in
// both modes and must add no step (the 29 baseline names stay identical).
export function realProfileVerdict({ tauri, before, after }) {
  const changed = (before || 0) !== (after || 0);
  if (!changed) return "ok";
  return tauri ? "fail" : "note";
}

function profileProcessIds(profileDir) {
  const result = spawnSync(
    "pwsh",
    [
      "-NoProfile",
      "-NonInteractive",
      "-Command",
      "Get-CimInstance Win32_Process -Filter \"Name='msedgewebview2.exe'\" | ForEach-Object { \"$($_.ProcessId)`t$($_.CommandLine)\" }",
    ],
    { encoding: "utf8", windowsHide: true, timeout: 30000 },
  );
  return selectProfileProcessIds((result.stdout || "").split(/\r?\n/), profileDir);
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
    await sleep(250);
  }
  return false;
}

// One fixed PowerShell program to WM_CLOSE the app's own "Nexus AI" window
// (same technique as frontend/scripts/smoke-tauri.mjs).
const WIN32_CLOSE = String.raw`
param([string]$Mode, [int]$ProcessId, [string]$Arg = "")
$ErrorActionPreference = "Stop"
Add-Type @"
using System; using System.Text; using System.Collections.Generic; using System.Runtime.InteropServices;
public static class NexusProofWin {
  delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  static string Cls(IntPtr h) { var s = new StringBuilder(256); GetClassName(h, s, 256); return s.ToString(); }
  static string Title(IntPtr h) { var s = new StringBuilder(512); GetWindowText(h, s, 512); return s.ToString(); }
  public static int CloseMain(uint pid) {
    int n = 0;
    EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p); if (p == pid && IsWindowVisible(h) && Title(h) == "Nexus AI" && Cls(h) != "#32770") { PostMessage(h, 0x0010, IntPtr.Zero, IntPtr.Zero); n++; } return true; }, IntPtr.Zero);
    return n;
  }
}
"@
switch ($Mode) {
  "close" { @{ closed = [NexusProofWin]::CloseMain($ProcessId) } | ConvertTo-Json -Compress }
}
`;

function win32Close(pid) {
  return new Promise((done) => {
    const helper = join(
      tmpdir(),
      `nexus-tauri-proof-win-${process.pid}-${Date.now()}-${Math.floor(Math.random() * 1e9)}.ps1`,
    );
    try {
      writeFileSync(helper, WIN32_CLOSE);
    } catch {
      done({ error: "helper write failed" });
      return;
    }
    const child = spawn("pwsh", ["-NoProfile", "-NonInteractive", "-File", helper, "close", String(pid)], {
      windowsHide: true,
      timeout: 30000,
    });
    let out = "";
    let err = "";
    child.stdout?.on("data", (chunk) => (out += chunk));
    child.stderr?.on("data", (chunk) => (err += chunk));
    child.on("close", (code) => {
      try {
        rmSync(helper, { force: true });
      } catch {}
      try {
        done(code === 0 ? JSON.parse(out.trim()) : { error: err.trim() || `exit ${code}` });
      } catch {
        done({ error: out.trim() });
      }
    });
    child.on("error", (error) => {
      try {
        rmSync(helper, { force: true });
      } catch {}
      done({ error: String(error?.message || error) });
    });
  });
}

async function attach(handle) {
  const { child, profileDir, cdpPort } = handle;
  // Verify the endpoint belongs to THIS run: it answers only after our
  // spawn, and a WebView2 process naming this run's profile exists.
  // The two checks run in separate phases: the CIM profile query spawns
  // pwsh and can be slow on a loaded machine, so it must not starve the
  // /json/version polling (run 2 failed exactly there, post-reboot).
  const deadline = Date.now() + 30000;
  let versionOk = false;
  while (Date.now() < deadline) {
    if (child.exitCode !== null) throw new Error(`Tauri app exited early (code ${child.exitCode})`);
    try {
      const response = await fetch(`http://127.0.0.1:${cdpPort}/json/version`, {
        signal: AbortSignal.timeout(1500),
      });
      await response.text().catch(() => "");
      if (response.ok) {
        versionOk = true;
        break;
      }
    } catch {
      // Not up yet.
    }
    await sleep(250);
  }
  if (!versionOk) throw new Error("WebView2 debugging endpoint for this run did not appear within 30 s");

  let confirmed = false;
  const profileDeadline = Date.now() + 15000;
  while (Date.now() < profileDeadline) {
    if (child.exitCode !== null) throw new Error(`Tauri app exited early (code ${child.exitCode})`);
    if (profileProcessIds(profileDir).length > 0) {
      confirmed = true;
      break;
    }
    await sleep(500);
  }
  if (!confirmed) throw new Error("No WebView2 process for this run's profile appeared within 15 s of the endpoint");

  let browser = null;
  const connectDeadline = Date.now() + 30000;
  while (Date.now() < connectDeadline) {
    if (child.exitCode !== null) throw new Error(`Tauri app exited early (code ${child.exitCode})`);
    try {
      browser = await chromium.connectOverCDP(`http://127.0.0.1:${cdpPort}`);
      break;
    } catch {
      await sleep(250);
    }
  }
  if (!browser) throw new Error("CDP connection for this run did not attach within 30 s");
  handle.browser = browser;

  let page = null;
  const pageDeadline = Date.now() + 30000;
  while (Date.now() < pageDeadline) {
    page = browser
      .contexts()
      .flatMap((c) => c.pages())
      .find((p) => {
        if (p.url() === APP_DOCUMENT) return true;
        try {
          const url = new URL(p.url());
          return url.port === String(APP_PORT) && url.pathname === "/";
        } catch {
          return false;
        }
      });
    if (page) break;
    await sleep(250);
  }
  if (!page) throw new Error("Tauri app page did not appear within 30 s");
  handle.page = page;
  handle.context = page.context();
  await page
    .waitForURL((url) => url.port === String(APP_PORT) && url.pathname === "/", { timeout: 60000 })
    .catch(() => {});
  await page.waitForLoadState("domcontentloaded").catch(() => {});
  return handle;
}

export async function launchTauri(profileDir, { exe, cdpPort } = {}) {
  if (!exe) throw new Error("Tauri exe not configured (NEXUS_TAURI_EXE unset)");
  const exePath = resolve(exe);
  if (!existsSync(exePath)) throw new Error("Tauri release exe not found");
  mkdirSync(join(profileDir, "appdata"), { recursive: true });
  mkdirSync(join(profileDir, "localappdata"), { recursive: true });
  const port = cdpPort ?? (await pickFreePort());
  const child = spawn(exePath, [], {
    env: buildChildEnv(profileDir, port),
    stdio: "ignore",
    cwd: dirname(exePath),
    windowsHide: false,
  });
  const handle = {
    app: child,
    child,
    pid: child.pid,
    exe: exePath,
    profileDir,
    cdpPort: port,
    browser: null,
    context: null,
    page: null,
    exited: new Promise((done) => child.once("exit", (code) => done(code))),
  };
  try {
    await attach(handle);
  } catch (error) {
    await closeTauri(handle).catch(() => {});
    throw error;
  }
  return handle;
}

export async function closeTauri(handle) {
  if (!handle) return;
  const { child, browser, profileDir, pid } = handle;
  try {
    await browser?.close();
  } catch {}
  handle.browser = null;
  if (pid && child && child.exitCode === null) {
    await win32Close(pid).catch(() => {});
  }
  if (child && child.exitCode === null) {
    await Promise.race([
      handle.exited || new Promise((done) => child.once("exit", () => done(true))),
      sleep(15000),
    ]);
  }
  if (child && child.exitCode === null && pid) {
    // Only the tree this run spawned.
    try {
      spawnSync("taskkill", ["/PID", String(pid), "/T", "/F"], { windowsHide: true, timeout: 15000 });
    } catch {}
    try {
      child.kill();
    } catch {}
  }
  if (profileDir) {
    // Only WebView2 processes whose command line names this run's profile.
    // Unrelated msedgewebview2.exe processes (Edge, Teams, ...) are never touched.
    try {
      for (const id of profileProcessIds(profileDir)) {
        try {
          process.kill(id);
        } catch {}
      }
      await sleep(500);
      for (const id of profileProcessIds(profileDir)) {
        try {
          process.kill(id);
        } catch {}
      }
      // Do not return while this run's WebView2 still lives: the next
      // launch reuses the profile directory and would race its lock
      // (the smoke waits for the same disappearance).
      const goneDeadline = Date.now() + 20000;
      while (Date.now() < goneDeadline && profileProcessIds(profileDir).length > 0) {
        await sleep(500);
      }
    } catch {}
  }
  await waitForPortFree(APP_PORT, 20000);
}
