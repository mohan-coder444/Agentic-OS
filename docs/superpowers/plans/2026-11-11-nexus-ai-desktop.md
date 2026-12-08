# Nexus AI Desktop Application Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ship a Windows desktop application (`Nexus AI`) that runs the existing Nexus AI interface in an Electron window against the local Docker stack, and can start that stack from a user-selected project folder.

**Architecture:** A new `desktop/` Electron package at the repository root serves the built `frontend/dist` over `http://localhost:4321` from the main process, keeps the UI same-site with the gateway at `http://localhost:8005` (so the `SameSite=lax` session cookie is still sent), probes the gateway for health, and shells out to `docker compose up -d` in a configured project folder. The renderer stays sandboxed with a four-function `contextBridge` surface, and a `ServicesGate` screen replaces the confusing "Not authenticated" failure when the stack is down.

**Tech Stack:** Electron 45, electron-builder 26, Node 22, Vite 5, React 18, Playwright `_electron` for tests, `sharp` for icon rasterisation.

**Spec:** `docs/superpowers/specs/2026-11-11-nexus-ai-desktop-design.md`

---

## Global Constraints

These apply to every task. They are copied verbatim from the spec and must not be relaxed without changing the spec.

- **UI origin must be the literal hostname `localhost`** on port `4321`. Never `127.0.0.1` in the URL: the session cookie is host-only for `localhost`, and `127.0.0.1` versus `localhost` are different sites, which would drop the cookie and silently break sign-in.
- **The static server binds both loopback addresses**: `127.0.0.1` and `::1`, on the same handler. Chromium may resolve `localhost` to either.
- **Gateway API URL is fixed at `http://localhost:8005`** for the desktop build. Not configurable.
- **`Cross-Origin-Opener-Policy: same-origin-allow-popups`** is set on the served document, because Firebase `signInWithPopup` depends on a live `window.opener`.
- **No Content-Security-Policy** is set on the served document in this version. A CSP would also apply to the `srcdoc` preview iframes, which run generated inline scripts, and to the inline theme-boot script in `index.html`.
- **Renderer security**: `contextIsolation: true`, `nodeIntegration: false`, `sandbox: true`.
- **The preload bridge exposes exactly four functions**: `status()`, `startServices()`, `stopServices()`, `pickProjectFolder()`. No filesystem, shell, or Node access in the renderer.
- **No new npm dependencies in `frontend/`** beyond what already exists. The Electron toolchain lives in `desktop/` only.
- **The web build must remain unchanged**: `npm run build` in `frontend/` still produces the same bundle for Vercel, and `frontend/.env` still points at `http://localhost:8005`.
- **Gateway CORS allowlist must include `http://localhost:4321`** (compose default and root `.env`).
- **Product name is `Nexus AI`.** No `Cortex` strings in new user-facing copy.
- **Windows targets only**: NSIS installer and portable executable. No macOS or Linux builds.
- **Unsigned installer.** No code-signing certificate is in scope; SmartScreen warnings are expected and documented.

---

## Review Focus

Failure modes the spec implies but that individual tasks' tests do not obviously cover. Each is pinned to a task below.

| #   | Input / condition                                                       | Expected behaviour                                                                        | Owning task    |
| --- | ----------------------------------------------------------------------- | ----------------------------------------------------------------------------------------- | -------------- |
| 1   | Chromium resolves `localhost` to `::1` while the server bound only IPv4 | Page still loads; both loopback addresses are bound                                       | Task 2         |
| 2   | UI loaded from `127.0.0.1:4321` instead of `localhost:4321`             | Cookie is dropped and sign-in silently fails — the origin string is asserted, not assumed | Task 2, Task 7 |
| 3   | `docker` binary absent, vs. daemon stopped, vs. compose failing         | Three distinct messages, not one generic error                                            | Task 4         |
| 4   | Compose succeeds but the gateway is still unhealthy after the timeout   | The gate reports the timeout and the last probe error, not a generic failure              | Task 4, Task 6 |
| 5   | Popup opens but the OAuth result never reaches the opener               | A 30-second timeout surfaces "Login timed out" instead of a silent hang                   | Task 3, Task 8 |
| 6   | `sharp` missing or failing to rasterise the SVG                         | Build continues with the default Electron icon and prints a warning                       | Task 5         |
| 7   | Port 4321 already occupied by another process                           | Startup fails with a dialog naming the port                                               | Task 2         |
| 8   | A `blob:` download triggered from the renderer                          | Native save dialog appears and the suggested filename is preserved                        | Task 3         |
| 9   | Project folder never configured                                         | Folder picker opens before any compose command runs                                       | Task 4, Task 6 |

---

## File Structure

```
desktop/                          NEW — Electron package (own node_modules)
  package.json                    electron, electron-builder, scripts
  main.js                         app lifecycle, window, wiring of the modules below
  preload.cjs                     contextBridge: exactly four functions
  static-server.js                serves frontend/dist on 127.0.0.1 + ::1
  health.js                       gateway reachability probe
  docker.js                       docker compose control
  settings.js                     persisted project folder
  build.js                        frontend build -> icon -> electron-builder
  electron-builder.yml            appId, product name, win targets
  icons/icon.png                  512x512 rasterised brand mark (generated)

frontend/
  .env.desktop                    NEW — VITE_SERVER_URL=http://localhost:8005
  src/ui/desktopBridge.js         NEW — bridge accessor with a browser no-op fallback
  src/components/ServicesGate.jsx NEW — "services not running" screen
  src/App.jsx                     MODIFIED — render ServicesGate before AuthScreen
  scripts/smoke-electron.mjs      NEW — Electron-mode smoke assertions
  scripts/smoke.mjs               MODIFIED — delegate to the electron script when --electron

docker-compose.yml                MODIFIED — add http://localhost:4321 to FRONTEND_URLS default
.env                              MODIFIED — add http://localhost:4321 to FRONTEND_URLS
SETUP.md                          MODIFIED — desktop application section
DEPLOY.md                         MODIFIED — note that the desktop app is local-only
paper/paper.md, paper/paper.tex   MODIFIED — one sentence in implementation status
paper/Nexus_AI_Second_Review_v1.2.pptx  MODIFIED — repository map on slide 18
```

Responsibility boundary: every file in `desktop/` is testable without Electron's window. `static-server.js`, `health.js`, `docker.js`, and `settings.js` export plain functions; `main.js` is the only file that imports `electron`.

---

## Task 1: Scaffold the `desktop/` package and prove the toolchain runs

**Files:**
- Create: `desktop/package.json`
- Create: `desktop/.gitignore`
- Create: `desktop/smoke.test.mjs` — the assertion harness used by Tasks 2, 4, 5
- Create: `desktop/smoke.run.mjs` — the runner entry point

**Interfaces:**
- Consumes: nothing.
- Produces: `desktop/smoke.test.mjs` exporting `runCase(name, fn)`, `assert(condition, message)`, `assertEqual(actual, expected, message)`, and `async summary()`; plus `desktop/smoke.run.mjs`, the `npm test` entry point that imports the harness and runs the suite. Tasks 2–5 append cases to `smoke.test.mjs` and never add a runner.

**The harness is split in two on purpose.** `smoke.test.mjs` only registers cases; `smoke.run.mjs` imports it and runs the suite. A single file that both registers cases and runs them cannot know when module evaluation has finished, so the runner can fire while later cases are still being registered — silently skipping them with a green exit. Splitting the files removes that failure mode structurally.

- [ ] **Step 1: Create the package manifest**

`desktop/package.json`:

```json
{
  "name": "nexus-ai-desktop",
  "version": "1.0.0",
  "private": true,
  "description": "Nexus AI desktop application",
  "type": "module",
  "main": "main.js",
  "scripts": {
    "start": "electron .",
    "test": "node smoke.run.mjs",
    "build": "node build.js",
    "package": "node build.js"
  },
  "devDependencies": {
    "electron": "^45.3.0",
    "electron-builder": "^26.18.0",
    "sharp": "^0.34.4"
  }
}
```

Note the exact versions: `electron` is `^45.3.0` and `electron-builder` is `^26.18.0`, matching the versions published to the npm registry at spec time. `sharp` is `^0.34.4`.

`"type": "module"` makes the main-process modules ES modules. The preload script is the exception: a **sandboxed** preload must be CommonJS, so it is named `preload.cjs` and is the only `.cjs` file in the package.

- [ ] **Step 2: Create the gitignore**

`desktop/.gitignore`:

```
node_modules
release
icons/icon.png
```

`icons/icon.png` is generated by the build, so it is not committed.

- [ ] **Step 3: Create the test harness**

`desktop/smoke.test.mjs` — registration and assertions only, no runner:

```javascript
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
```

