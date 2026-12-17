// Server command for `rust-anything app replay . --build "node rust/stage3/start-rust-core.mjs"` (Stage 3 replay, Task 7).
//
// Same shape as rust/stage0/start-rc3.mjs and rust/stage2/start-rust-gateway.mjs
// (model stub, nexus-record stack, fixed sessions in Redis, in-process TCP
// proxy on 18005), except auth and chat are the standalone Rust `nexus-core`
// binary (auth 18101, chat 18102, `--replay` mode) and the Node gateway
// container stays off: gateway/auth/chat are under the legacy-gateway
// profile, so the record stack starts only redis, chromadb, agent and
// cookbook. The agent container reaches the Rust chat at
// http://host.docker.internal:18102 (CHAT_SERVICE_URL in
// docker-compose.record.yml).
//
// Binaries: this script never runs cargo. It expects the DEBUG build of both
// binaries under CARGO_TARGET_DIR (default C:\nexus-target\stage3\debug):
//   $env:CARGO_BUILD_JOBS=2; $env:CARGO_INCREMENTAL=0
//   $env:CARGO_PROFILE_DEV_DEBUG=0; $env:CARGO_PROFILE_TEST_DEBUG=0
//   $env:CARGO_TARGET_DIR="C:\nexus-target\stage3"
//   cargo build --locked --bin nexus-core --bin nexus-gateway   (in desktop/src-tauri)
// A missing binary fails fast with that command named. Rust Anything stops
// this process with `taskkill /T /F`, which frees 18005 and kills both Rust
// children at once; the containers keep running until reset-test-db.mjs.
// Secrets are read at runtime and passed only to the compose child and the
// nexus-core child's environment (MONGO_URI); nothing secret is printed.
//
// Importing this module does nothing: all work lives in main(), which runs
// only when the file is executed directly (the isMain guard at the bottom),
// so start-rust-core.test.mjs can import the pure helpers.
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { request } from "node:http";
import net from "node:net";
import { resolve, dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { createModelStub } from "../stage0/model-stub.mjs";
import { assertTestDb, composeEnv as recordComposeEnv } from "../stage0/record-env.mjs";
import { redisCommands } from "../../frontend/scripts/test-session.mjs";
import { sessionCommands, testRoot } from "../stage0/sessions.mjs";
import { exitedServices } from "../stage0/compose-status.mjs";
import { isMainScript } from "./is-main.mjs";

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const PROJECT = "nexus-record";
export const PROXY_PORT = 18005;
export const GATEWAY_PORT = 18006;
export const REDIS_PORT = 16379;
const STUB_PORT = 18434;
export const AUTH_PORT = 18101;
export const CHAT_PORT = 18102;
const AGENT_PORT = 18103;
const COOKBOOK_PORT = 18104;
// Below Rust Anything's own --ready-timeout (180 s), so this script's
// diagnostic is seen before Rust Anything gives up.
const READY_BUDGET_MS = 150_000;
const PROGRESS_EVERY_MS = 15_000;

// The record stack starts ONLY these containers. auth, chat and the Node
// gateway sit under the legacy-gateway profile in docker-compose.yml and
// are not started; Rust nexus-core and the Rust gateway binary replace them.
export const RECORD_SERVICES = ["redis", "chromadb", "agent", "cookbook"];

// The debug profile under CARGO_TARGET_DIR: see the header for why (a
// release build needs frontend/dist; debug is what the tests build).
export const BINARY_PROFILE = "debug";
export const DEFAULT_TARGET_DIR = "C:\\nexus-target\\stage3";

// Each container answers on its own record port before anything Rust starts.
export const SERVICE_CHECKS = [
  { port: AGENT_PORT, path: "/api", ok: (r) => r.status === 200 },
  { port: COOKBOOK_PORT, path: "/api", ok: (r) => r.status === 200 },
];

// nexus-core's own /api routes need no service key, like RC3's.
export const CORE_CHECKS = [
  { port: AUTH_PORT, path: "/api", ok: (r) => r.status === 200 },
  { port: CHAT_PORT, path: "/api", ok: (r) => r.status === 200 },
];

// Each check crosses the gateway into one service, except /auth/me: without a
// cookie the gateway answers 401 itself, which proves its session check runs.
export const GATEWAY_CHECKS = [
  { port: GATEWAY_PORT, path: "/api", ok: (r) => r.status === 200 },
  { port: GATEWAY_PORT, path: "/auth/api", ok: (r) => r.status === 200 },
  { port: GATEWAY_PORT, path: "/auth/me", ok: (r) => r.status === 401 && jsonCode(r.body) === "NOT_AUTHENTICATED" },
  { port: GATEWAY_PORT, path: "/chat/api", ok: (r) => r.status === 200 },
  { port: GATEWAY_PORT, path: "/agent/api", ok: (r) => r.status === 200 },
  { port: GATEWAY_PORT, path: "/cookbook/api", ok: (r) => r.status === 200 },
];

export function composeArgs(args) {
  // No legacy-gateway profile: the Node gateway/auth/chat containers stay off.
  return ["compose", "-p", PROJECT, "-f", "docker-compose.yml", "-f", "docker-compose.record.yml", ...args];
}

export function composeUpArgs() {
  return ["up", "-d", "--build", ...RECORD_SERVICES];
}

export function coreArgs(root) {
  return [
    "--port-auth", String(AUTH_PORT),
    "--port-chat", String(CHAT_PORT),
    "--root-env", join(root, ".env"),
    "--gateway-env", join(root, "backend", "gateway", ".env"),
    "--redis", `127.0.0.1:${REDIS_PORT}`,
    "--replay",
  ];
}

export function gatewayArgs(root) {
  return [
    "--port", String(GATEWAY_PORT),
    "--env-file", join(root, "backend", "gateway", ".env"),
    "--root-env", join(root, ".env"),
    "--redis", `127.0.0.1:${REDIS_PORT}`,
    "--auth", `http://127.0.0.1:${AUTH_PORT}`,
    "--chat", `http://127.0.0.1:${CHAT_PORT}`,
    "--agent", `http://127.0.0.1:${AGENT_PORT}`,
    "--cookbook", `http://127.0.0.1:${COOKBOOK_PORT}`,
  ];
}

export function binaryPath(name, env = process.env) {
  const exe = process.platform === "win32" ? `${name}.exe` : name;
  return join(env.CARGO_TARGET_DIR || DEFAULT_TARGET_DIR, BINARY_PROFILE, exe);
}

export function missingBinaries(paths, exists = existsSync) {
  return paths.filter((p) => !exists(p));
}

export function missingBinaryMessage(path) {
  return (
    `missing binary: ${path}\n` +
    `build the Stage 3 binaries first (this starter never runs cargo):\n` +
    `  $env:CARGO_BUILD_JOBS=2; $env:CARGO_INCREMENTAL=0; $env:CARGO_PROFILE_DEV_DEBUG=0; $env:CARGO_PROFILE_TEST_DEBUG=0; $env:CARGO_TARGET_DIR="${DEFAULT_TARGET_DIR}"\n` +
    `  cargo build --locked --bin nexus-core --bin nexus-gateway   (in desktop/src-tauri)`
  );
}

// The record URI is built with the test database in its path by
// record-env.mjs; assert it again here so this starter can never point
// nexus-core at any other database. The error never carries the URI.
export function assertReplayDb(uri) {
  assertTestDb(uri);
}

// The one place the Atlas URI travels: the nexus-core child's environment.
export function coreChildEnv(composeEnvValues, baseEnv = process.env) {
  return { ...baseEnv, MONGO_URI: composeEnvValues.MONGO_URI_RECORD };
}

let composeEnv;
let coreChild;
let gatewayChild;

function log(message) {
  process.stderr.write(`[start-rust-core] ${message}\n`);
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

async function assertNoExitedServices() {
  const stopped = exitedServices(await composeOutput(["ps", "-a", "--format", "{{.Service}}|{{.State}}"]));
  if (stopped.length) throw new Error(`${stopped.join(", ")} exited`);
}

async function waitForChecks(checks, label) {
  const started = Date.now();
  let nextProgress = started + PROGRESS_EVERY_MS;
  const pending = new Set(checks);
  while (Date.now() - started < READY_BUDGET_MS) {
    await assertNoExitedServices();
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

async function waitForRedis() {
  const started = Date.now();
  let nextProgress = started + PROGRESS_EVERY_MS;
  while (Date.now() - started < READY_BUDGET_MS) {
    await assertNoExitedServices();
    try {
      const replies = await redisCommands(composeEnv.REDIS_PASSWORD, [["PING"]], { host: "127.0.0.1", port: REDIS_PORT });
      if (replies.includes("+PONG")) return;
    } catch {
      // Redis is still starting; the loop retries until the budget ends.
    }
    if (Date.now() >= nextProgress) {
      log(`waiting ${Math.round((Date.now() - started) / 1000)} s for redis on ${REDIS_PORT}`);
      nextProgress += PROGRESS_EVERY_MS;
    }
    await new Promise((r) => setTimeout(r, 1000));
  }
  throw new Error(`not ready within ${READY_BUDGET_MS / 1000} s: redis on ${REDIS_PORT}`);
}

// Starts a Rust binary and resolves once it prints `ready`. Its stdin pipe
// stays open (both binaries stop when stdin closes); stdout/stderr never
// reach this script's stdout, which carries only the final `ready`.
function startBinary(label, exePath, args, env) {
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawn(exePath, args, { stdio: ["pipe", "pipe", "pipe"], env });
    let stdout = "";
    let stderrTail = "";
    let settled = false;
    const timer = setTimeout(() => {
      if (settled) return;
      settled = true;
      rejectPromise(new Error(`${label} did not print ready within ${READY_BUDGET_MS / 1000} s${stderrTail ? `: ${stderrTail}` : ""}`));
    }, READY_BUDGET_MS);
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      stdout += chunk;
      if (!settled && stdout.split(/\r?\n/).includes("ready")) {
        settled = true;
        clearTimeout(timer);
        resolvePromise(child);
      }
    });
    child.stderr.setEncoding("utf8");
    child.stderr.on("data", (chunk) => {
      stderrTail = (stderrTail + chunk).slice(-500);
      process.stderr.write(chunk);
    });
    child.on("error", (error) => {
      clearTimeout(timer);
      if (!settled) {
        settled = true;
        rejectPromise(new Error(`${label} could not start: ${error.message}`));
      }
    });
    child.on("exit", (code) => {
      clearTimeout(timer);
      if (!settled && code !== null && code !== 0) {
        settled = true;
        rejectPromise(new Error(`${label} exited with ${code} before ready${stderrTail ? `: ${stderrTail.trim()}` : ""}`));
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
  coreChild?.kill();
  gatewayChild?.kill();
  try {
    await compose(["down", "-v", "--remove-orphans"]);
  } catch (error) {
    log(error.message);
  }
  await stub?.close().catch(() => {});
  process.exit(130);
});

export async function main() {
  try {
    // recordEnv's errors name files and variables, never their values.
    const root = testRoot();
    composeEnv = recordComposeEnv(root);
    assertReplayDb(composeEnv.MONGO_URI_RECORD);

    const coreExe = binaryPath("nexus-core");
    const gatewayExe = binaryPath("nexus-gateway");
    const missing = missingBinaries([coreExe, gatewayExe]);
    if (missing.length) throw new Error(missing.map((p) => missingBinaryMessage(p)).join("\n"));

    stub = await createModelStub({ port: STUB_PORT });
    log(`model stub on ${STUB_PORT}`);
    await compose(composeUpArgs());
    await waitForRedis();
    await waitForChecks(SERVICE_CHECKS, "agent and cookbook on their record ports");
    await writeSessions();

    coreChild = await startBinary("nexus-core", coreExe, coreArgs(root), coreChildEnv(composeEnv));
    log(`nexus-core auth on ${AUTH_PORT}, chat on ${CHAT_PORT}`);
    await waitForChecks(CORE_CHECKS, "nexus-core on its record ports");

    gatewayChild = await startBinary("nexus-gateway", gatewayExe, gatewayArgs(root));
    log(`nexus-gateway on ${GATEWAY_PORT}`);
    await waitForChecks(GATEWAY_CHECKS, `gateway on ${GATEWAY_PORT}`);

    await startProxy();
    console.log("ready");
  } catch (error) {
    coreChild?.kill();
    gatewayChild?.kill();
    log(`failed: ${error.message}`);
    process.exit(1);
  }
}

if (isMainScript(import.meta.url)) {
  await main();
}
