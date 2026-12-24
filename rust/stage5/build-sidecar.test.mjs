import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { afterEach, test } from "node:test";
import {
  NODE_ARCHIVE_SHA256,
  NODE_VERSION,
  assertRuntimeDependencies,
  copyAgentSources,
  withRuntimeDependencies,
  verifyArchiveHash,
} from "./build-sidecar.mjs";

const roots = [];
afterEach(() => {
  for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true });
});

function tempDir() {
  const root = mkdtempSync(join(tmpdir(), "nexus-sidecar-test-"));
  roots.push(root);
  return root;
}

test("refuses_hash_mismatch", () => {
  assert.throws(
    () => verifyArchiveHash(Buffer.from("not the release archive"), NODE_ARCHIVE_SHA256),
    /SHA-256 mismatch/,
  );
});

test("layout_matches_locate", () => {
  const out = tempDir();
  const sidecar = join(out, "sidecar");
  copyAgentSources(resolve("backend"), sidecar);

  assert.ok(readFileSync(join(sidecar, "agent", "index.js"), "utf8").includes("./services/agent/index.js"));
  assert.ok(readFileSync(join(sidecar, "agent", "services", "agent", "index.js"), "utf8"));
  assert.ok(readFileSync(join(sidecar, "agent", "shared", "http", "errors.mjs"), "utf8"));
  assert.ok(readFileSync(join(sidecar, "agent", "package.json"), "utf8"));
});

test("excludes_tests_and_env_files", () => {
  const sidecar = join(tempDir(), "sidecar");
  copyAgentSources(resolve("backend"), sidecar);
  const paths = [];
  const walk = (dir) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const path = join(dir, entry.name);
      paths.push(path.slice(sidecar.length + 1).replaceAll("\\", "/"));
      if (entry.isDirectory()) walk(path);
    }
  };
  walk(join(sidecar, "agent"));

  assert.ok(paths.length > 0);
  assert.ok(paths.every((path) => !/(^|\/)\.env[^/]*$/i.test(path)), paths.join("\n"));
  assert.ok(paths.every((path) => !/\.test\.[^/]+$/i.test(path)), paths.join("\n"));
  assert.ok(paths.every((path) => !path.includes("migrate-vector-owner.mjs")), paths.join("\n"));
});

test("excludes_sensitive_names_and_extensions_from_source_trees", () => {
  const root = tempDir();
  const backend = join(root, "backend");
  const agent = join(backend, "services", "agent");
  const shared = join(backend, "shared");
  mkdirSync(agent, { recursive: true });
  mkdirSync(shared, { recursive: true });
  writeFileSync(join(agent, "package.json"), JSON.stringify({ name: "agent", dependencies: {} }));
  writeFileSync(join(agent, "package-lock.json"), JSON.stringify({ lockfileVersion: 3, packages: {} }));
  writeFileSync(join(backend, "package-lock.json"), JSON.stringify({
    lockfileVersion: 3,
    packages: { "node_modules/ioredis": { version: "6.0.0" } },
  }));

  for (const relative of [
    ".envrc",
    ".ENV.local",
    ".npmrc",
    "private.pem",
    "private.KEY",
    "debug.LOG",
    ".envdir/secret.txt",
    "nested/.NPMRC",
    "nested/identity.PEM",
    "nested/identity.key",
    "nested/server.log",
  ]) {
    const path = join(agent, relative);
    mkdirSync(join(path, ".."), { recursive: true });
    writeFileSync(path, "fixture");
  }
  writeFileSync(join(shared, ".envrc"), "fixture");
  writeFileSync(join(shared, "credential.key"), "fixture");

  const sidecar = join(root, "sidecar");
  copyAgentSources(backend, sidecar);
  const paths = [];
  const walk = (dir) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const path = join(dir, entry.name);
      paths.push(path.slice(sidecar.length + 1).replaceAll("\\", "/"));
      if (entry.isDirectory()) walk(path);
    }
  };
  walk(join(sidecar, "agent"));

  assert.ok(paths.every((path) => !/(^|\/)\.env[^/]*(\/|$)/i.test(path)), paths.join("\n"));
  assert.ok(paths.every((path) => !/(^|\/)\.npmrc(\/|$)/i.test(path)), paths.join("\n"));
  assert.ok(paths.every((path) => !/\.(?:pem|key|log)$/i.test(path)), paths.join("\n"));
});

test("no_chromadb_or_ioredis_required_at_runtime", () => {
  assert.equal(NODE_VERSION, "v22.24.0");
  const pkg = JSON.parse(readFileSync("backend/services/agent/package.json", "utf8"));
  const lock = JSON.parse(readFileSync("backend/services/agent/package-lock.json", "utf8"));
  assert.equal(Object.hasOwn(pkg.dependencies, "chromadb"), false);
  assert.equal(Object.hasOwn(pkg.devDependencies ?? {}, "chromadb"), false);
  assert.equal(Object.hasOwn(lock.packages ?? {}, "node_modules/chromadb"), false);
  assert.equal(typeof NODE_ARCHIVE_SHA256, "string");
  assert.match(NODE_ARCHIVE_SHA256, /^[a-f0-9]{64}$/);
});

test("includes_shared_runtime_dependencies", () => {
  const packageJson = JSON.parse(readFileSync("backend/services/agent/package.json", "utf8"));
  const backendLock = JSON.parse(readFileSync("backend/package-lock.json", "utf8"));
  const staged = withRuntimeDependencies(packageJson, backendLock);
  assert.equal(staged.dependencies.ioredis, "6.0.0");
});

test("checks_installed_runtime_dependencies", () => {
  const agentRoot = tempDir();
  const ioredisPackage = join(agentRoot, "node_modules", "ioredis");
  mkdirSync(ioredisPackage, { recursive: true });
  writeFileSync(join(ioredisPackage, "package.json"), "{}");

  assert.doesNotThrow(() => assertRuntimeDependencies(agentRoot));
  writeFileSync(join(agentRoot, "node_modules", "chromadb"), "");
  assert.throws(() => assertRuntimeDependencies(agentRoot), /chromadb must not be present/);
  rmSync(join(agentRoot, "node_modules", "chromadb"));
  rmSync(ioredisPackage, { recursive: true });
  assert.throws(() => assertRuntimeDependencies(agentRoot), /ioredis must be present/);
});

