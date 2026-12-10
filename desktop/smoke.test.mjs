// Minimal assertion harness for the desktop package. No test framework:
// Electron's own runtime is awkward to unit-test, so each module is exercised
// directly through Node, and the Electron-level assertions live in
// frontend/scripts/smoke-electron.mjs.
//
// This file only REGISTERS cases. The runner is smoke.run.mjs, which imports
// this module and then runs the suite. Keeping registration and execution in
// separate modules guarantees every case is registered before the suite
// starts — a single file that both registers and runs cannot know when
// module evaluation has finished, and can skip later cases with a green exit.
//
// This file is the shared test surface for the desktop package. Later tasks
// append their cases to it:
//
//   import { runCase, assert, assertEqual, summary } from "./smoke.test.mjs";
//
//   runCase("static server serves index.html on localhost", async () => { … });
//
// The exported names below are this package's contract. Import them under an
// alias if you also need the same name from `node:url` or `node:path`,
// otherwise the two imports collide.

import { fileURLToPath as toFilePath } from "node:url";
import { resolve as toAbsolutePath } from "node:path";
import { fileURLToPath } from "node:url";
import { dirname, join, resolve } from "node:path";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { mkdtemp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { createServer, request } from "node:http";
import { createStaticServer } from "./static-server.js";
import { getStatus, resetHealthCache } from "./health.js";
import { startServices, stopServices, classifyDockerError } from "./docker.js";
import { getSettings, setProjectFolder } from "./settings.js";
import { resolveWindowOpen, isAllowedNavigation, preloadForKind, holdsBridge } from "./windowPolicy.js";

const here = dirname(fileURLToPath(import.meta.url));
const DIST_DIR = resolve(here, "..", "frontend", "dist");

const cases = [];

// A case runs at most once, so calling `summary()` again never re-runs a
// case that has already reported.
let nextCaseIndex = 0;
let totalFailed = 0;

export function runCase(name, fn) {
  cases.push({ name, fn });
}

export function assert(condition, message) {
  if (!condition) throw new Error(message || "assertion failed");
}

export function assertEqual(actual, expected, message) {
  if (actual !== expected) {
    throw new Error(`${message || "values differ"}: expected ${expected}, got ${actual}`);
  }
}

// A case that never settles must not hang the command, and must not be
// reported as a pass. Every case gets a bounded execution time; exceeding
// the bound is reported as a failure.
const CASE_TIMEOUT_MS = readPositiveInt(process.env.NEXUS_TEST_CASE_TIMEOUT_MS, 30000);

function readPositiveInt(raw, fallback) {
  const parsed = Number.parseInt(raw ?? "", 10);
  return Number.isInteger(parsed) && parsed > 0 ? parsed : fallback;
}

// Runs one case with a bounded execution time.
//
// The timer is deliberately not unref'd: a pending promise alone does not
// keep the event loop alive, so a case that never settles would otherwise
// let Node exit silently with a code of 0 — a green run that proved nothing.
async function runCaseBounded(testCase, timeoutMs) {
  let timer = null;
  const expiry = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error(`timed out after ${timeoutMs}ms`)), timeoutMs);
  });
  try {
    await Promise.race([Promise.resolve().then(() => testCase.fn()), expiry]);
  } finally {
    clearTimeout(timer);
  }
}

// Runs every case that has not run yet and returns the total number of
// failures across the whole suite.
export async function summary() {
  while (nextCaseIndex < cases.length) {
    const testCase = cases[nextCaseIndex];
    nextCaseIndex += 1;
    try {
      await runCaseBounded(testCase, CASE_TIMEOUT_MS);
      console.log(`PASS  ${testCase.name}`);
    } catch (error) {
      totalFailed += 1;
      console.log(`FAIL  ${testCase.name} — ${error.message}`);
    }
  }
  console.log(`\n${cases.length - totalFailed}/${cases.length} cases passed`);
  return totalFailed;
}

// The harness is itself under test: a broken assertion helper would make every
// later case meaningless, and these two cases run in every `npm test`. Without
// them `npm test` would report "0/0 cases passed" — a green run that proves
// nothing.
runCase("harness: assert throws when the condition is false", () => {
  let message = null;
  try {
    assert(false, "deliberate failure");
  } catch (error) {
    message = error.message;
  }
  assertEqual(message, "deliberate failure", "assert must report the message it was given");
});

runCase("harness: assertEqual reports both values when they differ", () => {
  let message = null;
  try {
    assertEqual(1, 2, "values mismatch");
  } catch (error) {
    message = error.message;
  }
  assert(message.includes("expected 2, got 1"), "assertEqual must name both values");
});

