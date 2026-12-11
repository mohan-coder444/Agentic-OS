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
import { recordEnv } from "./record-env.mjs";
import { redisCommands } from "../../frontend/scripts/test-session.mjs";
import { sessionCommands, testRoot } from "./sessions.mjs";

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const PROJECT = "nexus-record";
const PROXY_PORT = 18005;
const GATEWAY_PORT = 18006;
const REDIS_PORT = 16379;
const STUB_PORT = 18434;
const READY_BUDGET_MS = 180_000;

const root = testRoot();
const composeEnv = {
  ...process.env,
  NEXUS_ENV_ROOT: root.replace(/\\/g, "/"),
  ...recordEnv(root),
};
const redisPassword = composeEnv.REDIS_PASSWORD;

function log(message) {
  process.stderr.write(`[start-rc3] ${message}\n`);
}

function compose(args) {
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawn(
      "docker",
      ["compose", "-p", PROJECT, "-f", "docker-compose.yml", "-f", "docker-compose.record.yml", ...args],
      // Compose output goes to stderr so stdout carries only "ready".
      { cwd: REPO, env: composeEnv, stdio: ["ignore", 2, 2] },
    );
    child.on("error", rejectPromise);
    child.on("exit", (code) =>
      code === 0 ? resolvePromise() : rejectPromise(new Error(`docker compose ${args[0]} exited with ${code}`)),
    );
  });
}

function getStatus(port, path) {
  return new Promise((resolvePromise) => {
    const req = request({ host: "127.0.0.1", port, path, method: "GET", timeout: 5000 }, (res) => {
      res.resume();
      resolvePromise(res.statusCode);
    });
    req.on("timeout", () => req.destroy());
    req.on("error", () => resolvePromise(0));
    req.end();
  });
}

async function waitForGateway() {
  const deadline = Date.now() + READY_BUDGET_MS;
  while (Date.now() < deadline) {
    if ((await getStatus(GATEWAY_PORT, "/api")) === 200) return;
    await new Promise((r) => setTimeout(r, 1000));
  }
  throw new Error(`gateway on ${GATEWAY_PORT} did not answer GET /api with 200 within ${READY_BUDGET_MS / 1000} s`);
}

async function writeSessions() {
  const replies = await redisCommands(redisPassword, sessionCommands(), { host: "127.0.0.1", port: REDIS_PORT });
  const refused = replies.find((r) => r.startsWith("-"));
  if (refused) throw new Error(`Redis refused the fixed sessions: ${refused.slice(1)}`);
}

// Raw TCP piping keeps every request and response byte unchanged.
function startProxy() {
  const server = net.createServer((client) => {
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
  stub = await createModelStub({ port: STUB_PORT });
  log(`model stub on ${STUB_PORT}`);
  await compose(["up", "-d", "--build"]);
  await waitForGateway();
  await writeSessions();
  await startProxy();
  console.log("ready");
} catch (error) {
  log(`failed: ${error.message}`);
  process.exit(1);
}