Running `desktop/smoke.test.mjs` directly registers cases but runs nothing —
that file is a registration module, not an entry point. Use `npm test`, which
executes `desktop/smoke.run.mjs`.

`desktop/smoke.run.mjs` — the runner entry point:

```javascript
// Runner for the desktop package's assertion harness.
//
//   node smoke.run.mjs
//
// It imports the harness first, so every case in smoke.test.mjs — including
// the ones later tasks append to that file — is registered before the suite
// starts. Running the suite from a separate module is what prevents a case
// registered after the runner began from being silently skipped.

import { summary } from "./smoke.test.mjs";

// The harness prints nothing *while* a case is running, so the watchdog's
// quiet window must be LONGER than the harness's per-case bound — otherwise
// the watchdog reports a slow-but-failing case before the harness can name
// it, and a legitimate long case is failed by the watchdog instead of being
// allowed to finish. Both values are read from the same environment
// variable so they cannot drift apart.
const CASE_TIMEOUT_MS = readPositiveInt(process.env.NEXUS_TEST_CASE_TIMEOUT_MS, 30000);
const WATCHDOG_IDLE_MS = CASE_TIMEOUT_MS + 2000;
const WATCHDOG_TICK_MS = 250;

function readPositiveInt(raw, fallback) {
  const parsed = Number.parseInt(raw ?? "", 10);
  return Number.isInteger(parsed) && parsed > 0 ? parsed : fallback;
}

let lastActivityAt = Date.now();
const originalLog = console.log;
console.log = (...args) => {
  lastActivityAt = Date.now();
  originalLog(...args);
};

let quietSince = null;
const watchdog = setInterval(() => {
  if (Date.now() - lastActivityAt < WATCHDOG_IDLE_MS) {
    quietSince = null;
    return;
  }
  if (quietSince === null) {
    quietSince = Date.now();
    return;
  }
  originalLog("\nwatchdog: the suite did not settle — ending the process");
  process.exit(1);
}, WATCHDOG_TICK_MS);
watchdog.unref();

const failures = await summary();
process.exit(failures > 0 ? 1 : 0);
```

Set the `test` script in `desktop/package.json` to run the runner, not the harness:

```json
"test": "node smoke.run.mjs"
```

- [ ] **Step 4: Install dependencies**

Run: `cd desktop && npm install --no-audit --no-fund`
Expected: installs electron, electron-builder, and sharp. If `sharp` fails to install on this Windows machine, note it — Task 5 handles a missing `sharp` gracefully, so the install must not be treated as a hard failure. If it does fail, run `npm install --no-audit --no-fund --omit=optional` and record that `sharp` is unavailable.

- [ ] **Step 5: Verify Electron downloaded and starts**

Create `desktop/main.js` as a placeholder for this task only:

```javascript
import { app } from "electron";

app.whenReady().then(() => {
  console.log("electron-ready", process.versions.electron);
  app.quit();
});
```

Run: `cd desktop && npm start`
Expected: prints `electron-ready <version>` and exits cleanly.

- [ ] **Step 6: Commit**

```bash
git add desktop/package.json desktop/.gitignore desktop/smoke.test.mjs desktop/main.js
git commit -m "build(desktop): scaffold Electron package with assertion harness"
```

---

## Task 2: Serve the built frontend over `http://localhost:4321`

**Files:**
- Create: `desktop/static-server.js`
- Modify: `desktop/smoke.test.mjs` (append cases)
- Create: `desktop/main.js` (replace the placeholder)

**Interfaces:**
- Consumes: `frontend/dist` on disk.
- Produces: `createStaticServer({ rootDir, port })` returning `{ url, close(), port }`. Task 5's `build.js` and Task 7's smoke script depend on `url` being the literal string `http://localhost:4321`.

- [ ] **Step 1: Write the failing test**

Append to `desktop/smoke.test.mjs`:

```javascript
import { createStaticServer } from "./static-server.js";
import { request } from "node:http";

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
```

`await server.ready()` is required before reading `server.port`: the server binds
inside `ready()`, so the port is still `0` until it resolves.

Also add at the top of `desktop/smoke.test.mjs`, after the existing imports:

```javascript
import { fileURLToPath } from "node:url";
import { dirname, resolve } from "node:path";

const here = dirname(fileURLToPath(import.meta.url));
const DIST_DIR = resolve(here, "..", "frontend", "dist");
```

No runner is added to `desktop/smoke.test.mjs`. The runner is `desktop/smoke.run.mjs`, created in Task 1; `npm test` executes it.

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd desktop && npm test`
Expected: FAIL with `Cannot find module './static-server.js'` or `ERR_MODULE_NOT_FOUND`.

- [ ] **Step 3: Write the implementation**

`desktop/static-server.js`:

```javascript
import { createServer } from "node:http";
import { createReadStream, existsSync, statSync } from "node:fs";
import { extname, join, normalize, resolve, sep } from "node:path";

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".woff": "font/woff",
  ".woff2": "font/woff2",
  ".json": "application/json; charset=utf-8",
  ".ico": "image/x-icon",
};

// Both loopback addresses are bound because Chromium may resolve `localhost` to
// either. Binding only one of them makes the app fail on the other.
const LOOPBACK_HOSTS = ["127.0.0.1", "::1"];

function resolveFile(rootDir, urlPath) {
  const decoded = decodeURIComponent(urlPath.split("?")[0]);
  const candidate = resolve(rootDir, "." + normalize(decoded));
  // Directory traversal guard: the resolved path must stay under rootDir.
  if (candidate !== rootDir && !candidate.startsWith(rootDir + sep)) return null;
  if (existsSync(candidate) && statSync(candidate).isFile()) return candidate;
  return null;
}

