import { readFile } from "node:fs/promises";
import { resolve } from "node:path";

import { build } from "esbuild";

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

// --- Behaviour ---------------------------------------------------------------
// The real components are bundled with esbuild (installed with Vite) and run
// on a small hook runtime: no DOM, no browser, no desktop. Child components
// and libraries are stubbed, so their props and handlers can be driven here.

const hookRuntime = `
  let instance = null;
  const changed = (before, after) =>
    !before || !after || after.some((value, i) => !Object.is(value, before[i]));
  export function useState(initial) {
    const self = instance;
    const i = self.index++;
    if (!(i in self.slots)) self.slots[i] = typeof initial === "function" ? initial() : initial;
    return [self.slots[i], (next) => {
      self.slots[i] = typeof next === "function" ? next(self.slots[i]) : next;
    }];
  }
  export const useRef = (initial) => useState(() => ({ current: initial }))[0];
  export function useCallback(fn, deps) {
    const self = instance;
    const i = self.index++;
    if (changed(self.slots[i]?.deps, deps)) self.slots[i] = { fn, deps };
    return self.slots[i].fn;
  }
  export function useEffect(effect, deps) {
    const self = instance;
    const i = self.index++;
    if (changed(self.slots[i]?.deps, deps)) {
      self.slots[i] = { deps };
      self.effects.push(effect);
    }
  }
  export const useMemo = (make, deps) => useCallback(make, deps)();
  export const createContext = () => ({ Provider: "provider" });
  export const useContext = () => null;
  export const jsx = (type, props) => ({ type, props });
  export const jsxs = jsx;
  export const Fragment = "fragment";
  export function mount(Component, props) {
    const self = { slots: [], index: 0, effects: [] };
    return () => {
      self.index = 0;
      self.effects = [];
      instance = self;
      const tree = Component(props);
      instance = null;
      self.effects.forEach((effect) => effect());
      return tree;
    };
  }
`;

const named = (...names) =>
  names.map((name) => `export function ${name}() { return null; }`).join("\n");
const icons = (...names) => names.map((name) => `export const ${name} = "icon";`).join("\n");
const component = (name) => `export default function ${name}() { return null; }`;

const stubs = {
  react: hookRuntime,
  "react/jsx-runtime": `export { jsx, jsxs, Fragment } from "react";`,
  "react-redux": `
    export const useSelector = (select) => select({ user: { userData: globalThis.__test.user } });
    const dispatch = (action) => { if ("user" in action) globalThis.__test.user = action.user; };
    export const useDispatch = () => dispatch;`,
  "firebase/auth": `export class GoogleAuthProvider {}\nexport function signInWithPopup() {}`,
  "framer-motion": `export const AnimatePresence = "presence";\nexport const motion = { div: "div" };`,
  "react-icons/fc": icons("FcGoogle"),
  "react-icons/hi2": icons(
    "HiOutlineArrowPath", "HiOutlineArrowRightStartOnRectangle", "HiOutlineBars3", "HiOutlineBolt",
    "HiOutlineChatBubbleLeftRight", "HiOutlineCpuChip", "HiOutlineCube", "HiOutlineFolderOpen",
    "HiOutlineLockClosed", "HiOutlinePlay", "HiOutlineSquares2X2", "HiOutlineCheckCircle",
    "HiOutlineExclamationTriangle", "HiOutlineInformationCircle", "HiOutlineXMark"
  ),
  "./primitives": `export const cx = () => ""; export const IconButton = "button";`,
  "./firebase": `export const auth = {};`,
  "./axios": `export default {
    get: (...args) => globalThis.__test.api.get(...args),
    post: (...args) => globalThis.__test.api.post(...args),
  };`,
  "./slices/userSlice": `export const setUserData = (user) => ({ user });
    export const clearUserData = () => ({ user: null });`,
  "./components/Chat": component("Chat"),
  "./components/Cookbook": component("Cookbook"),
  "./components/ErrorBoundary": component("ErrorBoundary"),
  "./components/AuthScreen": component("AuthScreen"),
  "./components/ServicesGate": component("ServicesGate"),
  "./brand": named("Wordmark", "Avatar"),
  "../brand": named("Wordmark"),
  "./ui/primitives": named("Segmented", "IconButton", "Skeleton"),
  "../ui/primitives": `import { jsx } from "react/jsx-runtime";
    export function Button({ icon, variant, ...props }) { return jsx("button", props); }`,
  "./ui/ThemeToggle": component("ThemeToggle"),
  "../ui/ThemeToggle": component("ThemeToggle"),
  "./ui/toast": `export const useToast = () => globalThis.__test.toast;`,
};

