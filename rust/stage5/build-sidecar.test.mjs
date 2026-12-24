import assert from "node:assert/strict";
import { mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { afterEach, test } from "node:test";
import {
  NODE_ARCHIVE_SHA256,
  NODE_VERSION,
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

