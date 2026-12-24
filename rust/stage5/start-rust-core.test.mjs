// Unit tests for the pure parts of the Stage 5 replay starter: the database
// guard, the seeded session file, the absence of containers, the agent's
// environment, the nexus-core arguments and the isolated run folder. Everything
// here is synthetic: no Docker, database, network, Ollama or real data. Importing
// the starter must not start anything.
import { test } from "node:test";
import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve, sep } from "node:path";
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
  assertCallerProfile,
  defaultPreflight,
  AGENT_DIR,
  startReplayStack,
  COOKBOOK_TLS_CHECK,
  assertCookbookCa,
  checkCookbookCa,
  cookbookCaFile,
  cookbookTlsRequestOptions,
  initTlsArgs,
  runInitTls,
  tlsStatus,
  waitForCookbookTls,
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
  const spec = agentSpawn(REPO_DIR, paths);
  assert.equal(spec.command, process.execPath);
  assert.deepEqual(spec.args, [join(REPO_DIR, "backend", "services", "agent", "index.js")]);
  assert.equal(spec.cwd, join(REPO_DIR, "backend", "services", "agent"));
  assert.equal(spec.cwd, AGENT_DIR);
});

// Regression: the env root (the original checkout, for .env files) is not the
// code root. The agent code and its node_modules always come from this
// repository (the Stage 5 checkout), in the preflight and in the start alike.
const ENV_ROOT = join("C:", "original-checkout");
const REPO_DIR = resolve(HERE, "..", "..");

test("agent code and dependencies come from this repository, never from the env root", async () => {
  const checked = [];
  const exists = (p) => (checked.push(resolve(p)), !p.endsWith(".env"));
  const pre = defaultPreflight(ENV_ROOT, { exists });
  assert.equal(pre.spec.cwd, join(REPO_DIR, "backend", "services", "agent"));
  assert.deepEqual(pre.spec.args, [join(REPO_DIR, "backend", "services", "agent", "index.js")]);
  assert.ok(checked.some((p) => p.endsWith(join("agent", "index.js"))));
  assert.ok(checked.some((p) => p.endsWith(join("agent", "node_modules"))));
  for (const p of checked.filter((p) => p.includes(`${sep}agent${sep}`) || p.endsWith(`${sep}agent`))) {
    assert.ok(!p.toLowerCase().startsWith(resolve(ENV_ROOT).toLowerCase()), `${p} is under the env root`);
  }

  // The start path (preflight returning nothing) uses the repository too, while
  // the env still comes from the env root.
  const events = [];
  let spec;
  let recordRoot;
  const deps = fakeDeps(events, {
    preflight: () => undefined,
    recordEnv: (r) => ((recordRoot = r), FAKE_VALUES),
    startAgent: (s) => {
      spec = s;
      return { child: { kill() {}, on() {} }, exited: () => false, closed: Promise.resolve() };
    },
  });
  const stack = await startReplayStack({ root: ENV_ROOT, ...quiet, deps });
  try {
    assert.equal(recordRoot, ENV_ROOT, "secrets and env files still come from the env root");
    assert.equal(spec.cwd, join(REPO_DIR, "backend", "services", "agent"));
    assert.equal(events.lastCore.args[events.lastCore.args.indexOf("--root-env") + 1], join(ENV_ROOT, ".env"));
  } finally {
    await stack.stop();
  }
});

