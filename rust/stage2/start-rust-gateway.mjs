// Server command for `rust-anything app replay . --build "node rust/stage2/start-rust-gateway.mjs"`.
//
// Same shape as rust/stage0/start-rc3.mjs (model stub, nexus-record stack,
// fixed sessions in Redis, in-process TCP proxy on 18005), except the
// gateway is the standalone Rust `nexus-gateway` binary on 18006 and the
// Node gateway container stays off (no legacy-gateway profile). Rust
// Anything stops this process with `taskkill /T /F`, which frees 18005 and
// kills the gateway child at once; the containers keep running until
// reset-test-db.mjs. Secrets are read at runtime and passed only to the
// compose child and the gateway child.
import { spawn } from "node:child_process";
import { request } from "node:http";
import net from "node:net";
import { resolve, dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { createModelStub } from "../stage0/model-stub.mjs";
import { composeEnv as recordComposeEnv } from "../stage0/record-env.mjs";
import { redisCommands } from "../../frontend/scripts/test-session.mjs";
import { sessionCommands, testRoot } from "../stage0/sessions.mjs";
import { exitedServices } from "../stage0/compose-status.mjs";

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
const GATEWAY_EXE = resolve(
  REPO,
  "desktop/src-tauri/target/release",
  process.platform === "win32" ? "nexus-gateway.exe" : "nexus-gateway",
);

// Each service answers on its own record port before the gateway starts.
const SERVICE_CHECKS = [
  { port: 18101, path: "/api", ok: (r) => r.status === 200 },
  { port: 18102, path: "/api", ok: (r) => r.status === 200 },
  { port: 18103, path: "/api", ok: (r) => r.status === 200 },
  { port: 18104, path: "/api", ok: (r) => r.status === 200 },
];

// Each check crosses the gateway into one service, except /auth/me: without a
// cookie the gateway answers 401 itself, which proves its session check runs.
const GATEWAY_CHECKS = [
  { port: GATEWAY_PORT, path: "/api", ok: (r) => r.status === 200 },
  { port: GATEWAY_PORT, path: "/auth/api", ok: (r) => r.status === 200 },
  { port: GATEWAY_PORT, path: "/auth/me", ok: (r) => r.status === 401 && jsonCode(r.body) === "NOT_AUTHENTICATED" },
  { port: GATEWAY_PORT, path: "/chat/api", ok: (r) => r.status === 200 },
  { port: GATEWAY_PORT, path: "/agent/api", ok: (r) => r.status === 200 },
  { port: GATEWAY_PORT, path: "/cookbook/api", ok: (r) => r.status === 200 },
];

let composeEnv;
let gatewayChild;

function log(message) {
  process.stderr.write(`[start-rust-gateway] ${message}\n`);
}

function composeArgs(args) {
  // No legacy-gateway profile: the Node gateway container is not started.
  return ["compose", "-p", PROJECT, "-f", "docker-compose.yml", "-f", "docker-compose.record.yml", ...args];
}

function compose(args) {
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawn("docker", composeArgs(args), {
      cwd: REPO,
      env: composeEnv,
      // Compose output goes to stderr so stdout carries only "ready".
      stdio: ["ignore", 2, 2],
    });
    child.on("error", rejectPromise);
    child.on("exit", (code) =>
      code === 0 ? resolvePromise() : rejectPromise(new Error(`docker compose ${args[0]} exited with ${code}`)),
    );
  });
}

// Like compose(), but returns stdout. Used only for `ps`, which prints no secrets.
function composeOutput(args) {
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawn("docker", composeArgs(args), {
      cwd: REPO,
      env: composeEnv,
      stdio: ["ignore", "pipe", "ignore"],
    });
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

async function waitForChecks(checks, label) {
  const started = Date.now();
  let nextProgress = started + PROGRESS_EVERY_MS;
  const pending = new Set(checks);
  while (Date.now() - started < READY_BUDGET_MS) {
    const stopped = exitedServices(await composeOutput(["ps", "-a", "--format", "{{.Service}}|{{.State}}"]));
    if (stopped.length) throw new Error(`${stopped.join(", ")} exited`);
    for (const check of [...pending]) {
      if (check.ok(await get(check.port, check.path))) pending.delete(check);
    }
    if (!pending.size) return;
    if (Date.now() >= nextProgress) {
      log(
        `waiting ${Math.round((Date.now() - started) / 1000)} s for ${label}: ` +
          [...pending].map((c) => `${c.port}${c.path}`).join(", "),
      );
      nextProgress += PROGRESS_EVERY_MS;
    }
    await new Promise((r) => setTimeout(r, 1000));
  }
  throw new Error(
    `not ready within ${READY_BUDGET_MS / 1000} s: ${[...pending].map((c) => `${c.port}${c.path}`).join(", ")} (${label})`,
  );
}

// Starts nexus-gateway and resolves once it prints `ready`. Its stdin pipe
// stays open (the gateway stops when stdin closes); stdout/stderr never
// reach this script's stdout, which carries only the final `ready`.
function startGateway(root) {
  const args = [
    "--port", String(GATEWAY_PORT),
    "--env-file", join(root, "backend", "gateway", ".env"),
    "--root-env", join(root, ".env"),
    "--redis", `127.0.0.1:${REDIS_PORT}`,
    "--auth", "http://127.0.0.1:18101",
    "--chat", "http://127.0.0.1:18102",
    "--agent", "http://127.0.0.1:18103",
    "--cookbook", "http://127.0.0.1:18104",
  ];
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawn(GATEWAY_EXE, args, { stdio: ["pipe", "pipe", "pipe"] });
    gatewayChild = child;
    let stdout = "";
    let stderrTail = "";
    const timer = setTimeout(() => {
      rejectPromise(new Error(`nexus-gateway did not print ready within ${READY_BUDGET_MS / 1000} s${stderrTail ? `: ${stderrTail}` : ""}`));
    }, READY_BUDGET_MS);
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      stdout += chunk;
      if (stdout.split(/\r?\n/).includes("ready")) {
        clearTimeout(timer);
        resolvePromise();
      }
    });
    child.stderr.setEncoding("utf8");
    child.stderr.on("data", (chunk) => {
      stderrTail = (stderrTail + chunk).slice(-500);
      process.stderr.write(chunk);
    });
    child.on("error", (error) => {
      clearTimeout(timer);
      rejectPromise(new Error(`nexus-gateway could not start: ${error.message}`));
    });
    child.on("exit", (code) => {
      clearTimeout(timer);
      if (code !== null && code !== 0) {
        rejectPromise(new Error(`nexus-gateway exited with ${code} before ready${stderrTail ? `: ${stderrTail.trim()}` : ""}`));
      }
    });
  });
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
  gatewayChild?.kill();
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
  await waitForChecks(SERVICE_CHECKS, "services on their record ports");
  await startGateway(root);
  log(`nexus-gateway on ${GATEWAY_PORT}`);
  await waitForChecks(GATEWAY_CHECKS, `gateway on ${GATEWAY_PORT}`);
  await writeSessions();
  await startProxy();
  console.log("ready");
} catch (error) {
  gatewayChild?.kill();
  log(`failed: ${error.message}`);
  process.exit(1);
}
