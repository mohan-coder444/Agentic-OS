// Server command for `rust-anything app replay . --build "node rust/stage5/start-rust-core.mjs"` (Stage 5 replay, Task 9).
//
// Same shape as rust/stage4/start-rust-core.mjs (model stub on 18434, the
// nexus-record database, in-process TCP proxy on 18005), with the containers
// gone: no Redis, ChromaDB, agent or Cookbook container, and no Docker call.
//   - Sessions: the fixed sessions from rust/stage0/sessions.mjs are written
//     as a `SessionStore` version 1 file under this run's own LOCALAPPDATA and
//     passed with `--sessions-file`.
//   - nexus-core serves auth 18101, chat 18102, Cookbook 18104 (TLS 18106),
//     keyed vectors 18107 (empty `--vectors-dir` per run) and the gateway
//     18006 in one process. The proxy keeps 18005 pointed at 18006.
//   - The Cookbook certificate comes from `nexus-core --init-tls` (run before nexus-core
//     starts, then checked for validity and names) and the 18106 TLS listener is probed
//     with it before ready: a keyless request must answer 403.
//   - The agent is the native `node backend/services/agent/index.js` on 18103,
//     with the sidecar's environment shape pointed at the replay ports and the
//     model stub. Paid and cloud keys are blank, so the agent answers 503
//     MODEL_UNAVAILABLE as in the recording.
//
// Binary: this script never runs cargo. It expects the DEBUG build of
// nexus-core under CARGO_TARGET_DIR (default C:\nexus-target\stage3\debug).
// The agent's `node_modules` must already be installed.
// Rust Anything stops this process with `taskkill /T /F`, which frees 18005
// and ends nexus-core; the agent also exits when its stdin closes
// (NEXUS_AGENT_DESKTOP=1). Secrets are read at runtime and reach only the
// children's environments; nothing secret is printed.
//
// Importing this module does nothing: all work lives in main(), which runs
// only when the file is executed directly (the isMain guard at the bottom).
import { spawn } from "node:child_process";
import { existsSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { X509Certificate } from "node:crypto";
import { request } from "node:http";
import { request as httpsRequest } from "node:https";
import net from "node:net";
import { tmpdir } from "node:os";
import { resolve, dirname, join, basename, isAbsolute, parse, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { createModelStub } from "../stage0/model-stub.mjs";
import { PAID_KEYS, assertTestDb, recordEnv } from "../stage0/record-env.mjs";
import { EXPIRES_AT, sessionCommands, testRoot } from "../stage0/sessions.mjs";
import { isMainScript } from "../stage3/is-main.mjs";

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
export const PROXY_PORT = 18005;
export const GATEWAY_PORT = 18006;
export const OLLAMA_PORT = 18434;
export const AUTH_PORT = 18101;
export const CHAT_PORT = 18102;
export const AGENT_PORT = 18103;
export const COOKBOOK_PORT = 18104;
export const COOKBOOK_TLS_PORT = 18106;
export const VECTORS_PORT = 18107;
// Below Rust Anything's own --ready-timeout (180 s), so this script's
// diagnostic is seen before Rust Anything gives up.
const READY_BUDGET_MS = 150_000;
const PROGRESS_EVERY_MS = 15_000;

// This starter starts no container.
export const CONTAINER_SERVICES = [];

export const HARDWARE_PROFILE = ["rust", "stage4", "profiles", "case-103.json"];
export const BINARY_PROFILE = "debug";
export const DEFAULT_TARGET_DIR = "C:\\nexus-target\\stage3";

// nexus-core's own /api routes need no service key. Vectors are keyed, so
// that listener is only checked for an open port.
export const CORE_CHECKS = [
  { port: AUTH_PORT, path: "/api", ok: (r) => r.status === 200 },
  { port: CHAT_PORT, path: "/api", ok: (r) => r.status === 200 },
  { port: COOKBOOK_PORT, path: "/api", ok: (r) => r.status === 200 },
  { port: VECTORS_PORT, tcp: true },
];

export const AGENT_CHECKS = [{ port: AGENT_PORT, path: "/api", ok: (r) => r.status === 200 }];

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

export function hardwareProfilePath(repo = REPO) {
  return join(repo, ...HARDWARE_PROFILE);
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
    `build the replay binary first (this starter never runs cargo):\n` +
    `  $env:CARGO_BUILD_JOBS=2; $env:CARGO_INCREMENTAL=0; $env:CARGO_PROFILE_DEV_DEBUG=0; $env:CARGO_PROFILE_TEST_DEBUG=0; $env:CARGO_TARGET_DIR="${DEFAULT_TARGET_DIR}"\n` +
    `  cargo build --locked --bin nexus-core   (in desktop/src-tauri)`
  );
}

// ---- the run's own folder ---------------------------------------------------------------

// One fresh folder per run: it is the child's LOCALAPPDATA, so sessions,
// vectors and uploads never touch the real profile, and a stale session or
// vector file cannot leak into a replay. The prefix is also what
// `removeRunDir` requires, so cleanup can never touch a folder this starter
// did not make.
export const RUN_DIR_PREFIX = "nexus-stage5-run-";

export function freshRunDir(base = tmpdir()) {
  return mkdtempSync(join(base, RUN_DIR_PREFIX));
}

// Every run-local path, derived from the run folder the way the app derives
// them from LOCALAPPDATA (`Nexus AI\Sessions`, `\Vectors`, `\Agent\uploads`).
export function runPaths(dir) {
  const app = join(dir, "Nexus AI");
  return {
    profile: dir,
    sessionsFile: join(app, "Sessions", "sessions.json"),
    vectorsDir: join(app, "Vectors"),
    uploadsDir: join(app, "Agent", "uploads"),
    tmpDir: join(dir, "tmp"),
    cookbookStateDir: join(dir, "cookbook-state"),
  };
}

function isInside(base, target) {
  return resolve(target).toLowerCase().startsWith((resolve(base) + sep).toLowerCase());
}

// A run folder is isolated when it is one of ours (temp folder, prefixed
// name) and is not inside the real `%LOCALAPPDATA%\Nexus AI`.
function isolatedRunDir(dir, tmp, realLocalAppData) {
  if (typeof dir !== "string" || dir.length === 0) return false;
  if (!isInside(tmp, dir) || !basename(resolve(dir)).startsWith(RUN_DIR_PREFIX)) return false;
  if (realLocalAppData && isInside(join(realLocalAppData, "Nexus AI"), dir)) return false;
  return true;
}

// Best-effort removal of a run folder (it holds the session file and the
// Cookbook certificate key): accepted only for one of our own folders. A
// symlink is refused rather than followed. Returns whether it was removed.
export function removeRunDir(path, tmp = tmpdir()) {
  if (!isolatedRunDir(path, tmp, undefined)) return false;
  const target = resolve(path);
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

// ---- sessions as a SessionStore file ---------------------------------------------------

// The `SessionStore` version 1 file (desktop/src-tauri/src/core/session_store.rs):
// `session:<sid>` -> { value: <the JSON string Redis held>, expires_at: unix s }.
// The fixed expiry matches the fixed tokens' own, 2030-01-01.
export function sessionsFileContent(commands = sessionCommands()) {
  const entries = {};
  for (const [, key, value] of commands) entries[key] = { value, expires_at: EXPIRES_AT };
  return { version: 1, entries };
}

// A profile folder supplied by a caller (Task 10's access checks). It is never
// deleted by this starter, so it only has to be safe to write into: absolute,
// not a drive root, not a link, not the real `%LOCALAPPDATA%` or anything
// holding or inside the real `Nexus AI` folder, and without leftover vectors
// (a run starts with an empty vector store).
export function assertCallerProfile(dir, realLocalAppData = process.env.LOCALAPPDATA) {
  const refuse = () => {
    throw new Error("Refusing to use this profile: it is not an isolated profile folder");
  };
  if (typeof dir !== "string" || dir.length === 0 || !isAbsolute(dir)) refuse();
  const target = resolve(dir);
  if (parse(target).root.toLowerCase() === target.toLowerCase()) refuse();
  if (realLocalAppData) {
    const realApp = resolve(realLocalAppData, "Nexus AI");
    if (isInside(realApp, target) || isInside(target, realApp) || target.toLowerCase() === realApp.toLowerCase()) {
      refuse();
    }
  }
  try {
    if (lstatSync(target).isSymbolicLink()) refuse();
    const vectors = runPaths(target).vectorsDir;
    if (existsSync(vectors) && readdirSync(vectors).length > 0) refuse();
  } catch (error) {
    if (error.code !== "ENOENT") throw error;
  }
  return target;
}

// Written atomically (temp file, then rename), and only into an isolated
// profile: one of this starter's own run folders, or (`callerOwned`) a folder
// that passes `assertCallerProfile`. Never the real profile.
export function writeSessionsFile(paths, realLocalAppData = process.env.LOCALAPPDATA, tmp = tmpdir(), options = {}) {
  if (options.callerOwned) {
    assertCallerProfile(paths.profile, realLocalAppData);
  } else if (!isolatedRunDir(paths.profile, tmp, realLocalAppData)) {
    throw new Error("Refusing to write sessions: the profile is not an isolated run folder");
  }
  mkdirSync(dirname(paths.sessionsFile), { recursive: true });
  const temp = `${paths.sessionsFile}.tmp`;
  writeFileSync(temp, JSON.stringify(sessionsFileContent()));
  renameSync(temp, paths.sessionsFile);
}

// ---- children ---------------------------------------------------------------------------------

export function coreArgs(root, paths, options = {}) {
  const profile = options.hardwareProfile ?? hardwareProfilePath();
  return [
    "--port-auth", String(AUTH_PORT),
    "--port-chat", String(CHAT_PORT),
    "--root-env", join(root, ".env"),
    "--gateway-env", join(root, "backend", "gateway", ".env"),
    "--gateway-port", String(GATEWAY_PORT),
    "--sessions-file", paths.sessionsFile,
    "--vectors-port", String(VECTORS_PORT),
    "--vectors-dir", paths.vectorsDir,
    "--port-cookbook", String(COOKBOOK_PORT),
    "--port-cookbook-tls", String(COOKBOOK_TLS_PORT),
    "--cookbook-state-dir", paths.cookbookStateDir,
    "--ollama-port", String(OLLAMA_PORT),
    "--hardware-profile", profile,
    "--replay",
  ];
}

// The record URI is built with the test database in its path by
// record-env.mjs; assert it again here so this starter can never point a
// child at any other database. The error never carries the URI.
export function assertReplayDb(uri) {
  assertTestDb(uri);
}

// The only starter-environment keys a child may inherit: process creation and
// DLL/TEMP resolution on Windows need these; everything else the starter
// happens to hold (including any MONGO_URI or secret) stays out.
export const CHILD_ENV_KEYS = ["PATH", "SystemRoot", "windir", "TEMP", "TMP", "PATHEXT"];

export function minimalChildEnv(baseEnv = process.env) {
  const env = {};
  for (const key of CHILD_ENV_KEYS) {
    if (baseEnv[key] !== undefined) env[key] = baseEnv[key];
  }
  return env;
}

// nexus-core's environment: the minimal set, the record URI, and the run's
// folder as LOCALAPPDATA so nothing it derives can reach the real profile.
export function coreChildEnv(composeEnvValues, paths, baseEnv = process.env) {
  assertReplayDb(composeEnvValues.MONGO_URI_RECORD);
  return { ...minimalChildEnv(baseEnv), MONGO_URI: composeEnvValues.MONGO_URI_RECORD, LOCALAPPDATA: paths.profile };
}

// Keys the agent's own .env may hold for the container stack. They are set
// blank, never left to dotenv (which does not override a variable that is set).
const BLANKED_STACK_KEYS = ["REDIS_URL", "REDIS_PASSWORD", "CHROMA_URL", "NODE_EXTRA_CA_CERTS"];

// The native agent's environment: the sidecar's shape (desktop/src-tauri/src/sidecar.rs
// `agent_env`) pointed at the replay ports and the model stub. Built from
// scratch, not from the starter's environment: only SystemRoot is taken.
export function agentEnv(composeEnvValues, paths, baseEnv = process.env) {
  assertReplayDb(composeEnvValues.MONGO_URI_RECORD);
  const env = {};
  if (baseEnv.SystemRoot !== undefined) env.SystemRoot = baseEnv.SystemRoot;
  for (const key of BLANKED_STACK_KEYS) env[key] = "";
  for (const key of PAID_KEYS) env[key] = "";
  Object.assign(env, {
    PORT: String(AGENT_PORT),
    HOST: "127.0.0.1",
    CHAT_SERVICE_URL: `http://127.0.0.1:${CHAT_PORT}`,
    COOKBOOK_SERVICE_URL: `http://127.0.0.1:${COOKBOOK_PORT}`,
    VECTOR_SERVICE_URL: `http://127.0.0.1:${VECTORS_PORT}`,
    LOCAL_LLM_URL: `http://127.0.0.1:${OLLAMA_PORT}/v1`,
    OLLAMA_EMBED_URL: `http://127.0.0.1:${OLLAMA_PORT}/v1`,
    AGENT_UPLOAD_DIR: paths.uploadsDir,
    TEMP: paths.tmpDir,
    TMP: paths.tmpDir,
    NEXUS_SERVICE_KEY: composeEnvValues.NEXUS_SERVICE_KEY,
    MONGO_URI: composeEnvValues.MONGO_URI_RECORD,
    // Exit when stdin closes, so a killed starter never leaves the agent behind.
    NEXUS_AGENT_DESKTOP: "1",
  });
  return env;
}

// The agent folder of THIS repository (the Stage 5 checkout; in a throwaway root
// `backend` is a junction to it). The env root (`testRoot()`, the original
// checkout) supplies only .env files and secrets, never code or node_modules.
export const AGENT_DIR = join(REPO, "backend", "services", "agent");

export function agentSpawn(codeRoot, paths, env = process.env) {
  const cwd = join(codeRoot, "backend", "services", "agent");
  return { command: process.execPath, args: [join(cwd, "index.js")], cwd, paths, env };
}

// The secret values the starter itself knows: the redaction list for
// everything a child writes.
export function childSecrets(composeEnvValues) {
  return [composeEnvValues.MONGO_URI_RECORD, composeEnvValues.NEXUS_SERVICE_KEY];
}

// ---- redaction (same rules as the Stage 4 starter) -------------------------------------------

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

function holdbackLength(secrets) {
  let longest = 64;
  for (const needle of secretNeedles(secrets)) longest = Math.max(longest, needle.length);
  return longest;
}

// Every MongoDB URI token up to the next whitespace, then every secret
// needle, longest first, so a shorter secret inside a longer one cannot leave
// the longer one's residue behind.
export function redactSecrets(text, secrets = []) {
  let out = String(text).replace(/mongodb(?:\+srv)?:\/\/\S+/gi, "mongodb://[redacted]");
  for (const needle of secretNeedles(secrets).sort((a, b) => b.length - a.length)) {
    out = out.split(needle).join("[redacted]");
  }
  return out;
}

// Drops a trailing fragment that is a proper prefix of a needle: an
// incomplete secret whose rest will never arrive.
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

const PARTIAL_LINE_CAP = 8192;

// Forwards a text stream line by line, redacted. The trailing partial line
// stays buffered so a secret split across chunks is never forwarded in
// pieces; `flush` writes it (redacted, partial needle stripped) at the end.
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
      const segments = String(chunk).split("\n");
      for (let i = 0; i < segments.length - 1; i++) {
        const line = pendingLine + segments[i];
        pendingLine = "";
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

const ERROR_TAIL_LENGTH = 500;
const CLOSE_GRACE_MS = 1000;

// Starts nexus-core and returns `{ child, ready }` immediately, so every
// failure path can stop the child. `ready` resolves once it prints `ready`
// and rejects on timeout, spawn failure, or any exit before ready. Settlement
// waits for `close`, not `exit`, so the error tail is the completed, redacted
// text. Stderr is forwarded through a redacting forwarder; stdout never
// reaches this script's stdout, which carries only the final `ready`.
export function startBinary(label, exePath, args, options = {}) {
  const { env, secrets = [], timeoutMs = READY_BUDGET_MS, spawnImpl = spawn } = options;
  const child = spawnImpl(exePath, args, { stdio: ["pipe", "pipe", "pipe"], env });
  const tailWindow = ERROR_TAIL_LENGTH + holdbackLength(secrets);
  const forwarder = makeRedactingForwarder(secrets);
  let stdout = "";
  let tailRaw = "";
  let settled = false;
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
      graceTimer = setTimeout(() => failAtClose(), CLOSE_GRACE_MS);
    }, timeoutMs);
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      if (suppressed) return;
      stdout += chunk;
      const readyNow =
        !settled && !timedOut && !exited && !spawnError && stdout.split(/\r?\n/).includes("ready");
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
      if (tailRaw.length > tailWindow) tailRaw = redactSecrets(tailRaw, secrets).slice(-tailWindow);
      forwarder.push(chunk);
    });
    child.on("error", (error) => {
      spawnError = error;
      if (child.pid === undefined) failAtClose();
    });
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
      if (settled) forwarder.flush();
      else failAtClose();
    });
  });
  return { child, ready };
}

