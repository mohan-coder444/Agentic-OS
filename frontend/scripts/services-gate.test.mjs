import { readFile } from "node:fs/promises";
import { resolve } from "node:path";

const root = resolve(import.meta.dirname, "..");

function assert(condition, message) {
  if (!condition) throw new Error(message || "assertion failed");
}

function assertEqual(actual, expected, message) {
  if (actual !== expected) {
    throw new Error(`${message || "values differ"}: expected ${expected}, got ${actual}`);
  }
}

const cases = [];
function runCase(name, fn) {
  cases.push({ name, fn });
}

const app = await readFile(resolve(root, "src", "App.jsx"), "utf8");
const bridge = await readFile(resolve(root, "src", "ui", "desktopBridge.js"), "utf8");
const gate = await readFile(resolve(root, "src", "components", "ServicesGate.jsx"), "utf8");

runCase("desktopBridge returns null when no desktop bridge is present", async () => {
  assert(bridge.includes("window.nexus"), "bridge reads window.nexus");

  // The fallback is checked by behaviour, not by the text of the file: the
  // source could name `undefined` and still contain the word "null" in a
  // comment. The module reads `window` when it is loaded, so each situation
  // is imported under its own URL — Node caches a module by URL, and the
  // cache key has to differ for the module to be evaluated again.

  // 1. No window at all — plain Node.
  const inNode = await import("../src/ui/desktopBridge.js?case=node");
  assertEqual(inNode.desktopBridge, null, "no window means no bridge");
  assertEqual(inNode.isDesktop(), false, "no window means not the desktop app");

  // 2. A window without the preload bridge — the browser build.
  globalThis.window = {};
  const inBrowser = await import("../src/ui/desktopBridge.js?case=browser");
  assertEqual(inBrowser.desktopBridge, null, "a window without window.nexus means no bridge");
  assertEqual(
    inBrowser.isDesktop(),
    false,
    "a window without window.nexus means not the desktop app"
  );
  delete globalThis.window;

  // 3. A window with the preload bridge — the desktop build.
  const preloadBridge = { status: async () => ({}) };
  globalThis.window = { nexus: preloadBridge };
  const inDesktop = await import("../src/ui/desktopBridge.js?case=desktop");
  assertEqual(inDesktop.desktopBridge, preloadBridge, "the preload bridge is picked up");
  assertEqual(inDesktop.isDesktop(), true, "the preload bridge means the desktop app");
  delete globalThis.window;
});

runCase("App renders ServicesGate before the login screen", () => {
  // Match the early-return forms, not the import statements: an import of
  // ServicesGate sits above an import of AuthScreen whatever the render order
  // is, so comparing those offsets would prove nothing.
  const gateReturn = app.indexOf("if (isDesktop() && !servicesReady)");
  const authReturn = app.search(/if \(!user\)\s*\{\s*return\s*\(\s*<AuthScreen\b/);
  assert(gateReturn > -1, "App has the ServicesGate early return");
  assert(authReturn > -1, "App has the AuthScreen early return");
  assert(gateReturn < authReturn, "ServicesGate is rendered before AuthScreen");
});

runCase("App renders ServicesGate before the boot screen", () => {
  // The gate has to come above the boot check. The boot probe cannot succeed
  // while the stack is down, so a gate behind the boot screen would wait for a
  // probe that can never answer.
  const gateReturn = app.indexOf("if (isDesktop() && !servicesReady)");
  const bootReturn = app.indexOf("if (booting) return <BootScreen");
  assert(gateReturn > -1, "App has the ServicesGate early return");
  assert(bootReturn > -1, "App has the BootScreen early return");
  assert(gateReturn < bootReturn, "ServicesGate is rendered before the boot screen");
});

runCase("App waits for the stack before probing the session", () => {
  // The probe must not run while the stack is down. A failure then means
  // "the gateway is unreachable", not "you are signed out" — clearing the
  // user there would throw a valid session away, so the desktop recovery
  // path would end at the login screen instead of the workspace.
  assert(
    app.includes("if (!servicesReady) return;"),
    "the session probe waits until the stack can answer"
  );
  assert(
    app.includes("[dispatch, servicesReady]"),
    "the session probe runs again once the stack is ready"
  );
});

runCase("ServicesGate offers start, retry, and folder selection", () => {
  assert(gate.includes("Start services"), "start action present");
  assert(gate.includes("Retry"), "retry action present");
  assert(gate.includes("pickProjectFolder"), "folder picker present");
  assert(gate.includes("no-project-folder"), "handles the never-configured case");
  assert(gate.includes("project-folder-missing"), "handles the folder-vanished case");
});

runCase("desktop copy does not require Docker", () => {
  assert(gate.includes("window.__TAURI_INTERNALS__"), "the Tauri marker picks the copy");
  assert(
    gate.includes("Choose the folder with your Nexus AI configuration, then start services."),
    "desktop copy asks for the configuration folder"
  );
  assert(
    gate.includes("Nexus AI runs its chat, agent and model services locally in Docker."),
    "the other build keeps the Docker copy"
  );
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