// Running this file directly registers the cases above but runs none of them:
// it is a registration module, not an entry point. That would exit 0 without
// having tested anything, so say so instead.
//
// `import.meta.main` distinguishes a direct run from an import on Node 22.18
// and newer. On older runtimes the property does not exist, so the entry
// script path is compared instead; neither check can throw.
if (isDirectInvocation()) {
  process.exitCode = 1;
  // The message is written with a callback so it is flushed before the
  // process exits: stderr is written asynchronously to a pipe on some
  // platforms, and process.exit() does not wait for pending writes.
  process.stderr.write(
    "smoke.test.mjs only registers cases and runs none of them. " +
      "Run `npm test` in the desktop/ folder — it executes smoke.run.mjs, " +
      "which imports this file and runs the suite.\n",
    () => process.exit(1)
  );
  // The write callback is skipped on a broken pipe, so make sure the process
  // still ends rather than hanging.
  setTimeout(() => process.exit(1), 1000);
}

function isDirectInvocation() {
  if (typeof import.meta.main === "boolean") return import.meta.main;
  const entry = process.argv[1];
  if (!entry) return false;
  try {
    return samePath(toAbsolutePath(entry), toFilePath(import.meta.url));
  } catch {
    return false;
  }
}

// Windows paths are case-insensitive, so a path typed in a different case
// still names the same file.
function samePath(a, b) {
  return process.platform === "win32" ? a.toLowerCase() === b.toLowerCase() : a === b;
}

// --- Static server ------------------------------------------------------
//
// The UI is served over http://localhost:4321 rather than from file:// or a
// custom protocol: the session cookie is SameSite=lax and host-only for
// localhost, so a cross-site origin would make every API call drop it.

runCase("static server serves index.html on localhost", async () => {
  const server = createStaticServer({ rootDir: DIST_DIR, port: 0 });
  await server.ready();
  try {
    const body = await new Promise((resolve, reject) => {
      const req = request({ host: "localhost", port: server.port, path: "/", method: "GET" }, (res) => {
        let data = "";
        res.on("data", (chunk) => (data += chunk));
        res.on("end", () => resolve({ status: res.statusCode, headers: res.headers, body: data }));
      });
      req.on("error", reject);
      req.end();
    });
    assertEqual(body.status, 200, "status");
    assert(body.body.includes("<div id=\"root\">"), "index.html served");
  } finally {
    await server.close();
  }
});

runCase("static server sets the popup-friendly COOP header", async () => {
  const server = createStaticServer({ rootDir: DIST_DIR, port: 0 });
  await server.ready();
  try {
    const headers = await new Promise((resolve, reject) => {
      const req = request({ host: "localhost", port: server.port, path: "/", method: "GET" }, (res) => {
        res.resume();
        res.on("end", () => resolve(res.headers));
      });
      req.on("error", reject);
      req.end();
    });
    assertEqual(
      headers["cross-origin-opener-policy"],
      "same-origin-allow-popups",
      "COOP header"
    );
    assertEqual(headers["x-content-type-options"], "nosniff", "nosniff header");
    assertEqual(headers["content-security-policy"], undefined, "no CSP is set in this version");
  } finally {
    await server.close();
  }
});

runCase("static server falls back to index.html for unknown paths", async () => {
  const server = createStaticServer({ rootDir: DIST_DIR, port: 0 });
  await server.ready();
  try {
    const body = await new Promise((resolve, reject) => {
      const req = request({ host: "localhost", port: server.port, path: "/some/route", method: "GET" }, (res) => {
        let data = "";
        res.on("data", (chunk) => (data += chunk));
        res.on("end", () => resolve(data));
      });
      req.on("error", reject);
      req.end();
    });
    assert(body.includes("<div id=\"root\">"), "SPA fallback served index.html");
  } finally {
    await server.close();
  }
});

runCase("static server serves built assets as JavaScript, not the HTML fallback", async () => {
  // The root is spelled with forward slashes on purpose. The traversal guard
  // compares a resolved path against the root, so a root that is not
  // normalized rejects every file and the server silently answers scripts
  // with index.html — a blank window with no explanation.
  const rootDir = DIST_DIR.replace(/\\/g, "/");
  const builtIndex = readFileSync(join(DIST_DIR, "index.html"), "utf8");
  const entry = builtIndex.match(/src="(\/assets\/[^"]+\.js)"/);
  assert(entry, "the built index.html references a hashed script");

  const server = createStaticServer({ rootDir, port: 0 });
  await server.ready();
  try {
    const response = await new Promise((resolve, reject) => {
      const req = request({ host: "localhost", port: server.port, path: entry[1], method: "GET" }, (res) => {
        let data = "";
        res.on("data", (chunk) => (data += chunk));
        res.on("end", () => resolve({ status: res.statusCode, headers: res.headers, body: data }));
      });
      req.on("error", reject);
      req.end();
    });
    assertEqual(response.status, 200, "status");
    assertEqual(response.headers["content-type"], "text/javascript; charset=utf-8", "asset content type");
    assert(!response.body.includes("<div id=\"root\">"), "the asset is not the HTML fallback");
  } finally {
    await server.close();
  }
});

