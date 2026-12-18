// Unit tests for the pure parts of start-rust-core.mjs (the `--build`
// command for `rust-anything app replay` in Stage 3): argument
// building, the record service list, readiness checks, binary lookup,
// and the replay database refusal. Importing the starter must not
// start anything.
import { test } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";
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
  childSecrets,
  composeArgs,
  composeCommand,
  composeUpArgs,
  coreArgs,
  coreChildEnv,
  gatewayArgs,
  gatewayChildEnv,
  makeRedactingForwarder,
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

test("redactSecrets removes a whole multi-host URI token and encoded secret forms", () => {
  // The token runs to the next whitespace: commas and quotes inside
  // it (multi-host lists, passwords with those characters) go too.
  assert.equal(
    redactSecrets('x mongodb://h1:27017,h2:27017/db?y=1 y', []),
    "x mongodb://[redacted] y",
  );
  assert.equal(
    redactSecrets("x mongodb+srv://u:p@h1,h2/db y", []),
    "x mongodb://[redacted] y",
  );
  // The URL-encoded form of a secret value is redacted as well.
  const secret = "SYNTHETIC SECRET/with+specials=1234";
  assert.equal(redactSecrets(`leak ${encodeURIComponent(secret)} end`, [secret]), "leak [redacted] end");
  assert.equal(redactSecrets(`leak ${secret} end`, [secret]), "leak [redacted] end");
});

test("a secret and a multi-host URI split across stderr chunks never reach the forwarded output", async () => {
  const secret = SYNTHETIC_SECRET;
  const url =
    "mongodb+srv://user:TOPSECRET@h1.invalid:27017,h2.invalid:27017/nexus_rust_record?tls=true";
  // Three writes with delays: the URI is split mid-token, the secret
  // is split mid-value, and the line only terminates at the end.
  const script = [
    `process.stderr.write(${JSON.stringify(url.slice(0, 24))});`,
    `setTimeout(() => {`,
    `  process.stderr.write(${JSON.stringify(url.slice(24) + " " + secret.slice(0, 11))});`,
    `  setTimeout(() => {`,
    `    process.stderr.write(${JSON.stringify(secret.slice(11) + "\n")});`,
    `    process.exit(3);`,
    `  }, 80);`,
    `}, 80);`,
  ].join("\n");
  const captured = captureStderr();
  let error;
  try {
    const { ready } = startBinary("fake-split", process.execPath, ["-e", script], {
      timeoutMs: 5000,
      secrets: [secret],
    });
    await assert.rejects(ready, (e) => {
      error = e;
      return true;
    });
  } finally {
    captured.restore();
  }
  const forwarded = captured.text();
  for (const text of [forwarded, error.message]) {
    assert.ok(!text.includes(url), `full URI leaked: ${text}`);
    assert.ok(!text.includes(secret), `full secret leaked: ${text}`);
    assert.ok(!text.includes("TOPSECRET"), `password leaked: ${text}`);
    assert.ok(!text.includes("h1.invalid"), `first host leaked: ${text}`);
    assert.ok(!text.includes("h2.invalid"), `second host leaked: ${text}`);
    assert.ok(text.includes("[redacted]"), `expected redaction markers: ${text}`);
  }
  // Line buffering must not forward either half separately either:
  // no substring of the secret longer than 4 characters may appear.
  for (let i = 0; i + 5 <= secret.length; i++) {
    const fragment = secret.slice(i, i + 5);
    assert.ok(!forwarded.includes(fragment), `secret fragment ${JSON.stringify(fragment)} was forwarded`);
  }
});

test("a URL-encoded secret written by a child is redacted before forwarding", async () => {
  const secret = "SYNTHETIC SECRET/with+specials=1234";
  const encoded = encodeURIComponent(secret);
  const script = `process.stderr.write("k=${encoded}\\n"); process.exit(3);`;
  const captured = captureStderr();
  let error;
  try {
    const { ready } = startBinary("fake-encoded", process.execPath, ["-e", script], {
      timeoutMs: 5000,
      secrets: [secret],
    });
    await assert.rejects(ready, (e) => {
      error = e;
      return true;
    });
  } finally {
    captured.restore();
  }
  for (const text of [captured.text(), error.message]) {
    assert.ok(!text.includes(encoded), `encoded secret leaked: ${text}`);
    assert.ok(!text.includes(secret), `raw secret leaked: ${text}`);
    assert.ok(text.includes("[redacted]"), `expected redaction markers: ${text}`);
  }
});