const bundles = new Map();
async function load(path, name) {
  if (!bundles.has(path)) {
    const result = await build({
      stdin: {
        contents: `export { ${name} as Component } from "${path}";\nexport { mount } from "react";`,
        resolveDir: resolve(root, "src"),
      },
      bundle: true,
      write: false,
      format: "esm",
      jsx: "automatic",
      keepNames: true,
      logLevel: "silent",
      plugins: [
        {
          name: "stubs",
          setup(builder) {
            builder.onResolve({ filter: /.*/ }, (args) =>
              Object.hasOwn(stubs, args.path) ? { path: args.path, namespace: "stub" } : undefined
            );
            builder.onLoad({ filter: /.*/, namespace: "stub" }, (args) => ({
              contents: stubs[args.path],
              loader: "js",
              resolveDir: resolve(root, "src"),
            }));
          },
        },
      ],
    });
    bundles.set(path, result.outputFiles[0].text);
  }
  return bundles.get(path);
}

let loads = 0;
async function importComponent(path, name = "default") {
  const code = `${await load(path, name)}\n//${++loads}`;
  return import(`data:text/javascript;base64,${Buffer.from(code).toString("base64")}`);
}

// A fresh window, bridge, session API and toast log for one case.
async function world({ tauri = true, bridge = {}, api = {} } = {}) {
  const calls = { status: 0, startServices: 0, stopServices: 0, signIn: 0, get: 0 };
  const counted = (name, fn) => (...args) => {
    calls[name] += 1;
    return fn(...args);
  };
  const nexus = bridge && {
    status: counted("status", bridge.status || (async () => ({ reachable: false, detail: "" }))),
    startServices: counted("startServices", bridge.startServices || (async () => ({ ok: true }))),
    stopServices: counted("stopServices", bridge.stopServices || (async () => ({ ok: true }))),
    signIn: counted("signIn", bridge.signIn || (async () => ({ ok: false, code: "cancelled" }))),
  };
  globalThis.window = { ...(nexus && { nexus }), ...(tauri && { __TAURI_INTERNALS__: {} }) };
  const toasts = [];
  const record = (tone) => (title, description) => toasts.push({ tone, title, description });
  globalThis.__test = {
    user: null,
    toast: {
      success: record("success"),
      error: record("error"),
      info: record("info"),
      dismiss: () => {},
    },
    api: {
      get: counted("get", api.get || (async () => Promise.reject(new Error("no session")))),
      post: async () => ({ data: {} }),
    },
  };
  return { calls, toasts };
}

const settle = () => new Promise((resolve) => setImmediate(resolve));

function deferred() {
  let resolve;
  const promise = new Promise((done) => (resolve = done));
  return { promise, resolve };
}

function nodes(tree, found = []) {
  if (Array.isArray(tree)) tree.forEach((child) => nodes(child, found));
  else if (tree && typeof tree === "object") {
    if (typeof tree.type === "function") return nodes(tree.type(tree.props), found);
    found.push(tree);
    nodes(tree.props?.children, found);
  }
  return found;
}

function text(tree) {
  if (Array.isArray(tree)) return tree.map(text).join("");
  if (typeof tree === "string" || typeof tree === "number") return String(tree);
  if (!tree || typeof tree !== "object") return "";
  if (typeof tree.type === "function") return text(tree.type(tree.props));
  return text(tree.props?.children);
}

