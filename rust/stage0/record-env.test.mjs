import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync, writeFileSync, rmSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, isAbsolute } from "node:path";
import { fileURLToPath } from "node:url";
import { testMongoUri, assertTestDb, recordEnv, composeEnv, PAID_KEYS, RECORD_CA_PLACEHOLDER } from "./record-env.mjs";

test("the database name is replaced, options kept", () => {
  assert.equal(testMongoUri("mongodb+srv://u:p@c.x.net/prod?retryWrites=true"),
    "mongodb+srv://u:p@c.x.net/nexus_rust_record?retryWrites=true");
});

test("a URI without a database gets one", () => {
  assert.equal(testMongoUri("mongodb+srv://u:p@c.x.net/"), "mongodb+srv://u:p@c.x.net/nexus_rust_record");
  assert.equal(testMongoUri("mongodb+srv://u:p@c.x.net"), "mongodb+srv://u:p@c.x.net/nexus_rust_record");
});

test("any other database name is refused", () => {
  assert.throws(() => assertTestDb("mongodb+srv://u:p@c.x.net/prod"), /nexus_rust_record/);
  assert.throws(() => assertTestDb("mongodb+srv://u:p@c.x.net/"), /nexus_rust_record/);
  assert.throws(() => assertTestDb("mongodb+srv://u:p@c.x.net"), /nexus_rust_record/);
});

test("names that merely contain the test name are refused", () => {
  for (const name of ["nexus_rust_record2", "xnexus_rust_record", "nexus_rust_record_prod", "NEXUS_RUST_RECORD"]) {
    assert.throws(() => assertTestDb(`mongodb+srv://u:p@c.x.net/${name}?a=b`), /nexus_rust_record/, name);
  }
  assert.throws(() => assertTestDb("mongodb+srv://u:p@c.x.net/prod/nexus_rust_record"), /nexus_rust_record/);
  assert.throws(() => assertTestDb("not a uri"), /nexus_rust_record/);
});

test("the exact test database is accepted", () => {
  assert.doesNotThrow(() => assertTestDb("mongodb+srv://u:p@c.x.net/nexus_rust_record?retryWrites=true"));
  assert.doesNotThrow(() => assertTestDb(testMongoUri("mongodb://u:p@h1:27017,h2:27017/prod?replicaSet=r")));
});

const NINE = [
  "AWS_BEARER_TOKEN_BEDROCK", "OPENROUTER_API_KEY", "OPENCODE_ZEN_API_KEY", "MISTRAL_API_KEY",
  "GROQ_API_KEY", "TAVILY_API_KEY", "AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY", "HF_TOKEN",
];

const SERVICE_KEY = "k".repeat(43);

