// Pure helpers for running the desktop attendance proof (Tauri mode)
// against the gateway embedded in the app (port 8005, owned by the app).
//
// In Tauri mode nothing listens on 8005 before the app launches, so the
// old Docker-gateway prerequisite cannot apply. Instead the proof checks
// the four backend services directly, requires 8005 to be free for the
// app, seeds each disposable profile with the project folder, and after
// the first launch waits for the embedded gateway to answer. Electron
// mode keeps its original gateway check untouched (see
// runGatewayPrerequisite).

import { mkdir, readFile, writeFile } from "node:fs/promises";
import net from "node:net";
import { join, resolve } from "node:path";

export const TAURI_SERVICES = Object.freeze([
  { name: "auth", port: 8001 },
  { name: "chat", port: 8002 },
  { name: "agent", port: 8003 },
  { name: "cookbook", port: 8004 },
]);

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

// The embedded gateway binds 127.0.0.1:8005, so probe that address: a
// holder on any other stack must not let the check pass either way, and
// a 127.0.0.1 holder must not be missed.
export function defaultPortFree(port) {
  return new Promise((done) => {
    const server = net.createServer();
    server.once("error", () => done(false));
    server.once("listening", () => server.close(() => done(true)));
    server.listen(port, "127.0.0.1");
  });
}

// Tauri prerequisite: all four services answer GET /api with 200
// (concurrently, 3 s timeout each) and nothing holds port 8005, so the
// app can own it. The first down service is reported in the fixed
// auth, chat, agent, cookbook order.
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
  if (!(await isPortFree(gatewayPort))) {
    return {
      ok: false,
      reason: "port-held",
      port: gatewayPort,
      detail: `port ${gatewayPort} is already in use; close the running app or the old Docker gateway`,
    };
  }
  return {
    ok: true,
    reason: "ok",
    detail:
      "all four services answer on 127.0.0.1:8001-8004; port 8005 is free for the in-app gateway",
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

// After the first Tauri launch the app binds its embedded gateway in the
// background. Poll /auth/me until it answers 401 (anonymous) or 200.
export async function waitForEmbeddedGateway({
  fetchImpl = globalThis.fetch,
  url = EMBEDDED_GATEWAY_URL,
  timeoutMs = 30000,
  intervalMs = 500,
} = {}) {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    try {
      const response = await fetchImpl(url, {
        signal: AbortSignal.timeout(3000),
        redirect: "error",
      });
      if (response.status === 401 || response.status === 200) return true;
    } catch {
      // Not up yet.
    }
    const remaining = deadline - Date.now();
    if (remaining <= 0) return false;
    await new Promise((done) => setTimeout(done, Math.min(intervalMs, remaining)));
  }
}