const button = (tree, label) =>
  nodes(tree).find((node) => node.type === "button" && text(node).includes(label));

const DOCKER_COPY = "Nexus AI runs its chat, agent and model services locally in Docker.";
const TAURI_COPY = "Choose the folder with your Nexus AI configuration, then start services.";

runCase("the gate shows each build its own copy", async () => {
  for (const tauri of [true, false]) {
    await world({ tauri });
    const { Component, mount } = await importComponent("./components/ServicesGate.jsx");
    const shown = text(mount(Component, {})());
    assertEqual(shown.includes(TAURI_COPY), tauri, `tauri=${tauri} Tauri copy`);
    assertEqual(shown.includes(DOCKER_COPY), !tauri, `tauri=${tauri} Docker copy`);
  }
});

// The native answer when the Cookbook is unavailable but the gate is open.
const ready = (warning) => ({
  reachable: true,
  detail: `Gateway is running.${warning ? ` Cookbook forwarding is disabled: ${warning}` : ""}`,
});

const WARNINGS = [
  ["Another program is using port 8006.", "port 8006"],
  ["Another program is using port 8004.", "port 8004"],
  ["The Cookbook service could not start.", "could not start"],
  ["C:\\secret\\trace at line 3", ""],
  ["", ""],
];

// Calls the gate's onReady through the first status read, or through the poll
// that follows Start.
async function gateWarning(path, warning) {
  const answers = path === "poll" ? [{ reachable: false, detail: "" }] : [];
  await world({ bridge: { status: async () => answers.shift() ?? ready(warning) } });
  const { Component, mount } = await importComponent("./components/ServicesGate.jsx");
  const passed = [];
  const render = mount(Component, { onReady: (value) => passed.push(value) });
  const tree = render();
  await settle();
  if (path === "poll") {
    assertEqual(passed.length, 0, "not ready before Start");
    const wait = globalThis.setTimeout;
    globalThis.setTimeout = (fn) => setImmediate(fn);
    try {
      await button(tree, "Start services").props.onClick();
    } finally {
      globalThis.setTimeout = wait;
    }
  }
  assertEqual(passed.length, 1, `${path}: onReady calls`);
  return passed[0];
}

runCase("the gate passes a local Cookbook warning on from both ready paths", async () => {
  for (const path of ["refresh", "poll"]) {
    for (const [native, expected] of WARNINGS) {
      const passed = await gateWarning(path, native);
      if (!expected) {
        assertEqual(passed, "", `${path}: no warning for "${native}"`);
        continue;
      }
      assert(passed.includes(expected), `${path}: "${passed}" names ${expected}`);
      assert(passed.includes("Chat and sign-in still work."), `${path}: sign-in stays usable`);
      assert(!passed.includes("Gateway is running"), `${path}: only the warning is passed`);
    }
  }
});

// The App on the signed-out screen, past the gate.
async function signedOut(options, warning = "") {
  const state = await world(options);
  const { Component, mount } = await importComponent("./App.jsx");
  const render = mount(Component, {});
  let tree = render();
  if (tree.type.name === "ServicesGate") {
    tree.props.onReady(warning);
    render();
    await settle();
    tree = render();
  } else {
    await settle();
    tree = render();
  }
  assertEqual(tree.type.name, "AuthScreen", "signed out screen");
  return { ...state, render, tree };
}

runCase("App shows the Cookbook warning once, and not after a clean restart", async () => {
  const state = await world();
  const { Component, mount } = await importComponent("./App.jsx");
  const render = mount(Component, {});
  const gate = render();
  gate.props.onReady("Another program is using port 8006.");
  gate.props.onReady("Another program is using port 8006.");
  assertEqual(state.toasts.length, 1, "one toast for repeated readiness");
  assertEqual(state.toasts[0].title, "Cookbook unavailable", "toast title");
  assertEqual(state.toasts[0].description, "Another program is using port 8006.", "toast text");
  render();
  await settle();

  let tree = render();
  await tree.props.onStopAgent();
  render().props.onReady("");
  assertEqual(state.toasts.length, 1, "a clean restart shows nothing");

  render();
  await settle();
  tree = render();
  await tree.props.onStopAgent();
  render().props.onReady("Another program is using port 8006.");
  assertEqual(state.toasts.length, 2, "a conflict that is back is reported again");
});

