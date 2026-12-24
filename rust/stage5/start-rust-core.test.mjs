// Unit tests for the pure parts of the Stage 5 replay starter: the database
// guard, the seeded session file, the absence of containers, the agent's
// environment, the nexus-core arguments and the isolated run folder. Everything
// here is synthetic: no Docker, database, network, Ollama or real data. Importing
// the starter must not start anything.
import { test } from "node:test";
import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import * as starter from "./start-rust-core.mjs";
import { sessionCommands, EXPIRES_AT } from "../stage0/sessions.mjs";

const {
  AGENT_PORT,
  AUTH_PORT,
  CHAT_PORT,
  COOKBOOK_PORT,
  COOKBOOK_TLS_PORT,
  CONTAINER_SERVICES,
  CORE_CHECKS,
  GATEWAY_CHECKS,
  GATEWAY_PORT,
  OLLAMA_PORT,
  PROXY_PORT,
  RUN_DIR_PREFIX,
  VECTORS_PORT,
  agentEnv,
  agentSpawn,
  assertReplayDb,
  binaryPath,
  coreArgs,
  coreChildEnv,
  freshRunDir,
  makeRedactingForwarder,
  missingBinaries,
  redactSecrets,
  removeRunDir,
  runPaths,
  sessionsFileContent,
  writeSessionsFile,
} = starter;

const HERE = dirname(fileURLToPath(import.meta.url));
const SOURCE = readFileSync(join(HERE, "start-rust-core.mjs"), "utf8");
const PRODUCTION_PORTS = [8001, 8002, 8003, 8004, 8005, 8006, 8007];
const RECORD_URI = "mongodb://user:SYNTHETICPASSWORD@db.example.invalid/nexus_rust_record?retryWrites=true";
const SERVICE_KEY = "synthetic-service-key-value";
const ROOT = join("C:", "synthetic-root");
const exe = (name) => (process.platform === "win32" ? `${name}.exe` : name);

function withRunDir(fn) {
  const dir = freshRunDir();
  try {
    return fn(dir, runPaths(dir));
  } finally {
    removeRunDir(dir);
  }
}

// ---- the database guard ---------------------------------------------------------------

test("refuses_other_database_names: only nexus_rust_record is accepted, and no error carries the URI", () => {
  assert.doesNotThrow(() => assertReplayDb(RECORD_URI));
  const others = [
    "mongodb://user:SYNTHETICPASSWORD@db.example.invalid/nexus",
    "mongodb://user:SYNTHETICPASSWORD@db.example.invalid/admin",
    "mongodb://user:SYNTHETICPASSWORD@db.example.invalid/nexus_rust_record_x",
    "mongodb://user:SYNTHETICPASSWORD@db.example.invalid/",
    "mongodb://user:SYNTHETICPASSWORD@db.example.invalid",
    "mongodb+srv://user:SYNTHETICPASSWORD@cluster.example.invalid/production",
    "not-a-uri-SYNTHETICPASSWORD",
  ];
  for (const uri of others) {
    assert.throws(
      () => assertReplayDb(uri),
      (error) => {
        assert.match(error.message, /nexus_rust_record/);
        assert.ok(!error.message.includes("SYNTHETICPASSWORD"), "the error must not carry the URI");
        return true;
      },
      uri.replace("SYNTHETICPASSWORD", "x"),
    );
  }
});

test("the guard also holds where the URI is used: the agent and core environments refuse another database", () => {
  const other = "mongodb://user:SYNTHETICPASSWORD@db.example.invalid/nexus";
  const paths = runPaths(join("C:", "Temp", `${RUN_DIR_PREFIX}1`));
  assert.throws(() => agentEnv({ MONGO_URI_RECORD: other, NEXUS_SERVICE_KEY: SERVICE_KEY }, paths), /nexus_rust_record/);
  assert.throws(() => coreChildEnv({ MONGO_URI_RECORD: other }, paths, {}), /nexus_rust_record/);
});

// ---- sessions in a file, never Redis ---------------------------------------------------

