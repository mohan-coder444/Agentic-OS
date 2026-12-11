import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { testMongoUri, assertTestDb, recordEnv, composeEnv, PAID_KEYS } from "./record-env.mjs";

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

test("every paid key is blank", () => {
  const root = mkdtempSync(join(tmpdir(), "record-env-"));
  try {
    mkdirSync(join(root, "backend", "services", "auth"), { recursive: true });
    writeFileSync(join(root, ".env"), "REDIS_PASSWORD=dummy-redis-pw\n");
    writeFileSync(join(root, "backend", "services", "auth", ".env"),
      "MONGO_URI=mongodb+srv://u:p@c.x.net/prod?retryWrites=true\nJWT_SECRET=dummy-jwt\n");
    const env = recordEnv(root);
    assert.deepEqual([...PAID_KEYS].sort(), [...NINE].sort());
    for (const key of NINE) assert.equal(env[key], "", key);
    assert.equal(env.REDIS_PASSWORD, "dummy-redis-pw");
    assert.equal(env.MONGO_URI_RECORD, "mongodb+srv://u:p@c.x.net/nexus_rust_record?retryWrites=true");
    assert.equal(env.JWT_SECRET, undefined);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("composeEnv pins CORS origins and cookie mode over the caller's env", () => {
  const root = mkdtempSync(join(tmpdir(), "record-env-"));
  try {
    mkdirSync(join(root, "backend", "services", "auth"), { recursive: true });
    writeFileSync(join(root, ".env"), "REDIS_PASSWORD=dummy-redis-pw\n");
    writeFileSync(join(root, "backend", "services", "auth", ".env"),
      "MONGO_URI=mongodb+srv://u:p@c.x.net/prod?retryWrites=true\n");
    const fake = { FRONTEND_URLS: "https://evil.example", CROSS_SITE_COOKIES: "true", KEEP_ME: "1" };
    const env = composeEnv(root, fake);
    assert.equal(env.FRONTEND_URLS, "http://localhost:5173,http://localhost:4321");
    assert.equal(env.CROSS_SITE_COOKIES, "false");
    assert.equal(env.KEEP_ME, "1");
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
