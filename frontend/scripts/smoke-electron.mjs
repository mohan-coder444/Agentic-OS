// Electron-mode smoke assertions for the desktop application.
//
//   node scripts/smoke-electron.mjs
//
// The browser-mode smoke test drives the Vite dev server. None of the desktop
// application's properties are visible there: the desktop app serves the
// built frontend from its own local interface server, hands the renderer a
// nine-function preload bridge, and refuses to let a bridge-holding window
// navigate off its own origin. This script launches the real Electron
// application and asserts the properties that only exist at runtime:
//
//   - the window loads from the local interface server, on the literal
//     hostname "localhost"
//   - the served document carries the popup-friendly COOP header
//   - the renderer has no Node access
//   - the bridge exposes exactly nine functions
//   - the auth popup opens as a live window with a usable window.opener
//   - a window that holds the bridge may not navigate off the app origin
//
// Requires: the desktop package installed (npm install in desktop/) and the
// frontend built (npm run build in frontend/).

import { _electron as electron } from "playwright";
import { request } from "node:http";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { createRequire } from "node:module";

const here = fileURLToPath(new URL(".", import.meta.url));
const frontendDir = resolve(here, "..");
const desktopDir = resolve(frontendDir, "..", "desktop");

// The origin the app must use. The literal hostname matters: the session
// cookie is host-only for "localhost", and "127.0.0.1" is a different site,
// so a UI served from the wrong one silently fails to sign in. The comparison
// is on the parsed origin, never on a string prefix — "http://localhost:4321"
// is a prefix of "http://localhost:4321.example.com".
const APP_ORIGIN = "http://localhost:4321";

// The nine functions the preload bridge exposes, and nothing else.
const BRIDGE_FUNCTIONS =
  "attendanceEdit,attendanceOpen,attendanceSave,cancelSignIn,pickProjectFolder,signIn,startServices,status,stopServices";

// An auth origin. The window policy allows an https host that ends in
// ".firebaseapp.com" to open a window of its own, and that window has to
// stay connected to its opener — Firebase reads the credential back through
// window.opener.
//
// "about:blank" is NOT a usable probe: its origin is the string "null", so
// the policy classifies it as external and denies it, and window.open then
// returns null for a reason that has nothing to do with the popup.
const AUTH_ORIGIN = "https://cortexai-5df71.firebaseapp.com";
const AUTH_URL = `${AUTH_ORIGIN}/__/auth/iframe`;

// A foreign origin. A window that holds the bridge must not be able to
// navigate to one, or the bridge would be handed over with it.
const FOREIGN_URL = "https://example.com/";

// The control for the navigation guard: the same window must still be able
// to navigate within the app's own origin. Without it, a window that simply
// could not navigate at all would pass as a guarded window.
const OWN_ORIGIN_PROBE_URL = `${APP_ORIGIN}/index.html`;

const steps = [];