// The agent prints no `ready`; its health route says it is up. Both output
// streams go to this script's stderr through redacting forwarders. Returns
// `{ child, exited, closed }`: `exited()` tells the readiness loop whether it
// is still running, and `closed` settles when the process and its streams end.
export function startAgent(spec, env, secrets = [], spawnImpl = spawn) {
  const child = spawnImpl(spec.command, spec.args, {
    cwd: spec.cwd,
    env,
    stdio: ["pipe", "pipe", "pipe"],
    windowsHide: true,
  });
  let done = false;
  const closed = new Promise((resolvePromise) => child.on("close", resolvePromise));
  for (const stream of [child.stdout, child.stderr]) {
    const forwarder = makeRedactingForwarder(secrets);
    stream.setEncoding("utf8");
    stream.on("data", (chunk) => forwarder.push(chunk));
    stream.on("end", () => forwarder.flush());
  }
  child.on("error", () => (done = true));
  child.on("exit", () => (done = true));
  return { child, exited: () => done, closed };
}

// ---- the Cookbook certificate and its TLS listener -----------------------------------------

// The Cookbook's read-only TLS listener, checked as an agent would check it:
// HTTPS to the loopback, trusting only the certificate `--init-tls` created, and
// no service key. The certificate names host.docker.internal, localhost and
// 127.0.0.1; the probe verifies the name `localhost`, so a certificate that
// lost its DNS names fails here instead of in a client. A 403 proves the
// listener, the certificate and the key layer are live; 200 would mean the key
// layer fell out of the TLS gate.
export const COOKBOOK_TLS_SERVER_NAME = "localhost";
export const COOKBOOK_TLS_CHECK = {
  port: COOKBOOK_TLS_PORT,
  path: "/serve/models",
  expect: 403,
  ok: (status) => status === 403,
};