// The real toast provider, wired to the App, with the notifications on screen.
async function liveToasts() {
  const { Component, mount } = await importComponent("./ui/toast.jsx", "ToastProvider");
  const render = mount(Component, {});
  globalThis.__test.toast = render().props.value;
  return {
    push: (title) => globalThis.__test.toast.info(title),
    shown: () =>
      nodes(render())
        .filter((node) => String(node.props.className).includes("pointer-events-auto"))
        .map((node) => text(node))
        .join(" | "),
  };
}

runCase("Stop agent removes only the Cookbook notification, also before a quick Start", async () => {
  const conflict = "Another program is using port 8006.";
  const failure = "The Cookbook service could not start.";
  await world();
  const live = await liveToasts();
  const { Component, mount } = await importComponent("./App.jsx");
  const render = mount(Component, {});
  let gate = render();
  live.push("Unrelated");

  // Starts from the gate, then stops at once from the signed-out screen.
  const start = async (warning) => {
    gate.props.onReady(warning);
    render();
    await settle();
  };
  const stop = async () => {
    await render().props.onStopAgent();
    gate = render();
  };

  await start(conflict);
  assertEqual(live.shown(), `Unrelated | Cookbook unavailable${conflict}`, "the conflict is shown");
  await stop();
  assertEqual(live.shown(), "Unrelated", "Stop removes the Cookbook notification only");
  await start("");
  assertEqual(live.shown(), "Unrelated", "nothing stale after a clean Start");
  await stop();
  await start(conflict);
  await stop();
  await start(conflict);
  assertEqual(live.shown(), `Unrelated | Cookbook unavailable${conflict}`, "one, never two");
  gate.props.onReady(failure);
  assertEqual(live.shown(), `Unrelated | Cookbook unavailable${failure}`, "replaced, not stacked");
});

runCase("Stop agent returns to the gate and the next Start checks the session", async () => {
  const session = deferred();
  let probes = 0;
  const screen = await signedOut({
    api: {
      get: () => (++probes === 1 ? Promise.reject(new Error("no session")) : session.promise),
    },
  });
  await screen.tree.props.onStopAgent();
  let tree = screen.render();
  assertEqual(tree.type.name, "ServicesGate", "the gate is back");
  assertEqual(screen.calls.get, 1, "no probe while the agent is stopped");
  tree.props.onReady("");
  screen.render();
  tree = screen.render();
  assertEqual(screen.calls.get, 2, "the session is probed again");
  assertEqual(tree.type.name, "BootScreen", "no sign-in until the probe answers");
  session.resolve({ data: { user: { name: "Synthetic" } } });
  await settle();
  assertEqual(screen.render().type, "div", "the restored session opens the workspace");
});

runCase("Stop agent and sign-in exclude each other and themselves", async () => {
  const stop = deferred();
  const stopping = await signedOut({ bridge: { stopServices: () => stop.promise } });
  const first = stopping.tree.props.onStopAgent();
  // Both again before React has rendered, then after.
  stopping.tree.props.onStopAgent();
  stopping.tree.props.onLogin();
  const pending = stopping.render();
  assertEqual(pending.props.stopping, true, "the screen shows the pending Stop");
  pending.props.onStopAgent();
  pending.props.onLogin();
  assertEqual(stopping.calls.stopServices, 1, "one stop request");
  assertEqual(stopping.calls.signIn, 0, "no sign-in while stopping");
  stop.resolve({ ok: true });
  await first;

  const login = deferred();
  const signing = await signedOut({ bridge: { signIn: () => login.promise } });
  const attempt = signing.tree.props.onLogin();
  await signing.tree.props.onStopAgent();
  await signing.render().props.onStopAgent();
  assertEqual(signing.calls.stopServices, 0, "no Stop during sign-in");
  login.resolve({ ok: false, code: "cancelled" });
  await attempt;
  await signing.render().props.onStopAgent();
  assertEqual(signing.calls.stopServices, 1, "Stop works once sign-in ends");
});

