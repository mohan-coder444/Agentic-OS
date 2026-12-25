// Pure helpers for the bundled-agent part of smoke-tauri.mjs (Stage 5): the
// synthetic agent .env, the sidecar layout the app needs beside its exe, and
// the checks on the fake docker's call log. No network, no processes.
import { join } from "node:path";

export const AGENT_PORT = 8003;
export const RETIRE_CALL = "compose|rm|-sf|gateway|auth|chat|cookbook";
export const STOP_CALL = "compose|stop";
export const AGENT_HEALTH_BODY = "Hello from Agent";

// Start services returns only after the agent is healthy, and the app waits
// up to 120 s for a cold Node start (sidecar.rs HEALTH_TIMEOUT). The smoke
// waits longer, so a slow start is the app's verdict and never the smoke's.
export const START_WAIT_MS = 150_000;

// `promise`, failed with a clear message when it has not settled in `ms`.
export function withDeadline(promise, ms, label) {
  let timer;
  const deadline = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error(`${label} did not answer within ${ms}ms`)), ms);
  });
  return Promise.race([promise, deadline]).finally(() => clearTimeout(timer));
}
// The temp project's backend/services/agent/.env. Synthetic values only; the
// URIs are closed loopback endpoints that are never contacted. REDIS_URL and
// CHROMA_URL are Docker-era keys the app must drop before the agent starts,
// so a run in which the agent still became healthy shows they were dropped.
export function syntheticAgentEnv() {
  return [
    "MONGO_URI=mongodb://127.0.0.1:1/nexus-smoke-test",
    "JWT_SECRET=tauri-smoke-synthetic",
    "REDIS_URL=redis://127.0.0.1:1",
    "CHROMA_URL=http://127.0.0.1:1",
    "",
  ].join("\n");
}

// The files the app's sidecar start needs (sidecar.rs locate_in): the folder
// is `<exe dir>\sidecar` unless NEXUS_SIDECAR_DIR is set and non-empty.
// Returns the paths that are missing, using the injected existence check.
export function missingSidecarFiles(exeDir, override, exists) {
  const base = override ? override : join(exeDir, "sidecar");
  return [join(base, "node", "node.exe"), join(base, "agent", "index.js")].filter((path) => !exists(path));
}

// The calls the fake docker logged for the project folder, in order.
export function projectCallsFrom(logText, project) {
  const prefix = `${project}\t`;
  return String(logText ?? "")
    .trim()
    .split(/\r?\n/)
    .filter((line) => line.startsWith(prefix))
    .map((line) => line.slice(prefix.length));
}

// Start: the outcome code, the retire call first, and no `compose up` at all
// (the agent is the app's sidecar, not a Compose service).
export function checkStart(started, calls, expectedCode = "started") {
  const noUp = !calls.some((call) => call.startsWith("compose|up"));
  return {
    ok: started?.code === expectedCode && calls[0] === RETIRE_CALL && noUp,
    detail: `${started?.code ?? "no outcome"}; ${calls.join(" ; ")}`,
  };
}

// Stop: the outcome code and `compose stop` as the next project call.
export function checkStop(stopped, calls, index = 1) {
  return {
    ok: stopped?.code === "stopped" && calls[index] === STOP_CALL,
    detail: `${stopped?.code ?? "no outcome"}; ${calls.join(" ; ")}`,
  };
}

// The agent's own GET /api: 200 with its greeting.
export function isAgentHealthy(response) {
  return response?.status === 200 && String(response.body ?? "").includes(AGENT_HEALTH_BODY);
}
