// Unit tests for the pure parts of the Stage 4 replay starter: argument
// building, the record service list, the Cookbook ports, the agent's TLS
// environment, the Compose file set, readiness order, child environments,
// output redaction, and the `--init-tls` pre-step. Importing the starter must
// not start anything.
import { test } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { EventEmitter } from "node:events";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { PassThrough } from "node:stream";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import {
  AGENT_PORT,
  AUTH_PORT,
  BINARY_PROFILE,
  CHAT_PORT,
  COOKBOOK_PORT,
  COOKBOOK_TLS_CHECK,
  COOKBOOK_TLS_COMPOSE,
  COOKBOOK_TLS_PORT,
  CORE_CHECKS,
  GATEWAY_CHECKS,
  GATEWAY_PORT,
  OLLAMA_PORT,
  PROXY_PORT,
  RECORD_SERVICES,
  SERVICE_CHECKS,
  STATE_DIR_PREFIX,
  assertReplayDb,
  binaryPath,
  childSecrets,
  composeArgs,
  composeCommand,
  composeUpArgs,
  cookbookCaFile,
  cookbookTlsRequestOptions,
  coreArgs,
  coreChildEnv,
  gatewayArgs,
  gatewayChildEnv,
  hardwareProfilePath,
  initTlsArgs,
  makeRedactingForwarder,
  minimalChildEnv,
  missingBinaries,
  missingBinaryMessage,
  redactSecrets,
  removeStateDir,
  runInitTls,
  startBinary,
} from "./start-rust-core.mjs";
import {
  FIRST_CASE,
  LAST_CASE,
  checkCookbookReport,
  decodeReport,
} from "./compare-cookbook.mjs";

const ROOT = join("C:", "synthetic-root");
const STATE = join("C:", "Temp", "nexus-cookbook-state", "run-1");
const REPO = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const exe = (name) => (process.platform === "win32" ? `${name}.exe` : name);
const PRODUCTION_PORTS = [8001, 8002, 8003, 8004, 8005, 8006];

// ---- the stack and its ports --------------------------------------------------------

test("record_services_exclude_cookbook: the Cookbook container stays off", () => {
  assert.deepEqual(RECORD_SERVICES, ["redis", "chromadb", "agent"]);
  for (const banned of ["cookbook", "auth", "chat", "gateway"]) {
    assert.ok(!RECORD_SERVICES.includes(banned), `${banned} must not start`);
  }
  assert.deepEqual(composeUpArgs(), ["up", "-d", "--build", ...RECORD_SERVICES]);
});

test("cookbook_ports_are_record_only: the Cookbook is served by nexus-core on 18104 and 18106", () => {
  assert.equal(COOKBOOK_PORT, 18104);
  assert.equal(COOKBOOK_TLS_PORT, 18106);
  assert.equal(AUTH_PORT, 18101);
  assert.equal(CHAT_PORT, 18102);
  assert.equal(AGENT_PORT, 18103);
  assert.equal(GATEWAY_PORT, 18006);
  assert.equal(PROXY_PORT, 18005);
  assert.equal(OLLAMA_PORT, 18434);

  // No listener and no argument may name a production port.
  for (const check of [...SERVICE_CHECKS, ...CORE_CHECKS, ...GATEWAY_CHECKS]) {
    assert.ok(!PRODUCTION_PORTS.includes(check.port), `${check.port} is a production port`);
  }
  const argumentsText = [...coreArgs(ROOT, STATE), ...gatewayArgs(ROOT)].join(" ");
  for (const port of PRODUCTION_PORTS) {
    const named = new RegExp(`(^|[\\s/:])${port}([\\s/:]|$)`);
    assert.ok(!named.test(argumentsText), `production port ${port} appears in the arguments`);
  }
});