runCase("a failed Stop keeps the screen, says so safely and can be retried", async () => {
  const failures = [
    async () => ({ ok: false, code: "agent-not-stopped", message: "raw native text" }),
    async () => Promise.reject(new Error("raw bridge text")),
  ];
  for (const failure of failures) {
    let attempts = 0;
    const screen = await signedOut({
      bridge: { stopServices: () => (++attempts === 1 ? failure() : Promise.resolve({ ok: true })) },
    });
    await screen.tree.props.onStopAgent();
    const failed = screen.render();
    assertEqual(failed.type.name, "AuthScreen", "stays on the sign-in screen");
    assertEqual(failed.props.stopping, false, "ready to retry");
    assert(failed.props.stopError.includes("agent did not stop"), "says what happened");
    assert(!failed.props.stopError.includes("raw"), "no raw error text");
    assert(failed.props.stopError.includes("Sign-in is paused"), "explains the pause");
    // Stop already withdrew the agent, so a sign-in now would open a broken workspace.
    await failed.props.onLogin();
    await screen.tree.props.onLogin();
    assertEqual(screen.calls.signIn, 0, "no sign-in until Stop succeeds");
    await failed.props.onStopAgent();
    const gate = screen.render();
    assertEqual(gate.type.name, "ServicesGate", "the retry reaches the gate");
    gate.props.onReady("");
    screen.render();
    await settle();
    const restarted = screen.render();
    assertEqual(restarted.props.stopError, "", "no old failure after a restart");
    await restarted.props.onLogin();
    assertEqual(screen.calls.signIn, 1, "sign-in works after the restart");
  }
});

runCase("a second failed Stop keeps sign-in paused", async () => {
  const screen = await signedOut({ bridge: { stopServices: async () => ({ ok: false }) } });
  await screen.tree.props.onStopAgent();
  await screen.render().props.onStopAgent();
  await screen.render().props.onLogin();
  assertEqual(screen.calls.stopServices, 2, "retry stays active");
  assertEqual(screen.calls.signIn, 0, "still no sign-in");
});

runCase("sign-in works after a clean Stop and after a Cookbook conflict", async () => {
  const screen = await signedOut({}, "Another program is using port 8006.");
  await screen.tree.props.onLogin();
  assertEqual(screen.calls.signIn, 1, "a Cookbook conflict never pauses sign-in");
  await screen.render().props.onStopAgent();
  screen.render().props.onReady("");
  screen.render();
  await settle();
  await screen.render().props.onLogin();
  assertEqual(screen.calls.signIn, 2, "nor does a successful Stop");
});

runCase("a pending Stop keeps keyboard focus, is announced and runs once", async () => {
  const stop = deferred();
  const screen = await signedOut({ bridge: { stopServices: () => stop.promise } });
  const { Component, mount } = await importComponent("./components/AuthScreen.jsx");
  const draw = () => mount(Component, screen.render().props)();
  const status = (tree) => nodes(tree).find((node) => node.props.role === "status");

  assertEqual(text(status(draw())), "", "the status region is there before it speaks");
  // Enter and Space on a native button arrive as its click.
  const first = button(draw(), "Stop agent").props.onClick();
  const pending = draw();
  const control = button(pending, "Stopping agent");
  assert(!control.props.disabled, "a disabled button would drop focus");
  assertEqual(control.props["aria-disabled"], true, "announced as unavailable");
  assertEqual(text(status(pending)), "Stopping agent.", "pending is announced");
  control.props.onClick();
  control.props.onClick();
  assertEqual(screen.calls.stopServices, 1, "one stop request");
  stop.resolve({ ok: false });
  await first;
  const failed = draw();
  assert(!button(failed, "Stop agent").props.disabled, "retry enabled");
  assertEqual(button(failed, "Stop agent").props["aria-disabled"], false, "retry offered");
  assertEqual(button(failed, "Continue with Google").props.disabled, true, "sign-in paused");
  assertEqual(text(status(failed)), "", "no pending announcement left");
});

