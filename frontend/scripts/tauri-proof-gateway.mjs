// Pure helpers for running the desktop attendance proof (Tauri mode)
// against the gateway embedded in the app (port 8005, owned by the app).
//
// Only the agent runs before launch. Auth, chat, cookbook and the gateway
// bind both loopbacks in the desktop process. Check them after launch.

import { mkdir, readFile, writeFile } from "node:fs/promises";
import net from "node:net";
import { join, resolve } from "node:path";

export const TAURI_SERVICES = Object.freeze([{ name: "agent", port: 8003 }]);

export const EMBEDDED_GATEWAY_PORT = 8005;
export const EMBEDDED_GATEWAY_URL = `http://localhost:${EMBEDDED_GATEWAY_PORT}/auth/me`;

export function gatewayPrerequisiteMode(tauriMode) {
  return tauriMode ? "tauri" : "electron";
}

// The folder the in-app gateway reads its configuration from:
// NEXUS_PROJECT_FOLDER when set, otherwise the resolved test root.
export function resolveProjectFolder(env = process.env, testRoot) {
  const fromEnv = env?.NEXUS_PROJECT_FOLDER;
  if (typeof fromEnv === "string" && fromEnv) return fromEnv;
  return resolve(testRoot || ".");
}

// Make sure <profileDir>/settings.json names `folder` as projectFolder.
// An already-correct file is left untouched (idempotent across relaunches).
// Returns { file, written }.
export async function seedProfileSettings(profileDir, folder) {
  const file = join(profileDir, "settings.json");
  try {
    const existing = await readFile(file, "utf8");
    try {
      const parsed = JSON.parse(existing);
      if (parsed && parsed.projectFolder === folder) return { file, written: false };
    } catch {
      // Unreadable JSON: fall through and rewrite it.
    }
  } catch (error) {
    if (error?.code !== "ENOENT") throw error;
  }
  await mkdir(profileDir, { recursive: true });
  await writeFile(file, JSON.stringify({ projectFolder: folder }, null, 2), "utf8");
  return { file, written: true };
}

export function defaultPortFree(port, host = "127.0.0.1") {
  return new Promise((done) => {
    const server = net.createServer();
    server.once("error", () => done(false));
    server.once("listening", () => server.close(() => done(true)));
    server.listen(port, host);
  });
}

// A legacy auth/chat listener would leave the proof on the Start screen.
export async function checkTauriGatewayPrerequisite({
  fetchImpl = globalThis.fetch,
  isPortFree = defaultPortFree,
  services = TAURI_SERVICES,
  gatewayPort = EMBEDDED_GATEWAY_PORT,
  timeoutMs = 3000,
} = {}) {
  const up = await Promise.all(
    services.map(async (service) => {
      try {
        const response = await fetchImpl(`http://127.0.0.1:${service.port}/api`, {
          signal: AbortSignal.timeout(timeoutMs),
          redirect: "error",
        });
        return response.status === 200;
      } catch {
        return false;
      }
    }),
  );
  const downIndex = up.findIndex((ok) => !ok);
  if (downIndex !== -1) {
    const service = services[downIndex];
    return {
      ok: false,
      reason: "service-down",
      service,
      detail: `${service.name} service is not answering on 127.0.0.1:${service.port}`,
    };
  }
  for (const port of [8001, 8002, 8004, 8006, gatewayPort]) {
    for (const host of ["127.0.0.1", "::1"]) {
      if (!(await isPortFree(port, host))) {
        return {
          ok: false,
          reason: "port-held",
          port,
          detail: `port ${port} is unavailable on ${host}; check for a running app or legacy Docker service`,
        };
      }
    }
  }
  return {
    ok: true,
    reason: "ok",
    detail: "agent answers; both loopbacks are free for auth, chat, cookbook and the gateway",
  };
}

// Mode dispatch for the proof's gateway prerequisite. Electron mode runs
// only the injected original check; the Tauri probe (fetch + port check)
// is never invoked there.
export async function runGatewayPrerequisite({
  tauriMode,
  checkElectronGateway,
  ...tauriOptions
} = {}) {
  if (!tauriMode) {
    const ok = checkElectronGateway ? await checkElectronGateway() : false;
    return { mode: "electron", ok: Boolean(ok) };
  }
  const result = await checkTauriGatewayPrerequisite(tauriOptions);
  return { mode: "tauri", ...result };
}

// An anonymous /auth/me can return 401 from the gateway alone. Require
// successful proxying to all embedded services in the same attempt,
// including proxied /cookbook/api through the gateway.
export async function waitForEmbeddedGateway({
  fetchImpl = globalThis.fetch,
  url = EMBEDDED_GATEWAY_URL,
  timeoutMs = 30000,
  intervalMs = 500,
} = {}) {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    try {
      const options = { signal: AbortSignal.timeout(3000), redirect: "error" };
      const [me, auth, chat, cookbook] = await Promise.all([
        fetchImpl(url, options),
        fetchImpl(new URL("/auth/api", url).href, options),
        fetchImpl(new URL("/chat/api", url).href, options),
        fetchImpl(new URL("/cookbook/api", url).href, options),
      ]);
      if (
        (me.status === 401 || me.status === 200) &&
        auth.status === 200 &&
        chat.status === 200 &&
        cookbook.status === 200
      ) {
        return true;
      }
    } catch {
      // Not up yet.
    }
    const remaining = deadline - Date.now();
    if (remaining <= 0) return false;
    await new Promise((done) => setTimeout(done, Math.min(intervalMs, remaining)));
  }
}