test("readiness: agent, then nexus-core with the Cookbook, then through the gateway", () => {
  // The Cookbook container check is gone: Rust owns 18104 now.
  assert.deepEqual(
    SERVICE_CHECKS.map((c) => `${c.port}${c.path}`),
    ["18103/api"],
  );
  assert.deepEqual(
    CORE_CHECKS.map((c) => `${c.port}${c.path}`),
    ["18101/api", "18102/api", "18104/api"],
  );
  assert.ok(GATEWAY_CHECKS.every((c) => c.port === GATEWAY_PORT));
  const paths = GATEWAY_CHECKS.map((c) => c.path);
  for (const path of ["/api", "/auth/api", "/chat/api", "/agent/api", "/cookbook/api"]) {
    assert.ok(paths.includes(path), `gateway check for ${path}`);
  }
});

test("the TLS listener check trusts the generated CA and expects the key layer's 403", () => {
  const dir = mkdtempSync(join(tmpdir(), "nexus-tls-check-"));
  try {
    const ca = join(dir, "cert.pem");
    writeFileSync(ca, "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n");
    const options = cookbookTlsRequestOptions(ca);
    assert.equal(options.host, "127.0.0.1");
    assert.equal(options.port, COOKBOOK_TLS_PORT);
    assert.equal(options.port, 18106);
    assert.equal(options.path, "/serve/models");
    assert.equal(options.rejectUnauthorized, true);
    assert.equal(options.ca.toString(), readFileSync(ca).toString());

    // No service key is sent, so only the key layer's 403 proves the
    // listener, the certificate and the gate are all live.
    assert.equal(COOKBOOK_TLS_CHECK.expect, 403);
    assert.equal(COOKBOOK_TLS_CHECK.ok(403), true);
    for (const wrong of [0, 200, 401, 404, 500]) {
      assert.equal(COOKBOOK_TLS_CHECK.ok(wrong), false, `status ${wrong} must not pass`);
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

// ---- arguments and binaries ------------------------------------------------------------

test("nexus-core takes the Cookbook quartet, the pinned profile and no secret", () => {
  const profile = hardwareProfilePath();
  assert.ok(profile.endsWith(join("rust", "stage4", "profiles", "case-103.json")), profile);
  assert.ok(existsSync(profile), `the pinned profile exists: ${profile}`);
  assert.deepEqual(coreArgs(ROOT, STATE), [
    "--port-auth",
    "18101",
    "--port-chat",
    "18102",
    "--root-env",
    join(ROOT, ".env"),
    "--gateway-env",
    join(ROOT, "backend", "gateway", ".env"),
    "--redis",
    "127.0.0.1:16379",
    "--port-cookbook",
    "18104",
    "--port-cookbook-tls",
    "18106",
    "--cookbook-state-dir",
    STATE,
    "--ollama-port",
    "18434",
    "--hardware-profile",
    profile,
    "--replay",
  ]);
  const joined = coreArgs(ROOT, STATE).join(" ");
  assert.ok(!joined.includes("MONGO"), "the Mongo URI is never a flag");
  assert.ok(!joined.includes("--project-id"), "replay resolves the project id itself");
});

test("the TLS pre-step runs before Compose and names the CA file to mount", () => {
  assert.deepEqual(initTlsArgs(STATE), ["--init-tls", "--cookbook-state-dir", STATE]);
  assert.equal(cookbookCaFile(STATE), join(STATE, "tls", "cert.pem"));
  // The pre-step carries no ports and no secrets: it only makes the pair.
  const text = initTlsArgs(STATE).join(" ");
  for (const banned of ["--port", "--replay", "MONGO"]) {
    assert.ok(!text.includes(banned), `init-tls args must not carry ${banned}`);
  }
});

test("gateway arguments still point at the Rust core and the record containers", () => {
  assert.deepEqual(gatewayArgs(ROOT), [
    "--port",
    "18006",
    "--env-file",
    join(ROOT, "backend", "gateway", ".env"),
    "--root-env",
    join(ROOT, ".env"),
    "--redis",
    "127.0.0.1:16379",
    "--auth",
    "http://127.0.0.1:18101",
    "--chat",
    "http://127.0.0.1:18102",
    "--agent",
    "http://127.0.0.1:18103",
    "--cookbook",
    "http://127.0.0.1:18104",
  ]);
});

test("compose runs the base, record and agent TLS files under the isolated project", () => {
  const args = composeArgs(["ps"]);
  assert.deepEqual(args.slice(0, 10), [
    "compose",
    "-p",
    "nexus-record",
    "-f",
    "docker-compose.yml",
    "-f",
    "docker-compose.record.yml",
    "-f",
    COOKBOOK_TLS_COMPOSE,
    "ps",
  ]);
  assert.equal(COOKBOOK_TLS_COMPOSE, "docker-compose.record-cookbook-tls.yml");
  assert.ok(!args.includes("--profile"), "no legacy-gateway profile");
});

test("agent_uses_tls_url_and_extra_ca: the agent's block points at 18106 and mounts the CA", () => {
  const text = readFileSync(join(REPO, COOKBOOK_TLS_COMPOSE), "utf8");
  assert.match(text, /^\s{2}agent:\s*$/m, "the file overrides the agent service");
  assert.ok(
    text.includes("COOKBOOK_SERVICE_URL=https://host.docker.internal:18106"),
    "the agent talks to the Rust TLS listener",
  );
  assert.ok(
    text.includes("NODE_EXTRA_CA_CERTS=/run/nexus/cookbook-ca.pem"),
    "Node trusts exactly the mounted certificate",
  );
  assert.match(
    text,
    /\$\{NEXUS_COOKBOOK_CA_FILE:\?[^}]+\}:\/run\/nexus\/cookbook-ca\.pem:ro/,
    "cert.pem is mounted read-only at the CA target",
  );
  // !override would drop NEXUS_SERVICE_KEY, REDIS_URL and CHROMA_URL from the
  // base environment, so the file must not use it.
  assert.ok(!text.includes("!override"), "no !override in the agent TLS file");
  assert.ok(!text.includes("8001") && !text.includes("8004") && !text.includes("8006"), "record ports only");
});

test("binaries are the debug build under CARGO_TARGET_DIR (default C:\\nexus-target\\stage3)", () => {
  assert.equal(BINARY_PROFILE, "debug");
  assert.equal(
    binaryPath("nexus-core", {}),
    join("C:\\nexus-target\\stage3", "debug", exe("nexus-core")),
  );
});

test("missing binaries are reported with the build command, never built here", () => {
  const wanted = [binaryPath("nexus-core", {}), binaryPath("nexus-gateway", {})];
  assert.deepEqual(missingBinaries(wanted, () => false), wanted);
  assert.deepEqual(missingBinaries(wanted, (p) => p === wanted[0]), [wanted[1]]);
  assert.deepEqual(missingBinaries(wanted, () => true), []);
  const message = missingBinaryMessage(wanted[0]);
  assert.ok(message.includes(wanted[0]));
  assert.ok(message.includes("cargo build"), "tells the owner how to build");
  assert.ok(message.includes("CARGO_TARGET_DIR"));
});

// ---- child environments and the replay database guard ----------------------------------

test("children get a minimal environment, never the starter's wholesale", () => {
  const base = {
    PATH: "C:\\Windows",
    SystemRoot: "C:\\Windows",
    windir: "C:\\Windows",
    TEMP: "C:\\Temp",
    TMP: "C:\\Temp",
    PATHEXT: ".EXE",
    KEEP: "1",
    MONGO_URI: "mongodb://starter-env-must-not-leak/other",
    NEXUS_SERVICE_KEY: "starter-secret",
    JWT_SECRET: "starter-secret",
  };
  const gatewayEnv = gatewayChildEnv(base);
  assert.deepEqual(gatewayEnv, {
    PATH: "C:\\Windows",
    SystemRoot: "C:\\Windows",
    windir: "C:\\Windows",
    TEMP: "C:\\Temp",
    TMP: "C:\\Temp",
    PATHEXT: ".EXE",
  });
  assert.ok(!("MONGO_URI" in gatewayEnv), "gateway child must not see MONGO_URI");

  const uri = "mongodb://user:TOPSECRET@db.example.invalid/nexus_rust_record";
  const env = coreChildEnv({ MONGO_URI_RECORD: uri }, base);
  assert.deepEqual(env, { ...minimalChildEnv(base), MONGO_URI: uri });
  assert.deepEqual(minimalChildEnv({ PATH: "P" }), { PATH: "P" });
});

test("the production child secret list matches exactly what each child is entrusted with", () => {
  const values = {
    MONGO_URI_RECORD: "mongodb://user:TOPSECRET@db.example.invalid/nexus_rust_record",
    REDIS_PASSWORD: "redis-synthetic-value",
    NEXUS_SERVICE_KEY: "key-synthetic-value",
  };
  const list = childSecrets(values);
  assert.deepEqual(list, [values.MONGO_URI_RECORD, values.REDIS_PASSWORD, values.NEXUS_SERVICE_KEY]);

  const base = {
    PATH: "P",
    MONGO_URI: "mongodb://starter-env/other",
    REDIS_PASSWORD: "starter-redis",
    NEXUS_SERVICE_KEY: "starter-key",
  };
  const coreEnv = coreChildEnv(values, base);
  assert.equal(coreEnv.MONGO_URI, values.MONGO_URI_RECORD);
  assert.ok(!Object.values(coreEnv).includes(values.REDIS_PASSWORD));
  assert.ok(!Object.values(coreEnv).includes(values.NEXUS_SERVICE_KEY));
  const gatewayEnv = gatewayChildEnv(base);
  for (const secret of list) {
    assert.ok(!Object.values(gatewayEnv).includes(secret), "the gateway env carries no secret");
  }
});

test("the replay database guard refuses everything but nexus_rust_record", () => {
  assert.doesNotThrow(() =>
    assertReplayDb("mongodb://user:TOPSECRET@db.example.invalid/nexus_rust_record?retryWrites=true"),
  );
  for (const bad of [
    "mongodb://user:TOPSECRET@db.example.invalid/test",
    "mongodb://db.example.invalid",
    "mongodb://db.example.invalid/",
    "not-a-mongo-uri",
    "",
  ]) {
    assert.throws(
      () => assertReplayDb(bad),
      (error) => {
        assert.ok(error.message.includes("nexus_rust_record"), error.message);
        assert.ok(!error.message.includes("TOPSECRET"), "the URI must never be printed");
        return true;
      },
      `expected refusal for ${JSON.stringify(bad)}`,
    );
  }
});

// ---- redaction and child lifecycle (fake children) --------------------------------------

const SYNTHETIC_SECRET = "SYNTHETIC-SECRET-VALUE-1234";

function captureStderr() {
  const original = process.stderr.write.bind(process.stderr);
  const chunks = [];
  process.stderr.write = (chunk) => {
    chunks.push(String(chunk));
    return true;
  };
  return {
    text: () => chunks.join(""),
    restore: () => {
      process.stderr.write = original;
    },
  };
}

async function waitForExit(child, budgetMs = 3000) {
  const started = Date.now();
  while (Date.now() - started < budgetMs) {
    if (child.exitCode !== null || child.signalCode !== null) return true;
    await new Promise((r) => setTimeout(r, 25));
  }
  return child.exitCode !== null || child.signalCode !== null;
}

test("redactSecrets replaces Mongo URIs and exact long secret values only", () => {
  assert.equal(
    redactSecrets("a mongodb+srv://u:TOPSECRET@h/db b mongodb://u:p@h2/db c", []),
    "a mongodb://[redacted] b mongodb://[redacted] c",
  );
  assert.equal(
    redactSecrets(`${SYNTHETIC_SECRET} and ${SYNTHETIC_SECRET}`, [SYNTHETIC_SECRET]),
    "[redacted] and [redacted]",
  );
  assert.equal(redactSecrets("x abc1234 y", ["abc1234"]), "x abc1234 y");
  assert.equal(redactSecrets("x abc12345 y", ["abc12345"]), "x [redacted] y");
});

test("forwarded stderr and error tails carry neither Mongo URIs nor secret values", async () => {
  const script =
    `process.stderr.write("boom mongodb+srv://user:TOPSECRET@h.invalid/nexus_rust_record?x=1 " +` +
    ` "${SYNTHETIC_SECRET}" + " mongodb://u:p2@h2.invalid/other\\n");` +
    `process.exit(3);`;
  const captured = captureStderr();
  let error;
  try {
    const { ready } = startBinary("fake-leaky", process.execPath, ["-e", script], {
      timeoutMs: 5000,
      secrets: [SYNTHETIC_SECRET],
    });
    await assert.rejects(ready, (e) => {
      error = e;
      return true;
    });
  } finally {
    captured.restore();
  }
  for (const text of [captured.text(), error.message]) {
    assert.ok(!text.includes("TOPSECRET"), `password leaked: ${text}`);
    assert.ok(!text.includes(SYNTHETIC_SECRET), `secret value leaked: ${text}`);
    assert.ok(!text.includes("h.invalid"), `URI host leaked: ${text}`);
    assert.ok(text.includes("[redacted]"), `expected redaction markers: ${text}`);
  }
});

test("a child that never prints ready is killed when the ready wait times out", async () => {
  const { child, ready } = startBinary(
    "fake-silent",
    process.execPath,
    ["-e", "setInterval(() => {}, 1000);"],
    { timeoutMs: 300 },
  );
  await assert.rejects(ready, /fake-silent did not print ready/);
  assert.ok(await waitForExit(child), "the timed-out child must be killed, not left running");
});

test("compose output is forwarded redacted on both streams, never raw", async () => {
  const secret = SYNTHETIC_SECRET;
  const uri = "mongodb+srv://user:TOPSECRET@h1.invalid,h2.invalid/db";
  const script =
    `process.stdout.write("out " + ${JSON.stringify(uri)} + " " + ${JSON.stringify(secret)} + "\\n");` +
    `process.stderr.write("err " + ${JSON.stringify(secret)} + " plain\\n");` +
    `process.exit(2);`;
  const fakeSpawn = (_cmd, _args, opts) => spawn(process.execPath, ["-e", script], opts);
  const captured = captureStderr();
  let error;
  try {
    await assert.rejects(
      composeCommand(["up", "-d", "--build"], { env: {}, secrets: [secret, uri], spawnImpl: fakeSpawn }),
      (e) => {
        error = e;
        return true;
      },
    );
  } finally {
    captured.restore();
  }
  assert.match(error.message, /docker compose up exited with 2/);
  const forwarded = captured.text();
  for (const text of [forwarded, error.message]) {
    assert.ok(!text.includes("TOPSECRET"), `password leaked: ${text.slice(0, 200)}`);
    assert.ok(!text.includes(secret), `secret leaked: ${text.slice(0, 200)}`);
    assert.ok(!text.includes("h1.invalid"), `host leaked: ${text.slice(0, 200)}`);
  }
  assert.ok(forwarded.includes("[redacted]"), "expected redaction markers");
  assert.ok(forwarded.includes("plain"), "benign compose diagnostics must still be forwarded");
});

// ---- complete lines are not mangled ------------------------------------------------------

test("completed lines are forwarded intact (no partial-needle stripping on full lines)", () => {
  const canary = "stub-for-late-final-write";
  const forwarded = [];
  const forwarder = makeRedactingForwarder([canary], (text) => forwarded.push(text));
  forwarder.push("progress\n");
  forwarder.push(`value ${canary} end\n`);
  forwarder.flush();
  assert.equal(forwarded.join(""), "progress\nvalue [redacted] end\n");
});

test("startBinary settles on close: a secret split across exit and the final data event is redacted whole", async () => {
  const canary = "stub-for-late-final-write";
  const child = new EventEmitter();
  child.stdout = new PassThrough();
  child.stderr = new PassThrough();
  child.kill = () => true;
  const captured = captureStderr();
  let error;
  const tick = () => new Promise((r) => setImmediate(r));
  try {
    const { ready } = startBinary("fake-stub", "fake-exe", [], {
      timeoutMs: 5000,
      secrets: [canary],
      spawnImpl: () => child,
    });
    child.stderr.write(canary.slice(0, 10));
    await tick();
    child.emit("exit", 3);
    child.stderr.end(canary.slice(10) + "\n");
    child.stdout.end();
    await tick();
    child.emit("close", 3);
    await assert.rejects(ready, (e) => {
      error = e;
      return true;
    });
    await tick();
  } finally {
    captured.restore();
  }
  assert.match(error.message, /fake-stub exited with 3 before ready/);
  assert.ok(!captured.text().includes(canary), "the forwarded output must not carry the secret");
  assert.ok(!error.message.includes(canary), "the error must not carry the secret");
  assert.ok(captured.text().includes("[redacted]"), "expected the completed line forwarded redacted");
});

test("init_tls_failure_error_is_redacted", async () => {
  const serviceKey = "SERVICE-KEY-SYNTHETIC-0123456789";
  const uri = "mongodb+srv://user:TOPSECRET@h.invalid/nexus_rust_record";
  const child = new EventEmitter();
  child.stdout = new PassThrough();
  child.stderr = new PassThrough();
  child.kill = () => true;
  const promise = runInitTls("fake-nexus-core", join("C:", "state"), {
    secrets: [serviceKey, uri],
    spawnImpl: () => child,
  });
  child.stderr.write(`cannot write: key=${serviceKey} uri=${uri}\n`);
  await new Promise((r) => setImmediate(r));
  child.emit("exit", 2);
  child.stderr.end();
  child.stdout.end();
  child.emit("close", 2);
  const error = await promise.then(
    () => {
      throw new Error("a failing --init-tls must reject");
    },
    (rejection) => rejection,
  );
  assert.match(error.message, /exited with 2/);
  for (const secret of ["TOPSECRET", serviceKey, "h.invalid"]) {
    assert.ok(!error.message.includes(secret), `${secret} leaked: ${error.message}`);
  }
  assert.ok(error.message.includes("[redacted]"), error.message);
});

test("state_dir_is_removed_on_exit_and_failure", () => {
  const base = mkdtempSync(join(tmpdir(), "nexus-state-test-"));
  try {
    // The root this run made, with the key inside, is removed on a clean
    // stop or a failed start.
    const runRoot = join(base, `${STATE_DIR_PREFIX}run1`);
    mkdirSync(join(runRoot, "tls"), { recursive: true });
    writeFileSync(join(runRoot, "tls", "cert.pem"), "cert");
    writeFileSync(join(runRoot, "tls", "key.pem"), "key");
    assert.equal(removeStateDir(runRoot, base), true);
    assert.equal(existsSync(runRoot), false);

    // Anything that is not ours survives: a non-prefixed name, a path
    // outside the temp base, and the base itself.
    const keep = join(base, "keep-me");
    mkdirSync(keep);
    writeFileSync(join(keep, "cert.pem"), "cert");
    assert.equal(removeStateDir(keep, base), false);
    assert.ok(existsSync(keep), "a non-prefixed directory must survive");

    const outside = mkdtempSync(join(tmpdir(), `${STATE_DIR_PREFIX}outside-`));
    try {
      assert.equal(removeStateDir(outside, base), false);
      assert.ok(existsSync(outside), "a directory outside the temp base must survive");
    } finally {
      removeStateDir(outside);
    }

    assert.equal(removeStateDir(base, base), false);
    assert.ok(existsSync(base), "the temp base itself must survive");
  } finally {
    rmSync(base, { recursive: true, force: true });
  }
});

// ---- compare-cookbook.mjs ------------------------------------------------------------

function cleanReport(overrides = {}) {
  return { passed: 98, total: 98, failures: [], ...overrides };
}

test("compare-cookbook accepts a complete run with no failure", () => {
  assert.equal(FIRST_CASE, 100);
  assert.equal(LAST_CASE, 124);
  assert.deepEqual(checkCookbookReport(cleanReport()), []);
  // Another case failing is not this gate's business.
  assert.deepEqual(
    checkCookbookReport(
      cleanReport({ passed: 97, failures: [{ case: "042-chat-builds", problems: [] }] }),
    ),
    [],
  );
});

test("compare-cookbook fails when any of 100-124 failed, and names case 103", () => {
  const report = cleanReport({
    passed: 97,
    failures: [
      {
        case: "103-cookbook-models",
        problems: [{ field: "body", detail: "+ {\"system\":{}}" }],
      },
    ],
  });
  const problems = checkCookbookReport(report);
  assert.ok(problems.length > 0);
  assert.ok(problems.some((p) => p.includes("103-cookbook-models")), problems.join("\n"));
  assert.ok(
    problems.some((p) => p.includes("no shape-only exception")),
    "Stage 4 must refuse the old case-103 shape exception",
  );

  // A failing 124 counts too.
  const late = cleanReport({ passed: 97, failures: [{ case: "124-cookbook-unknown" }] });
  assert.ok(checkCookbookReport(late).some((p) => p.includes("124-cookbook-unknown")));
});

test("compare-cookbook refuses every shape-only exception flag", () => {
  const exceptionCarrier = cleanReport({
    passed: 97,
    failures: [{ case: "042-chat-builds" }],
    exceptions: [{ case: "103-cookbook-models", kind: "shape-only" }],
  });
  assert.ok(checkCookbookReport(exceptionCarrier).some((p) => p.includes("exceptions")));

  const flaggedFailure = cleanReport({
    passed: 97,
    failures: [{ case: "103-cookbook-models", shape_only: true, problems: [] }],
  });
  const problems = checkCookbookReport(flaggedFailure);
  assert.ok(problems.some((p) => p.includes("shape_only")), problems.join("\n"));
  assert.ok(problems.some((p) => p.includes("103-cookbook-models")), problems.join("\n"));

  const topLevelFlag = cleanReport({ shape_only: ["103-cookbook-models"] });
  assert.ok(checkCookbookReport(topLevelFlag).some((p) => p.includes("shape_only")));
});

test("compare-cookbook rejects a non-numeric skip, an empty case list, and tolerates an empty exception list", () => {
  const stringSkipped = cleanReport({ skipped: "1" });
  assert.ok(
    checkCookbookReport(stringSkipped).some((p) => p.includes("skipped is not a number")),
    "a string skip count is not a count",
  );

  const emptyCases = cleanReport({ cases: [] });
  assert.ok(
    checkCookbookReport(emptyCases).some((p) => p.includes("cases list is empty")),
    "an empty case list proves nothing ran",
  );

  // An empty exception list authorises nothing, so it must not fail the
  // gate; a non-empty one must.
  assert.deepEqual(checkCookbookReport(cleanReport({ exceptions: [] })), []);
  const nonEmpty = cleanReport({
    exceptions: [{ case: "103-cookbook-models", kind: "shape-only" }],
  });
  assert.ok(checkCookbookReport(nonEmpty).some((p) => p.includes("exceptions")));
});

test("compare-cookbook refuses an inconsistent or incomplete report", () => {
  const missingTotals = { failures: [] };
  assert.ok(checkCookbookReport(missingTotals).length > 0);

  const inconsistent = cleanReport({ passed: 97, failures: [] });
  assert.ok(checkCookbookReport(inconsistent).some((p) => p.includes("total - passed")));

  const shortRun = cleanReport({ passed: 25, total: 25 });
  assert.ok(checkCookbookReport(shortRun).some((p) => p.includes("98")));

  const skipped = cleanReport({ skipped: 1 });
  assert.ok(checkCookbookReport(skipped).some((p) => p.includes("skipped")));

  // When the report lists every case, the 25 Cookbook cases must all be there.
  const listed = cleanReport({
    cases: [{ case: "100-cookbook-api" }, { case: "101-cookbook-system-signed-out" }],
  });
  assert.ok(checkCookbookReport(listed).some((p) => p.includes("110-*")));
});

test("compare-cookbook reads the report as UTF-8, UTF-8 with a BOM, or UTF-16", () => {
  const json = JSON.stringify(cleanReport());
  const utf8Bom = Buffer.concat([Buffer.from([0xef, 0xbb, 0xbf]), Buffer.from(json, "utf8")]);
  const utf16Le = Buffer.concat([Buffer.from([0xff, 0xfe]), Buffer.from(json, "utf16le")]);
  const utf16BeBody = Buffer.from(json, "utf16le").swap16();
  const utf16Be = Buffer.concat([Buffer.from([0xfe, 0xff]), utf16BeBody]);
  for (const [label, bytes] of [
    ["UTF-8", Buffer.from(json, "utf8")],
    ["UTF-8 BOM", utf8Bom],
    ["UTF-16 LE", utf16Le],
    ["UTF-16 BE", utf16Be],
  ]) {
    assert.deepEqual(checkCookbookReport(JSON.parse(decodeReport(bytes))), [], label);
  }
});