test("writes_sessions_file_not_redis: the fixed sessions land in SessionStore's version 1 file", () => {
  withRunDir((dir, paths) => {
    writeSessionsFile(paths);
    const file = JSON.parse(readFileSync(paths.sessionsFile, "utf8"));
    assert.equal(file.version, 1);
    const commands = sessionCommands();
    assert.equal(commands.length, 3);
    assert.deepEqual(Object.keys(file.entries).sort(), commands.map((c) => c[1]).sort());
    for (const [verb, key, value] of commands) {
      assert.equal(verb, "SET");
      assert.match(key, /^session:rec-session-/);
      const entry = file.entries[key];
      assert.equal(entry.value, value, "the value is the same string Redis held");
      assert.deepEqual(Object.keys(entry).sort(), ["expires_at", "value"]);
      assert.ok(Number.isInteger(entry.expires_at) && entry.expires_at > Date.now() / 1000);
      assert.equal(entry.expires_at, EXPIRES_AT);
      assert.deepEqual(Object.keys(JSON.parse(entry.value)).sort(), ["createdAt", "userId"]);
    }
    assert.ok(paths.sessionsFile.startsWith(dir), "the file lives in the run's own profile");
    assert.ok(paths.sessionsFile.endsWith(join("Nexus AI", "Sessions", "sessions.json")));
    assert.ok(!existsSync(`${paths.sessionsFile}.tmp`), "the write is atomic and leaves no temp file");
  });

  assert.ok(!/redisCommands|\bioredis\b|"--redis"|REDIS_PORT/.test(SOURCE), "the starter has no Redis client or flag");
  assert.ok(!("redisCommands" in starter) && !("REDIS_PORT" in starter));
  assert.ok(!coreArgs(ROOT, runPaths(join("C:", "Temp", `${RUN_DIR_PREFIX}1`))).includes("--redis"));
});

test("the sessions file is written only into an isolated run folder", () => {
  const fake = runPaths(join("C:", "Temp", "not-a-run-dir"));
  assert.throws(() => writeSessionsFile(fake), /isolated/);
  assert.equal(sessionsFileContent().version, 1);

  // The real profile folder is refused even when the name looks right.
  const lad = join(tmpdir(), "synthetic-local-app-data");
  const real = runPaths(join(lad, "Nexus AI", `${RUN_DIR_PREFIX}1`));
  assert.throws(() => writeSessionsFile(real, lad), /isolated/);
  assert.equal(existsSync(real.sessionsFile), false);
});

// ---- no containers ------------------------------------------------------------------------