export function createStaticServer({ rootDir, port }) {
  const servers = [];

  const handler = (req, res) => {
    const file = resolveFile(rootDir, req.url || "/");
    const isDocument = !file || extname(file) === ".html";

    if (file) {
      const headers = {
        "Content-Type": MIME[extname(file)] || "application/octet-stream",
        "X-Content-Type-Options": "nosniff",
      };
      // Hashed assets are immutable; the document never is.
      headers["Cache-Control"] = isDocument ? "no-store" : "public, max-age=31536000, immutable";
      if (isDocument) {
        // Firebase's popup flow needs a live window.opener.
        headers["Cross-Origin-Opener-Policy"] = "same-origin-allow-popups";
      }
      res.writeHead(200, headers);
      createReadStream(file).pipe(res);
      return;
    }

    // SPA fallback.
    const index = join(rootDir, "index.html");
    if (!existsSync(index)) {
      res.writeHead(404, { "Content-Type": "text/plain; charset=utf-8" });
      res.end("frontend/dist not found — run the frontend build first");
      return;
    }
    res.writeHead(200, {
      "Content-Type": MIME[".html"],
      "Cache-Control": "no-store",
      "X-Content-Type-Options": "nosniff",
      "Cross-Origin-Opener-Policy": "same-origin-allow-popups",
    });
    createReadStream(index).pipe(res);
  };

  let boundPort = port;

  const listen = (host) =>
    new Promise((resolvePromise, rejectPromise) => {
      const server = createServer(handler);
      server.on("error", rejectPromise);
      server.listen(port, host, () => {
        const address = server.address();
        if (address && typeof address === "object") boundPort = address.port;
        servers.push(server);
        resolvePromise();
      });
    });

  return {
    get port() {
      return boundPort;
    },
    // The literal hostname matters: `localhost` keeps the UI same-site with
    // the gateway, so the SameSite=lax session cookie is still sent.
    get url() {
      return `http://localhost:${boundPort}`;
    },
    async ready() {
      await Promise.all(LOOPBACK_HOSTS.map(listen));
      return this;
    },
    async close() {
      await Promise.all(
        servers.map((server) => new Promise((resolvePromise) => server.close(resolvePromise)))
      );
    },
  };
}
```

- [ ] **Step 4: Run the test to verify it passes**

Run: `cd frontend && npm run build` then `cd ../desktop && npm test`
Expected: PASS for all three cases.

The frontend build must exist before this test passes; `DIST_DIR` points at `../frontend/dist`.

- [ ] **Step 5: Replace the placeholder main.js**

`desktop/main.js`:

```javascript
import { app, BrowserWindow, dialog, shell } from "electron";
import { existsSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { createStaticServer } from "./static-server.js";

const here = fileURLToPath(new URL(".", import.meta.url));
const PORT = 4321;
const APP_URL = `http://localhost:${PORT}`;

// In development the frontend build sits next to the desktop package. In a
// packaged app it is copied into the resources directory by electron-builder's
// extraResources rule, so the two paths differ.
const DIST_DIR = app.isPackaged
  ? join(process.resourcesPath, "dist")
  : resolve(here, "..", "frontend", "dist");

let server = null;
let mainWindow = null;

async function createWindow() {
  mainWindow = new BrowserWindow({
    width: 1440,
    height: 900,
    minWidth: 960,
    minHeight: 640,
    backgroundColor: "#0A0B0D",
    show: false,
    webPreferences: {
      preload: resolve(here, "preload.cjs"),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
    },
  });

  mainWindow.once("ready-to-show", () => mainWindow.show());

  // The window-open handler is deliberately NOT installed here. The app signs
  // in with Firebase `signInWithPopup`, which opens an https://...firebaseapp.com
  // window; a handler that denies every non-localhost URL would break sign-in
  // and nullify the COOP header this task sets. Task 3 owns the handler and
  // allows the auth origin explicitly.

  await mainWindow.loadURL(APP_URL);
}

app.whenReady().then(async () => {
  if (!existsSync(DIST_DIR)) {
    dialog.showErrorBox(
      "Nexus AI",
      `The frontend build was not found at:\n${DIST_DIR}\n\nRun "npm run build" in the frontend folder first.`
    );
    app.quit();
    return;
  }

  server = createStaticServer({ rootDir: DIST_DIR, port: PORT });
  try {
    await server.ready();
  } catch (error) {
    dialog.showErrorBox(
      "Nexus AI",
      `Could not start the local interface server on port ${PORT}.\n\n${error.message}\n\n` +
        "Another program may already be using that port."
    );
    app.quit();
    return;
  }

  await createWindow();

  app.on("activate", () => {
    if (BrowserWindow.getAllWindows().length === 0) createWindow();
  });
});

app.on("window-all-closed", () => {
  if (process.platform !== "darwin") app.quit();
});

app.on("before-quit", async () => {
  if (server) await server.close();
});
```

- [ ] **Step 6: Commit**

```bash
git add desktop/static-server.js desktop/main.js desktop/smoke.test.mjs
git commit -m "feat(desktop): serve the built frontend over http://localhost:4321"
```

---

## Task 3: Preload bridge, popup handling, and download handling

**Files:**
- Create: `desktop/preload.cjs`
- Modify: `desktop/main.js`
- Modify: `desktop/smoke.test.mjs` (append cases)

**Interfaces:**
- Consumes: `createStaticServer` from Task 2.
- Produces: `desktop/preload.cjs` exposing `window.nexus` with exactly `status()`, `startServices()`, `stopServices()`, `pickProjectFolder()`. Task 4 fills in `status`/`startServices`/`stopServices`; Task 6's `ServicesGate` consumes `window.nexus` from the renderer.

**The preload must be CommonJS.** A sandboxed preload runs in a restricted context where `require` is a small built-in shim: `electron` is available, but ESM `import` is not. The file is therefore named `preload.cjs` so Node treats it as CommonJS while the rest of the package is ESM.

- [ ] **Step 1: Write the failing test**

Append to `desktop/smoke.test.mjs`:

```javascript
runCase("preload exposes exactly the four bridge functions", async () => {
  const source = await readFile(resolve(here, "preload.cjs"), "utf8");
  for (const name of ["status", "startServices", "stopServices", "pickProjectFolder"]) {
    assert(source.includes(`${name}:`), `preload exposes ${name}`);
  }
  // Nothing beyond the four functions may cross the bridge.
  const exposed = [...source.matchAll(/^\s{2}(\w+):/gm)].map((match) => match[1]);
  assertEqual(
    exposed.sort().join(","),
    "pickProjectFolder,startServices,status,stopServices",
    "preload surface"
  );
  // A sandboxed preload must be CommonJS and must not pull in Node modules.
  assert(source.includes('require("electron")'), "preload requires electron");
  assert(!source.includes("from 'electron'"), "preload must not use ESM import");
  assert(!source.includes("ipcRenderer.on"), "preload must not register listeners");
  assert(!/require\("(?!electron")/.test(source), "preload must not require other modules");
});
```

Add `import { readFile } from "node:fs/promises";` to the imports at the top of `desktop/smoke.test.mjs`.

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd desktop && npm test`
Expected: FAIL with `ENOENT: no such file or directory ... preload.cjs`.

- [ ] **Step 3: Write the preload**

`desktop/preload.cjs`:

```javascript
const { contextBridge, ipcRenderer } = require("electron");

// Exactly four functions cross the bridge. The renderer gets no filesystem,
// shell, or Node access — each function maps to one user-visible action.
contextBridge.exposeInMainWorld("nexus", {
  status: () => ipcRenderer.invoke("nexus:status"),
  startServices: () => ipcRenderer.invoke("nexus:start-services"),
  stopServices: () => ipcRenderer.invoke("nexus:stop-services"),
  pickProjectFolder: () => ipcRenderer.invoke("nexus:pick-project-folder"),
});
```

- [ ] **Step 4: Run the test to verify it passes**

Run: `cd desktop && npm test`
Expected: PASS for the preload case; the other cases still pass.

- [ ] **Step 5: Wire the IPC handlers and popup/download behaviour into main.js**

Add to `desktop/main.js`, above `app.whenReady()`:

```javascript
import { ipcMain } from "electron";
import { getStatus } from "./health.js";
import { startServices, stopServices } from "./docker.js";
import { getSettings, setProjectFolder } from "./settings.js";

// IPC handlers are registered before the window opens so the renderer's first
// status call always finds a handler.
ipcMain.handle("nexus:status", async () => {
  const settings = await getSettings();
  const health = await getStatus();
  return { ...health, projectFolder: settings.projectFolder };
});

ipcMain.handle("nexus:start-services", async () => {
  const settings = await getSettings();
  if (!settings.projectFolder) {
    return { ok: false, code: "no-project-folder", message: "Choose the Nexus AI project folder first." };
  }
  return startServices(settings.projectFolder);
});

ipcMain.handle("nexus:stop-services", async () => {
  const settings = await getSettings();
  if (!settings.projectFolder) {
    return { ok: false, code: "no-project-folder", message: "No project folder is configured." };
  }
  return stopServices(settings.projectFolder);
});

ipcMain.handle("nexus:pick-project-folder", async () => {
  const result = await dialog.showOpenDialog({
    title: "Select the Nexus AI project folder",
    properties: ["openDirectory"],
    message: "Choose the folder that contains docker-compose.yml",
  });
  if (result.canceled || !result.filePaths[0]) {
    return { ok: false, code: "cancelled", message: "No folder was selected." };
  }
  const folder = result.filePaths[0];
  await setProjectFolder(folder);
  return { ok: true, projectFolder: folder };
});
```

Then, inside `createWindow()`, add:

```javascript
  // The Google sign-in popup is a real child window. It must keep its
  // relationship with the opener — Firebase reads the credential back from
  // window.opener — so the window is ALLOWED to be created rather than
  // denied, and the static server's COOP header keeps that relationship
  // alive across the origin change.
  //
  // Returning `{ action: "deny" }` makes `window.open()` return null, which
  // Firebase treats as a blocked popup (`auth/popup-blocked`) and which also
  // severs `window.opener` — so the sign-in flow fails outright.
  mainWindow.webContents.setWindowOpenHandler(({ url }) => {
    const origin = originOf(url);
    if (origin === AUTH_ORIGIN) {
      // A third-party page: it gets no bridge, and it stays sandboxed.
      return {
        action: "allow",
        overrideBrowserWindowOptions: {
          width: 520,
          height: 640,
          parent: mainWindow,
          modal: false,
          show: true,
          webPreferences: {
            preload: undefined,
            contextIsolation: true,
            nodeIntegration: false,
            sandbox: true,
          },
        },
      };
    }
    if (origin === APP_ORIGIN) {
      // A second window of the app itself: it keeps the preload bridge and
      // the same session as the window that opened it.
      return {
        action: "allow",
        overrideBrowserWindowOptions: {
          width: 520,
          height: 640,
          parent: mainWindow,
          modal: false,
          show: true,
          webPreferences: {
            preload: resolve(here, "preload.cjs"),
            contextIsolation: true,
            nodeIntegration: false,
            sandbox: true,
          },
        },
      };
    }
    // Everything else opens in the system browser — but only an http(s) URL,
    // so a file: or custom-scheme URL can never be launched by the OS.
    if (url.startsWith("http://") || url.startsWith("https://")) {
      shell.openExternal(url).catch(() => {});
    }
    return { action: "deny" };
  });

  // The app window must not be navigated to a foreign origin: the preload
  // bridge stays attached to the window and would otherwise be handed to
  // whatever page the window loaded.
  mainWindow.webContents.on("will-navigate", (event, url) => {
    if (!url.startsWith(APP_URL)) event.preventDefault();
  });
```

Task 2 does not install a window-open handler, so this handler is the only one.

The auth popup is a real child window. It must keep its relationship with the
opener, so it is created with the same session and parented to the main window.
The allowlist matters: Firebase opens `https://<project>.firebaseapp.com`, and
denying that origin would break sign-in entirely and nullify the COOP header
the static server sets. Anything that is neither the local app nor the auth
origin opens in the system browser — and only if it is an `http:`/`https:` URL,
so a `file:` or custom-scheme URL can never be launched by the OS.

Add a navigation guard as well: the app window must not be navigated to a
foreign origin, because the preload bridge stays attached to the window and
would otherwise be handed to that origin.

Add the download handler inside `createWindow()`, before `await mainWindow.loadURL(APP_URL);`:

```javascript
  // The Build view and PDF agent download via blob: URLs. Electron's own save
  // dialog is used, pre-filled with the filename the renderer suggested.
  //
  // The download must NOT be prevented here. `event.preventDefault()` cancels
  // the item outright — Electron removes it — so a save path set afterwards
  // has no effect and the file is never written. Setting the dialog's options
  // instead leaves the download alive and lets Electron show the dialog.
  attachDownloadHandler(mainWindow.webContents.session);
```

with the handler itself defined at module scope, because the session outlives
any one window and the handler must be attached only once:

```javascript
let downloadHandlerAttached = false;

function attachDownloadHandler(session) {
  if (downloadHandlerAttached) return;
  downloadHandlerAttached = true;
  session.on("will-download", (event, item) => {
    item.setSaveDialogOptions({
      title: "Save file",
      defaultPath: join(app.getPath("downloads"), item.getFilename()),
    });
  });
}
```

Note: `defaultPath` is the user's Downloads folder with the suggested filename.
A bare relative filename would resolve against the process working directory,
which is not where the user expects the file.

- [ ] **Step 6: Commit**

```bash
git add desktop/preload.cjs desktop/main.js desktop/smoke.test.mjs
git commit -m "feat(desktop): add the four-function preload bridge, popup and download handling"
```

Note: `main.js` now imports `./health.js`, `./docker.js`, and `./settings.js`, which do not exist yet. The Electron app will fail to start until Task 4 creates them. That is expected; the smoke cases in this task do not import `main.js`.

### 6.1 Ruling: window policy is a pure module, and the auth origin is a pattern

Two amendments to this task, both forced by review findings:

**The auth origin must not be a hard-coded copy of a frontend build-time value.**
The frontend reads `VITE_FIREBASE_AUTH_DOMAIN` at build time; the desktop main
process would have to duplicate it, and nothing in the repo could catch the two
drifting — and a drift reproduces exactly the symptom this task fixed (the
popup opens, the credential never reaches the opener).

Instead the allowlist is **pattern-based**: any `https` host ending in
`.firebaseapp.com`, plus `accounts.google.com`, is a third-party origin that may
open a window. Such a window receives **no preload**, so it gains no bridge
access; only the app's own origin ever receives the preload. The allowlist can
therefore be slightly broad without becoming a privilege boundary.

**The window policy is a pure function in its own module**, so it can be tested
without launching Electron. `desktop/windowPolicy.js` exports:

```javascript
// Decides what happens when the app tries to open a window.
//
// Returns one of:
//   { kind: "app" }         — our own origin; the child keeps the preload bridge
//   { kind: "third-party" } — an allowed auth origin; the child gets NO preload
//   { kind: "external" }    — anything else; opens in the system browser
export function resolveWindowOpen(url, { appOrigin }) { /* … */ }

// True when the window may navigate to the given URL. The app's own origin
// only — a child window that navigates elsewhere would hand the preload
// bridge to a foreign page.
export function isAllowedNavigation(url, { appOrigin }) { /* … */ }
```

`main.js` applies the result. The child-window navigation guard is attached
through `did-create-window`, so it covers every child the app opens — not just
the main window.


---

## Task 4: Health probe, Docker control, and settings persistence

**Files:**
- Create: `desktop/health.js`
- Create: `desktop/docker.js`
- Create: `desktop/settings.js`
- Modify: `desktop/smoke.test.mjs` (append cases)

**Interfaces:**
- Consumes: nothing from earlier tasks except the Node standard library.
- Produces:
  - `getStatus()` → `Promise<{ reachable: boolean, detail: string }>`
  - `startServices(projectFolder)` → `Promise<{ ok: boolean, code: string, message: string }>`
  - `stopServices(projectFolder)` → `Promise<{ ok: boolean, code: string, message: string }>`
  - `getSettings()` → `Promise<{ projectFolder: string | null }>`
  - `setProjectFolder(folder)` → `Promise<void>`

  Task 3's `main.js` and Task 6's `ServicesGate` consume these exact names and shapes.

- [ ] **Step 1: Write the failing tests**

Append to `desktop/smoke.test.mjs`:

```javascript
import { getStatus } from "./health.js";
import { startServices, classifyDockerError } from "./docker.js";
import { getSettings, setProjectFolder } from "./settings.js";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";

runCase("health probe reports the gateway as unreachable when nothing is listening", async () => {
  // Port 1 is privileged and never listening.
  const status = await getStatus({ port: 1, timeoutMs: 800 });
  assertEqual(status.reachable, false, "reachable");
  assert(status.detail.length > 0, "detail is populated");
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
});
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cd desktop && npm test`
Expected: FAIL with `Cannot find module './health.js'`.

- [ ] **Step 3: Write the health probe**

`desktop/health.js`:

```javascript
import { request } from "node:http";

const DEFAULT_PORT = 8005;
const DEFAULT_TIMEOUT_MS = 3000;
const CACHE_MS = 5000;

let cached = null;
let cachedAt = 0;

export async function getStatus({ port = DEFAULT_PORT, timeoutMs = DEFAULT_TIMEOUT_MS } = {}) {
  const now = Date.now();
  if (cached && now - cachedAt < CACHE_MS) return cached;

  const result = await new Promise((resolvePromise) => {
    const req = request(
      { host: "127.0.0.1", port, path: "/api", method: "GET", timeout: timeoutMs },
      (res) => {
        let body = "";
        res.on("data", (chunk) => (body += chunk));
        res.on("end", () => {
          if (res.statusCode === 200) {
            resolvePromise({ reachable: true, detail: "Gateway is running." });
          } else {
            resolvePromise({
              reachable: false,
              detail: `The gateway answered with HTTP ${res.statusCode}.`,
            });
          }
        });
      }
    );
    req.on("timeout", () => {
      req.destroy();
      resolvePromise({ reachable: false, detail: "The gateway did not respond in time." });
    });
    req.on("error", (error) => {
      resolvePromise({
        reachable: false,
        detail: `The gateway is not reachable (${error.code || error.message}).`,
      });
    });
    req.end();
  });

  cached = result;
  cachedAt = now;
  return result;
}

export function resetHealthCache() {
  cached = null;
  cachedAt = 0;
}
```

- [ ] **Step 4: Write the Docker controller**

`desktop/docker.js`:

```javascript
import { spawn } from "node:child_process";

const TIMEOUT_MS = 300000;

export function classifyDockerError({ code, stderr }) {
  const text = String(stderr || "");
  if (code === "ENOENT") {
    return {
      ok: false,
      code: "docker-missing",
      message: "Docker Desktop is not installed on this machine.",
    };
  }
  if (/cannot connect to the docker daemon|docker daemon is not running/i.test(text)) {
    return {
      ok: false,
      code: "docker-not-running",
      message: "Docker Desktop is not running. Start it and try again.",
    };
  }
  return {
    ok: false,
    code: "compose-failed",
    message: text.trim() || "docker compose failed.",
  };
}

function runCompose(projectFolder, args) {
  return new Promise((resolvePromise) => {
    const child = spawn("docker", args, { cwd: projectFolder, shell: true });
    let stdout = "";
    let stderr = "";
    const timer = setTimeout(() => {
      child.kill();
      resolvePromise({
        code: 1,
        stdout,
        stderr: "docker compose timed out after 5 minutes.",
      });
    }, TIMEOUT_MS);

    child.stdout.on("data", (chunk) => (stdout += chunk));
    child.stderr.on("data", (chunk) => (stderr += chunk));
    child.on("error", (error) => {
      clearTimeout(timer);
      resolvePromise({ code: error.code || 1, stdout, stderr: error.message });
    });
    child.on("close", (code) => {
      clearTimeout(timer);
      resolvePromise({ code, stdout, stderr });
    });
  });
}

export async function startServices(projectFolder) {
  if (!projectFolder) {
    return {
      ok: false,
      code: "no-project-folder",
      message: "Choose the Nexus AI project folder first.",
    };
  }
  const result = await runCompose(projectFolder, ["compose", "up", "-d"]);
  if (result.code !== 0) return classifyDockerError(result);
  return { ok: true, code: "started", message: "Nexus AI services are starting." };
}

export async function stopServices(projectFolder) {
  if (!projectFolder) {
    return {
      ok: false,
      code: "no-project-folder",
      message: "No project folder is configured.",
    };
  }
  const result = await runCompose(projectFolder, ["compose", "stop"]);
  if (result.code !== 0) return classifyDockerError(result);
  return { ok: true, code: "stopped", message: "Nexus AI services stopped." };
}
```

- [ ] **Step 5: Write the settings store**

`desktop/settings.js`:

```javascript
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { tmpdir } from "node:os";

const SETTINGS_FILE = "settings.json";

function settingsDir() {
  if (process.env.NEXUS_SETTINGS_DIR) return resolve(process.env.NEXUS_SETTINGS_DIR);
  // Electron's userData path when running inside the app; a temp path when
  // exercised from plain Node.
  if (process.env.NEXUS_USER_DATA) return resolve(process.env.NEXUS_USER_DATA);
  return join(tmpdir(), "nexus-ai-desktop");
}

function settingsFile() {
  return join(settingsDir(), SETTINGS_FILE);
}

export async function getSettings() {
  try {
    const raw = await readFile(settingsFile(), "utf8");
    const parsed = JSON.parse(raw);
    return { projectFolder: parsed.projectFolder || null };
  } catch {
    return { projectFolder: null };
  }
}

export async function setProjectFolder(folder) {
  await mkdir(settingsDir(), { recursive: true });
  await writeFile(settingsFile(), JSON.stringify({ projectFolder: folder }, null, 2), "utf8");
}
```

- [ ] **Step 6: Run the tests to verify they pass**

Run: `cd desktop && npm test`
Expected: PASS for all cases.

- [ ] **Step 7: Commit**

```bash
git add desktop/health.js desktop/docker.js desktop/settings.js desktop/smoke.test.mjs
git commit -m "feat(desktop): add gateway health probe, docker control, and settings persistence"
```

---

## Task 5: Build pipeline and Windows packaging

**Files:**
- Create: `desktop/build.js`
- Create: `desktop/electron-builder.yml`
- Modify: `desktop/package.json` (add the `package` script)
- Modify: `desktop/smoke.test.mjs` (append cases)

**Interfaces:**
- Consumes: `frontend/dist` produced by the frontend build.
- Produces: `desktop/release/Nexus AI Setup 1.0.0.exe` and `desktop/release/Nexus AI 1.0.0.exe`.

- [ ] **Step 1: Write the failing tests**

Append to `desktop/smoke.test.mjs`:

```javascript
runCase("electron-builder config targets both Windows artifacts", async () => {
  const source = await readFile(resolve(here, "electron-builder.yml"), "utf8");
  assert(source.includes("nsis"), "nsis target present");
  assert(source.includes("portable"), "portable target present");
  assert(source.includes("com.nexusai.desktop"), "appId present");
  assert(source.includes("Nexus AI"), "product name present");
});

runCase("icon generation degrades gracefully when sharp is unavailable", async () => {
  const { ensureIcon } = await import("./build.js");
  const result = await ensureIcon({ target: resolve(here, "icons", "icon.png"), source: resolve(here, "..", "frontend", "public", "favicon.svg") });
  assert(typeof result.ok === "boolean", "returns an ok flag");
  if (result.ok) {
    assert(result.warning === undefined, "no warning on success");
  } else {
    assert(result.warning.length > 0, "a warning explains the fallback");
  }
});
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cd desktop && npm test`
Expected: FAIL with `ENOENT ... electron-builder.yml`.

- [ ] **Step 3: Write the build script**

`desktop/build.js`:

```javascript
import { spawn } from "node:child_process";
import { mkdir } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const FRONTEND_DIR = resolve(here, "..", "frontend");
const ICON_TARGET = resolve(here, "icons", "icon.png");
const ICON_SOURCE = resolve(FRONTEND_DIR, "public", "favicon.svg");

function run(command, args, cwd) {
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawn(command, args, { cwd, shell: true, stdio: "inherit" });
    child.on("error", rejectPromise);
    child.on("close", (code) => {
      if (code === 0) resolvePromise();
      else rejectPromise(new Error(`${command} ${args.join(" ")} exited with code ${code}`));
    });
  });
}

// The brand mark is rasterised for the installer icon. If sharp is missing or
// the SVG will not rasterise, the build continues with the default Electron
// icon and says so — an icon is not worth a failed build.
export async function ensureIcon({ target, source }) {
  try {
    const { default: sharp } = await import("sharp");
    await mkdir(dirname(target), { recursive: true });
    await sharp(source, { density: 384 }).resize(512, 512, { fit: "contain" }).png().toFile(target);
    return { ok: true, path: target };
  } catch (error) {
    return {
      ok: false,
      path: null,
      warning: `Icon generation skipped (${error.message}). Using the default Electron icon.`,
    };
  }
}

async function main() {
  console.log("[1/3] Building the frontend for the desktop target…");
  await run("npm", ["run", "build", "--", "--mode", "desktop"], FRONTEND_DIR);

  console.log("[2/3] Preparing the application icon…");
  const icon = await ensureIcon({ target: ICON_TARGET, source: ICON_SOURCE });
  if (icon.ok) {
    console.log(`      icon written to ${icon.path}`);
  } else {
    console.warn(`      ${icon.warning}`);
  }

  console.log("[3/3] Packaging Windows artifacts…");
  await run("npx", ["electron-builder", "--win", "--config", "electron-builder.yml"], here);
  console.log("Done. Artifacts are in desktop/release.");
}

if (process.argv[1] && import.meta.url.endsWith(process.argv[1].replace(/\\/g, "/"))) {
  main().catch((error) => {
    console.error(error.message);
    process.exit(1);
  });
}
```

- [ ] **Step 4: Write the electron-builder config**

`desktop/electron-builder.yml`:

```yaml
appId: com.nexusai.desktop
productName: Nexus AI
copyright: Nexus AI
directories:
  output: release
  buildResources: icons
files:
  - main.js
  - preload.cjs
  - static-server.js
  - health.js
  - docker.js
  - settings.js
  - package.json
extraResources:
  - from: ../frontend/dist
    to: dist
    filter:
      - "**/*"
asar: true
win:
  target:
    - target: nsis
      arch:
        - x64
    - target: portable
      arch:
        - x64
  icon: icons/icon.png
nsis:
  oneClick: false
  perMachine: false
  allowToChangeInstallationDirectory: true
  createDesktopShortcut: true
  createStartMenuShortcut: true
  shortcutName: Nexus AI
  artifactName: "Nexus AI Setup ${version}.exe"
portable:
  artifactName: "Nexus AI ${version}.exe"
```

Each YAML key appears exactly once — `nsis:` and `portable:` are separate sections, not repeated blocks. `preload.cjs` is listed explicitly because the package is `"type": "module"` and the `.cjs` extension is what keeps it CommonJS.

- [ ] **Step 5: Add the desktop env file and the package script**

`frontend/.env.desktop`:

```
# Baked into the desktop build only. The desktop app always talks to the
# local gateway; the browser build uses frontend/.env.
VITE_SERVER_URL=http://localhost:8005
```

In `desktop/package.json`, add to `scripts`:

```json
"package": "node build.js"
```

- [ ] **Step 6: Run the tests to verify they pass**

Run: `cd desktop && npm test`
Expected: PASS for all cases, including the icon-fallback case.

- [ ] **Step 7: Commit**

```bash
git add desktop/build.js desktop/electron-builder.yml desktop/package.json desktop/smoke.test.mjs frontend/.env.desktop
git commit -m "build(desktop): add the Windows packaging pipeline with icon fallback"
```

---

## Task 6: The `ServicesGate` screen and the renderer bridge

**Files:**
- Create: `frontend/src/ui/desktopBridge.js`
- Create: `frontend/src/components/ServicesGate.jsx`
- Modify: `frontend/src/App.jsx`

**Interfaces:**
- Consumes: `window.nexus` exposed by Task 3's `desktop/preload.cjs`, with the Task 4 shapes: `status()` → `{ reachable, detail, projectFolder }`, `startServices()` → `{ ok, code, message }`, `stopServices()` → `{ ok, code, message }`, `pickProjectFolder()` → `{ ok, code, message, projectFolder }`.
- Produces: `desktopBridge` from `frontend/src/ui/desktopBridge.js` — an object that is `null` in a browser build and the bridge in a desktop build. Task 7 asserts on the rendered gate.

- [ ] **Step 1: Write the failing test**

Create `frontend/scripts/services-gate.test.mjs` — a static-source assertion test that runs without a browser:

```javascript
import { readFile } from "node:fs/promises";
import { resolve } from "node:path";

const root = resolve(import.meta.dirname, "..");

function assert(condition, message) {
  if (!condition) throw new Error(message || "assertion failed");
}

const cases = [];
function runCase(name, fn) {
  cases.push({ name, fn });
}

const app = await readFile(resolve(root, "src", "App.jsx"), "utf8");
const bridge = await readFile(resolve(root, "src", "ui", "desktopBridge.js"), "utf8");
const gate = await readFile(resolve(root, "src", "components", "ServicesGate.jsx"), "utf8");

runCase("desktopBridge returns null when no desktop bridge is present", () => {
  assert(bridge.includes("window.nexus"), "bridge reads window.nexus");
  assert(bridge.includes("null"), "bridge has a null fallback");
});

runCase("App renders ServicesGate before the login screen", () => {
  // Match the early-return forms, not the import statements: an import of
  // ServicesGate sits above an import of AuthScreen whatever the render order
  // is, so comparing those offsets would prove nothing.
  const gateReturn = app.indexOf("if (isDesktop() && !servicesReady)");
  const authReturn = app.indexOf("if (!user) return <AuthScreen");
  assert(gateReturn > -1, "App has the ServicesGate early return");
  assert(authReturn > -1, "App has the AuthScreen early return");
  assert(gateReturn < authReturn, "ServicesGate is rendered before AuthScreen");
});

runCase("ServicesGate offers start, retry, and folder selection", () => {
  assert(gate.includes("Start services"), "start action present");
  assert(gate.includes("Retry"), "retry action present");
  assert(gate.includes("pickProjectFolder"), "folder picker present");
  assert(gate.includes("no-project-folder"), "handles the never-configured case");
  assert(gate.includes("project-folder-missing"), "handles the folder-vanished case");
});

let failed = 0;
for (const testCase of cases) {
  try {
    await testCase.fn();
    console.log(`PASS  ${testCase.name}`);
  } catch (error) {
    failed += 1;
    console.log(`FAIL  ${testCase.name} — ${error.message}`);
  }
}
console.log(`\n${cases.length - failed}/${cases.length} cases passed`);
process.exit(failed > 0 ? 1 : 0);
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd frontend && node scripts/services-gate.test.mjs`
Expected: FAIL with `ENOENT ... desktopBridge.js`.

- [ ] **Step 3: Write the bridge accessor**

`frontend/src/ui/desktopBridge.js`:

```javascript
// The desktop app exposes window.nexus through its preload script. In a
// browser build there is no bridge, and every consumer treats null as
// "this is the web app" — the desktop-only screens then never render.
export const desktopBridge =
  typeof window !== "undefined" && window.nexus ? window.nexus : null;

export function isDesktop() {
  return desktopBridge !== null;
}
```

- [ ] **Step 4: Write the ServicesGate screen**

`frontend/src/components/ServicesGate.jsx`:

```jsx
import { useCallback, useEffect, useState } from "react";
import {
  HiOutlineArrowPath,
  HiOutlineCube,
  HiOutlineFolderOpen,
  HiOutlinePlay,
} from "react-icons/hi2";
import { Button, cx } from "../ui/primitives";
import { Wordmark } from "../brand";
import { desktopBridge } from "../ui/desktopBridge";

const POLL_INTERVAL_MS = 2000;
const POLL_LIMIT_MS = 90000;

export default function ServicesGate({ onReady }) {
  const [status, setStatus] = useState({ reachable: false, detail: "", projectFolder: null });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  const refresh = useCallback(async () => {
    if (!desktopBridge) return;
    const result = await desktopBridge.status();
    setStatus(result);
    if (result.reachable) onReady?.();
    return result;
  }, [onReady]);

  useEffect(() => {
    refresh();
  }, [refresh]);

  const start = useCallback(async () => {
    if (!desktopBridge) return;
    setBusy(true);
    setError("");

    const started = await desktopBridge.startServices();
    if (!started.ok) {
      // Two distinct reasons mean "we need a project folder": it was never
      // configured, or the configured folder no longer exists. Both are fixed
      // the same way — ask the user to pick it.
      if (started.code === "no-project-folder" || started.code === "project-folder-missing") {
        const picked = await desktopBridge.pickProjectFolder();
        if (!picked.ok) {
          setError(picked.message);
          setBusy(false);
          return;
        }
        setStatus((current) => ({ ...current, projectFolder: picked.projectFolder }));
        const retried = await desktopBridge.startServices();
        if (!retried.ok) {
          setError(retried.message);
          setBusy(false);
          return;
        }
      } else {
        setError(started.message);
        setBusy(false);
        return;
      }
    }

    // Poll until the gateway answers, then hand control back to the app.
    // The last probe detail is kept, so a timeout says what the probe last
    // saw rather than a generic failure.
    const deadline = Date.now() + POLL_LIMIT_MS;
    let lastDetail = "";
    while (Date.now() < deadline) {
      await new Promise((resolve) => setTimeout(resolve, POLL_INTERVAL_MS));
      const result = await desktopBridge.status();
      lastDetail = result.detail || lastDetail;
      if (result.reachable) {
        setBusy(false);
        onReady?.();
        return;
      }
    }
    setError(
      `The services started but the gateway did not become reachable in 90 seconds.` +
        (lastDetail ? ` Last check: ${lastDetail}` : "")
    );
    setBusy(false);
  }, [onReady]);

  const pickFolder = useCallback(async () => {
    if (!desktopBridge) return;
    const picked = await desktopBridge.pickProjectFolder();
    if (picked.ok) setStatus((current) => ({ ...current, projectFolder: picked.projectFolder }));
    else setError(picked.message);
  }, []);

  return (
    <div className="relative flex min-h-[100dvh] flex-col items-center justify-center bg-bg px-6 py-12 text-ink">
      <div className="grain" aria-hidden="true" />
      <div className="ambient" aria-hidden="true" />

      <div className="relative z-10 w-full max-w-md text-center">
        <Wordmark size="lg" className="justify-center" />

        <span className="mx-auto mt-10 grid h-14 w-14 place-items-center rounded-2xl border border-brass-line bg-brass-soft text-brass">
          <HiOutlineCube className="h-6 w-6" aria-hidden="true" />
        </span>

        <h1 className="mt-6 font-display text-[34px] leading-tight tracking-[-0.01em] text-ink">
          Services are not running
        </h1>
        <p className="mx-auto mt-3 max-w-sm text-[13.5px] leading-relaxed text-muted">
          Nexus AI runs its chat, agent and model services locally in Docker. Start them to
          continue.
        </p>

        <p className="mono mt-4 text-[11.5px] text-subtle" data-testid="gateway-detail">
          {status.detail || "Checking the gateway…"}
        </p>

        {status.projectFolder && (
          <p className="mono mt-2 truncate text-[11px] text-subtle" data-testid="project-folder">
            {status.projectFolder}
          </p>
        )}

        {error && (
          <p className="mt-4 rounded-lg border border-[color:var(--danger-line)] bg-[color:var(--danger-soft)] px-3 py-2 text-[12px] leading-relaxed text-danger">
            {error}
          </p>
        )}

        <div className="mt-7 flex flex-wrap items-center justify-center gap-2">
          <Button variant="primary" icon={HiOutlinePlay} onClick={start} disabled={busy}>
            {busy ? "Starting…" : "Start services"}
          </Button>
          <Button variant="secondary" icon={HiOutlineArrowPath} onClick={refresh} disabled={busy}>
            Retry
          </Button>
          <Button variant="ghost" icon={HiOutlineFolderOpen} onClick={pickFolder} disabled={busy}>
            Choose project folder
          </Button>
        </div>

        <p className={cx("mt-6 text-[11.5px] text-subtle")}>
          The gateway is expected at <span className="mono">http://localhost:8005</span>.
        </p>
      </div>
    </div>
  );
}
```

- [ ] **Step 5: Wire the gate into App.jsx**

In `frontend/src/App.jsx`, add the import:

```jsx
import ServicesGate from "./components/ServicesGate";
import { isDesktop } from "./ui/desktopBridge";
```

Add a state flag inside `function App()`:

```jsx
  const [servicesReady, setServicesReady] = useState(!isDesktop());
```

The gate's early return goes **above** the boot check, and the session probe
waits for the stack. In the desktop app the boot probe fails while the stack is
down — that failure means "the gateway is unreachable", not "you are signed
out" — and the app must not treat it as a sign-out:

```jsx
  // The gate comes first: while the stack is down there is no session to
  // restore, and the boot probe would fail and clear the user.
  if (isDesktop() && !servicesReady) {
    return <ServicesGate onReady={handleServicesReady} />;
  }

  if (booting) return <BootScreen />;
```

and the boot effect re-probes the session once the stack is reachable, so a
session that was valid before the stack stopped is restored rather than
discarded:

```jsx
  useEffect(() => {
    // Desktop: wait until the gateway answers before asking who the user is.
    // A failure here with the stack down means "unreachable", not "signed out".
    if (!servicesReady) return;
    let cancelled = false;
    api
      .get("/auth/me")
      .then((r) => {
        if (!cancelled) dispatch(setUserData(r.data.user));
      })
      .catch(() => {
        if (!cancelled) dispatch(clearUserData());
      })
      .finally(() => {
        if (!cancelled) setBooting(false);
      });
    return () => {
      cancelled = true;
    };
  }, [dispatch, servicesReady]);
```

The `onReady` handler is memoised so the gate's effect does not re-fire on
every render of `App`:

```jsx
  const handleServicesReady = useCallback(() => setServicesReady(true), []);
```

- [ ] **Step 5b: Fix the two remaining "Cortex" strings in user-facing copy**

The canonical product name is Nexus AI, and the desktop build now ships this
frontend — so the last two user-facing "Cortex" strings become visible in a
shipped artifact. In `frontend/src/components/Chat.jsx`:

```jsx
// line ~371 — the generated PDF's filename
a.download = "Nexus-AI.pdf";

// line ~648 — the assistant's name in the message header
<b className="text-[12.5px] font-semibold tracking-[-0.005em] text-ink">Nexus</b>
```

Leave the internal identifiers alone: the `prose-cortex` CSS class, the
`CORTEX_MONACO_THEME` / `defineCortexTheme` exports, and the
`cortex-theme` localStorage key. Renaming the storage key would discard every
user's saved theme preference, and it is not user-facing copy.

- [ ] **Step 6: Run the test to verify it passes**

Run: `cd frontend && node scripts/services-gate.test.mjs`
Expected: PASS for all three cases.

- [ ] **Step 7: Verify the web build is unaffected**

Run: `cd frontend && npm run build`
Expected: the build succeeds and the output contains no reference to `ServicesGate` being loaded eagerly in a way that breaks the web bundle. The gate module is small and is included in the web bundle; it renders nothing because `isDesktop()` is false there.

- [ ] **Step 7b: Give the gate test a runner so it is not orphaned**

`frontend/scripts/services-gate.test.mjs` is currently reachable only by typing
its path. Add a script to `frontend/package.json` so it runs as part of the
normal workflow:

```json
"test:gate": "node scripts/services-gate.test.mjs"
```

- [ ] **Step 8: Commit**

```bash
git add frontend/src/ui/desktopBridge.js frontend/src/components/ServicesGate.jsx frontend/src/App.jsx frontend/scripts/services-gate.test.mjs
git commit -m "feat: add the desktop services gate shown when the local stack is down"
```

---

## Task 7: Electron-mode smoke test

**Files:**
- Create: `frontend/scripts/smoke-electron.mjs`
- Modify: `frontend/scripts/smoke.mjs` (delegate when `--electron` is passed)

**Interfaces:**
- Consumes: `desktop/main.js` (Task 5), the `ServicesGate` markup (Task 6), `window.nexus` (Task 3).
- Produces: `frontend/scripts/smoke-electron.mjs` exporting `runElectronSmoke()`, and `npm run smoke:electron`.

- [ ] **Step 1: Write the failing test**

`frontend/scripts/smoke-electron.mjs`:

```javascript
// Electron-mode smoke assertions. Requires the desktop package to be
// installed and the frontend to be built.
//
//   node scripts/smoke-electron.mjs
//
import { _electron as electron } from "playwright";
import { request } from "node:http";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = fileURLToPath(new URL(".", import.meta.url));
const frontendDir = resolve(here, "..");
const desktopDir = resolve(frontendDir, "..", "desktop");

const steps = [];
function step(name, ok, detail = "") {
  steps.push({ name, ok, detail });
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${detail ? ` — ${detail}` : ""}`);
}