function step(name, ok, detail = "") {
  steps.push({ name, ok, detail });
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${detail ? ` — ${detail}` : ""}`);
}

// The parsed origin of a URL, or null when it cannot be parsed.
function originOf(url) {
  try {
    return new URL(url).origin;
  } catch {
    return null;
  }
}

// A window that never appears must fail the run rather than hang it.
function withTimeout(promise, ms, label) {
  let timer = null;
  const expiry = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error(`${label} did not happen within ${ms}ms`)), ms);
  });
  return Promise.race([promise, expiry]).finally(() => clearTimeout(timer));
}

// Playwright resolves the electron package next to its own installation,
// which is the frontend's node_modules. The Electron toolchain lives in
// desktop/ — the frontend must not depend on it — so the binary is resolved
// from the desktop package and handed to Playwright explicitly.
function resolveElectronBinary() {
  const desktopRequire = createRequire(resolve(desktopDir, "package.json"));
  try {
    return desktopRequire("electron");
  } catch (error) {
    throw new Error(
      `The Electron binary was not found in ${desktopDir}. ` +
        `Run "npm install" in the desktop folder first. (${error.message})`
    );
  }
}

// The response headers of the served document.
//
// The COOP header is observable here and nowhere else: a page cannot read
// the response headers of the document it was served. The document is
// fetched while the application is running, because the local interface
// server stops with it.
function fetchDocumentHeaders() {
  return new Promise((resolvePromise) => {
    const req = request({ host: "localhost", port: 4321, path: "/", method: "GET" }, (res) => {
      res.resume();
      res.on("end", () => resolvePromise(res.headers));
    });
    req.on("error", () => resolvePromise({}));
    req.end();
  });
}

// The three screens the application can settle on: the services gate (the
// Docker stack is down), the login screen (no session to restore), and the
// workspace (a session was restored). Which one it is depends on the running
// stack, so the assertion is that the application rendered something — not
// which screen it rendered.
const SCREEN_MARKERS = [
  ["services gate", "Start services"],
  ["login screen", "Continue with Google"],
  ["workspace", "New chat"],
];

// Waits for the application to settle on a screen and names it.
async function waitForScreen(page, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    for (const [name, marker] of SCREEN_MARKERS) {
      if (await page.getByText(marker, { exact: true }).count()) return name;
    }
    await page.waitForTimeout(250);
  }
  return "";
}

async function assertElectronApp(app) {
  const page = await withTimeout(app.firstWindow(), 30000, "the application window");
  await page.waitForLoadState("domcontentloaded");

  /* ── the window loads the local interface server ───────────── */

  const url = page.url();
  step("window loads the local interface server", originOf(url) === APP_ORIGIN, url);

  /* ── the app renders a screen ──────────────────────────────── */

  // The desktop app boots through the services gate and dismisses it as soon
  // as the gateway answers, so which screen is on screen depends on whether
  // the Docker stack is running. The wait accepts any of them.
  const screen = await waitForScreen(page, 30000);
  step("the app renders a screen, not a blank window", screen !== "", screen || "no screen appeared");

  const wordmark = await page.getByText("Nexus", { exact: true }).count();
  step("Nexus wordmark is present", wordmark > 0, `${wordmark} match(es)`);

  /* ── the renderer is sandboxed ─────────────────────────────── */

  const isolation = await page.evaluate(() => ({
    require: typeof window.require,
    process: typeof window.process,
    module: typeof window.module,
    nexus: typeof window.nexus,
  }));
  step(
    "renderer has no Node access",
    isolation.require === "undefined" &&
      isolation.process === "undefined" &&
      isolation.module === "undefined",
    JSON.stringify(isolation)
  );
  step("desktop bridge is exposed", isolation.nexus === "object", isolation.nexus);

  const bridge = await page.evaluate(() => {
    const nexus = window.nexus || {};
    const names = Object.keys(nexus).sort();
    return { names, types: names.map((name) => typeof nexus[name]) };
  });
  step(
    "bridge exposes exactly nine functions",
    bridge.names.join(",") === BRIDGE_FUNCTIONS && bridge.types.every((type) => type === "function"),
    `${bridge.names.join(",")} (${bridge.types.join(",")})`
  );

  const status = await page.evaluate(() => window.nexus.status());
  step(
    "status reports the gateway's reachability",
    !!status &&
      typeof status.reachable === "boolean" &&
      typeof status.detail === "string" &&
      "projectFolder" in status,
    JSON.stringify(status).slice(0, 160)
  );

  /* ── the auth popup ────────────────────────────────────────── */

  // The window event is registered before the popup is opened: the child
  // window appears asynchronously, and a listener attached afterwards would
  // miss it.
  const popupWindow = app.waitForEvent("window", { timeout: 20000 }).catch(() => null);

  // The probe runs inside the page, because the point is to see what the page
  // itself gets back from window.open. The parent's read of child.opener is
  // one of the few cross-origin properties a parent may read, so it proves
  // the opener relationship survived the popup's change of origin. A message
  // event is NOT used to detect the bridge: a page that never posts anything
  // resolves such a probe as "timeout", which reads as "no bridge" whether or
  // not one is present.
  const popup = await page.evaluate(async (authUrl) => {
    const child = window.open(authUrl, "_blank");
    if (!child) return { opened: false, reason: "window.open returned null", alive: false, openerAlive: false };
    await new Promise((resolve) => setTimeout(resolve, 1000));
    const alive = child.closed === false;
    let openerAlive = false;
    try {
      openerAlive = child.opener !== null && child.opener !== undefined;
    } catch {
      openerAlive = false;
    }
    return { opened: true, reason: "", alive, openerAlive };
  }, AUTH_URL);

  const popupPage = await popupWindow;
  // The popup is a window of the auth origin, not a blank one: the window
  // event may arrive before the navigation has committed, so the URL is given
  // a moment to settle.
  if (popupPage) {
    await popupPage
      .waitForURL(/^https:\/\/[^/]+\.firebaseapp\.com\//, { timeout: 15000 })
      .catch(() => {});
  }
  const popupUrl = popupPage ? popupPage.url() : "";
  // The child confirms the relationship from its own side: it holds a live
  // opener, whatever the origin it ended up on.
  const childSide = popupPage
    ? await popupPage
        .evaluate(() => ({ hasOpener: !!window.opener }))
        .catch(() => null)
    : null;

  step(
    "the auth popup opens as a live window",
    popup.opened === true &&
      popup.alive === true &&
      !!popupPage &&
      originOf(popupUrl) === AUTH_ORIGIN,
    popup.opened
      ? `window.open → a window (alive=${popup.alive}), ${popupUrl}`
      : popup.reason
  );
  step(
    "the popup keeps a usable window.opener",
    popup.openerAlive === true && !!childSide && childSide.hasOpener === true,
    `parent reads opener: ${popup.openerAlive}, child reports opener: ${childSide ? childSide.hasOpener : "no child"}`
  );

  if (popupPage) await popupPage.close().catch(() => {});

  /* ── the bridge-holding child window ───────────────────────── */

  // A cross-origin child's window.nexus cannot be read from the parent:
  // cross-origin property access is blocked regardless of the preload, so
  // "the child could not read nexus" would prove nothing about the preload.
  // The window that HOLDS the bridge is the app's own origin, which is
  // same-origin and therefore inspectable.
  const childWindow = app.waitForEvent("window", { timeout: 20000 }).catch(() => null);
  await page.evaluate((ownUrl) => {
    window.open(ownUrl, "_blank");
  }, `${APP_ORIGIN}/`);

  const childPage = await childWindow;
  const childUrl = childPage ? childPage.url() : "";
  step(
    "a second window of the app's own origin opens",
    !!childPage && originOf(childUrl) === APP_ORIGIN,
    childUrl || "(no window opened)"
  );

  const childBridge = childPage
    ? await childPage
        .evaluate(() => {
          const nexus = window.nexus || {};
          return { nexus: typeof window.nexus, names: Object.keys(nexus).sort() };
        })
        .catch(() => null)
    : null;
  step(
    "the app's own child window holds the bridge",
    !!childBridge &&
      childBridge.nexus === "object" &&
      childBridge.names.join(",") === BRIDGE_FUNCTIONS,
    childBridge ? `${childBridge.nexus}: ${childBridge.names.join(",")}` : "(no child window)"
  );

  /* ── the navigation guard ──────────────────────────────────── */

  if (childPage) {
    await childPage.evaluate((foreign) => {
      window.location.href = foreign;
    }, FOREIGN_URL).catch(() => {});
    await childPage.waitForTimeout(1500);
    const afterForeign = childPage.url();
    step(
      "a bridge-holding window may not navigate off the app origin",
      originOf(afterForeign) === APP_ORIGIN,
      afterForeign
    );

    // The control: the guard is scoped to the origin, not a blanket ban on
    // navigation. If this did not move the window, the blocked navigation
    // above would prove nothing.
    await childPage.evaluate((own) => {
      window.location.href = own;
    }, OWN_ORIGIN_PROBE_URL).catch(() => {});
    await childPage.waitForTimeout(2000);
    const afterOwn = childPage.url();
    step(
      "a bridge-holding window may still navigate within the app origin",
      originOf(afterOwn) === APP_ORIGIN && afterOwn !== afterForeign,
      afterOwn
    );

    await childPage.close().catch(() => {});
  }

  /* ── the served document's headers ─────────────────────────── */

  const headers = await fetchDocumentHeaders();
  step(
    "served document carries the popup-friendly COOP header",
    headers["cross-origin-opener-policy"] === "same-origin-allow-popups",
    headers["cross-origin-opener-policy"] || "(missing)"
  );
}

export async function runElectronSmoke() {
  // The harness may be run more than once in a process; each run reports on
  // its own steps.
  steps.length = 0;

  const app = await electron.launch({
    args: [desktopDir],
    cwd: desktopDir,
    executablePath: resolveElectronBinary(),
  });

  try {
    await assertElectronApp(app);
  } catch (error) {
    step("the Electron smoke run completed", false, error.message);
  } finally {
    const child = app.process();
    try {
      await withTimeout(app.close(), 10000, "Electron shutdown");
      step("the app exits cleanly", child.exitCode === 0, `exit code ${child.exitCode}`);
    } catch (error) {
      child.kill();
      step("the app exits cleanly", false, error.message);
    }
  }

  const failed = steps.filter((entry) => !entry.ok);
  console.log(`\n${steps.length - failed.length}/${steps.length} steps passed`);
  if (failed.length) console.log(`FAILED: ${failed.map((entry) => entry.name).join(", ")}`);
  return failed;
}

// Run when this file is the entry point, not when smoke.mjs delegates to it.
function isEntryPoint() {
  if (!process.argv[1]) return false;
  const invoked = resolve(process.argv[1]).toLowerCase();
  const self = fileURLToPath(import.meta.url).toLowerCase();
  return invoked === self;
}

if (isEntryPoint()) {
  const failures = await runElectronSmoke();
  process.exit(failures.length > 0 ? 1 : 0);
}