// The browser sign-in page is a second entry point in the same build. It is
// only reachable through the desktop static server, and only when that server
// has a handoff registered - otherwise the capability it carries could never
// be returned and the page would be a dead end.
runCase("the sign-in page ships with the build and is closed without a handoff", async () => {
  const page = readFileSync(join(DIST_DIR, "desktop-sign-in.html"), "utf8");
  assert(/<script type="module" [^>]*src="\/assets\//.test(page), "the page loads its hashed bundle");

  const server = createStaticServer({ rootDir: DIST_DIR, port: 0 });
  await server.ready();
  try {
    const response = await fetchFrom(server.port, "localhost", "/desktop-sign-in.html");
    assertEqual(response.status, 404, "without a handoff the page is not served");
  } finally {
    await server.close();
  }
});

runCase("static server survives a malformed request URL", async () => {
  const server = createStaticServer({ rootDir: DIST_DIR, port: 0 });
  await server.ready();
  try {
    const status = await new Promise((resolve, reject) => {
      const req = request({ host: "localhost", port: server.port, path: "/%", method: "GET" }, (res) => {
        res.resume();
        res.on("end", () => resolve(res.statusCode));
      });
      req.on("error", reject);
      req.end();
    });
    assertEqual(status, 400, "a malformed URL is rejected, not crashed on");

    // The server must still be answering after the bad request.
    const after = await new Promise((resolve, reject) => {
      const req = request({ host: "localhost", port: server.port, path: "/", method: "GET" }, (res) => {
        res.resume();
        res.on("end", () => resolve(res.statusCode));
      });
      req.on("error", reject);
      req.end();
    });
    assertEqual(after, 200, "the server is still serving after a malformed URL");
  } finally {
    await server.close();
  }
});

// --- Shared port, cache policy, MIME types -------------------------------
//
// The static server's contract is `url`/`port`, so the port it advertises has
// to be the port every loopback address serves.

function fetchFrom(port, host, path) {
  return new Promise((resolve, reject) => {
    const req = request({ host, port, path, method: "GET" }, (res) => {
      let data = "";
      res.on("data", (chunk) => (data += chunk));
      res.on("end", () => resolve({ status: res.statusCode, headers: res.headers, body: data }));
    });
    req.on("error", reject);
    req.end();
  });
}

// A fixture root keeps these cases independent of whatever the frontend
// build happens to contain.
function makeFixtureRoot(files) {
  const dir = mkdtempSync(join(tmpdir(), "nexus-static-"));
  for (const [name, content] of Object.entries(files)) {
    writeFileSync(join(dir, name), content);
  }
  return dir;
}

runCase("static server serves both loopback addresses on one port", async () => {
  const server = createStaticServer({ rootDir: DIST_DIR, port: 0 });
  await server.ready();
  try {
    assert(server.port > 0, "the server reports the port it bound");
    // Both addresses must answer on the advertised port. Binding them
    // independently would give each one its own ephemeral port, and the
    // advertised port would then serve only one of them.
    for (const host of ["127.0.0.1", "::1"]) {
      const response = await fetchFrom(server.port, host, "/");
      assertEqual(response.status, 200, `http://${host}:${server.port}/ answers`);
    }
  } finally {
    await server.close();
  }
});

runCase("static server caches hashed assets immutably and revalidates the rest", async () => {
  const dir = makeFixtureRoot({
    "index.html": "<div id=\"root\"></div>",
    // Vite writes content-hashed names; the favicon is not hashed.
    "app-AbCdEfGh12.js": "console.log(1)",
    "favicon.svg": "<svg></svg>",
  });
  const server = createStaticServer({ rootDir: dir, port: 0 });
  await server.ready();
  try {
    const hashed = await fetchFrom(server.port, "localhost", "/app-AbCdEfGh12.js");
    assertEqual(
      hashed.headers["cache-control"],
      "public, max-age=31536000, immutable",
      "a hashed asset is cached forever"
    );

    const unhashed = await fetchFrom(server.port, "localhost", "/favicon.svg");
    assert(
      unhashed.headers["cache-control"] !== "public, max-age=31536000, immutable",
      "an unhashed file is never cached forever"
    );
    assertEqual(unhashed.headers["cache-control"], "no-cache", "an unhashed file is revalidated");
  } finally {
    await server.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

runCase("static server types known assets and refuses to sniff unknown ones", async () => {
  const dir = makeFixtureRoot({
    "index.html": "<div id=\"root\"></div>",
    "app-AbCdEfGh12.ttf": "not really a font",
    "payload.bin": "whatever",
  });
  const server = createStaticServer({ rootDir: dir, port: 0 });
  await server.ready();
  try {
    const font = await fetchFrom(server.port, "localhost", "/app-AbCdEfGh12.ttf");
    assertEqual(font.headers["content-type"], "font/ttf", "font content type");

    const unknown = await fetchFrom(server.port, "localhost", "/payload.bin");
    assertEqual(unknown.headers["content-type"], "application/octet-stream", "unknown content type");
    // Sniffing an unknown type would let a file under dist/ be run as HTML.
    assertEqual(unknown.headers["x-content-type-options"], "nosniff", "an unknown type is not sniffed");
  } finally {
    await server.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

// --- Health probe, Docker control, settings store ------------------------
//
// These three modules are the backend half of the desktop app: the main
// process asks the health probe whether the gateway is up, asks the Docker
// controller to start or stop the local stack, and asks the settings store
// which folder the stack lives in.
//
// None of these cases runs Docker. The Docker controller is exercised through
// its pure error-classification function, and `startServices("")` is refused
// before anything is spawned.

runCase("health probe reports the gateway as unreachable when nothing is listening", async () => {
  // Port 1 is privileged and never listening.
  const status = await getStatus({ port: 1, timeoutMs: 800 });
  assertEqual(status.reachable, false, "reachable");
  assert(status.detail.length > 0, "detail is populated");
});

// The probe caches its result for a few seconds, but the cache belongs to
// the port that was probed: an answer about one port must never be served
// for another.
runCase("the health cache does not answer one port with another's result", async () => {
  const server = createServer((req, res) => {
    res.writeHead(200, { "Content-Type": "application/json" });
    res.end('{"msg":"gateway"}');
  });
  await new Promise((resolvePromise) => server.listen(0, "127.0.0.1", resolvePromise));
  const livePort = server.address().port;
  try {
    resetHealthCache();
    const down = await getStatus({ port: 1, timeoutMs: 800 });
    assertEqual(down.reachable, false, "port 1 is unreachable");

    const up = await getStatus({ port: livePort, timeoutMs: 800 });
    assertEqual(up.reachable, true, "the live port is reachable");
  } finally {
    resetHealthCache();
    await new Promise((resolvePromise) => server.close(resolvePromise));
  }
});

runCase("docker errors are classified into three distinct modes", async () => {
  const missing = classifyDockerError({ code: "ENOENT", stderr: "" });
  assertEqual(missing.code, "docker-missing", "missing binary code");
  assert(missing.message.includes("not installed"), "missing binary message");

  const stopped = classifyDockerError({ code: 1, stderr: "Cannot connect to the Docker daemon" });
  assertEqual(stopped.code, "docker-not-running", "daemon down code");
  assert(stopped.message.includes("not running"), "daemon down message");

  const composeFail = classifyDockerError({ code: 1, stderr: "service \"agent\" failed to build" });
  assertEqual(composeFail.code, "compose-failed", "compose failure code");
  assert(composeFail.message.includes("failed to build"), "compose failure message");
});

runCase("settings persist the project folder and survive a reload", async () => {
  const dir = await mkdtemp(resolve(tmpdir(), "nexus-settings-"));
  const previous = process.env.NEXUS_SETTINGS_DIR;
  process.env.NEXUS_SETTINGS_DIR = dir;
  try {
    await setProjectFolder(resolve(dir, "project"));
    const settings = await getSettings();
    assertEqual(settings.projectFolder, resolve(dir, "project"), "projectFolder");
  } finally {
    if (previous === undefined) delete process.env.NEXUS_SETTINGS_DIR;
    else process.env.NEXUS_SETTINGS_DIR = previous;
    await rm(dir, { recursive: true, force: true });
  }
});

runCase("starting services without a project folder is refused", async () => {
  const result = await startServices("");
  assertEqual(result.ok, false, "ok");
  assertEqual(result.code, "no-project-folder", "code");
  assertEqual(result.message, "Choose the Nexus AI project folder first.", "message");
});

runCase("stopping services without a project folder is refused", async () => {
  const result = await stopServices("");
  assertEqual(result.ok, false, "ok");
  assertEqual(result.code, "no-project-folder", "code");
  assertEqual(result.message, "No project folder is configured.", "message");
});

// The "no project folder" check lives in the Docker module, not in the IPC
// layer: it is the one that knows whether the folder is merely unset or has
// since vanished. A copy in each place would drift silently.
runCase("only the Docker module owns the no-project-folder check", async () => {
  const main = await readFile(resolve(here, "main.js"), "utf8");
  assert(
    !main.includes("no-project-folder"),
    "main.js does not duplicate the check"
  );
  const docker = await readFile(resolve(here, "docker.js"), "utf8");
  assert(docker.includes("no-project-folder"), "docker.js owns the check");
});

// A project folder that has been moved or deleted must not be reported as
// "Docker Desktop is not installed": spawning docker in a folder that does
// not exist fails with ENOENT, exactly as a missing binary does.
runCase("a project folder that no longer exists is not reported as a missing docker", async () => {
  // The folder is created and then removed, so the path is guaranteed to be
  // absent: a fixed path could exist on some machine, and the case would
  // then run `docker compose up -d` in it.
  const dir = await mkdtemp(resolve(tmpdir(), "nexus-missing-folder-"));
  const missing = resolve(dir, "gone");
  await rm(dir, { recursive: true, force: true });

  const result = await startServices(missing);
  assertEqual(result.ok, false, "ok");
  assertEqual(result.code, "project-folder-missing", "code");
  assert(result.message.length > 0, "detail is populated");
});

// --- Preload bridge ------------------------------------------------------
//
// The bridge is the only thing the renderer can reach. It must expose
// exactly the nine documented actions and nothing else.

runCase("preload exposes exactly the nine bridge functions", async () => {
  const source = await readFile(resolve(here, "preload.cjs"), "utf8");
  for (const name of [
    "status",
    "startServices",
    "stopServices",
    "pickProjectFolder",
    "signIn",
    "cancelSignIn",
    "attendanceOpen",
    "attendanceSave",
    "attendanceEdit",
  ]) {
    assert(source.includes(`${name}:`), `preload exposes ${name}`);
  }
  // Nothing beyond the nine functions may cross the bridge.
  const exposed = [...source.matchAll(/^\s{2}(\w+):/gm)].map((match) => match[1]);
  assertEqual(
    exposed.sort().join(","),
    "attendanceEdit,attendanceOpen,attendanceSave,cancelSignIn,pickProjectFolder,signIn,startServices,status,stopServices",
    "preload surface"
  );
  // A sandboxed preload must be CommonJS and must not pull in Node modules.
  assert(source.includes('require("electron")'), "preload requires electron");
  assert(!source.includes("from 'electron'"), "preload must not use ESM import");
  assert(!source.includes("ipcRenderer.on"), "preload must not register listeners");
  assert(!/require\("(?!electron")/.test(source), "preload must not require other modules");
});

// The main process wires the preload's nine channels to handlers. The
// channel names are the contract between the two halves, so they are asserted
// on both sides: the preload invokes them, and main.js handles them.
runCase("main process handles every channel the preload invokes", async () => {
  const preload = await readFile(resolve(here, "preload.cjs"), "utf8");
  const main = await readFile(resolve(here, "main.js"), "utf8");
  const invoked = [...preload.matchAll(/ipcRenderer\.invoke\("([^"]+)"[,)]/g)].map((m) => m[1]);
  assertEqual(invoked.length, 9, "the preload invokes nine channels");
  for (const channel of invoked) {
    assert(main.includes(`ipcMain.handle("${channel}"`), `main.js handles ${channel}`);
  }
});

// --- Window policy --------------------------------------------------------
//
// The decision about a window is a pure function, so it is tested here
// rather than through Electron. The rules it encodes:
//
//   * the app's own origin opens an app window, which keeps the preload
//     bridge — it is our own UI and needs the four functions;
//   * an auth origin opens a third-party window with NO preload, so it can
//     never reach the bridge;
//   * anything else goes to the system browser, and a `file:` or custom
//     scheme is never handed to the OS at all.
//
// The allowlist is a pattern rather than a single hard-coded origin: the
// frontend reads its Firebase auth domain from a build-time environment
// variable, and a copy of it here would drift with nothing to catch it.
// Only the app's own origin ever receives the preload, so a slightly broad
// allowlist is not a privilege boundary.

runCase("the window policy keeps the app's own origin in the app", async () => {
  const options = { appOrigin: "http://localhost:4321" };
  assertEqual(resolveWindowOpen("http://localhost:4321/", options).kind, "app", "the app root");
  assertEqual(resolveWindowOpen("http://localhost:4321/chat", options).kind, "app", "an app route");
  // A look-alike host is not the app: the port is part of the origin.
  assertEqual(resolveWindowOpen("http://localhost:4322/", options).kind, "external", "another port");
  assertEqual(resolveWindowOpen("http://127.0.0.1:4321/", options).kind, "external", "another host");
});

runCase("the window policy allows the auth origins as third-party windows", async () => {
  const options = { appOrigin: "http://localhost:4321" };
  for (const url of [
    "https://cortexai-5df71.firebaseapp.com/__/auth/iframe?apiKey=x",
    "https://other-project.firebaseapp.com/",
    "https://accounts.google.com/o/oauth2/auth",
  ]) {
    assertEqual(resolveWindowOpen(url, options).kind, "third-party", url);
  }
});

runCase("the window policy refuses an auth origin that is not https", async () => {
  const options = { appOrigin: "http://localhost:4321" };
  for (const url of [
    "http://cortexai-5df71.firebaseapp.com/",
    "http://accounts.google.com/",
    "https://firebaseapp.com.evil.example/",
  ]) {
    assert(resolveWindowOpen(url, options).kind !== "third-party", `${url} is not an auth origin`);
  }
});

runCase("the window policy sends everything else to the system browser", async () => {
  const options = { appOrigin: "http://localhost:4321" };
  for (const url of [
    "https://example.com/page",
    "http://example.com/page",
    "https://huggingface.co/some/model",
  ]) {
    assertEqual(resolveWindowOpen(url, options).kind, "external", url);
  }
});

runCase("the window policy never lets the OS launch a file or custom scheme", async () => {
  const options = { appOrigin: "http://localhost:4321" };
  for (const url of [
    "file:///C:/Windows/System32/calc.exe",
    "ms-msdt:/id",
    "nexusai://open",
    "javascript:alert(1)",
    "data:text/html,<script>1</script>",
  ]) {
    const decision = resolveWindowOpen(url, options);
    assertEqual(decision.kind, "external", url);
    assertEqual(decision.launchExternally, false, `${url} is not launched by the OS`);
  }
});

runCase("the window policy allows the OS to launch an http or https URL", async () => {
  const options = { appOrigin: "http://localhost:4321" };
  assertEqual(resolveWindowOpen("https://example.com/", options).launchExternally, true, "https");
  assertEqual(resolveWindowOpen("http://example.com/", options).launchExternally, true, "http");
});

runCase("navigation is allowed only to the app's own origin", async () => {
  const options = { appOrigin: "http://localhost:4321" };
  assertEqual(isAllowedNavigation("http://localhost:4321/chat", options), true, "an app route");
  assertEqual(isAllowedNavigation("http://localhost:4321/", options), true, "the app root");
  for (const url of [
    "https://example.com/",
    "http://localhost:4322/",
    "http://127.0.0.1:4321/",
    "file:///C:/Windows/System32/calc.exe",
  ]) {
    assertEqual(isAllowedNavigation(url, options), false, url);
  }
});

// The preload is the privilege boundary. Only a window of the app's own
// origin may hold it: a third-party page that held the bridge could ask the
// main process to run `docker compose` in the user's project folder.
runCase("only a window of the app's own origin receives the preload", async () => {
  const preload = "/app/desktop/preload.cjs";
  assertEqual(preloadForKind("app", preload), preload, "the app window keeps the preload");
  assertEqual(preloadForKind("third-party", preload), undefined, "the third-party window gets none");
  assertEqual(preloadForKind("external", preload), undefined, "an external window gets none");
});

// A child window that holds the bridge is guarded; one that does not — the
// third-party auth popup — is left free to navigate, because the Google
// sign-in flow moves between firebaseapp.com and accounts.google.com.
runCase("a window is told apart by whether it holds the bridge", async () => {
  assertEqual(holdsBridge({ options: { webPreferences: { preload: "/p.cjs" } } }), true, "holds it");
  assertEqual(holdsBridge({ options: { webPreferences: { preload: undefined } } }), false, "no preload");
  assertEqual(holdsBridge({ options: { webPreferences: {} } }), false, "no preload key");
  assertEqual(holdsBridge({}), false, "no options");
  assertEqual(holdsBridge(undefined), false, "no details");
});

// The popup must keep its relationship with the opener: Firebase reads the
// credential back from window.opener, so the auth origin has to be allowed
// to open a real child window rather than being denied. The policy decides
// that; main.js applies it.
//
// The preload bridge is the privilege boundary, and only the app's own
// origin may hold it. main.js must therefore ask the policy which preload a
// window of each kind receives, rather than deciding for itself.
runCase("main.js takes the preload from the policy, not from its own judgement", async () => {
  const source = await readFile(resolve(here, "main.js"), "utf8");
  assert(
    source.includes("preloadForKind(decision.kind"),
    "the preload comes from the policy"
  );
  // No branch may name the preload path directly any more: that is how a
  // third-party window would end up with the bridge.
  const windowOpen = source.slice(
    source.indexOf("setWindowOpenHandler"),
    source.indexOf("did-create-window")
  );
  assert(
    !windowOpen.includes("preload.cjs"),
    "the window-open handler does not name the preload path itself"
  );
});

// The navigation guard must cover every window the app opens, not only the
// main one: a child window has its own webContents, so the parent's guard
// never fires for it.
runCase("the navigation guard is attached to child windows as well", async () => {
  const source = await readFile(resolve(here, "main.js"), "utf8");
  assert(source.includes("did-create-window"), "child windows are observed");
  const afterCreate = source.slice(source.indexOf("did-create-window"));
  assert(
    afterCreate.includes("guardNavigation"),
    "the child window gets its own navigation guard"
  );
  assert(
    afterCreate.includes("holdsBridge"),
    "the child is guarded only when it holds the bridge"
  );
});

// The download handler must not cancel the download. Electron's source
// shows that `event.preventDefault()` cancels the item AND removes it, so a
// save path set afterwards has no effect and the file is never written.
//
// The live behaviour — a blob: download writing a file — needs a real
// Electron session and belongs to the Electron-mode smoke test. What is
// pinned here is the unit-level behaviour that makes it possible: the
// handler never prevents the default, and it asks for the save dialog to
// carry the Downloads path plus the filename the renderer suggested.
runCase("the download handler never cancels the download", async () => {
  const source = await readFile(resolve(here, "main.js"), "utf8");
  const start = source.indexOf('"will-download"');
  assert(start > -1, "the will-download handler was found");
  const handler = source.slice(start, start + 700);
  assert(!handler.includes("preventDefault"), "the download is not cancelled");
  assert(
    handler.includes("setSaveDialogOptions"),
    "the save dialog is configured instead"
  );
  assert(
    handler.includes('join(app.getPath("downloads"), item.getFilename())'),
    "the dialog carries the Downloads path and the suggested filename"
  );
});

// The app window must not be navigated to a foreign origin, because the
// preload bridge stays attached to the window.
runCase("the app window refuses navigation away from its own origin", async () => {
  const source = await readFile(resolve(here, "main.js"), "utf8");
  assert(source.includes("will-navigate"), "a navigation guard is installed");
  assert(
    source.includes("isAllowedNavigation"),
    "the guard uses the shared policy"
  );
  assert(/will-navigate[\s\S]{0,300}preventDefault/.test(source), "foreign navigation is prevented");
});

// --- Build pipeline and Windows packaging ---------------------------------
//
// The desktop app is shipped as two Windows artifacts: an NSIS installer and
// a portable executable. The packaging config is the contract for both, and
// the icon generation must never be the reason a build fails.

runCase("electron-builder config targets both Windows artifacts", async () => {
  const source = await readFile(resolve(here, "electron-builder.yml"), "utf8");
  assert(source.includes("nsis"), "nsis target present");
  assert(source.includes("portable"), "portable target present");
  assert(source.includes("com.nexusai.desktop"), "appId present");
  assert(source.includes("Nexus AI"), "product name present");
});

runCase("icon generation degrades gracefully when sharp is unavailable", async () => {
  const { ensureIcon } = await import("./build-guard.js");
  const result = await ensureIcon({ target: resolve(here, "icons", "icon.png"), source: resolve(here, "..", "frontend", "public", "favicon.svg") });
  assert(typeof result.ok === "boolean", "returns an ok flag");
  if (result.ok) {
    assert(result.warning === undefined, "no warning on success");
  } else {
    assert(result.warning.length > 0, "a warning explains the fallback");
  }
});

// The fallback branch is the binding constraint — a missing sharp must never
// fail the build — and it is the branch a machine WITH sharp never takes. So
// it is exercised deliberately: a source path that does not exist makes sharp
// throw, deterministically, on every machine.
runCase("a missing icon source falls back to the default Electron icon", async () => {
  const { ensureIcon } = await import("./build-guard.js");
  const dir = await mkdtemp(resolve(tmpdir(), "nexus-icon-"));
  try {
    const result = await ensureIcon({
      target: resolve(dir, "icon.png"),
      source: resolve(dir, "no-such-source.svg"),
    });
    assertEqual(result.ok, false, "a missing source does not produce an icon");
    assertEqual(result.path, null, "no icon path is reported");
    assert(result.warning.length > 0, "a warning explains the fallback");
    assert(result.warning.includes("default Electron icon"), "the warning names the fallback");
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

// A frontend build with no Firebase configuration still renders, still loads
// and still offers the sign-in button — and can never sign in. The failure is
// silent, so the build has to refuse to package it.
//
// The detector reads the BUILT BUNDLE, not the env file: Vite inlines the
// values, so their absence from the bundle is what actually breaks the app,
// and one check covers a missing .env and an .env with empty values alike.
// It is a pure function of the bundle text, so the cases below need no build.

runCase("the build detects a frontend bundle with no Firebase configuration", async () => {
  const { detectFirebaseConfig } = await import("./build-guard.js");
  const withoutConfig = "const c={apiKey:void 0,authDomain:void 0,projectId:void 0,appId:void 0};";
  const withConfig =
    'const c={apiKey:"AIzaSy' +
    "A".repeat(33) +
    '",authDomain:"x.firebaseapp.com",projectId:"x",appId:"x"};';
  assertEqual(detectFirebaseConfig(withoutConfig).status, "missing", "a bundle without the key is missing the config");
  assertEqual(detectFirebaseConfig(withConfig).status, "present", "a bundle with the key has the config");
});

// The API key alone is not enough. Firebase Auth needs the auth domain, the
// project id and the app id as well, and a bundle carrying only the key
// still cannot sign in — so it must not pass the guard.
runCase("the build rejects a bundle that is missing one Firebase value", async () => {
  const { detectFirebaseConfig } = await import("./build-guard.js");
  const key = '"AIzaSy' + "A".repeat(33) + '"';
  const partial =
    `{apiKey:${key},authDomain:void 0,projectId:"x",storageBucket:"b",messagingSenderId:"m",appId:"x"}`;
  const result = detectFirebaseConfig(partial);
  assertEqual(result.status, "missing", "a bundle missing one value is missing the config");
  assert(
    result.missing.includes("VITE_FIREBASE_AUTH_DOMAIN"),
    "the missing value is named"
  );
  assert(!result.missing.includes("VITE_FIREBASE_API_KEY"), "the present value is not reported missing");
});

// An empty string is as good as absent: Firebase Auth cannot use it.
runCase("the build rejects a bundle with an empty Firebase value", async () => {
  const { detectFirebaseConfig } = await import("./build-guard.js");
  const key = '"AIzaSy' + "A".repeat(33) + '"';
  const empty = `{apiKey:${key},authDomain:"",projectId:"x",storageBucket:"b",messagingSenderId:"m",appId:"x"}`;
  const result = detectFirebaseConfig(empty);
  assertEqual(result.status, "missing", "an empty value is missing the config");
  assert(result.missing.includes("VITE_FIREBASE_AUTH_DOMAIN"), "the empty value is named");
});

runCase("the build fails loudly when the Firebase configuration is missing", async () => {
  const { missingFirebaseConfigMessage } = await import("./build-guard.js");
  const message = missingFirebaseConfigMessage(["VITE_FIREBASE_API_KEY", "VITE_FIREBASE_AUTH_DOMAIN"]);
  // The message has to name the file to copy, the values that are missing and
  // what breaks, or the person who hits it has nothing to act on.
  assert(message.includes("frontend/.env"), "the message names the file to copy");
  assert(message.includes("sign in"), "the message says what breaks");
  assert(message.includes("VITE_FIREBASE_API_KEY"), "the message names the missing value");
  assert(message.includes("VITE_FIREBASE_AUTH_DOMAIN"), "the message names every missing value");
  // A wildcard would leave the reader guessing which value to fix.
  assert(!message.includes("VITE_FIREBASE_*"), "the message names the values rather than a wildcard");
});

// Three different failures, three different messages. "The frontend build
// produced no assets" is a BUILD problem and "no Firebase configuration" is a
// CONFIGURATION problem; reporting one as the other sends the reader to the
// wrong file.
runCase("the build tells a missing frontend build apart from a missing configuration", async () => {
  const { checkFrontendConfig, noAssetsMessage, missingFirebaseConfigMessage } = await import(
    "./build-guard.js"
  );
  const empty = await mkdtemp(resolve(tmpdir(), "nexus-empty-"));
  try {
    const noAssets = await checkFrontendConfig(empty);
    assertEqual(noAssets.ok, false, "a build with no assets fails");
    assertEqual(noAssets.kind, "no-assets", "the failure is reported as a build problem");
    assert(
      noAssets.message.includes("produced no assets"),
      "the message says the build produced nothing"
    );
    assert(
      !noAssets.message.includes("frontend/.env"),
      "the message does not blame the configuration for a build problem"
    );
  } finally {
    await rm(empty, { recursive: true, force: true });
  }

  // And a build that ran but carries no configuration is a configuration
  // problem.
  const unconfigured = await mkdtemp(resolve(tmpdir(), "nexus-unconfigured-"));
  try {
    await mkdir(resolve(unconfigured, "assets"), { recursive: true });
    await writeFile(
      resolve(unconfigured, "assets", "index-abc.js"),
      "const c={apiKey:void 0,authDomain:void 0,projectId:void 0,appId:void 0};"
    );
    const missingConfig = await checkFrontendConfig(unconfigured);
    assertEqual(missingConfig.ok, false, "a build with no configuration fails");
    assertEqual(missingConfig.kind, "missing-config", "the failure is reported as a configuration problem");
    assert(
      missingConfig.message.includes("frontend/.env"),
      "the message points at the env file"
    );
  } finally {
    await rm(unconfigured, { recursive: true, force: true });
  }
});

runCase("packaging rejects a configured web build without the desktop sign-in page", async () => {
  const { checkFrontendConfig } = await import("./build-guard.js");
  const web = await mkdtemp(resolve(tmpdir(), "nexus-web-build-"));
  try {
    await mkdir(resolve(web, "assets"));
    await writeFile(
      resolve(web, "assets", "index-abc.js"),
      `const c={apiKey:"AIzaSy${"A".repeat(33)}",authDomain:"x.firebaseapp.com",projectId:"x",appId:"x"};`
    );
    assertEqual((await checkFrontendConfig(web)).kind, "missing-sign-in-page", "a web build cannot be packaged");
  } finally {
    await rm(web, { recursive: true, force: true });
  }
});

// Test missing assets independently from missing configuration.
runCase("reading the built bundle distinguishes absent assets from absent values", async () => {
  const { readBuiltBundle } = await import("./build-guard.js");

  const noAssets = await mkdtemp(resolve(tmpdir(), "nexus-noassets-"));
  try {
    const result = await readBuiltBundle(noAssets);
    assertEqual(result.status, "no-assets", "a directory with no assets directory reports no-assets");
    assertEqual(result.bundle, "", "no bundle is returned");
  } finally {
    await rm(noAssets, { recursive: true, force: true });
  }

  const withAssets = await mkdtemp(resolve(tmpdir(), "nexus-withassets-"));
  try {
    await mkdir(resolve(withAssets, "assets"), { recursive: true });
    await writeFile(resolve(withAssets, "assets", "index-abc.js"), "const c=1;");
    // A non-JavaScript file in assets is not a chunk and must not count.
    await writeFile(resolve(withAssets, "assets", "style.css"), "body{}");
    const result = await readBuiltBundle(withAssets);
    assertEqual(result.status, "ok", "a directory with a chunk reads ok");
    assert(result.bundle.includes("const c=1;"), "the chunk content is returned");
    assert(!result.bundle.includes("body{}"), "the stylesheet is not read as a chunk");
  } finally {
    await rm(withAssets, { recursive: true, force: true });
  }
});

// The guard only protects the artifacts if it runs on every packaging route.
// A bare `npx electron-builder` must not be able to ship an artifact the
// script would have refused.
runCase("the packaging config runs the Firebase guard on every route", async () => {
  const source = await readFile(resolve(here, "electron-builder.yml"), "utf8");
  assert(source.includes("beforePack"), "the config declares a beforePack hook");
  assert(source.includes("build-guard.js"), "the hook is the shared guard module");

  const { beforePack } = await import("./build-guard.js");
  assert(typeof beforePack === "function", "the hook exports a beforePack function");
});