// Reads a response header from the local interface server. The COOP header is
// observable here and nowhere else: the renderer's own document does not
// expose response headers to the page.
function fetchHeader(path, name) {
  return new Promise((resolvePromise) => {
    const req = request({ host: "127.0.0.1", port: 4321, path, method: "GET" }, (res) => {
      res.resume();
      res.on("end", () => resolvePromise(res.headers[name] || ""));
    });
    req.on("error", () => resolvePromise(""));
    req.end();
  });
}

export async function runElectronSmoke() {
  const app = await electron.launch({ args: [desktopDir], cwd: desktopDir });
  const window = await app.firstWindow();

  try {
    await window.waitForLoadState("domcontentloaded");

    const url = window.url();
    step("window loads the local interface server", url.startsWith("http://localhost:4321"), url);

    const wordmark = await window.locator("text=Nexus").first().count();
    step("Nexus wordmark is present", wordmark > 0, `${wordmark} matches`);

    const isolated = await window.evaluate(() => ({
      require: typeof window.require,
      process: typeof window.process,
      nexus: typeof window.nexus,
    }));
    step(
      "renderer has no Node access",
      isolated.require === "undefined" && isolated.process === "undefined",
      JSON.stringify(isolated)
    );
    step("desktop bridge is exposed", isolated.nexus === "object", typeof isolated.nexus);

    const bridgeFns = await window.evaluate(() => Object.keys(window.nexus || {}).sort());
    step(
      "bridge exposes exactly four functions",
      bridgeFns.join(",") === "pickProjectFolder,startServices,status,stopServices",
      bridgeFns.join(",")
    );

    const status = await window.evaluate(() => window.nexus.status());
    step(
      "status reports a reachable field",
      typeof status.reachable === "boolean",
      JSON.stringify(status).slice(0, 120)
    );

    // The auth popup must survive as a real window: `window.open` may not
    // return null, and `window.opener` must stay usable so Firebase can read
    // the credential back. See the note below for how to probe this without
    // writing a vacuous assertion.
    const popup = await window.evaluate(async () => {
      // An https host ending in .firebaseapp.com is what the policy treats as
      // an auth origin. It must open as a real window, not be denied.
      const child = window.open("https://cortexai-5df71.firebaseapp.com/__/auth/iframe", "_blank");
      if (!child) return { opened: false };
      await new Promise((resolve) => setTimeout(resolve, 500));
      let openerAlive = false;
      try {
        // `opener` is one of the few cross-origin properties a parent may read.
        openerAlive = child.opener !== null && child.opener !== undefined;
      } catch {
        openerAlive = false;
      }
      const alive = child.closed === false;
      child.close();
      return { opened: true, alive, openerAlive };
    });
    step("the auth popup opens as a live window", popup.opened && popup.alive, JSON.stringify(popup));
    step("the popup keeps a usable window.opener", popup.openerAlive === true, JSON.stringify(popup));
  } finally {
    await app.close();
  }

  const coop = await fetchHeader("/", "cross-origin-opener-policy");
  step(
    "served document carries the popup-friendly COOP header",
    coop === "same-origin-allow-popups",
    coop || "(missing)"
  );

  const failed = steps.filter((entry) => !entry.ok);
  console.log(`\n${steps.length - failed.length}/${steps.length} steps passed`);
  return failed;
}
```

- [ ] **Step 2: Run it to verify it fails**

Run: `cd frontend && node scripts/smoke-electron.mjs`
Expected: FAIL — either the desktop package is not installed in this workspace, or the window fails to open.

- [ ] **Step 3: Install Electron where the test can find it**

Run: `cd desktop && npm install --no-audit --no-fund`
Expected: `desktop/node_modules/electron` exists.

- [ ] **Step 4: Run it again**

Run: `cd frontend && node scripts/smoke-electron.mjs`
Expected: every assertion PASSes. The `status` assertion passes regardless of whether the gateway is up, because it only asserts the shape of the response.

- [ ] **Step 5: Delegate from the main smoke script**

In `frontend/scripts/smoke.mjs`, add near the top, after the imports:

```javascript
if (process.argv.includes("--electron")) {
  const { runElectronSmoke } = await import("./smoke-electron.mjs");
  const failures = await runElectronSmoke();
  process.exit(failures.length > 0 ? 1 : 0);
}
```

Add to `frontend/package.json` scripts:

```json
"smoke:electron": "node scripts/smoke.mjs --electron"
```

- [ ] **Step 7: Commit**

```bash
git add frontend/scripts/smoke-electron.mjs frontend/scripts/smoke.mjs frontend/package.json
git commit -m "test: add Electron-mode smoke assertions for the desktop app"
```

### 7.1 How to probe the popup and the bridge without a vacuous assertion

Three traps, each of which produces a green test that proves nothing:

1. **Do not open `about:blank`.** `new URL("about:blank").origin` is the string
   `"null"`, so the window policy classifies it as external and denies it —
   `window.open` returns `null` and the assertion fails for a reason that has
   nothing to do with the popup. Open an `https` host that ends in
   `.firebaseapp.com`, which is what the policy treats as an auth origin.
2. **Do not wait for a `message` event to detect the bridge.** A child page
   that never posts anything resolves the probe as "timeout", which then reads
   as "no bridge" whether or not a bridge is present. The parent's
   `child.opener` is one of the few cross-origin properties a parent may
   read, so use it to prove the opener survived.
3. **A cross-origin child's `window.nexus` cannot be read from the parent.**
   Cross-origin property access is blocked regardless of the preload, so "the
   child could not read `nexus`" proves nothing about the preload. Test the
   *bridge-holding* child instead — the app's own origin, which is same-origin
   and therefore inspectable — and assert both that it has the bridge and that
   it may not navigate away from the app origin.

To assert the navigation guard, open a second window on the app's own origin,
attempt to navigate it to a foreign origin, and confirm the location did not
change.

---

## Task 8: CORS allowlist, documentation, and paper updates

**Files:**
- Modify: `docker-compose.yml` (FRONTEND_URLS default)
- Modify: `.env` (FRONTEND_URLS)
- Modify: `SETUP.md`
- Modify: `DEPLOY.md`
- Modify: `paper/paper.md`
- Modify: `paper/paper.tex`
- Modify: `paper/Nexus_AI_Second_Review_v1.2.pptx` (slide 18 repository map)

**Interfaces:**
- Consumes: the finished desktop app.
- Produces: no new code interfaces.

- [ ] **Step 1: Widen the gateway CORS allowlist**

In `docker-compose.yml`, change the gateway environment line to:

```yaml
      - FRONTEND_URLS=${FRONTEND_URLS:-http://localhost:5173,http://localhost:4321}
```

In the root `.env`, change `FRONTEND_URLS` to:

```
FRONTEND_URLS=http://localhost:5173,http://localhost:4321,https://agentic-os-nu-seven.vercel.app
```

- [ ] **Step 2: Apply the compose change and verify the allowlist**

Run: `docker compose up -d gateway`
Expected: the gateway logs `CORS allowlist: http://localhost:5173, http://localhost:4321, https://agentic-os-nu-seven.vercel.app`.

Run: `curl.exe -s -i -m 8 "http://127.0.0.1:8005/auth/me" -H "Origin: http://localhost:4321" | Select-String "access-control-allow-origin"`
Expected: `Access-Control-Allow-Origin: http://localhost:4321`.

- [ ] **Step 3: Verify the desktop origin is still rejected when not allowlisted**

Run: `curl.exe -s -i -m 8 "http://127.0.0.1:8005/auth/me" -H "Origin: http://localhost:9999" | Select-String "access-control-allow-origin"`
Expected: no `Access-Control-Allow-Origin` header. This proves the allowlist did not become a wildcard.

- [ ] **Step 4: Document the desktop application**

Add to `SETUP.md`, after the Docker section:

```markdown
## Desktop application (Windows)

The same interface ships as a native Windows app. The installer contains the
frontend only — the backend still runs in Docker.

```bash
# 1. Build the desktop artifacts
cd desktop
npm install
npm run package          # -> desktop/release/

# 2. Install "Nexus AI Setup 1.0.0.exe", or run the portable exe
```

On first launch the app serves the interface on `http://localhost:4321` and
checks the gateway at `http://localhost:8005`. If the stack is not running, the
app offers to start it: choose the folder that contains `docker-compose.yml`
once, and the app remembers it.

Requirements: Docker Desktop running, and the Nexus AI repository cloned
locally. The app never bundles the backend.

The gateway must allow the desktop origin. It is included by default:

```
FRONTEND_URLS=http://localhost:5173,http://localhost:4321,https://agentic-os-nu-seven.vercel.app
```

Verify the desktop build with:

```bash
cd frontend
npm run smoke:electron
```
```

Add to `DEPLOY.md`, under "Going back to local-only" or as a new section:

```markdown
## Desktop app vs. deployed app

The desktop application is local-only: it always talks to the gateway on
`http://localhost:8005` and starts the Docker stack itself. It does not change
the Vercel or Cloudflare Tunnel flow described above. Use the deployed URL for
anyone who does not have Docker on their machine.
```

- [ ] **Step 5: Update the paper**

In `paper/paper.md`, in the "What Runs" paragraph, append this sentence:

```
A packaged Electron desktop application ships the same interface for Windows and can start the local stack itself, while the browser deployment is unchanged.
```

Apply the identical sentence to `paper/paper.tex` in the matching paragraph, as a separate sentence at the end of the paragraph.

- [ ] **Step 6: Update the deck's repository map**

Open `paper/Nexus_AI_Second_Review_v1.2.pptx` and update the repository-map text on slide 18 to include the new package. The existing map text is:

```
cortexAI/
├─ frontend/          React 18 + Vite
├─ backend/
│  ├─ gateway/         Express :8000
│  └─ services/
│     ├─ auth/          :8001
│     ├─ chat/          :8002
│     ├─ agent/         :8003 · 10 agents
│     └─ cookbook/      :8004 · FastAPI
├─ docker-compose.yml    7 containers
├─ .github/workflows/    build + smoke
└─ paper/                paper + refs
```

Replace it with:

```
cortexAI/
├─ frontend/          React 18 + Vite
├─ desktop/           Electron shell · nsis + portable
├─ backend/
│  ├─ gateway/         Express :8000
│  └─ services/
│     ├─ auth/          :8001
│     ├─ chat/          :8002
│     ├─ agent/         :8003 · 10 agents
│     └─ cookbook/      :8004 · FastAPI
├─ docker-compose.yml    7 containers
├─ .github/workflows/    build + smoke
└─ paper/                paper + refs
```

Use `paper/update_deck_v12.py` to apply this change, adding the slide-18 map replacement to its `REPLACEMENTS` table, then regenerate the deck and re-render to confirm the map still fits its box. If the extra line overflows the shape, shorten the `backend/` subtree instead of removing the `desktop/` line.

- [ ] **Step 7: Recompile the paper**

Run: `cd paper && pdflatex -interaction=nonstopmode paper.tex && bibtex paper && pdflatex -interaction=nonstopmode paper.tex && pdflatex -interaction=nonstopmode paper.tex`
Expected: the PDF builds with no undefined references and remains within the 8–10 page target.

- [ ] **Step 8: Commit**

```bash
git add docker-compose.yml .env SETUP.md DEPLOY.md paper/paper.md paper/paper.tex paper/update_deck_v12.py
git commit -m "docs: allow the desktop origin and document the Electron application"
```

Note: `.env` is gitignored, so it is listed for clarity but will not be committed. The committed change is `docker-compose.yml`.

---

## Task 9: Final verification

**Files:**
- No new files. Verification only.

**Interfaces:**
- Consumes: everything from Tasks 1–8.
- Produces: the verification evidence for the definition of done.

- [ ] **Step 1: Run the desktop unit suite**

Run: `cd desktop && npm test`
Expected: every case PASSes.

- [ ] **Step 2: Run the web build**

Run: `cd frontend && npm run build`
Expected: the build succeeds. The web bundle still targets `http://localhost:8005` and the Vercel deployment is unaffected.

- [ ] **Step 3: Run the desktop build**

Run: `cd frontend && npm run build -- --mode desktop`
Expected: the build succeeds and the served module contains `http://localhost:8005`.

- [ ] **Step 4: Run the existing browser smoke suite**

Run: `cd frontend && npm run smoke`
Expected: 8/8 steps pass, no failed requests, no console errors.

- [ ] **Step 5: Run the Electron smoke suite**

Run: `cd frontend && npm run smoke:electron`
Expected: all Electron-mode assertions pass.

- [ ] **Step 6: Build the Windows artifacts**

Run: `cd desktop && npm run package`
Expected: `desktop/release/Nexus AI Setup 1.0.0.exe` and `desktop/release/Nexus AI 1.0.0.exe` both exist and are non-empty.

- [ ] **Step 7: Verify the artifacts carry the payload**

Run: `Get-ChildItem desktop/release` and confirm both `.exe` files are present with a non-zero length.

- [ ] **Step 8: Manual verification, recorded not assumed**

Perform and record these on a Windows machine with Docker Desktop running:

1. Install and launch the application.
2. Confirm the interface loads and shows the login screen when the stack is running.
3. Stop the stack, confirm the "Services are not running" screen appears with the **Start services** button.
4. Click **Start services**, confirm the stack starts and the app proceeds to the login screen.
5. Sign in with Google, confirm the popup opens and the session persists across a restart.

Step 5 cannot be automated and must be reported as a manual result, not as an automated pass.

- [ ] **Step 9: Commit any final adjustments**

```bash
git status
git add -A
git commit -m "chore(desktop): final verification adjustments"
```

Only run this if Step 8 produced changes that need recording. Otherwise there is nothing to commit and the work is complete.
