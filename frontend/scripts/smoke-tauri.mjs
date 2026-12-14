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
// folder. The live gateway is only asked GET /api. Native dialogs are found
// by window class inside the app's own process and answered there; no
// keystrokes are sent anywhere.
//
// Requires: the release build (cargo build --release in desktop/src-tauri)
// and the fake_docker example (cargo test or cargo build --example
// fake_docker in desktop/src-tauri).

import { chromium } from "playwright";
import { spawn, spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { request } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const tauriDir = resolve(here, "..", "..", "desktop", "src-tauri");
const targetDir = process.env.CARGO_TARGET_DIR ? resolve(process.env.CARGO_TARGET_DIR) : join(tauriDir, "target");
const EXE = join(targetDir, "release", "nexus-ai-desktop.exe");
const FAKE_DOCKER = ["debug", "release"]
  .map((profile) => join(targetDir, profile, "examples", "fake_docker.exe"))
  .find(existsSync);

const APP_DOCUMENT = "http://localhost:4321/";
const CDP_PORT = 9333;
const BRIDGE_FUNCTIONS = "pickProjectFolder,startServices,status,stopServices";

const run = join(tmpdir(), `nexus-tauri-smoke-${process.pid}`);
const profile = join(run, "profile");
const bin = join(run, "bin");
const project = join(run, "Nexus AI project");
const fakeLog = join(run, "docker-calls.log");
const saved = join(run, "saved", "nexus smoke.txt");

const steps = [];
function step(name, ok, detail = "") {
  steps.push({ name, ok });
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${detail ? ` - ${detail}` : ""}`);
}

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
  if (await fetchHead("/")) throw new Error("port 4321 is already in use; close the other Nexus AI app first");

  rmSync(run, { recursive: true, force: true });
  for (const dir of [profile, bin, project, dirname(saved)]) mkdirSync(dir, { recursive: true });
  copyFileSync(FAKE_DOCKER, join(bin, "docker.exe"));
  writeFileSync(helper, WIN32);

  const app = spawn(EXE, [], {
    env: {
      ...process.env,
      NEXUS_USER_DATA: profile,
      PATH: `${bin};${process.env.PATH}`,
      NEXUS_FAKE_DOCKER: "ok",
      NEXUS_FAKE_DOCKER_LOG: fakeLog,
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${CDP_PORT}`,
    },
    stdio: "ignore",
  });
  let browser = null;
  try {
    browser = await until("the WebView2 debugging endpoint", 30000, () =>
      chromium.connectOverCDP(`http://127.0.0.1:${CDP_PORT}`)
    );
    const page = await until("the app document", 30000, async () =>
      browser.contexts().flatMap((c) => c.pages()).find((p) => p.url() === APP_DOCUMENT)
    );
    await page.waitForFunction(() => document.readyState === "complete");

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
    step("bridge exposes exactly the four Task 2 actions", shape.keys === BRIDGE_FUNCTIONS, shape.keys);
    step("bridge is frozen", shape.frozen);
    step("no global Tauri API", !shape.globalTauri);

    // The four actions.
    const status = await page.evaluate(() => window.nexus.status());
    step(
      "status() returns the RC3 shape",
      typeof status.reachable === "boolean" && typeof status.detail === "string" && status.projectFolder === null,
      JSON.stringify(status)
    );
    const noFolder = await page.evaluate(() => window.nexus.startServices());
    step("startServices() without a folder", noFolder.code === "no-project-folder", noFolder.message);
    const noFolderStop = await page.evaluate(() => window.nexus.stopServices());
    step("stopServices() without a folder", noFolderStop.code === "no-project-folder", noFolderStop.message);

    const pending = page.evaluate(() => window.nexus.pickProjectFolder());
    const dialog = await win32("cancel", app.pid);
    const cancelled = await pending;
    step("pickProjectFolder() opens the native picker", dialog.title === "Select the Nexus AI project folder", dialog.title ?? dialog.error);
    step("cancelling the picker", cancelled.ok === false && cancelled.code === "cancelled", cancelled.message);

    writeFileSync(join(profile, "settings.json"), JSON.stringify({ projectFolder: project }, null, 2));
    const started = await page.evaluate(() => window.nexus.startServices());
    const stopped = await page.evaluate(() => window.nexus.stopServices());
    const calls = existsSync(fakeLog) ? readFileSync(fakeLog, "utf8").trim().split(/\r?\n/) : [];
    step("startServices() runs compose up -d in the folder", started.code === "started" && calls[0] === `${project}\tcompose|up|-d`, calls[0]);
    step("stopServices() runs compose stop in the folder", stopped.code === "stopped" && calls[1] === `${project}\tcompose|stop`, calls[1]);
    const afterStatus = await page.evaluate(() => window.nexus.status());
    step("status() reads the configured folder", afterStatus.projectFolder === project, afterStatus.projectFolder);

    // Direct IPC without the lease.
    const raw = await page.evaluate(async () => {
      const invoke = window.__TAURI_INTERNALS__.invoke;
      const attempt = (cmd, args) => invoke(cmd, args).then((v) => ({ ok: v }), (e) => ({ err: String(e) }));
      return {
        claim: await attempt("nexus_claim", {}),
        noLease: await attempt("nexus_status", {}),
        badLease: await attempt("nexus_status", { lease: "A".repeat(43) }),
        plugin: await attempt("plugin:window|close", { label: "main" }),
      };
    });
    step("a second claim is refused", raw.claim.ok === null, JSON.stringify(raw.claim));
    step("a command without the lease is refused", "err" in raw.noLease, raw.noLease.err);
    step("a command with a wrong lease is refused", "err" in raw.badLease, raw.badLease.err);
    step("core plugins are not granted", "err" in raw.plugin, raw.plugin.err);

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
    step(
      "preview frame raw IPC is refused",
      frameCalls.every(([, r]) => !("ok" in r) || r.ok === null),
      `internals ${framed.internals}, window.ipc ${framed.ipc}, chrome.webview ${framed.webview}; ${frameCalls.map(([k, r]) => `${k}: ${r.err ?? JSON.stringify(r.ok)}`).join("; ")}`
    );
    await page.evaluate(() => document.getElementById("nexus-smoke-preview").remove());
    const stillHeld = await page.evaluate(() =>
      window.nexus.status().then((s) => s.projectFolder, (e) => `rejected: ${e}`)
    );
    step("the app document keeps its lease after the frame's attempts", stillHeld === project, stillHeld);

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
  } finally {
    await browser?.close().catch(() => {});
    await win32("close", app.pid);
    const exited = await Promise.race([
      new Promise((done) => app.once("exit", () => done(true))),
      sleep(15000).then(() => false),
    ]);
    if (!exited) app.kill();
    step("app exits when its window closes", exited);
    // WebView2's browser process exits on its own after its host; with the
    // debugging port open it can take several seconds more.
    const waitedFrom = Date.now();
    let left = profileProcesses();
    while (left.length && Date.now() - waitedFrom < 30000) {
      await sleep(500);
      left = profileProcesses();
    }
    step(
      "no WebView2 process of this run is left",
      left.length === 0,
      left.length ? left.join(",") : `gone after ${Date.now() - waitedFrom} ms`
    );
    // Only processes whose command line names this run's private profile.
    for (const pid of left) {
      try {
        process.kill(pid);
      } catch {}
    }
    const port = await fetchHead("/");
    step("port 4321 is released", port === null);
    rmSync(run, { recursive: true, force: true, maxRetries: 5, retryDelay: 500 });
  }
}

try {
  await main();
} catch (error) {
  step("smoke ran to completion", false, error.message);
}
const failed = steps.filter((s) => !s.ok).length;
console.log(`\n${steps.length - failed}/${steps.length} passed`);
process.exit(failed ? 1 : 0);
