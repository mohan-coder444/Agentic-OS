// Server command for `rust-anything app record --http --port 18005`.
// Starts the model stub and the nexus-record stack (gateway on 18006), writes
// the fixed sessions to Redis, then holds 18005 as an in-process TCP proxy to
// the gateway. Rust Anything stops this process with `taskkill /T /F`, which
// frees 18005 at once; the containers keep running until reset-test-db.mjs.
// Secrets are read at runtime and passed only to the docker compose child.
import { spawn } from "node:child_process";
import { request } from "node:http";
import net from "node:net";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { createModelStub } from "./model-stub.mjs";
import { composeEnv as recordComposeEnv } from "./record-env.mjs";
import { redisCommands } from "../../frontend/scripts/test-session.mjs";
import { sessionCommands, testRoot } from "./sessions.mjs";
import { exitedServices } from "./compose-status.mjs";

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const PROJECT = "nexus-record";
const PROXY_PORT = 18005;
const GATEWAY_PORT = 18006;
const REDIS_PORT = 16379;
const STUB_PORT = 18434;
// Below Rust Anything's own --ready-timeout (180 s), so this script's
// diagnostic is seen before Rust Anything gives up.
const READY_BUDGET_MS = 150_000;
const PROGRESS_EVERY_MS = 15_000;

// Each check crosses the gateway into one service, except /auth/me: without a
// cookie the gateway answers 401 itself, which proves its session check runs.
const READY_CHECKS = [
  { path: "/api", ok: (r) => r.status === 200 },
  { path: "/auth/api", ok: (r) => r.status === 200 },
  { path: "/auth/me", ok: (r) => r.status === 401 && jsonCode(r.body) === "NOT_AUTHENTICATED" },
  { path: "/chat/api", ok: (r) => r.status === 200 },
  { path: "/agent/api", ok: (r) => r.status === 200 },
  { path: "/cookbook/api", ok: (r) => r.status === 200 },
];

let composeEnv;

function log(message) {
  process.stderr.write(`[start-rc3] ${message}\n`);
}

function compose(args) {
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawn(
      "docker",
      // The record stack replays the legacy Node gateway, which the base file
      // keeps behind the legacy-gateway profile; name the profile on every call.
      ["compose", "-p", PROJECT, "--profile", "legacy-gateway", "-f", "docker-compose.yml", "-f", "docker-compose.record.yml", ...args],
      // Compose output goes to stderr so stdout carries only "ready".
      { cwd: REPO, env: composeEnv, stdio: ["ignore", 2, 2] },
    );
    child.on("error", rejectPromise);
    child.on("exit", (code) =>
      code === 0 ? resolvePromise() : rejectPromise(new Error(`docker compose ${args[0]} exited with ${code}`)),
    );
  });
}

// Like compose(), but returns stdout. Used only for `ps`, which prints no secrets.
function composeOutput(args) {
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawn(
      "docker",
      ["compose", "-p", PROJECT, "--profile", "legacy-gateway", "-f", "docker-compose.yml", "-f", "docker-compose.record.yml", ...args],
      { cwd: REPO, env: composeEnv, stdio: ["ignore", "pipe", "ignore"] },
    );
    let out = "";
    child.stdout.on("data", (chunk) => (out += chunk));
    child.on("error", rejectPromise);
    child.on("exit", (code) =>
      code === 0 ? resolvePromise(out) : rejectPromise(new Error(`docker compose ${args[0]} exited with ${code}`)),
    );
  });
}

function jsonCode(body) {
  try {
    return JSON.parse(body).code;
  } catch {
    return undefined;
  }
}

function get(port, path) {
  return new Promise((resolvePromise) => {
    const req = request({ host: "127.0.0.1", port, path, method: "GET", timeout: 5000 }, (res) => {
      let body = "";
      res.setEncoding("utf8");
      res.on("data", (chunk) => (body += chunk));
      res.on("end", () => resolvePromise({ status: res.statusCode, body }));
    });
    req.on("timeout", () => req.destroy());
    req.on("error", () => resolvePromise({ status: 0, body: "" }));
    req.end();
  });
}

async function waitForServices() {
  const started = Date.now();
  let nextProgress = started + PROGRESS_EVERY_MS;
  const pending = new Set(READY_CHECKS);
  while (Date.now() - started < READY_BUDGET_MS) {
    const stopped = exitedServices(await composeOutput(["ps", "-a", "--format", "{{.Service}}|{{.State}}"]));
    if (stopped.length) throw new Error(`${stopped.join(", ")} exited`);
    for (const check of [...pending]) {
      if (check.ok(await get(GATEWAY_PORT, check.path))) pending.delete(check);
    }
    if (!pending.size) return;
    if (Date.now() >= nextProgress) {
      log(`waiting ${Math.round((Date.now() - started) / 1000)} s for ${[...pending].map((c) => c.path).join(", ")}`);
      nextProgress += PROGRESS_EVERY_MS;
    }
    await new Promise((r) => setTimeout(r, 1000));
  }
  throw new Error(
    `not ready within ${READY_BUDGET_MS / 1000} s: ${[...pending].map((c) => c.path).join(", ")} via gateway on ${GATEWAY_PORT}`,
  );
}

async function writeSessions() {
  const replies = await redisCommands(composeEnv.REDIS_PASSWORD, sessionCommands(), { host: "127.0.0.1", port: REDIS_PORT });
  const refused = replies.find((r) => r.startsWith("-"));
  if (refused) throw new Error(`Redis refused the fixed sessions: ${refused.slice(1)}`);
}

// Raw TCP piping keeps every request and response byte unchanged.
function startProxy() {
  const server = net.createServer({ allowHalfOpen: true }, (client) => {
    const upstream = net.createConnection({ host: "127.0.0.1", port: GATEWAY_PORT });
    client.pipe(upstream);
    upstream.pipe(client);
    client.on("error", () => upstream.destroy());
    upstream.on("error", () => client.destroy());
  });
  return new Promise((resolvePromise, rejectPromise) => {
    server.once("error", rejectPromise);
    server.listen(PROXY_PORT, "127.0.0.1", () => resolvePromise(server));
  });
}

let stub;
let stopping = false;
// Manual runs only: Rust Anything's taskkill /F never reaches this handler.
process.on("SIGINT", async () => {
  if (stopping) return;
  stopping = true;
  log("SIGINT: removing the nexus-record stack");
  try {
    await compose(["down", "-v", "--remove-orphans"]);
  } catch (error) {
    log(error.message);
  }
  await stub?.close().catch(() => {});
  process.exit(130);
});

try {
  // recordEnv's errors name files and variables, never their values.
  const root = testRoot();
  composeEnv = recordComposeEnv(root);
  stub = await createModelStub({ port: STUB_PORT });
  log(`model stub on ${STUB_PORT}`);
  await compose(["up", "-d", "--build"]);
  await waitForServices();
  await writeSessions();
  await startProxy();
  console.log("ready");
} catch (error) {
  log(`failed: ${error.message}`);
  process.exit(1);
}
