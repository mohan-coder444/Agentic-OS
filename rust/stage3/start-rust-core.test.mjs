// Unit tests for the pure parts of start-rust-core.mjs (the `--build`
// command for `rust-anything app replay` in Stage 3): argument
// building, the record service list, readiness checks, binary lookup,
// and the replay database refusal. Importing the starter must not
// start anything.
import { test } from "node:test";
import assert from "node:assert/strict";
import { join } from "node:path";
import {
  AUTH_PORT,
  BINARY_PROFILE,
  CHAT_PORT,
  CORE_CHECKS,
  GATEWAY_CHECKS,
  GATEWAY_PORT,
  PROXY_PORT,
  RECORD_SERVICES,
  SERVICE_CHECKS,
  assertReplayDb,
  binaryPath,
  composeArgs,
  composeUpArgs,
  coreArgs,
  coreChildEnv,
  gatewayArgs,
  gatewayChildEnv,
  minimalChildEnv,
  missingBinaries,
  missingBinaryMessage,
  redactSecrets,
  startBinary,
} from "./start-rust-core.mjs";

const ROOT = join("C:", "synthetic-root");
const exe = (name) => (process.platform === "win32" ? `${name}.exe` : name);

test("the record stack starts only redis, chromadb, agent and cookbook", () => {
  assert.deepEqual(RECORD_SERVICES, ["redis", "chromadb", "agent", "cookbook"]);
  for (const banned of ["auth", "chat", "gateway"]) {
    assert.ok(!RECORD_SERVICES.includes(banned), `${banned} must not start`);
  }
  // compose up carries exactly that list, and no profile re-enables
  // the legacy Node services.
  assert.deepEqual(composeUpArgs(), ["up", "-d", "--build", ...RECORD_SERVICES]);
  const args = composeArgs(["ps"]);
  assert.deepEqual(args.slice(0, 7), [
    "compose",
    "-p",
    "nexus-record",
    "-f",
    "docker-compose.yml",
    "-f",
    "docker-compose.record.yml",
  ]);
  assert.ok(!args.includes("--profile"), "no legacy-gateway profile");
});

test("record ports: proxies and services keep their Stage 0/2 numbers", () => {
  assert.equal(AUTH_PORT, 18101);
  assert.equal(CHAT_PORT, 18102);
  assert.equal(GATEWAY_PORT, 18006);
  assert.equal(PROXY_PORT, 18005);
});

test("nexus-core arguments mirror the gateway flags and carry no secret", () => {
  const args = coreArgs(ROOT);
  assert.deepEqual(args, [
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
    "--replay",
  ]);
  const joined = args.join(" ");
  assert.ok(!joined.includes("MONGO"), "the Mongo URI is never a flag");
  assert.ok(!args.includes("--project-id"), "replay resolves the project id itself");
});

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
  // The gateway child needs no MONGO_URI at all, even when the
  // starter's own environment carries one.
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

  // nexus-core gets the minimal set plus exactly the record URI.
  const uri = "mongodb://user:TOPSECRET@db.example.invalid/nexus_rust_record";
  const env = coreChildEnv({ MONGO_URI_RECORD: uri }, base);
  assert.deepEqual(env, { ...minimalChildEnv(base), MONGO_URI: uri });

  // Keys absent from the base environment stay absent.
  assert.deepEqual(minimalChildEnv({ PATH: "P" }), { PATH: "P" });
});

test("gateway arguments point at the Rust core and the record containers", () => {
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

test("binaries are the debug build under CARGO_TARGET_DIR (default C:\\nexus-target\\stage3)", () => {
  assert.equal(BINARY_PROFILE, "debug");
  assert.equal(
    binaryPath("nexus-core", {}),
    join("C:\\nexus-target\\stage3", "debug", exe("nexus-core")),
  );
  assert.equal(
    binaryPath("nexus-gateway", { CARGO_TARGET_DIR: join("D:", "tgt") }),
    join("D:", "tgt", "debug", exe("nexus-gateway")),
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

test("readiness: containers first, then the core, then through the gateway", () => {
  assert.deepEqual(
    SERVICE_CHECKS.map((c) => `${c.port}${c.path}`),
    ["18103/api", "18104/api"],
  );
  assert.deepEqual(
    CORE_CHECKS.map((c) => `${c.port}${c.path}`),
    ["18101/api", "18102/api"],
  );
  assert.ok(GATEWAY_CHECKS.every((c) => c.port === GATEWAY_PORT));
  const paths = GATEWAY_CHECKS.map((c) => c.path);
  for (const path of ["/api", "/auth/api", "/chat/api", "/agent/api", "/cookbook/api"]) {
    assert.ok(paths.includes(path), `gateway check for ${path}`);
  }
  // No readiness check may target the production ports.
  for (const check of [...SERVICE_CHECKS, ...CORE_CHECKS, ...GATEWAY_CHECKS]) {
    assert.ok(![8001, 8002, 8003, 8004, 8005].includes(check.port), `${check.port} is a production port`);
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
        assert.ok(!error.message.includes("db.example.invalid"), error.message);
        return true;
      },
      `expected refusal for ${JSON.stringify(bad)}`,
    );
  }
});

// ---- child lifecycle and output redaction (fake children) -----------------------------

const SYNTHETIC_SECRET = "SYNTHETIC-SECRET-VALUE-1234";

function captureStderr() {
  const original = process.stderr.write.bind(process.stderr);
  const chunks = [];
  process.stderr.write = (chunk, ...rest) => {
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
    assert.ok(!text.includes("mongodb+srv://"), `SRV URI leaked: ${text}`);
    assert.ok(text.includes("[redacted]"), `expected redaction markers: ${text}`);
  }
});

test("redactSecrets replaces Mongo URIs and exact long secret values only", () => {
  assert.equal(
    redactSecrets("a mongodb+srv://u:TOPSECRET@h/db b mongodb://u:p@h2/db c", []),
    "a mongodb://[redacted] b mongodb://[redacted] c",
  );
  assert.equal(redactSecrets(`${SYNTHETIC_SECRET} and ${SYNTHETIC_SECRET}`, [SYNTHETIC_SECRET]), "[redacted] and [redacted]");
  // Shorter than 8 characters: not treated as a secret value.
  assert.equal(redactSecrets("x abc1234 y", ["abc1234"]), "x abc1234 y");
  assert.equal(redactSecrets("x abc12345 y", ["abc12345"]), "x [redacted] y");
  assert.equal(redactSecrets("nothing to hide", [undefined, null, "", SYNTHETIC_SECRET]), "nothing to hide");
});