test("a partial last line is flushed, redacted, when the child exits", async () => {
  const script =
    `process.stderr.write("tail ${SYNTHETIC_SECRET} mongodb://u:TOPSECRET@h.invalid/db");` +
    `process.exit(3);`;
  const captured = captureStderr();
  let error;
  try {
    const { ready } = startBinary("fake-partial", process.execPath, ["-e", script], {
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
  const forwarded = captured.text();
  assert.ok(!forwarded.includes(SYNTHETIC_SECRET), `secret leaked in flushed line: ${forwarded}`);
  assert.ok(!forwarded.includes("TOPSECRET"), `password leaked in flushed line: ${forwarded}`);
  assert.ok(forwarded.includes("[redacted]"), `expected the flushed line to be forwarded redacted: ${forwarded}`);
});

test("no project id reaches nexus-core from the starter: the record root's key file supplies it", () => {
  // Deliberate: the starter passes neither `--project-id` nor
  // FIREBASE_PROJECT_ID. nexus-core resolves the Firebase project id
  // itself from the selected project's
  // `backend/services/auth/.env` (`FIREBASE_PROJECT_ID`), falling
  // back to `backend/services/auth/serviceAccountKey.json` under the
  // record root (verified present there, holding `project_id`), and
  // if that ever fails its error names the file and the variable,
  // never a value (covered on the Rust side in tests/nexus_core.rs).
  const base = { PATH: "P", FIREBASE_PROJECT_ID: "must-not-pass-through" };
  const env = coreChildEnv({ MONGO_URI_RECORD: "mongodb://h.invalid/nexus_rust_record" }, base);
  assert.ok(!("FIREBASE_PROJECT_ID" in env), "the core child env must not carry FIREBASE_PROJECT_ID");
  const args = coreArgs(ROOT);
  assert.ok(!args.includes("--project-id"), "core args must not carry a project id");
  assert.ok(!args.join(" ").includes("FIREBASE_PROJECT_ID"));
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
  // nexus-core is entrusted with exactly MONGO_URI, and that value is
  // the head of its redaction list.
  const coreEnv = coreChildEnv(values, base);
  assert.equal(coreEnv.MONGO_URI, values.MONGO_URI_RECORD);
  assert.equal(coreEnv.MONGO_URI, list[0]);
  assert.ok(!Object.values(coreEnv).includes(values.REDIS_PASSWORD));
  assert.ok(!Object.values(coreEnv).includes(values.NEXUS_SERVICE_KEY));

  // The gateway child is entrusted with nothing: its minimal env
  // carries none of the production secret values, while the same
  // list still redacts anything it might print.
  const gatewayEnv = gatewayChildEnv(base);
  for (const secret of list) {
    assert.ok(!Object.values(gatewayEnv).includes(secret), `gateway env leaked ${secret.slice(0, 12)}...`);
  }
});

test("overlapping secrets redact longest first, exact and encoded forms alike", () => {
  const short = "SECRETVALUE-123";
  const long = "SECRETVALUE-1234567";
  // Short-first would leave "[redacted]4567" behind; longest-first
  // removes the whole value.
  assert.equal(redactSecrets(`x ${long} y`, [short, long]), "x [redacted] y");
  assert.equal(redactSecrets(`x ${long} y`, [long, short]), "x [redacted] y");
  assert.equal(redactSecrets(`x ${short} y`, [short, long]), "x [redacted] y");
  const spaced = "SECRET VALUE-1234567";
  assert.equal(
    redactSecrets(`x ${encodeURIComponent(spaced)} y`, ["SECRET V", spaced]),
    "x [redacted] y",
  );
});

test("a 100 KB single line is forwarded in bounded pieces and a secret split at the cap never leaks", async () => {
  const secret = SYNTHETIC_SECRET;
  const script = [
    `for (let i = 0; i < 100; i++) process.stderr.write("a".repeat(1000));`,
    `process.stderr.write(${JSON.stringify(secret.slice(0, 9))});`,
    `setTimeout(() => {`,
    `  process.stderr.write(${JSON.stringify(secret.slice(9) + "\n")});`,
    `  process.exit(3);`,
    `}, 400);`,
  ].join("\n");
  const captured = captureStderr();
  let error;
  const started = Date.now();
  try {
    const { ready } = startBinary("fake-huge-line", process.execPath, ["-e", script], {
      timeoutMs: 10000,
      secrets: [secret],
    });
    // Mid-run, while the child still holds its one huge line open
    // (first secret half written, newline 400 ms away), a bounded
    // buffer has already forwarded a prefix. The old unbounded
    // whole-line buffer forwards nothing until the newline arrives.
    await new Promise((r) => setTimeout(r, 200));
    const midRun = captured.text();
    assert.ok(midRun.length > 0, "over-cap output must be forwarded before the line ends");
    assert.ok(midRun.includes("aaaa"), "the forwarded prefix must carry the line's data");
    await assert.rejects(ready, (e) => {
      error = e;
      return true;
    });
  } finally {
    captured.restore();
  }
  const elapsed = Date.now() - started;
  assert.ok(elapsed < 2000, `bounded handling must stay fast, took ${elapsed} ms`);
  const forwarded = captured.text();
  assert.ok(forwarded.length > 90000, `the line's data must still be forwarded, got ${forwarded.length} chars`);
  assert.ok(!forwarded.includes(secret), "the secret leaked");
  assert.ok(!error.message.includes(secret), "the secret leaked into the error");
  for (let i = 0; i + 5 <= secret.length; i++) {
    const fragment = secret.slice(i, i + 5);
    assert.ok(!forwarded.includes(fragment), `secret fragment ${JSON.stringify(fragment)} was forwarded`);
    assert.ok(!error.message.includes(fragment), `secret fragment ${JSON.stringify(fragment)} reached the error`);
  }
  assert.ok(forwarded.includes("[redacted]"), "the final partial text must be forwarded redacted");
});

test("the error tail is cut from redacted text, so a secret straddling the 500-char boundary cannot leak", async () => {
  const secret = SYNTHETIC_SECRET;
  // 300 padding chars, the secret, then 480 more: the last-500 cut of
  // the RAW text lands inside the secret, leaving a >4-char fragment
  // that per-chunk redaction cannot recognise. Redacting the
  // accumulated text first, then cutting, removes it whole.
  const script =
    `process.stderr.write("x".repeat(300) + ${JSON.stringify(secret)} + "y".repeat(480) + "\\n");` +
    `process.exit(3);`;
  const captured = captureStderr();
  let error;
  try {
    const { ready } = startBinary("fake-tail", process.execPath, ["-e", script], {
      timeoutMs: 5000,
      secrets: [secret],
    });
    await assert.rejects(ready, (e) => {
      error = e;
      return true;
    });
  } finally {
    captured.restore();
  }
  assert.ok(error.message.includes("[redacted]"), `expected the redacted marker in the tail: ${error.message}`);
  for (let i = 0; i + 5 <= secret.length; i++) {
    const fragment = secret.slice(i, i + 5);
    assert.ok(!error.message.includes(fragment), `secret fragment ${JSON.stringify(fragment)} reached the error: ${error.message}`);
  }
});

test("a single URI token far beyond the cap stays bounded and leaks nothing, stream or error tail", async () => {
  const secret = SYNTHETIC_SECRET;
  const uriPrefix = "mongodb+srv://user:TOPSECRET@h1.invalid:27017,h2.invalid:27017/db?x=";
  // One whitespace-free token of ~20 MB: with the old early-return
  // overflow path the raw pending line grows with every chunk and
  // each chunk re-redacts the whole accumulated token (quadratic).
  const script = [
    `process.stderr.write(${JSON.stringify(uriPrefix)});`,
    `for (let i = 0; i < 20000; i++) process.stderr.write("x".repeat(1000));`,
    `process.stderr.write(" " + ${JSON.stringify(secret.slice(0, 9))});`,
    `setTimeout(() => {`,
    `  process.stderr.write(${JSON.stringify(secret.slice(9) + "\n")});`,
    `  process.exit(3);`,
    `}, 60);`,
  ].join("\n");
  const captured = captureStderr();
  let error;
  const started = Date.now();
  try {
    const { ready } = startBinary("fake-huge-token", process.execPath, ["-e", script], {
      timeoutMs: 30000,
      secrets: [secret],
    });
    await assert.rejects(ready, (e) => {
      error = e;
      return true;
    });
  } finally {
    captured.restore();
  }
  const elapsed = Date.now() - started;
  assert.ok(elapsed < 2000, `bounded handling must stay fast, took ${elapsed} ms`);
  const forwarded = captured.text();
  assert.ok(forwarded.length < 100000, `forwarded output must stay bounded, got ${forwarded.length} chars`);
  for (const text of [forwarded, error.message]) {
    assert.ok(!text.includes("TOPSECRET"), `password leaked: ${text.slice(0, 200)}`);
    assert.ok(!text.includes("h1.invalid"), `first host leaked: ${text.slice(0, 200)}`);
    assert.ok(!text.includes("h2.invalid"), `second host leaked: ${text.slice(0, 200)}`);
    assert.ok(!text.includes(secret), `secret leaked: ${text.slice(0, 200)}`);
    assert.ok(text.includes("[redacted]"), `expected redaction markers: ${text.slice(0, 200)}`);
  }
  for (let i = 0; i + 5 <= secret.length; i++) {
    const fragment = secret.slice(i, i + 5);
    assert.ok(!forwarded.includes(fragment), `secret fragment ${JSON.stringify(fragment)} was forwarded`);
  }
});

test("an error tail whose window lost the URI prefix still cannot leak URI fragments", async () => {
  // Token sized so the raw 500+holdback window starts INSIDE the
  // password: cutting first would leave "OPSECRET@h1.invalid..."
  // fragments that scheme-anchored redaction cannot recognise.
  const prefix = "mongodb+srv://user:TOPSECRET@h1.invalid:27017/db?pad=";
  const token = prefix + "p".repeat(590 - prefix.length);
  const script = `process.stderr.write(${JSON.stringify(token)}); process.exit(3);`;
  const captured = captureStderr();
  let error;
  try {
    const { ready } = startBinary("fake-tail-prefix", process.execPath, ["-e", script], {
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
    assert.ok(!text.includes("TOPSECRET"), `password leaked: ${text.slice(0, 200)}`);
    assert.ok(!text.includes("OPSECRET"), `password fragment leaked: ${text.slice(0, 200)}`);
    assert.ok(!text.includes("h1.invalid"), `host leaked: ${text.slice(0, 200)}`);
    assert.ok(text.includes("[redacted]"), `expected redaction markers: ${text.slice(0, 200)}`);
  }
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
    assert.ok(!text.includes("mongodb+srv://"), `raw URI leaked: ${text.slice(0, 200)}`);
  }
  assert.ok(forwarded.includes("[redacted]"), `expected redaction markers: ${forwarded.slice(0, 200)}`);
  assert.ok(forwarded.includes("plain"), "benign compose diagnostics must still be forwarded");

  // A successful compose run resolves and forwards its output.
  const okScript = `process.stderr.write("compose benign progress\\n");`;
  const captured2 = captureStderr();
  try {
    await composeCommand(["ps"], {
      env: {},
      spawnImpl: (_cmd, _args, opts) => spawn(process.execPath, ["-e", okScript], opts),
    });
  } finally {
    captured2.restore();
  }
  assert.ok(captured2.text().includes("compose benign progress"));
});

// ---- settle-on-close lifecycle (fake emitter children, no real processes) -----------

function fakeChild() {
  const child = new EventEmitter();
  child.stdout = new PassThrough();
  child.stderr = new PassThrough();
  child.kill = () => true;
  return child;
}

const tick = () => new Promise((r) => setImmediate(r));

function assertNoSecretFragment(text, secret, label) {
  assert.ok(!text.includes(secret), `${label} leaked the whole secret: ${text.slice(0, 200)}`);
  for (let i = 0; i + 5 <= secret.length; i++) {
    const fragment = secret.slice(i, i + 5);
    assert.ok(!text.includes(fragment), `${label} leaked secret fragment ${JSON.stringify(fragment)}: ${text.slice(0, 200)}`);
  }
}

test("composeCommand settles on close: a secret split across exit and the final data event is redacted whole", async () => {
  const canary = "stub-for-late-final-write";
  const child = fakeChild();
  const captured = captureStderr();
  try {
    const promise = composeCommand(["up"], {
      env: {},
      secrets: [canary],
      spawnImpl: () => child,
    });
    child.stderr.write(canary.slice(0, 10));
    await tick(); // first data event lands in the forwarder's pending line
    child.emit("exit", 0); // exit fires while stdio is still draining
    child.stderr.end(canary.slice(10) + "\n");
    child.stdout.end();
    await tick();
    child.emit("close", 0);
    await promise;
    await tick();
  } finally {
    captured.restore();
  }
  const forwarded = captured.text();
  assertNoSecretFragment(forwarded, canary, "compose forwarded output");
  assert.ok(forwarded.includes("[redacted]"), `expected the completed line to be forwarded redacted: ${forwarded.slice(0, 200)}`);
});

test("startBinary settles on close: a secret split across exit and the final data event is redacted whole", async () => {
  const canary = "stub-for-late-final-write";
  const child = fakeChild();
  const captured = captureStderr();
  let error;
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
  assertNoSecretFragment(captured.text(), canary, "startBinary forwarded output");
  assertNoSecretFragment(error.message, canary, "startBinary error");
  assert.ok(captured.text().includes("[redacted]"), "expected the completed line forwarded redacted");
});

test("a ready printed after exit does not resolve startBinary", async () => {
  const child = fakeChild();
  const { ready } = startBinary("fake-late-ready", "fake-exe", [], {
    timeoutMs: 5000,
    spawnImpl: () => child,
  });
  child.emit("exit", 3);
  child.stdout.end("ready\n");
  await tick();
  child.emit("close", 3);
  await assert.rejects(ready, /fake-late-ready exited with 3 before ready/);
});

test("a timeout kill cannot expose the incomplete secret fragment in forwarded output or the error", async () => {
  const secret = SYNTHETIC_SECRET;
  const script = `process.stderr.write(${JSON.stringify(secret.slice(0, 17))}); setInterval(() => {}, 1000);`;
  const captured = captureStderr();
  let error;
  let child;
  try {
    const started = startBinary("fake-timeout-fragment", process.execPath, ["-e", script], {
      timeoutMs: 300,
      secrets: [secret],
    });
    child = started.child;
    await assert.rejects(started.ready, (e) => {
      error = e;
      return true;
    });
    assert.ok(await waitForExit(child), "the timed-out child must be killed");
    await tick();
  } finally {
    captured.restore();
  }
  assert.match(error.message, /fake-timeout-fragment did not print ready/);
  assertNoSecretFragment(captured.text(), secret, "timeout forwarded output");
  assertNoSecretFragment(error.message, secret, "timeout error");
});

test("after timeout grace failure, late stderr data is suppressed entirely", async () => {
  const canary = "stub-for-late-final-write";
  const child = fakeChild();
  child.pid = 1;
  const captured = captureStderr();
  let error;
  try {
    const { ready } = startBinary("fake-grace", "fake-exe", [], {
      timeoutMs: 5,
      secrets: [canary],
      spawnImpl: () => child,
    });
    child.stderr.write(canary.slice(0, 10));
    // Rejects only when the post-kill grace expires (~1 s): close never comes.
    await assert.rejects(ready, (e) => {
      error = e;
      return true;
    });
    // The stream finally drains after the failure has settled.
    child.stderr.end(canary.slice(10) + "\n");
    child.emit("close", null, "SIGTERM");
    await tick();
    await tick();
  } finally {
    captured.restore();
  }
  assert.match(error.message, /fake-grace did not print ready/);
  assertNoSecretFragment(captured.text(), canary, "post-grace forwarded output");
  assertNoSecretFragment(error.message, canary, "post-grace error");
});

test("a signal exit (code null) counts as exited: a late ready does not resolve a dead child", async () => {
  const child = fakeChild();
  child.pid = 1;
  const { ready } = startBinary("fake-signal", "fake-exe", [], {
    timeoutMs: 5000,
    spawnImpl: () => child,
  });
  child.emit("exit", null, "SIGTERM");
  child.stdout.end("ready\n");
  await tick();
  child.emit("close", null, "SIGTERM");
  await assert.rejects(ready, /fake-signal exited by signal SIGTERM before ready/);
});

test("completed lines are forwarded intact (no partial-needle stripping on full lines)", () => {
  const canary = "stub-for-late-final-write";
  const forwarded = [];
  const forwarder = makeRedactingForwarder([canary], (text) => forwarded.push(text));
  // "progress" ends with "s", a proper prefix of the canary: stripping
  // partial needles from completed lines would corrupt it to "progres".
  forwarder.push("progress\n");
  forwarder.push(`value ${canary} end\n`);
  forwarder.flush();
  assert.equal(forwarded.join(""), "progress\nvalue [redacted] end\n");
});

const PREFIX_CANARY = "synthetic-prefix-test-only-0123456789";

function prefixFragments(prefix) {
  const fragments = [];
  for (let i = 0; i + 5 <= prefix.length; i++) fragments.push(prefix.slice(i, i + 5));
  return fragments;
}

test("a completed line ending in a long secret prefix is masked; shorter coincidences and benign lines are kept", () => {
  const forwarded = [];
  const forwarder = makeRedactingForwarder([PREFIX_CANARY], (text) => forwarded.push(text));
  forwarder.push("progress\n");
  forwarder.push(`key=${PREFIX_CANARY.slice(0, 25)}\n`);
  forwarder.push(`short=${PREFIX_CANARY.slice(0, 4)}\n`);
  forwarder.push(`five=${PREFIX_CANARY.slice(0, 5)}\n`);
  forwarder.flush();
  assert.equal(forwarded.join(""), "progress\nkey=[redacted]\nshort=synt\nfive=[redacted]\n");
});

test("a completed CRLF line ending in a long secret prefix is masked and keeps its CRLF", () => {
  const forwarded = [];
  const forwarder = makeRedactingForwarder([PREFIX_CANARY], (text) => forwarded.push(text));
  forwarder.push(`key=${PREFIX_CANARY.slice(0, 25)}\r\n`);
  forwarder.push("progress\r\n");
  forwarder.flush();
  assert.equal(forwarded.join(""), "key=[redacted]\r\nprogress\r\n");
});

test("a long secret prefix split across chunks before the line completes is masked once whole", () => {
  const forwarded = [];
  const forwarder = makeRedactingForwarder([PREFIX_CANARY], (text) => forwarded.push(text));
  forwarder.push(`key=${PREFIX_CANARY.slice(0, 10)}`);
  forwarder.push(`${PREFIX_CANARY.slice(10, 25)}\r`);
  forwarder.push("\n");
  forwarder.flush();
  assert.equal(forwarded.join(""), "key=[redacted]\r\n");
});

test("a completed line masks the longest matching secret prefix across all needles, not the first needle found", () => {
  const short = "abcdefghij9876";
  const long = "fghij-very-long-unrelated-canary";
  const forwarded = [];
  const forwarder = makeRedactingForwarder([short, long], (text) => forwarded.push(text));
  forwarder.push("key=abcdefghij\n");
  forwarder.flush();
  assert.equal(forwarded.join(""), "key=[redacted]\n");
});

test("an error tail masks a completed long secret prefix even when more lines follow it", async () => {
  const script = `process.stderr.write(${JSON.stringify(`key=${PREFIX_CANARY.slice(0, 25)}\nafter line\n`)}); process.exit(3);`;
  const captured = captureStderr();
  let error;
  try {
    const { ready } = startBinary("fake-tail-lines", process.execPath, ["-e", script], {
      timeoutMs: 5000,
      secrets: [PREFIX_CANARY],
    });
    await assert.rejects(ready, (e) => {
      error = e;
      return true;
    });
  } finally {
    captured.restore();
  }
  assert.ok(error.message.includes("after line"), `the tail must keep later lines: ${error.message}`);
  assert.ok(error.message.includes("[redacted]"), `expected the masked prefix in the tail: ${error.message}`);
  for (const text of [captured.text(), error.message]) {
    for (const fragment of prefixFragments(PREFIX_CANARY.slice(0, 25))) {
      assert.ok(!text.includes(fragment), `prefix fragment ${JSON.stringify(fragment)} leaked: ${text}`);
    }
  }
});