runCase("the browser sign-in screen is unchanged", async () => {
  await world({ tauri: false, bridge: null });
  const { Component, mount } = await importComponent("./components/AuthScreen.jsx");
  const tree = mount(Component, {})();
  assert(!button(tree, "Continue with Google").props.disabled, "web sign-in is unchanged");
  assert(!nodes(tree).some((node) => node.props.role === "status"), "no Stop status in the browser");
});

runCase("only the Tauri signed-out screen offers Stop agent", async () => {
  const tauri = await signedOut();
  assertEqual(typeof tauri.tree.props.onStopAgent, "function", "Tauri offers it");
  const electron = await signedOut({ tauri: false });
  assertEqual(electron.tree.props.onStopAgent, undefined, "not in Electron");
  const web = await signedOut({ tauri: false, bridge: null });
  assertEqual(web.tree.props.onStopAgent, undefined, "not in the browser");
});

// The page body never scrolls (index.css), so a signed-out screen taller than
// the window needs its own scroll area or its buttons cannot be reached.
runCase("only the Tauri signed-out screen scrolls inside the window", async () => {
  const rootClass = async (options) => {
    const screen = await signedOut(options);
    const { Component, mount } = await importComponent("./components/AuthScreen.jsx");
    return mount(Component, screen.tree.props)().props.className;
  };
  const unchanged = "relative flex min-h-[100dvh] flex-col overflow-hidden bg-bg text-ink";
  assertEqual(await rootClass({ tauri: false }), unchanged, "Electron root");
  assertEqual(await rootClass({ tauri: false, bridge: null }), unchanged, "browser root");

  const tauri = (await rootClass()).split(" ");
  for (const name of ["h-[100dvh]", "overflow-y-auto", "overflow-x-hidden"]) {
    assert(tauri.includes(name), `Tauri root has ${name}`);
  }
  for (const name of ["min-h-[100dvh]", "overflow-hidden"]) {
    assert(!tauri.includes(name), `Tauri root drops ${name}`);
  }
});

runCase("AuthScreen draws the Stop agent control in every state", async () => {
  await world();
  const { Component, mount } = await importComponent("./components/AuthScreen.jsx");
  const draw = (props) => mount(Component, { desktop: true, ...props })();
  const onStopAgent = () => {};
  assert(!button(draw({}), "Stop agent"), "absent without a handler");

  const idle = draw({ onStopAgent });
  const stop = button(idle, "Stop agent");
  assert(stop && !stop.props.disabled, "offered and enabled");
  assert(stop.props.className.includes("h-11"), "44px target");
  assert(!stop.props.className.includes("outline-none"), "keeps the focus ring");
  assert(!nodes(idle).some((node) => node.props.role === "alert"), "no alert at rest");

  const pending = draw({ onStopAgent, stopping: true });
  assertEqual(button(pending, "Stopping agent").props["aria-disabled"], true, "pending Stop");
  assertEqual(button(pending, "Continue with Google").props.disabled, true, "no sign-in");

  const signingIn = draw({ onStopAgent, loggingIn: true });
  assertEqual(button(signingIn, "Stop agent").props.disabled, true, "no Stop during sign-in");

  const failed = draw({ onStopAgent, stopError: "The agent did not stop." });
  const alert = nodes(failed).find((node) => node.props.role === "alert");
  assertEqual(text(alert), "The agent did not stop.", "the failure is announced");
  assert(!button(failed, "Stop agent").props.disabled, "retry stays available");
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