function tempRoot(t, rootEnv) {
  const root = mkdtempSync(join(tmpdir(), "record-env-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  mkdirSync(join(root, "backend", "services", "auth"), { recursive: true });
  writeFileSync(join(root, ".env"), rootEnv);
  writeFileSync(join(root, "backend", "services", "auth", ".env"),
    "MONGO_URI=mongodb+srv://u:p@c.x.net/prod?retryWrites=true\nJWT_SECRET=dummy-jwt\n");
  return root;
}

test("every paid key is blank", (t) => {
  const root = tempRoot(t, `REDIS_PASSWORD=dummy-redis-pw\nNEXUS_SERVICE_KEY=${SERVICE_KEY}\n`);
  const env = recordEnv(root);
  assert.deepEqual([...PAID_KEYS].sort(), [...NINE].sort());
  for (const key of NINE) assert.equal(env[key], "", key);
  assert.equal(env.REDIS_PASSWORD, "dummy-redis-pw");
  assert.equal(env.MONGO_URI_RECORD, "mongodb+srv://u:p@c.x.net/nexus_rust_record?retryWrites=true");
  assert.equal(env.JWT_SECRET, undefined);
});

test("the service key is passed through from the root .env and never logged", (t) => {
  const root = tempRoot(t, `REDIS_PASSWORD=dummy-redis-pw\nNEXUS_SERVICE_KEY=${SERVICE_KEY}\n`);
  const logged = [];
  const origLog = console.log;
  const origError = console.error;
  const origWarn = console.warn;
  console.log = (...args) => logged.push(args.join(" "));
  console.error = (...args) => logged.push(args.join(" "));
  console.warn = (...args) => logged.push(args.join(" "));
  try {
    const env = recordEnv(root);
    assert.equal(env.NEXUS_SERVICE_KEY, SERVICE_KEY);
    const composed = composeEnv(root, {});
    assert.equal(composed.NEXUS_SERVICE_KEY, SERVICE_KEY);
  } finally {
    console.log = origLog;
    console.error = origError;
    console.warn = origWarn;
  }
  assert.ok(!logged.some((line) => line.includes(SERVICE_KEY)), "the service key must never be logged");
});

test("a missing service key throws naming the file and variable, without any secret value", (t) => {
  const root = tempRoot(t, "REDIS_PASSWORD=dummy-redis-pw\n");
  let caught;
  try {
    recordEnv(root);
  } catch (e) {
    caught = e;
  }
  assert.ok(caught, "recordEnv must refuse when NEXUS_SERVICE_KEY is missing");
  assert.match(caught.message, /NEXUS_SERVICE_KEY/);
  assert.match(caught.message, /\.env/);
  assert.match(caught.message, /ensure-service-key\.mjs/);
  assert.ok(!caught.message.includes("dummy-redis-pw"), "error must not leak other secret values");
  assert.ok(!caught.message.includes(SERVICE_KEY), "error must not contain a service key value");
});

test("an empty service key throws the same way", (t) => {
  const root = tempRoot(t, "REDIS_PASSWORD=dummy-redis-pw\nNEXUS_SERVICE_KEY=\n");
  assert.throws(() => recordEnv(root), /NEXUS_SERVICE_KEY/);
  assert.throws(() => recordEnv(root), /ensure-service-key\.mjs/);
});

test("composeEnv pins CORS origins and cookie mode over the caller's env", (t) => {
  const root = tempRoot(t, `REDIS_PASSWORD=dummy-redis-pw\nNEXUS_SERVICE_KEY=${SERVICE_KEY}\n`);
  const fake = { FRONTEND_URLS: "https://evil.example", CROSS_SITE_COOKIES: "true", KEEP_ME: "1" };
  const env = composeEnv(root, fake);
  assert.equal(env.FRONTEND_URLS, "http://localhost:5173,http://localhost:4321");
  assert.equal(env.CROSS_SITE_COOKIES, "false");
  assert.equal(env.KEEP_ME, "1");
});

test("composeEnv sets a non-secret placeholder CA path over an inherited one", (t) => {
  const root = tempRoot(t, `REDIS_PASSWORD=dummy-redis-pw\nNEXUS_SERVICE_KEY=${SERVICE_KEY}\n`);
  const env = composeEnv(root, { NEXUS_COOKBOOK_CA_FILE: "C:/inherited/real-ca.pem" });
  assert.equal(env.NEXUS_COOKBOOK_CA_FILE, RECORD_CA_PLACEHOLDER);
  assert.equal(RECORD_CA_PLACEHOLDER, fileURLToPath(new URL("./record-env.mjs", import.meta.url)).replace(/\\/g, "/"));
  assert.ok(isAbsolute(RECORD_CA_PLACEHOLDER), "the placeholder must be an absolute path");
  assert.ok(existsSync(RECORD_CA_PLACEHOLDER), "the placeholder must name an existing file");
  assert.ok(!RECORD_CA_PLACEHOLDER.includes("\\"), "forward slashes keep it usable as a Compose path");
});

test("composeEnv sets the placeholder when the caller has no CA variable, and recordEnv alone does not", (t) => {
  const root = tempRoot(t, `REDIS_PASSWORD=dummy-redis-pw\nNEXUS_SERVICE_KEY=${SERVICE_KEY}\n`);
  assert.equal(composeEnv(root, {}).NEXUS_COOKBOOK_CA_FILE, RECORD_CA_PLACEHOLDER);
  assert.equal(recordEnv(root).NEXUS_COOKBOOK_CA_FILE, undefined);
});

test("a caller that adds the real CA after composeEnv wins over the placeholder", (t) => {
  const root = tempRoot(t, `REDIS_PASSWORD=dummy-redis-pw\nNEXUS_SERVICE_KEY=${SERVICE_KEY}\n`);
  const merged = { ...composeEnv(root, {}), NEXUS_COOKBOOK_CA_FILE: "C:/tmp/state/tls/cert.pem" };
  assert.equal(merged.NEXUS_COOKBOOK_CA_FILE, "C:/tmp/state/tls/cert.pem");
});