test("starts_no_containers_except_attendance: the starter runs no container at all", () => {
  // The attendance cases are not part of this starter's stack; no compose
  // service (redis, chromadb, agent, cookbook, gateway, auth, chat) is started.
  assert.deepEqual(CONTAINER_SERVICES, []);
  for (const name of ["composeArgs", "composeUpArgs", "composeCommand", "RECORD_SERVICES", "SERVICE_CHECKS"]) {
    assert.ok(!(name in starter), `${name} must not exist`);
  }
  assert.ok(!/spawn\(\s*["']docker["']/.test(SOURCE), "docker is never spawned");
  assert.ok(!/compose-status|docker-compose/.test(SOURCE), "no compose file or status helper is used");
});

// ---- the native agent ---------------------------------------------------------------------

test("agent_env_has_no_redis_or_chroma: loopback replay URLs, blank paid keys, no container leftovers", () => {
  const paths = runPaths(join("C:", "Temp", `${RUN_DIR_PREFIX}1`));
  const env = agentEnv({ MONGO_URI_RECORD: RECORD_URI, NEXUS_SERVICE_KEY: SERVICE_KEY }, paths, {
    SystemRoot: "C:\\Windows",
    REDIS_URL: "redis://:x@redis:6379",
    CHROMA_URL: "http://chromadb:8000",
    PATH: "C:\\must-not-pass",
    GROQ_API_KEY: "must-not-pass",
  });

  // Whatever the agent's .env file holds under these names is blanked; the
  // value never names Redis or ChromaDB.
  for (const key of Object.keys(env)) {
    if (/redis|chroma/i.test(key)) assert.equal(env[key], "", `${key} must be blank`);
  }
  for (const [key, value] of Object.entries(env)) {
    if (key === "MONGO_URI") continue;
    assert.ok(!/redis|chroma/i.test(value), `${key} must not name Redis or ChromaDB`);
  }
  assert.equal(env.NODE_EXTRA_CA_CERTS ?? "", "", "no container CA mount");

  assert.equal(env.PORT, String(AGENT_PORT));
  assert.equal(env.HOST, "127.0.0.1");
  assert.equal(env.CHAT_SERVICE_URL, `http://127.0.0.1:${CHAT_PORT}`);
  assert.equal(env.COOKBOOK_SERVICE_URL, `http://127.0.0.1:${COOKBOOK_PORT}`);
  assert.equal(env.VECTOR_SERVICE_URL, `http://127.0.0.1:${VECTORS_PORT}`);
  assert.equal(env.LOCAL_LLM_URL, `http://127.0.0.1:${OLLAMA_PORT}/v1`);
  assert.equal(env.OLLAMA_EMBED_URL, `http://127.0.0.1:${OLLAMA_PORT}/v1`);
  assert.equal(env.AGENT_UPLOAD_DIR, paths.uploadsDir);
  assert.equal(env.TEMP, paths.tmpDir);
  assert.equal(env.TMP, paths.tmpDir);
  assert.equal(env.NEXUS_AGENT_DESKTOP, "1");
  assert.equal(env.NEXUS_SERVICE_KEY, SERVICE_KEY);
  assert.equal(env.MONGO_URI, RECORD_URI);
  assert.equal(env.SystemRoot, "C:\\Windows");

  // Paid and cloud keys are blank so the agent answers 503 MODEL_UNAVAILABLE
  // exactly as the recording did; dotenv does not override a set (blank) value.
  for (const key of [
    "AWS_BEARER_TOKEN_BEDROCK",
    "OPENROUTER_API_KEY",
    "OPENCODE_ZEN_API_KEY",
    "MISTRAL_API_KEY",
    "GROQ_API_KEY",
    "TAVILY_API_KEY",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "HF_TOKEN",
  ]) {
    assert.equal(env[key], "", `${key} must be blank`);
  }
  assert.ok(!("PATH" in env), "the starter's PATH is not passed on");

  // Replay ports only.
  for (const value of Object.values(env)) {
    for (const port of PRODUCTION_PORTS) {
      assert.ok(!new RegExp(`:${port}(/|$)`).test(value), `production port ${port} in an agent value`);
    }
  }
});

test("the agent starts from the repository's own agent folder with this node", () => {
  const paths = runPaths(join("C:", "Temp", `${RUN_DIR_PREFIX}1`));
  const spec = agentSpawn(ROOT, paths);
  assert.equal(spec.command, process.execPath);
  assert.deepEqual(spec.args, [join(ROOT, "backend", "services", "agent", "index.js")]);
  assert.equal(spec.cwd, join(ROOT, "backend", "services", "agent"));
});

// ---- nexus-core -------------------------------------------------------------------------

test("nexus-core takes the replay ports, the run's own files and no Redis or secret", () => {
  const paths = runPaths(join("C:", "Temp", `${RUN_DIR_PREFIX}1`));
  const profile = join(HERE, "..", "stage4", "profiles", "case-103.json");
  assert.ok(existsSync(resolve(profile)), "the pinned hardware profile exists");
  const args = coreArgs(ROOT, paths, { hardwareProfile: profile });
  assert.deepEqual(args, [
    "--port-auth", "18101",
    "--port-chat", "18102",
    "--root-env", join(ROOT, ".env"),
    "--gateway-env", join(ROOT, "backend", "gateway", ".env"),
    "--gateway-port", "18006",
    "--sessions-file", paths.sessionsFile,
    "--vectors-port", "18107",
    "--vectors-dir", paths.vectorsDir,
    "--port-cookbook", "18104",
    "--port-cookbook-tls", "18106",
    "--cookbook-state-dir", paths.cookbookStateDir,
    "--ollama-port", "18434",
    "--hardware-profile", profile,
    "--replay",
  ]);
  const text = args.join(" ");
  assert.ok(!text.includes("MONGO") && !text.includes("redis"), "no secret and no Redis flag");

  assert.deepEqual(
    [AUTH_PORT, CHAT_PORT, AGENT_PORT, COOKBOOK_PORT, COOKBOOK_TLS_PORT, VECTORS_PORT, GATEWAY_PORT, PROXY_PORT, OLLAMA_PORT],
    [18101, 18102, 18103, 18104, 18106, 18107, 18006, 18005, 18434],
  );
  for (const check of [...CORE_CHECKS, ...GATEWAY_CHECKS]) {
    assert.ok(!PRODUCTION_PORTS.includes(check.port), `${check.port} is a production port`);
  }
  for (const port of PRODUCTION_PORTS) {
    assert.ok(!new RegExp(`(^|[\\s/:])${port}([\\s/:]|$)`).test(text), `production port ${port} in the arguments`);
  }
});

test("the core child gets a minimal environment, the record URI and the run's profile as LOCALAPPDATA", () => {
  const paths = runPaths(join("C:", "Temp", `${RUN_DIR_PREFIX}1`));
  const base = {
    PATH: "P",
    SystemRoot: "C:\\Windows",
    TEMP: "T",
    LOCALAPPDATA: "C:\\Users\\real\\AppData\\Local",
    MONGO_URI: "mongodb://starter-env-must-not-leak/other",
    NEXUS_SERVICE_KEY: "starter-key",
  };
  const env = coreChildEnv({ MONGO_URI_RECORD: RECORD_URI }, paths, base);
  assert.deepEqual(env, {
    PATH: "P",
    SystemRoot: "C:\\Windows",
    TEMP: "T",
    MONGO_URI: RECORD_URI,
    LOCALAPPDATA: paths.profile,
  });
});

test("binaries: only nexus-core is needed, as the debug build under CARGO_TARGET_DIR", () => {
  assert.equal(binaryPath("nexus-core", {}), join("C:\\nexus-target\\stage3", "debug", exe("nexus-core")));
  assert.equal(binaryPath("nexus-core", { CARGO_TARGET_DIR: "D:\\t" }), join("D:\\t", "debug", exe("nexus-core")));
  const wanted = [binaryPath("nexus-core", {})];
  assert.deepEqual(missingBinaries(wanted, () => false), wanted);
  assert.deepEqual(missingBinaries(wanted, () => true), []);
  assert.ok(!/nexus-gateway/.test(SOURCE.replace(/^\s*\/\/.*$/gm, "")), "the gateway runs inside nexus-core");
});

// ---- the isolated run folder --------------------------------------------------------------

test("the run folder is fresh, holds every run-local path, and is removed only when it is ours", () => {
  const dir = freshRunDir();
  try {
    assert.ok(dir.startsWith(tmpdir()) && dir.includes(RUN_DIR_PREFIX));
    const paths = runPaths(dir);
    for (const key of ["sessionsFile", "vectorsDir", "uploadsDir", "tmpDir", "cookbookStateDir"]) {
      assert.ok(paths[key].startsWith(dir), `${key} lies inside the run folder`);
    }
    assert.equal(existsSync(paths.vectorsDir), false, "vectors start empty and are not created by the starter");
  } finally {
    assert.equal(removeRunDir(dir), true);
  }
  assert.equal(existsSync(dir), false);

  const outsider = mkdtempSync(join(tmpdir(), "unrelated-"));
  mkdirSync(join(outsider, "keep"));
  try {
    assert.equal(removeRunDir(outsider), false, "a folder without the prefix is left alone");
    assert.equal(removeRunDir(tmpdir()), false);
    assert.equal(removeRunDir(""), false);
    assert.equal(removeRunDir(undefined), false);
    assert.ok(existsSync(join(outsider, "keep")));
  } finally {
    rmSync(outsider, { recursive: true, force: true });
  }
});

// ---- redaction ----------------------------------------------------------------------------

test("child output is redacted before it is forwarded", () => {
  const written = [];
  const forwarder = makeRedactingForwarder([RECORD_URI, SERVICE_KEY], (text) => written.push(text));
  forwarder.push(`connecting to ${RECORD_URI} with ${SERVICE_KEY.slice(0, 10)}`);
  forwarder.push(`${SERVICE_KEY.slice(10)}\nsecond line\n`);
  forwarder.flush();
  const out = written.join("");
  assert.ok(!out.includes("SYNTHETICPASSWORD") && !out.includes(SERVICE_KEY));
  assert.ok(out.includes("second line"));
  assert.equal(redactSecrets(`k=${SERVICE_KEY}`, [SERVICE_KEY]), "k=[redacted]");
});