export function cookbookCaFile(stateDir) {
  return join(stateDir, "tls", "cert.pem");
}

// The pre-step: create `<state-dir>\tls\{cert.pem,key.pem}` and exit.
export function initTlsArgs(stateDir) {
  return ["--init-tls", "--cookbook-state-dir", stateDir];
}

export function cookbookTlsRequestOptions(caFile) {
  return {
    host: "127.0.0.1",
    servername: COOKBOOK_TLS_SERVER_NAME,
    port: COOKBOOK_TLS_PORT,
    path: COOKBOOK_TLS_CHECK.path,
    method: "GET",
    ca: readFileSync(caFile),
    rejectUnauthorized: true,
    timeout: 5000,
  };
}

// CA preflight, before anything is declared ready: the file must be a
// certificate that is valid now and names every address a client may use.
// Errors say what is wrong, never what the file holds.
export const COOKBOOK_CA_NAMES = ["DNS:host.docker.internal", "DNS:localhost", "IP Address:127.0.0.1"];

export function checkCookbookCa(pem, now = Date.now()) {
  let cert;
  try {
    cert = new X509Certificate(pem);
  } catch {
    throw new Error("Cookbook certificate is not a readable certificate");
  }
  if (Date.parse(cert.validFrom) > now || Date.parse(cert.validTo) <= now) {
    throw new Error("Cookbook certificate is not valid now");
  }
  const names = String(cert.subjectAltName ?? "").split(/,\s*/);
  for (const wanted of COOKBOOK_CA_NAMES) {
    if (!names.includes(wanted)) throw new Error(`Cookbook certificate does not name ${wanted.replace(/^[^:]*:/, "")}`);
  }
}