test("the agent folder must hold no .env: dotenv would fill unset keys from it", () => {
  assert.doesNotThrow(() => defaultPreflight(ENV_ROOT, { exists: (p) => !p.endsWith(".env") }));
  assert.throws(() => defaultPreflight(ENV_ROOT, { exists: () => true }), /\.env/);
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

// ---- the programmatic interface (Task 10 coordination) ---------------------------------

const FAKE_VALUES = { MONGO_URI_RECORD: RECORD_URI, NEXUS_SERVICE_KEY: SERVICE_KEY };

function fakeDeps(events, overrides = {}) {
  // A child whose `close` fires after kill, as a real one does (never, when `hang`).
  const child = (name, hang = false) => {
    const handlers = {};
    return {
      kill: () => {
        events.push(`${name} killed`);
        if (!hang) setImmediate(() => handlers.close?.());
      },
      on: (event, fn) => (handlers[event] = fn),
      exitCode: null,
      pid: 1,
    };
  };
  return {
    recordEnv: () => FAKE_VALUES,
    preflight: () => events.push("preflight"),
    runInitTls: async (exe, dir) => events.push("init-tls"),
    assertCookbookCa: () => events.push("ca checked"),
    waitForCookbookTls: async () => events.push("tls probed"),
    createModelStub: async () => ({ close: async () => events.push("stub closed") }),
    startBinary: (label, exe, args, options) => {
      events.push("core started");
      events.lastCore = { args, env: options.env };
      const c = child("core", overrides.hangCore);
      return { child: c, ready: Promise.resolve(c) };
    },
    startAgent: () => {
      events.push("agent started");
      const c = child("agent");
      return { child: c, exited: () => false, closed: new Promise((resolvePromise) => c.on("close", resolvePromise)) };
    },
    waitForChecks: async (checks, label) => events.push(`wait ${label.split(" ")[0]}`),
    startProxy: async () => ({ close: () => events.push("proxy closed") }),
    ...overrides,
  };
}


const quiet = { log: () => {} };

test("beforeCoreStart runs after the fixed sessions are written and before nexus-core starts", async () => {
  const events = [];
  const seen = {};
  const stack = await startReplayStack({
    root: ROOT,
    ...quiet,
    deps: fakeDeps(events),
    beforeCoreStart: async ({ localAppData, root, paths }) => {
      events.push("hook");
      seen.localAppData = localAppData;
      seen.root = root;
      seen.paths = paths;
      seen.sessions = JSON.parse(readFileSync(paths.sessionsFile, "utf8"));
      seen.core = events.includes("core started");
    },
  });
  try {
    assert.equal(seen.core, false);
    assert.ok(events.indexOf("hook") < events.indexOf("core started"));
    assert.ok(events.indexOf("core started") < events.indexOf("agent started"));
    assert.equal(seen.root, ROOT, "root is the record env root");
    assert.equal(seen.localAppData, stack.localAppData);
    assert.equal(seen.paths.profile, stack.localAppData);
    assert.deepEqual(Object.keys(seen.sessions.entries).sort(), sessionCommands().map((c) => c[1]).sort());
    // The core is told to read the very file the hook saw, and sees that profile.
    assert.equal(events.lastCore.args[events.lastCore.args.indexOf("--sessions-file") + 1], seen.paths.sessionsFile);
    assert.equal(events.lastCore.env.LOCALAPPDATA, stack.localAppData);
  } finally {
    await stack.stop();
  }
});

test("stop ends every child once, removes its own run folder and is safe to repeat", async () => {
  const events = [];
  const stack = await startReplayStack({ root: ROOT, ...quiet, deps: fakeDeps(events) });
  assert.ok(existsSync(stack.localAppData) && stack.localAppData.includes(RUN_DIR_PREFIX));
  await stack.stop();
  await stack.stop();
  for (const name of ["agent killed", "core killed", "proxy closed", "stub closed"]) {
    assert.equal(events.filter((e) => e === name).length, 1, name);
  }
  assert.equal(existsSync(stack.localAppData), false);
});

test("a caller-supplied profile is used, written to, and never deleted", async () => {
  const caller = mkdtempSync(join(tmpdir(), "caller-profile-"));
  const events = [];
  try {
    const stack = await startReplayStack({ root: ROOT, ...quiet, localAppData: caller, deps: fakeDeps(events) });
    assert.equal(stack.localAppData, resolve(caller));
    assert.ok(existsSync(runPaths(caller).sessionsFile));
    await stack.stop();
    assert.ok(existsSync(caller), "the caller's folder survives stop");
    assert.ok(existsSync(runPaths(caller).sessionsFile), "its files are left in place");
    assert.ok(events.includes("core killed"));
  } finally {
    rmSync(caller, { recursive: true, force: true });
  }
});

test("a profile that could be the real one is refused before anything starts", async () => {
  const lad = mkdtempSync(join(tmpdir(), "synthetic-lad-"));
  try {
    mkdirSync(join(lad, "Nexus AI", "Sessions"), { recursive: true });
    const refused = [
      lad,
      join(lad, "Nexus AI"),
      join(lad, "Nexus AI", "Sessions"),
      dirname(lad),
      parseRoot(lad),
      "relative-profile",
      "",
    ];
    for (const dir of refused) {
      assert.throws(() => assertCallerProfile(dir, lad), /isolated/, JSON.stringify(dir));
      const events = [];
      await assert.rejects(
        startReplayStack({
          root: ROOT,
          ...quiet,
          localAppData: dir,
          realLocalAppData: lad,
          deps: fakeDeps(events),
          beforeCoreStart: async () => events.push("hook"),
        }),
        /isolated/,
      );
      assert.deepEqual(events.filter((e) => e !== "preflight"), [], `nothing starts for ${JSON.stringify(dir)}`);
    }
    // A sibling of the real folder is fine; stale vectors are not.
    const sibling = mkdtempSync(join(tmpdir(), "sibling-profile-"));
    try {
      assert.equal(assertCallerProfile(sibling, lad), resolve(sibling));
      const vectors = runPaths(sibling).vectorsDir;
      mkdirSync(vectors, { recursive: true });
      assert.equal(assertCallerProfile(sibling, lad), resolve(sibling), "an empty vector dir is fine");
      writeFileSync(join(vectors, "cortex_docs.json"), "{}");
      assert.throws(() => assertCallerProfile(sibling, lad), /isolated/);
    } finally {
      rmSync(sibling, { recursive: true, force: true });
    }
  } finally {
    rmSync(lad, { recursive: true, force: true });
  }
});

function parseRoot(path) {
  return resolve(path).split(/[\\/]/)[0] + "\\";
}

test("a failing hook stops the start, leaves no run folder, and its message is redacted", async () => {
  const events = [];
  let folder;
  await assert.rejects(
    startReplayStack({
      root: ROOT,
      ...quiet,
      deps: fakeDeps(events),
      beforeCoreStart: async ({ localAppData }) => {
        folder = localAppData;
        throw new Error(`could not seed ${RECORD_URI} with ${SERVICE_KEY}`);
      },
    }),
    (error) => {
      assert.ok(!error.message.includes("SYNTHETICPASSWORD") && !error.message.includes(SERVICE_KEY));
      assert.match(error.message, /could not seed/);
      return true;
    },
  );
  assert.ok(!events.includes("core started") && !events.includes("agent started"));
  assert.equal(existsSync(folder), false, "our own folder is removed");
});

test("a failed child start stops what already started", async () => {
  const events = [];
  const deps = fakeDeps(events, {
    waitForChecks: async (checks, label) => {
      if (label.startsWith("the")) throw new Error("not ready");
    },
  });
  await assert.rejects(startReplayStack({ root: ROOT, ...quiet, deps }), /not ready/);
  for (const name of ["agent killed", "core killed", "stub closed"]) assert.ok(events.includes(name), name);
});

// ---- the Cookbook certificate and TLS probe -------------------------------------------------

// Public, self-signed, synthetic certificates (their keys were discarded).
// FULL names host.docker.internal, localhost and 127.0.0.1; ONLY_LOCALHOST names localhost.
const FULL_CERT = `-----BEGIN CERTIFICATE-----
MIIDVTCCAj2gAwIBAgIUKMDT/WyzhmP69plxQZyK2PiaFFQwDQYJKoZIhvcNAQEL
BQAwHzEdMBsGA1UEAwwUbmV4dXMtc3ludGhldGljLXRlc3QwIBcNMjYxMjI0MTQy
NjU5WhgPMjEyNjExMzAxNDI2NTlaMB8xHTAbBgNVBAMMFG5leHVzLXN5bnRoZXRp
Yy10ZXN0MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAqUtoCXVo1RQa
UDGjfB5MnuaVuBnccJ8MzcxWX5J+2x2tM59+gRswLAn94dJuUIBgqXCBnSQBpkR9
puZ0zp6gKBOWJCOAe92C9NGWLzl4mqqQUziZ1qMTsmF6q9HoVU3S5QjbsR775IBu
XK6Ev19dG+s60KWkpcpLs7+nNpXTrI8kDsPfdOYpRtBlkKVYxMWe79XG8sSarvHL
Y1kcXSWGNyJMNE4Iz9LVpq+IAlvIOdbVfwyMMUC1HEUr/S0hewWMKA8opl61nIe/
vdtwBGf0im5bfu0yFpVfygJChHJeHi39JGKzZyTe+XtrMejD+2HQg4ak+6CYnH0z
vU2edJkSNQIDAQABo4GGMIGDMB0GA1UdDgQWBBRpddO+Ycz8rq9oPEwdsBODieT3
ajAfBgNVHSMEGDAWgBRpddO+Ycz8rq9oPEwdsBODieT3ajAPBgNVHRMBAf8EBTAD
AQH/MDAGA1UdEQQpMCeCFGhvc3QuZG9ja2VyLmludGVybmFsgglsb2NhbGhvc3SH
BH8AAAEwDQYJKoZIhvcNAQELBQADggEBABQzbd9KkHGXzLjdObCxhUSWTPlrQBHK
rtMJsOsGYKrhquhYHZ7B7H8rV5RZtb4tGBGeBIfcSd9w0yCSqt95x2ajxlTV/9dW
Y+oPDG5Z5WjzxHG4G++nIzUSQBC6JnldpPMLsLnzyjGQLV+hws/M7Z/zc0y0xrVr
yS5REbXhUWgqjMB9POa7x2xCxqWq7/E1gZYcMejaozwQfLy2D9Wo4KRFvDoYIw1K
CUg1AW4PSLiLOMeFIjPCFnJO4iY+LgHSy4hgchVIzdAYMBYwxL6pjb/qKm73HUrg
/AzrBtixYsicya+B2c0UXcVPBHU7w4U2WwVIoGJuF4vrZBa062zCi9E=
-----END CERTIFICATE-----
`;
const ONLY_LOCALHOST_CERT = `-----BEGIN CERTIFICATE-----
MIIDNzCCAh+gAwIBAgIUOWmp6N+cYRIX2W14nK0gO5NOiGUwDQYJKoZIhvcNAQEL
BQAwHzEdMBsGA1UEAwwUbmV4dXMtc3ludGhldGljLXRlc3QwIBcNMjYxMjI0MTQy
NzAwWhgPMjEyNjExMzAxNDI3MDBaMB8xHTAbBgNVBAMMFG5leHVzLXN5bnRoZXRp
Yy10ZXN0MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA1vgYn+Egojtb
wST101x+rlUT/mvw1PomYbLamwEzhgcNy3owya6YcxtTtbRGmNLdq+go5yn8l74d
g7N+WUDkDxn/rK1kg3BFxRQ2j/0hm7Kt+xc3pzR6MAWCovgIScliPHcdilA9IMxf
KDP2hwJTBG9Z/1HdxdSC48nur2iZ9v9YE9VIMtWiywC92aUJrDHXRHpnT6+Ez3cN
qEFQ0KAkC7qW/dVbf6+x6qDM9yy6cXUFowAc/HUSw6Bzobk7LFwN4QLXP9OImieN
FgHSipKIk137XN0XI6XH89Pq0lcVzhoMoMQ9xi1TlOkTXzH3yR7SuDRig3zZdngg
65SIrnLWaQIDAQABo2kwZzAdBgNVHQ4EFgQUTqyXTvhcD+IKCyYFzxqxqnaYS/sw
HwYDVR0jBBgwFoAUTqyXTvhcD+IKCyYFzxqxqnaYS/swDwYDVR0TAQH/BAUwAwEB
/zAUBgNVHREEDTALgglsb2NhbGhvc3QwDQYJKoZIhvcNAQELBQADggEBAIFobCXc
qtw7nSsALNtvaxLN+gUKUpT2gDNactD/4gfzQ24PCwmTbJnUPv87SYP2OYtysMWE
cFn65JC9e8csvM+eZkW4k/0wiWYsko8fD3AzuQVlEVFlcmZ/QNfAppLOQbfLPP7d
ns6H9AIc88CikFFF8vsfrHoi/4H73acrCFVvWLGYnRfVA9Dj70sjDXtyaUyG5/q6
9WcWdkeHaqNXgJZPwUOFOHz+DtU2ya5OpLvKwgO867Lp98vNixcl0C3Hmp9XzS5C
O+xVLIAClfdlIMazLgPFGgx4pwV4s2JUK6ldkd1dmnKczj3Q2ozBUFVJhRyk8qnA
zSlQ9IRO+YlBw4M=
-----END CERTIFICATE-----
`;

test("tls_init_runs_before_core_and_the_ca_is_checked: --init-tls then a certificate check, then the hook", async () => {
  const events = [];
  const stack = await startReplayStack({
    root: ROOT,
    ...quiet,
    deps: fakeDeps(events),
    beforeCoreStart: async () => events.push("hook"),
  });
  try {
    const order = ["init-tls", "ca checked", "hook", "core started", "tls probed", "agent started"];
    assert.deepEqual(events.filter((e) => order.includes(e)), order);
  } finally {
    await stack.stop();
  }
});

test("a bad certificate stops the start before the hook and before nexus-core", async () => {
  const events = [];
  const deps = fakeDeps(events, {
    assertCookbookCa: () => {
      throw new Error("Cookbook certificate does not name localhost");
    },
  });
  await assert.rejects(
    startReplayStack({ root: ROOT, ...quiet, deps, beforeCoreStart: async () => events.push("hook") }),
    /does not name localhost/,
  );
  assert.ok(!events.includes("hook") && !events.includes("core started"));
});

test("the TLS probe never gets ready when the listener is wrong", async () => {
  const events = [];
  const deps = fakeDeps(events, {
    waitForCookbookTls: async () => {
      throw new Error("not ready within 150 s: 18106/serve/models over TLS");
    },
  });
  await assert.rejects(startReplayStack({ root: ROOT, ...quiet, deps }), /over TLS/);
  assert.ok(!events.includes("agent started"), "the agent is not started before the TLS check");
  assert.ok(events.includes("core killed"));
});

test("the certificate check needs a valid certificate that names localhost, host.docker.internal and 127.0.0.1", () => {
  assert.doesNotThrow(() => checkCookbookCa(FULL_CERT));
  assert.throws(() => checkCookbookCa(ONLY_LOCALHOST_CERT), /does not name host\.docker\.internal/);
  assert.throws(() => checkCookbookCa("-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n"), /not a readable/);
  assert.throws(() => checkCookbookCa(""), /not a readable/);
  assert.throws(() => checkCookbookCa(FULL_CERT, Date.parse("2200-01-01")), /not valid now/);
  assert.throws(() => checkCookbookCa(FULL_CERT, Date.parse("2000-01-01")), /not valid now/);

  const dir = mkdtempSync(join(tmpdir(), "tls-ca-check-"));
  try {
    const file = join(dir, "cert.pem");
    assert.throws(() => assertCookbookCa(file), /did not create/);
    writeFileSync(file, FULL_CERT);
    assert.doesNotThrow(() => assertCookbookCa(file));
    assert.equal(cookbookCaFile(dir), join(dir, "tls", "cert.pem"));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the TLS probe trusts only the generated CA, verifies the name localhost, and sends no key", async () => {
  const dir = mkdtempSync(join(tmpdir(), "tls-probe-"));
  try {
    const ca = join(dir, "cert.pem");
    writeFileSync(ca, FULL_CERT);
    const options = cookbookTlsRequestOptions(ca);
    assert.equal(options.host, "127.0.0.1");
    assert.equal(options.servername, "localhost");
    assert.equal(options.port, 18106);
    assert.equal(options.path, "/serve/models");
    assert.equal(options.rejectUnauthorized, true);
    assert.equal(options.ca.toString(), FULL_CERT);
    assert.equal(options.headers, undefined, "no service key header");

    assert.equal(COOKBOOK_TLS_CHECK.expect, 403);
    assert.equal(COOKBOOK_TLS_CHECK.ok(403), true);
    for (const wrong of [0, 200, 401, 404, 500]) assert.equal(COOKBOOK_TLS_CHECK.ok(wrong), false, `${wrong}`);

    // A fake HTTPS request: status passes through; an error or a throw is 0.
    const fake = (status) => (opts, onResponse) => {
      const handlers = {};
      return {
        on: (name, fn) => (handlers[name] = fn),
        destroy() {},
        end() {
          if (status === "error") return handlers.error?.(new Error("handshake"));
          onResponse({ statusCode: status, resume() {}, on: (n, fn) => n === "end" && fn() });
        },
      };
    };
    assert.equal(await tlsStatus(ca, fake(403)), 403);
    assert.equal(await tlsStatus(ca, fake(200)), 200);
    assert.equal(await tlsStatus(ca, fake("error")), 0);
    assert.equal(await tlsStatus(ca, () => { throw new Error("x"); }), 0);
    // Ready only on the keyless 403.
    await waitForCookbookTls(ca, () => {}, async () => 403);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the --init-tls pre-step carries only the state dir and fails on output or a bad exit", async () => {
  assert.deepEqual(initTlsArgs("S"), ["--init-tls", "--cookbook-state-dir", "S"]);
  for (const banned of ["--port", "--replay", "MONGO"]) assert.ok(!initTlsArgs("S").join(" ").includes(banned));

  const fakeSpawn = ({ code, out = "", err = "" }) => () => {
    const handlers = {};
    const stream = (text) => ({ setEncoding() {}, on: (n, fn) => n === "data" && text && fn(text) });
    const child = { stdout: stream(out), stderr: stream(err), on: (n, fn) => (handlers[n] = fn) };
    setImmediate(() => handlers.close?.(code));
    return child;
  };
  await runInitTls("x", "S", { spawnImpl: fakeSpawn({ code: 0 }) });
  await assert.rejects(runInitTls("x", "S", { spawnImpl: fakeSpawn({ code: 2, err: `bad ${SERVICE_KEY}` }), secrets: [SERVICE_KEY] }), (error) => {
    assert.match(error.message, /exited with 2/);
    assert.ok(!error.message.includes(SERVICE_KEY));
    return true;
  });
  await assert.rejects(runInitTls("x", "S", { spawnImpl: fakeSpawn({ code: 0, out: "x" }) }), /must print nothing/);
});

// ---- teardown ---------------------------------------------------------------------------------

test("stop waits for every child to close before the run folder is removed", async () => {
  const events = [];
  const state = {};
  const deps = fakeDeps(events, {
    startBinary: (label, exe, args) => {
      events.push("core started");
      const handlers = {};
      const sessions = args[args.indexOf("--sessions-file") + 1];
      const child = {
        pid: 1,
        exitCode: null,
        on: (event, fn) => (handlers[event] = fn),
        // Closes 25 ms after kill; the folder must still exist at that moment.
        kill: () =>
          setTimeout(() => {
            state.folderAtClose = existsSync(sessions);
            handlers.close?.();
          }, 25),
      };
      return { child, ready: Promise.resolve(child) };
    },
  });
  const stack = await startReplayStack({ root: ROOT, ...quiet, deps });
  assert.equal(await stack.stop(), true);
  assert.equal(state.folderAtClose, true, "the folder was removed before the core closed");
  assert.equal(existsSync(stack.localAppData), false, "and is removed after");
});

test("a child that does not close leaves the run folder in place and is reported", async () => {
  const lines = [];
  const stack = await startReplayStack({
    root: ROOT,
    log: (m) => lines.push(m),
    stopBoundMs: 30,
    deps: fakeDeps([], { hangCore: true }),
  });
  assert.equal(await stack.stop(), false);
  assert.ok(existsSync(stack.localAppData), "kept while a child may still hold files");
  assert.ok(lines.some((l) => /did not stop in time/.test(l)));
  rmSync(stack.localAppData, { recursive: true, force: true });
});

test("a failed start with a child that will not close says so in the error", async () => {
  let folder;
  const deps = fakeDeps([], {
    hangCore: true,
    waitForChecks: async (checks, label) => {
      if (label.startsWith("the")) throw new Error("agent not ready");
    },
  });
  await assert.rejects(
    startReplayStack({
      root: ROOT,
      ...quiet,
      stopBoundMs: 30,
      deps,
      beforeCoreStart: async ({ localAppData }) => (folder = localAppData),
    }),
    /agent not ready.*did not stop in time/,
  );
  assert.ok(existsSync(folder));
  rmSync(folder, { recursive: true, force: true });
});
test("the starter seeds no database: the per-suite db-reset wrapper does", () => {
  const code = SOURCE.replace(/^\s*\/\/.*$/gm, "");
  assert.ok(!/seed-record-db|mongoose|loadMongoose|MongoClient/i.test(code));
});
