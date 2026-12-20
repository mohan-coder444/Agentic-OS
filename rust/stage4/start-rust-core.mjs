// Server command for `rust-anything app replay . --build "node rust/stage4/start-rust-core.mjs"` (Stage 4 replay, Task 8).
//
// Same shape as rust/stage3/start-rust-core.mjs (model stub on 18434, the
// nexus-record stack, fixed sessions in Redis, in-process TCP proxy on 18005),
// except the Cookbook now runs inside the standalone Rust `nexus-core` binary:
// auth 18101, chat 18102, Cookbook HTTP 18104 (keyed, for the gateway) and
// Cookbook read-only TLS 18106 (for the Docker agent). The Cookbook container
// stays OFF — `RECORD_SERVICES` starts only redis, chromadb and agent — and
// the agent reaches the Rust listener through `https://host.docker.internal:18106`
// with `NODE_EXTRA_CA_CERTS` pointing at the certificate this starter creates
// before Compose starts.
//
// The certificate comes from the binary's own early mode, run against a fresh
// temp state root before `compose up` so the file exists when Compose mounts
// it:
//   nexus-core --init-tls --cookbook-state-dir <dir>
// The third Compose file, docker-compose.record-cookbook-tls.yml, points the
// agent at 18106 and mounts `<dir>\tls\cert.pem` read-only. It uses no
// `!override`, so the base NEXUS_SERVICE_KEY, REDIS_URL and CHROMA_URL survive
// the merge. docker-compose.record.yml stays unchanged.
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
import { existsSync, lstatSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { request as httpsRequest } from "node:https";
import { request } from "node:http";
import net from "node:net";
import { tmpdir } from "node:os";
import { resolve, dirname, join, basename, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { createModelStub } from "../stage0/model-stub.mjs";
import { assertTestDb, composeEnv as recordComposeEnv } from "../stage0/record-env.mjs";
import { redisCommands } from "../../frontend/scripts/test-session.mjs";
import { sessionCommands, testRoot } from "../stage0/sessions.mjs";
import { exitedServices } from "../stage0/compose-status.mjs";
import { isMainScript } from "../stage3/is-main.mjs";

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const PROJECT = "nexus-record";
export const PROXY_PORT = 18005;
export const GATEWAY_PORT = 18006;
export const REDIS_PORT = 16379;
export const OLLAMA_PORT = 18434;
export const AUTH_PORT = 18101;
export const CHAT_PORT = 18102;
export const AGENT_PORT = 18103;
export const COOKBOOK_PORT = 18104;
export const COOKBOOK_TLS_PORT = 18106;
export const COOKBOOK_TLS_COMPOSE = "docker-compose.record-cookbook-tls.yml";
// Below Rust Anything's own --ready-timeout (180 s), so this script's
// diagnostic is seen before Rust Anything gives up.
const READY_BUDGET_MS = 150_000;
const PROGRESS_EVERY_MS = 15_000;

// The record stack starts ONLY these containers. The Cookbook container stays
// off: nexus-core serves the Cookbook now. auth, chat and the Node gateway sit
// under the legacy-gateway profile in docker-compose.yml and are not started.
export const RECORD_SERVICES = ["redis", "chromadb", "agent"];

// The pinned profile the replay scores against (the spec's case-103 input).
// Resolved from the repository so the child's working directory cannot change
// which file it reads; the value is the same path named in the plan.
export const HARDWARE_PROFILE = ["rust", "stage4", "profiles", "case-103.json"];

// The debug profile under CARGO_TARGET_DIR: see the header for why (a
// release build needs frontend/dist; debug is what the tests build).
export const BINARY_PROFILE = "debug";
export const DEFAULT_TARGET_DIR = "C:\\nexus-target\\stage3";

// The agent container answers on its record port before anything Rust starts.
// The Cookbook container check is gone: Rust owns 18104 now.
export const SERVICE_CHECKS = [{ port: AGENT_PORT, path: "/api", ok: (r) => r.status === 200 }];

// nexus-core's own /api routes need no service key, like RC3's.
export const CORE_CHECKS = [
  { port: AUTH_PORT, path: "/api", ok: (r) => r.status === 200 },
  { port: CHAT_PORT, path: "/api", ok: (r) => r.status === 200 },
  { port: COOKBOOK_PORT, path: "/api", ok: (r) => r.status === 200 },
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

// The Cookbook TLS listener, checked as the agent checks it: HTTPS to the
// loopback, trusting only the certificate this starter created, and with no
// service key. A 403 proves the listener, the certificate and the key layer
// are all live; 200 would mean the key layer fell out of the TLS gate.
export const COOKBOOK_TLS_CHECK = {
  port: COOKBOOK_TLS_PORT,
  path: "/serve/models",
  expect: 403,
  ok: (status) => status === 403,
};

export function cookbookTlsRequestOptions(caFile) {
  return {
    host: "127.0.0.1",
    port: COOKBOOK_TLS_PORT,
    path: COOKBOOK_TLS_CHECK.path,
    method: "GET",
    ca: readFileSync(caFile),
    rejectUnauthorized: true,
    timeout: 5000,
  };
}

export function composeArgs(args) {
  // No legacy-gateway profile: the Node gateway/auth/chat containers stay off.
  return [
    "compose",
    "-p",
    PROJECT,
    "-f",
    "docker-compose.yml",
    "-f",
    "docker-compose.record.yml",
    "-f",
    COOKBOOK_TLS_COMPOSE,
    ...args,
  ];
}

export function composeUpArgs() {
  return ["up", "-d", "--build", ...RECORD_SERVICES];
}

export function hardwareProfilePath(repo = REPO) {
  return join(repo, ...HARDWARE_PROFILE);
}

export function cookbookCaFile(stateDir) {
  return join(stateDir, "tls", "cert.pem");
}

// The pre-Compose step: create `<state-dir>\tls\{cert.pem,key.pem}` and exit.
export function initTlsArgs(stateDir) {
  return ["--init-tls", "--cookbook-state-dir", stateDir];
}

// A fresh state root for this run, so no earlier certificate or registry can
// leak into a replay. The prefix is also what `removeStateDir` requires, so
// cleanup can never touch a directory this starter did not make.
export const STATE_DIR_PREFIX = "nexus-cookbook-state-";

export function freshStateDir(base = tmpdir()) {
  return mkdtempSync(join(base, STATE_DIR_PREFIX));
}

// Best-effort removal of a run's state root (it holds tls/key.pem): accepted
// only when the name carries STATE_DIR_PREFIX and the path lies strictly
// inside `tmp`. A symlink is refused rather than followed. Returns whether a
// directory was removed; anything else is left alone.
export function removeStateDir(path, tmp = tmpdir()) {
  if (typeof path !== "string" || path.length === 0) return false;
  const base = resolve(tmp);
  const target = resolve(path);
  const inside = target.toLowerCase().startsWith((base + sep).toLowerCase());
  if (!inside) return false;
  if (!basename(target).startsWith(STATE_DIR_PREFIX)) return false;
  try {
    if (lstatSync(target).isSymbolicLink()) return false;
  } catch {
    return false;
  }
  try {
    rmSync(target, { recursive: true, force: true, maxRetries: 3 });
    return true;
  } catch {
    return false;
  }
}

export function coreArgs(root, stateDir, options = {}) {
  const profile = options.hardwareProfile ?? hardwareProfilePath();
  return [
    "--port-auth", String(AUTH_PORT),
    "--port-chat", String(CHAT_PORT),
    "--root-env", join(root, ".env"),
    "--gateway-env", join(root, "backend", "gateway", ".env"),
    "--redis", `127.0.0.1:${REDIS_PORT}`,
    "--port-cookbook", String(COOKBOOK_PORT),
    "--port-cookbook-tls", String(COOKBOOK_TLS_PORT),
    "--cookbook-state-dir", stateDir,
    "--ollama-port", String(OLLAMA_PORT),
    "--hardware-profile", profile,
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
    `build the replay binaries first (this starter never runs cargo):\n` +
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

// The only starter-environment keys a Rust child may inherit: process
// creation and DLL/TEMP resolution on Windows need these; everything
// else the starter happens to hold (including any MONGO_URI or secret
// in its own environment) stays out of the child.
export const CHILD_ENV_KEYS = ["PATH", "SystemRoot", "windir", "TEMP", "TMP", "PATHEXT"];

export function minimalChildEnv(baseEnv = process.env) {
  const env = {};
  for (const key of CHILD_ENV_KEYS) {
    if (baseEnv[key] !== undefined) env[key] = baseEnv[key];
  }
  return env;
}

// The one place the Atlas URI travels: the nexus-core child's environment,
// on top of the minimal set. Nothing else from the starter leaks in.
export function coreChildEnv(composeEnvValues, baseEnv = process.env) {
  return { ...minimalChildEnv(baseEnv), MONGO_URI: composeEnvValues.MONGO_URI_RECORD };
}

// The gateway child reads its secrets from the env files itself and
// must never see MONGO_URI: minimal set only, whatever the starter's
// own environment contains.
export function gatewayChildEnv(baseEnv = process.env) {
  return minimalChildEnv(baseEnv);
}

// The secret values the starter itself knows, used as the redaction
// list for everything either Rust child writes. Only the first
// (MONGO_URI) is actually passed to a child — to nexus-core, through
// its environment; the gateway child receives none of them.
export function childSecrets(composeEnvValues) {
  return [
    composeEnvValues.MONGO_URI_RECORD,
    composeEnvValues.REDIS_PASSWORD,
    composeEnvValues.NEXUS_SERVICE_KEY,
  ];
}

// The strings that must never survive redaction: each secret value
// of 8+ characters and its `encodeURIComponent` form. Short strings
// are left alone so ordinary words are never mangled.
function secretNeedles(secrets) {
  const needles = [];
  for (const secret of secrets) {
    if (typeof secret !== "string" || secret.length < 8) continue;
    needles.push(secret);
    const encoded = encodeURIComponent(secret);
    if (encoded !== secret) needles.push(encoded);
  }
  return needles;
}

// How much trailing text must be held back wherever a cut could
// otherwise slice through a secret: at least the longest needle
// (exact or encoded), and never less than 64 characters.
function holdbackLength(secrets) {
  let longest = 64;
  for (const needle of secretNeedles(secrets)) {
    longest = Math.max(longest, needle.length);
  }
  return longest;
}

// Redacts before anything a child writes is forwarded or embedded in
// an error: every MongoDB URI token up to the next whitespace (so
// multi-host lists and passwords containing `,`/`'`/`"` go entirely),
// and every secret needle, longest first across exact and encoded
// forms alike, so a shorter secret that is a substring of a longer
// one cannot leave the longer one's residue behind.
export function redactSecrets(text, secrets = []) {
  let out = String(text).replace(/mongodb(?:\+srv)?:\/\/\S+/gi, "mongodb://[redacted]");
  const needles = secretNeedles(secrets).sort((a, b) => b.length - a.length);
  for (const needle of needles) {
    out = out.split(needle).join("[redacted]");
  }
  return out;
}

// Drops a trailing fragment that is a proper prefix of a needle: an
// incomplete secret whose remaining bytes will never arrive (the
// stream ended, or its writer was killed, mid-value). Exact
// replacement cannot recognise such a fragment, so the two
// uncompleted boundaries strip it instead of forwarding a piece of
// the secret: the forwarder's end-of-stream flush and the error
// tail. Completed lines are never stripped (a whole line ending in
// a needle-prefix character is ordinary diagnostics, e.g.
// "progress"). Deliberately NOT part of `redactSecrets`: mid-stream
// buffer management must keep fragments intact so a needle split
// across chunks can still be recognised whole when its rest arrives.
function stripPartialNeedleSuffix(text, secrets) {
  let end = text.length;
  for (const needle of secretNeedles(secrets)) {
    const maxK = Math.min(needle.length - 1, end);
    for (let k = maxK; k >= 1; k--) {
      if (text.endsWith(needle.slice(0, k), end)) {
        end -= k;
        break;
      }
    }
  }
  return text.slice(0, end);
}

// A completed line ending in a secret prefix of at least 5 characters
// (the child printed the first part of a secret, then a newline) gets
// that prefix masked. Shorter coincidences, like "synt" at the end of
// "short=synt", and ordinary words are left alone.
const PREFIX_MASK_MIN = 5;

function maskLinePrefix(line, secrets) {
  const cr = line.endsWith("\r") ? "\r" : "";
  const body = cr ? line.slice(0, -1) : line;
  let longest = 0;
  for (const needle of secretNeedles(secrets)) {
    const maxK = Math.min(needle.length - 1, body.length);
    for (let k = maxK; k > longest && k >= PREFIX_MASK_MIN; k--) {
      if (body.endsWith(needle.slice(0, k))) {
        longest = k;
        break;
      }
    }
  }
  return longest ? `${body.slice(0, -longest)}[redacted]${cr}` : line;
}

function maskCompletedLines(text, secrets) {
  const parts = text.split("\n");
  for (let i = 0; i < parts.length - 1; i++) parts[i] = maskLinePrefix(parts[i], secrets);
  return parts.join("\n");
}

let composeEnv;
let coreChild;
let gatewayChild;

function log(message) {
  process.stderr.write(`[start-rust-core] ${message}\n`);
}

// Runs one compose command with both output streams forwarded
// through redacting, line-buffered forwarders. Compose holds the
// secrets in its environment, so its raw output is never inherited:
// operation and exit diagnostics still reach the starter's stderr,
// with Mongo URIs and every secret value replaced first. Settlement
// waits for `close`, not `exit`: `exit` can fire while stdio is
// still draining, and flushing or resolving then would forward a
// secret split across the exit and the final data events in pieces.
// The error itself carries only the operation and code.
export function composeCommand(args, options = {}) {
  const { env, secrets = [], cwd = REPO, spawnImpl = spawn } = options;
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawnImpl("docker", composeArgs(args), {
      cwd,
      env,
      // Piped (not inherited) so both streams pass the redactor;
      // this script's stdout still carries only "ready".
      stdio: ["ignore", "pipe", "pipe"],
    });
    const stdoutForwarder = makeRedactingForwarder(secrets);
    const stderrForwarder = makeRedactingForwarder(secrets);
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => stdoutForwarder.push(chunk));
    child.stderr.setEncoding("utf8");
    child.stderr.on("data", (chunk) => stderrForwarder.push(chunk));
    let spawnError = null;
    let exitCode = null;
    let settled = false;
    const settle = () => {
      if (settled) return;
      settled = true;
      stdoutForwarder.flush();
      stderrForwarder.flush();
      if (spawnError) {
        rejectPromise(spawnError);
      } else if (exitCode === 0) {
        resolvePromise();
      } else {
        rejectPromise(new Error(`docker compose ${args[0]} exited with ${exitCode}`));
      }
    };
    child.on("error", (error) => {
      spawnError = error;
      // A child that never started has no streams to drain.
      if (child.pid === undefined) settle();
    });
    child.on("exit", (code) => {
      exitCode = code;
    });
    child.on("close", (code) => {
      if (exitCode === null) exitCode = code;
      settle();
    });
  });
}

function compose(args) {
  return composeCommand(args, { env: composeEnv, secrets: childSecrets(composeEnv ?? {}) });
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

// One HTTPS GET to the Cookbook TLS listener, as the agent makes it: the
// certificate from `--init-tls` is the only trust anchor, and no service key
// is sent. Returns 0 when the connection, handshake or request fails.
function tlsStatus(caFile) {
  return new Promise((resolvePromise) => {
    const probe = httpsRequest(cookbookTlsRequestOptions(caFile), (response) => {
      response.resume();
      response.on("end", () => resolvePromise(response.statusCode ?? 0));
    });
    probe.on("timeout", () => probe.destroy());
    probe.on("error", () => resolvePromise(0));
    probe.end();
  });
}

async function waitForCookbookTls(caFile) {
  const started = Date.now();
  let nextProgress = started + PROGRESS_EVERY_MS;
  while (Date.now() - started < READY_BUDGET_MS) {
    await assertNoExitedServices();
    if (COOKBOOK_TLS_CHECK.ok(await tlsStatus(caFile))) return;
    if (Date.now() >= nextProgress) {
      log(
        `waiting ${Math.round((Date.now() - started) / 1000)} s for the Cookbook TLS listener: ` +
          `${COOKBOOK_TLS_CHECK.port}${COOKBOOK_TLS_CHECK.path} without the key`,
      );
      nextProgress += PROGRESS_EVERY_MS;
    }
    await new Promise((r) => setTimeout(r, 1000));
  }
  throw new Error(
    `not ready within ${READY_BUDGET_MS / 1000} s: ${COOKBOOK_TLS_CHECK.port}${COOKBOOK_TLS_CHECK.path} over TLS ` +
      `(expected ${COOKBOOK_TLS_CHECK.expect} without the service key)`,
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

// Starts a Rust binary and returns `{ child, ready }` immediately:
// the caller keeps `child` from the first moment, so every failure
// path (including the ready timeout, which kills the child itself)
// can stop it. `ready` resolves once the binary prints `ready` and
// rejects on timeout, spawn failure, or any exit before ready. The
// child's stdin pipe stays open (both binaries stop when stdin
// closes); its stdout never reaches this script's stdout, which
// carries only the final `ready`. Settlement waits for `close`, not
// `exit` (`exit` can precede the final stdio data): flushing or
// building the error tail at `exit` would forward a secret split
// across exit and the last data event in clear pieces, and a
// `ready` arriving after exit must not resolve. On timeout the
// child is killed and given a bounded grace period to close; the
// rejection is built only then, from the completed, redacted tail.
// Stderr is forwarded through a `makeRedactingForwarder`
// (line-buffered, capped, redacted). The same forwarder guards
// Compose's own output in `composeCommand`.
const ERROR_TAIL_LENGTH = 500;

// Forwards a text stream line by line, redacted. Complete lines are
// redacted and written immediately; the trailing partial line stays
// buffered so a secret split across chunks is never forwarded in
// pieces, and `flush` writes it (redacted) at end of stream. The
// partial line is capped at 8192 characters: past the cap the whole
// buffer is redacted and adopted as the new pending text — a single
// over-cap URI token collapses to its `mongodb://[redacted]` marker
// instead of growing the buffer without bound, and following chunks
// keep appending to that marker token so they re-collapse instead of
// forwarding raw continuations — then all but a holdback tail (at
// least the longest secret needle) is forwarded. The pending text is
// therefore bounded by cap + one chunk, the work per chunk stays
// bounded, and no secret can be cut at a flush point.
const PARTIAL_LINE_CAP = 8192;

export function makeRedactingForwarder(secrets = [], write = (text) => process.stderr.write(text)) {
  const holdback = Math.min(holdbackLength(secrets), PARTIAL_LINE_CAP);
  let pendingLine = "";
  const flushOverflow = () => {
    const redacted = redactSecrets(pendingLine, secrets);
    pendingLine = redacted;
    if (redacted.length <= holdback) return;
    const cut = redacted.length - holdback;
    write(redacted.slice(0, cut));
    pendingLine = redacted.slice(cut);
  };
  return {
    push(chunk) {
      // Split only the new text for newlines; the held partial line
      // is prepended only when a line actually completes.
      const segments = String(chunk).split("\n");
      for (let i = 0; i < segments.length - 1; i++) {
        const line = pendingLine + segments[i];
        pendingLine = "";
        // Completed lines forward intact apart from redaction and
        // masking of a long secret prefix at line end. Partial-needle
        // stripping applies only at uncompleted boundaries (flush /
        // error tail), never to whole lines.
        write(maskLinePrefix(redactSecrets(line, secrets), secrets) + "\n");
      }
      pendingLine += segments[segments.length - 1];
      if (pendingLine.length > PARTIAL_LINE_CAP) flushOverflow();
    },
    flush() {
      if (!pendingLine) return;
      const line = pendingLine;
      pendingLine = "";
      write(stripPartialNeedleSuffix(redactSecrets(line, secrets), secrets));
    },
  };
}

const CLOSE_GRACE_MS = 1000;

export function startBinary(label, exePath, args, options = {}) {
  const { env, secrets = [], timeoutMs = READY_BUDGET_MS, spawnImpl = spawn } = options;
  const child = spawnImpl(exePath, args, { stdio: ["pipe", "pipe", "pipe"], env });
  const holdback = holdbackLength(secrets);
  const tailWindow = ERROR_TAIL_LENGTH + holdback;
  const forwarder = makeRedactingForwarder(secrets);
  let stdout = "";
  let tailRaw = "";
  let settled = false;
  // The error tail: redact the accumulated text first, then cut the
  // last 500 characters of the REDACTED text. Cutting first could
  // slice a secret into a fragment redaction no longer recognises;
  // the window kept is 500 + holdback, so any needle crossing the
  // final cut is still whole when redaction runs. The window itself
  // is kept collapsed the same way: past the window the accumulated
  // text is redacted before trimming, so a cut that loses a URI's
  // `mongodb://` prefix cannot leave its password/host fragments in
  // the tail either.
  const errorTail = () =>
    stripPartialNeedleSuffix(
      maskCompletedLines(redactSecrets(tailRaw, secrets), secrets).slice(-ERROR_TAIL_LENGTH),
      secrets,
    ).trim();
  let timedOut = false;
  let exited = false;
  let exitCode = null;
  let exitSignal = null;
  let spawnError = null;
  let graceTimer = null;
  // Once a failure has settled (in particular when the timeout grace
  // expires before `close`), the child's stream is discarded: any
  // bytes arriving afterwards are suppressed, never forwarded. The
  // held partial line was already flushed, stripped, at failure
  // time; forwarding a late suffix would print the rest of a split
  // secret in clear.
  let suppressed = false;
  const ready = new Promise((resolvePromise, rejectPromise) => {
    const failNow = (message) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (graceTimer) clearTimeout(graceTimer);
      forwarder.flush();
      suppressed = true;
      rejectPromise(new Error(redactSecrets(message, secrets)));
    };
    const failAtClose = () => {
      if (spawnError) {
        failNow(`${label} could not start: ${spawnError.message}`);
        return;
      }
      const tail = errorTail();
      if (timedOut) {
        failNow(`${label} did not print ready within ${timeoutMs / 1000} s${tail ? `: ${tail}` : ""}`);
      } else {
        const how = exitCode !== null ? `exited with ${exitCode}` : `exited by signal ${exitSignal}`;
        failNow(`${label} ${how} before ready${tail ? `: ${tail}` : ""}`);
      }
    };
    const timer = setTimeout(() => {
      timedOut = true;
      child.kill();
      // Bounded wait for the killed child's streams to drain and
      // `close` to fire; the rejection is built only after that, so
      // its tail is the completed, redacted text — never the
      // incomplete fragment visible at the moment of the kill.
      graceTimer = setTimeout(() => failAtClose(), CLOSE_GRACE_MS);
    }, timeoutMs);
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      if (suppressed) return;
      stdout += chunk;
      const readyNow =
        !settled &&
        !timedOut &&
        !exited &&
        !spawnError &&
        stdout.split(/\r?\n/).includes("ready");
      if (readyNow) {
        settled = true;
        clearTimeout(timer);
        if (graceTimer) clearTimeout(graceTimer);
        resolvePromise(child);
      }
    });
    child.stderr.setEncoding("utf8");
    child.stderr.on("data", (chunk) => {
      if (suppressed) return;
      tailRaw += chunk;
      if (tailRaw.length > tailWindow) {
        tailRaw = redactSecrets(tailRaw, secrets).slice(-tailWindow);
      }
      forwarder.push(chunk);
    });
    child.on("error", (error) => {
      spawnError = error;
      // A child that never started has no streams to drain.
      if (child.pid === undefined) failAtClose();
    });
    // Recorded only: `exit` can precede the final stdio data, so
    // nothing is flushed and nothing settles here. `exited` is
    // tracked separately from the code because a signal exit
    // reports `code === null` just like "not exited yet".
    child.on("exit", (code, signal) => {
      exited = true;
      exitCode = code;
      exitSignal = signal ?? null;
    });
    child.on("close", (code, signal) => {
      if (!exited) {
        exitCode = code;
        exitSignal = signal ?? null;
      }
      exited = true;
      if (graceTimer) {
        clearTimeout(graceTimer);
        graceTimer = null;
      }
      if (settled) {
        forwarder.flush();
      } else {
        failAtClose();
      }
    });
  });
  return { child, ready };
}

// `nexus-core --init-tls`: it prints nothing and exits 0, so this is not
// startBinary (which waits for `ready`). A non-zero exit or any stdout fails
// the start before Compose runs; the error carries the redacted tail only,
// using the same starter-secret set every other child output is checked with.
export function runInitTls(exePath, stateDir, options = {}) {
  const { env = minimalChildEnv(), secrets = [], spawnImpl = spawn } = options;
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawnImpl(exePath, initTlsArgs(stateDir), {
      stdio: ["ignore", "pipe", "pipe"],
      env,
    });
    let stdout = "";
    let stderr = "";
    let settled = false;
    const fail = (message) => {
      if (settled) return;
      settled = true;
      rejectPromise(new Error(redactSecrets(message, secrets)));
    };
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => (stdout += chunk));
    child.stderr.setEncoding("utf8");
    child.stderr.on("data", (chunk) => (stderr += chunk));
    child.on("error", (error) => fail(`nexus-core --init-tls could not start: ${error.message}`));
    child.on("close", (code) => {
      if (code !== 0) {
        const tail = stderr.trim();
        fail(`nexus-core --init-tls exited with ${code}${tail ? `: ${tail}` : ""}`);
        return;
      }
      if (stdout !== "") {
        fail("nexus-core --init-tls printed on stdout; it must print nothing");
        return;
      }
      if (settled) return;
      settled = true;
      resolvePromise();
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
// This run's temp state root (the certificate lives in it) and the secret
// values every child output is redacted with. Both are hoisted so the signal
// handlers and the failure path can reach them. The directory is removed on a
// clean signal once the children and Compose are down, and on a failed start;
// the replay harness stops this process with `taskkill /T /F`, which runs no
// handler, so that path leaves the directory to the OS temp sweep.
let stateDir;
let secrets = [];

async function stopEverything() {
  coreChild?.kill();
  gatewayChild?.kill();
  try {
    await compose(["down", "-v", "--remove-orphans"]);
  } catch (error) {
    log(error.message);
  }
  await stub?.close().catch(() => {});
}

async function onSignal(signal, code) {
  if (stopping) return;
  stopping = true;
  log(`${signal}: removing the nexus-record stack`);
  await stopEverything();
  removeStateDir(stateDir);
  process.exit(code);
}

// Manual runs only: Rust Anything's taskkill /F never reaches these handlers.
process.on("SIGINT", () => void onSignal("SIGINT", 130));
process.on("SIGTERM", () => void onSignal("SIGTERM", 143));

export async function main() {
  try {
    // recordEnv's errors name files and variables, never their values.
    const root = testRoot();
    const baseEnv = recordComposeEnv(root);
    assertReplayDb(baseEnv.MONGO_URI_RECORD);
    // The redaction list for everything every child writes, and the only
    // secrets the children are invoked with; computed before --init-tls so
    // its error tail is redacted too.
    secrets = childSecrets(baseEnv);

    const coreExe = binaryPath("nexus-core");
    const gatewayExe = binaryPath("nexus-gateway");
    const missing = missingBinaries([coreExe, gatewayExe]);
    if (missing.length) throw new Error(missing.map((p) => missingBinaryMessage(p)).join("\n"));

    // The certificate must exist before Compose mounts it: a fresh state
    // root, then nexus-core's early mode, then the CA path for the mount.
    stateDir = freshStateDir();
    await runInitTls(coreExe, stateDir, { secrets });
    const caFile = cookbookCaFile(stateDir);
    if (!existsSync(caFile)) throw new Error(`nexus-core --init-tls did not create ${caFile}`);
    log(`Cookbook certificate ready in ${stateDir}`);

    // Compose interpolates NEXUS_COOKBOOK_CA_FILE; forward slashes keep the
    // Windows path usable as a volume source.
    composeEnv = { ...baseEnv, NEXUS_COOKBOOK_CA_FILE: caFile.replace(/\\/g, "/") };

    stub = await createModelStub({ port: OLLAMA_PORT });
    log(`model stub on ${OLLAMA_PORT}`);
    await compose(composeUpArgs());
    await waitForRedis();
    await waitForChecks(SERVICE_CHECKS, "agent on its record port");
    await writeSessions();

    // Secret values known to the starter, for redacting everything
    // the children write. Only MONGO_URI is passed on (to nexus-core);
    // the rest stay in the compose child's environment.
    const core = startBinary("nexus-core", coreExe, coreArgs(root, stateDir), {
      env: coreChildEnv(composeEnv),
      secrets,
    });
    coreChild = core.child;
    await core.ready;
    log(
      `nexus-core auth on ${AUTH_PORT}, chat on ${CHAT_PORT}, cookbook on ${COOKBOOK_PORT}` +
        ` (read-only TLS ${COOKBOOK_TLS_PORT})`,
    );
    await waitForChecks(CORE_CHECKS, "nexus-core on its record ports");
    // The agent reaches the Cookbook over TLS only; a keyless 403 there
    // proves the listener, the certificate and the key layer are live.
    await waitForCookbookTls(caFile);
    log(
      `Cookbook TLS listener on ${COOKBOOK_TLS_PORT}: keyless ${COOKBOOK_TLS_CHECK.path} -> ${COOKBOOK_TLS_CHECK.expect}`,
    );

    const gateway = startBinary("nexus-gateway", gatewayExe, gatewayArgs(root), {
      env: gatewayChildEnv(),
      secrets,
    });
    gatewayChild = gateway.child;
    await gateway.ready;
    log(`nexus-gateway on ${GATEWAY_PORT}`);
    await waitForChecks(GATEWAY_CHECKS, `gateway on ${GATEWAY_PORT}`);

    await startProxy();
    console.log("ready");
  } catch (error) {
    coreChild?.kill();
    gatewayChild?.kill();
    log(`failed: ${error.message}`);
    removeStateDir(stateDir);
    process.exit(1);
  }
}

if (isMainScript(import.meta.url)) {
  await main();
}