export function assertCookbookCa(caFile, now = Date.now()) {
  if (!existsSync(caFile)) throw new Error("nexus-core --init-tls did not create the Cookbook certificate");
  checkCookbookCa(readFileSync(caFile), now);
}

// `nexus-core --init-tls` prints nothing and exits 0, so this is not
// startBinary (which waits for `ready`). A non-zero exit or any stdout fails the
// start; the error carries the redacted tail only.
export function runInitTls(exePath, stateDir, options = {}) {
  const { env = minimalChildEnv(), secrets = [], spawnImpl = spawn } = options;
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawnImpl(exePath, initTlsArgs(stateDir), { stdio: ["ignore", "pipe", "pipe"], env });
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

// One HTTPS GET to the Cookbook TLS listener. Returns 0 when the connection,
// handshake (including the name check) or request fails.
export function tlsStatus(caFile, requestImpl = httpsRequest) {
  return new Promise((resolvePromise) => {
    let probe;
    try {
      probe = requestImpl(cookbookTlsRequestOptions(caFile), (response) => {
        response.resume();
        response.on("end", () => resolvePromise(response.statusCode ?? 0));
      });
    } catch {
      resolvePromise(0);
      return;
    }
    probe.on("timeout", () => probe.destroy());
    probe.on("error", () => resolvePromise(0));
    probe.end();
  });
}

// ---- probes -----------------------------------------------------------------------------------

function log(message) {
  process.stderr.write(`[start-rust-core] ${message}\n`);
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

function portOpen(port) {
  return new Promise((resolvePromise) => {
    const socket = net.createConnection({ host: "127.0.0.1", port, timeout: 2000 });
    socket.once("connect", () => {
      socket.destroy();
      resolvePromise(true);
    });
    socket.once("timeout", () => {
      socket.destroy();
      resolvePromise(false);
    });
    socket.once("error", () => resolvePromise(false));
  });
}

// `running` throws when a child has exited; it is called on every round.
export async function waitForChecks(checks, label, running = () => {}) {
  const started = Date.now();
  let nextProgress = started + PROGRESS_EVERY_MS;
  const pending = new Set(checks);
  const name = (c) => `${c.port}${c.path ?? ""}`;
  while (Date.now() - started < READY_BUDGET_MS) {
    running();
    for (const check of [...pending]) {
      const passed = check.tcp ? await portOpen(check.port) : check.ok(await get(check.port, check.path));
      if (passed) pending.delete(check);
    }
    if (!pending.size) return;
    if (Date.now() >= nextProgress) {
      log(`waiting ${Math.round((Date.now() - started) / 1000)} s for ${label}: ${[...pending].map(name).join(", ")}`);
      nextProgress += PROGRESS_EVERY_MS;
    }
    await new Promise((r) => setTimeout(r, 1000));
  }
  throw new Error(`not ready within ${READY_BUDGET_MS / 1000} s: ${[...pending].map(name).join(", ")} (${label})`);
}

export async function waitForCookbookTls(caFile, running = () => {}, probe = tlsStatus) {
  const started = Date.now();
  let nextProgress = started + PROGRESS_EVERY_MS;
  while (Date.now() - started < READY_BUDGET_MS) {
    running();
    if (COOKBOOK_TLS_CHECK.ok(await probe(caFile))) return;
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

// What can be missing before anything starts: the nexus-core binary and the
// agent's files. The agent is always this repository's (`AGENT_DIR`), whatever
// the env root is. Its own `.env` must not exist: dotenv would fill every key
// the starter leaves unset (model names, regions) from it. Returns what the
// start needs.
export function defaultPreflight(_envRoot, options = {}) {
  const { exists = existsSync, repo = REPO } = options;
  const coreExe = binaryPath("nexus-core");
  const missing = missingBinaries([coreExe], exists);
  if (missing.length) throw new Error(missing.map((p) => missingBinaryMessage(p)).join("\n"));
  const spec = agentSpawn(repo, null);
  if (!exists(spec.args[0]) || !exists(join(spec.cwd, "node_modules"))) {
    throw new Error(`the agent is not ready at ${spec.cwd} (index.js and node_modules must exist; run npm ci there first)`);
  }
  if (exists(join(spec.cwd, ".env"))) {
    throw new Error(`the agent folder holds a .env (${spec.cwd}); a replay must not read one: move it away`);
  }
  return { coreExe, spec };
}

const defaultDeps = {
  recordEnv,
  preflight: defaultPreflight,
  createModelStub,
  runInitTls,
  assertCookbookCa,
  startBinary,
  startAgent,
  waitForChecks,
  waitForCookbookTls,
  startProxy,
};

// ---- starting and stopping the stack ------------------------------------------------------

const activeStops = new Set();
const STOP_BOUND_MS = 5000;

// Whether `child` has ended: already, or within `bound` ms of `closed`
// settling. A child that never started counts as ended.
async function waitClosed(child, closed, bound) {
  if (!child || child.pid === undefined && child.exitCode !== undefined) return true;
  if (child.exitCode !== null && child.exitCode !== undefined) return true;
  if (child.signalCode) return true;
  if (!closed) return true;
  let timer;
  const result = await Promise.race([
    closed.then(() => true),
    new Promise((resolvePromise) => (timer = setTimeout(() => resolvePromise(false), bound))),
  ]);
  clearTimeout(timer);
  return result;
}

// Starts the whole replay stack and returns `{ localAppData, paths, root, stop }`
// once everything is ready (the proxy on 18005 included).
//
// Options:
//   root              record env root (default: the Stage 0 test root, NEXUS_TEST_ROOT)
//   localAppData      a profile folder the caller owns. It must pass
//                     `assertCallerProfile` (absolute, not the real profile, no
//                     stale vectors) and is NEVER deleted by `stop`. Without it
//                     the starter makes, and removes, its own run folder.
//   beforeCoreStart   async ({ localAppData, root, paths }) called after the
//                     fixed sessions are written and the Cookbook certificate
//                     is checked, before nexus-core starts. `SessionStore` reads
//                     its file only at start, so this is where extra sessions
//                     can be added to `paths.sessionsFile` (version 1 format).
//   realLocalAppData  the real profile to refuse (default: %LOCALAPPDATA%)
//   stopBoundMs       how long `stop` waits for each child to close (default 5000)
//   deps, log         test seams
// Any failure, including the hook's, stops everything started and removes the
// starter's own folder before the error (redacted) is thrown. `stop` is
// idempotent.
export async function startReplayStack(options = {}) {
  const {
    root = testRoot(),
    localAppData,
    realLocalAppData = process.env.LOCALAPPDATA,
    beforeCoreStart,
    log: say = log,
    stopBoundMs = STOP_BOUND_MS,
  } = options;
  const d = { ...defaultDeps, ...options.deps };
  let secrets = [];
  let ownedDir;
  let core;
  let coreExited = false;
  let coreClosed;
  let agent;
  let stub;
  let proxy;
  let stopPromise;

  // Kills the children, waits (bounded) for each to close, and only then
  // removes the starter's own folder, so no child still holds files in it. A
  // child that does not close in time is reported, never ignored, and the
  // folder is left in place. Resolves to whether everything stopped cleanly.
  const stop = () => {
    stopPromise ??= (async () => {
      activeStops.delete(stop);
      agent?.child.kill();
      core?.kill();
      proxy?.close();
      const closed = await Promise.all([
        waitClosed(agent?.child, agent?.closed, stopBoundMs),
        waitClosed(core, coreClosed, stopBoundMs),
      ]);
      await stub?.close().catch(() => {});
      const clean = closed.every(Boolean);
      if (clean) removeRunDir(ownedDir);
      else say("a child did not stop in time; its run folder is left in place");
      return clean;
    })();
    return stopPromise;
  };
  activeStops.add(stop);
  const running = () => {
    if (coreExited) throw new Error("nexus-core exited");
    if (agent?.exited()) throw new Error("the agent exited");
  };

  try {
    const values = d.recordEnv(root);
    assertReplayDb(values.MONGO_URI_RECORD);
    secrets = childSecrets(values);

    const callerProfile = localAppData === undefined ? undefined : assertCallerProfile(localAppData, realLocalAppData);
    const pre = d.preflight(root) ?? {};
    const coreExe = pre.coreExe ?? binaryPath("nexus-core");

    let profile = callerProfile;
    if (profile === undefined) {
      profile = freshRunDir();
      ownedDir = profile;
    }
    const paths = runPaths(profile);
    const spec = pre.spec ?? agentSpawn(REPO, paths);
    for (const dir of [paths.tmpDir, paths.uploadsDir, paths.cookbookStateDir]) mkdirSync(dir, { recursive: true });
    writeSessionsFile(paths, realLocalAppData, tmpdir(), { callerOwned: callerProfile !== undefined });
    say(`isolated profile ready: ${paths.profile}`);

    // The certificate must exist and be sound before nexus-core starts.
    await d.runInitTls(coreExe, paths.cookbookStateDir, { secrets });
    const caFile = cookbookCaFile(paths.cookbookStateDir);
    d.assertCookbookCa(caFile);
    say("Cookbook certificate ready");

    await beforeCoreStart?.({ localAppData: profile, root, paths });

    stub = await d.createModelStub({ port: OLLAMA_PORT });
    say(`model stub on ${OLLAMA_PORT}`);

    const started = d.startBinary("nexus-core", coreExe, coreArgs(root, paths), {
      env: coreChildEnv(values, paths),
      secrets,
    });
    core = started.child;
    coreClosed = new Promise((resolvePromise) => core.on("close", () => {
      coreExited = true;
      resolvePromise();
    }));
    await started.ready;
    say(
      `nexus-core auth on ${AUTH_PORT}, chat on ${CHAT_PORT}, cookbook on ${COOKBOOK_PORT}` +
        ` (TLS ${COOKBOOK_TLS_PORT}), vectors on ${VECTORS_PORT}, gateway on ${GATEWAY_PORT}`,
    );
    await d.waitForChecks(CORE_CHECKS, "nexus-core on its record ports", running);
    await d.waitForCookbookTls(caFile, running);
    say(`Cookbook TLS listener on ${COOKBOOK_TLS_PORT}: keyless ${COOKBOOK_TLS_CHECK.path} -> ${COOKBOOK_TLS_CHECK.expect}`);

    agent = d.startAgent(spec, agentEnv(values, paths), secrets);
    await d.waitForChecks(AGENT_CHECKS, `the agent on ${AGENT_PORT}`, running);
    say(`agent on ${AGENT_PORT}`);
    await d.waitForChecks(GATEWAY_CHECKS, `gateway on ${GATEWAY_PORT}`, running);

    proxy = await d.startProxy();
    return { localAppData: profile, paths, root, stop };
  } catch (error) {
    const clean = await stop();
    const note = clean ? "" : " (a child did not stop in time and its run folder was left in place)";
    throw new Error(redactSecrets(error?.message ?? String(error), secrets) + note);
  }
}

export async function main() {
  let stopping = false;
  const onSignal = async (signal, code) => {
    if (stopping) return;
    stopping = true;
    log(`${signal}: stopping the replay stack`);
    await Promise.all([...activeStops].map((stop) => stop()));
    process.exit(code);
  };
  // Manual runs only: Rust Anything's taskkill /F never reaches these handlers.
  process.on("SIGINT", () => void onSignal("SIGINT", 130));
  process.on("SIGTERM", () => void onSignal("SIGTERM", 143));
  try {
    await startReplayStack();
    console.log("ready");
  } catch (error) {
    log(`failed: ${error.message}`);
    process.exit(1);
  }
}

if (isMainScript(import.meta.url)) {
  await main();
}