import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  realpathSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, test } from "node:test";
import { NODE_ARCHIVE_SHA256, NODE_VERSION, withRuntimeDependencies } from "../stage5/build-sidecar.mjs";
import {
  STAGE_OUTPUT_ROOT,
  assertStageOutput,
  buildInventory,
  pruneStage,
  stagePayload,
} from "./stage-payload.mjs";

// Every test works on synthetic trees under the temp directory with a substitute
// build. Nothing here downloads, installs or starts anything.
const roots = [];
afterEach(() => {
  for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true });
});

function tempDir() {
  const root = mkdtempSync(join(realpathSync.native(tmpdir()), "nexus-stage7-test-"));
  roots.push(root);
  return root;
}

function put(root, relative, content = "fixture") {
  const path = join(root, relative);
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, content);
  return path;
}

const manifest = (name, version) => JSON.stringify({ name, version });

const PACKAGES = {
  "node_modules/ioredis": "6.0.0",
  "node_modules/express": "5.2.1",
  "node_modules/express/node_modules/debug": "4.4.0",
  "node_modules/@langchain/core": "1.2.9",
  "node_modules/zod": "4.6.7",
  "node_modules/@napi-rs/canvas-win32-x64-msvc": "0.1.80",
};

function writeSidecar(sidecar) {
  put(sidecar, "node/node.exe", "node binary");
  put(sidecar, "node/LICENSE", "node license");
  put(sidecar, "agent/index.js", 'import "./services/agent/index.js";\n');
  put(sidecar, "agent/package.json", manifest("agent", "1.0.0"));
  put(sidecar, "agent/services/agent/index.js", "export {};\n");
  const packages = { "": { name: "agent", version: "1.0.0" } };
  for (const [path, version] of Object.entries(PACKAGES)) {
    packages[path] = { version };
    put(sidecar, `agent/${path}/package.json`, manifest(path.split("node_modules/").at(-1), version));
    put(sidecar, `agent/${path}/LICENSE`, "dependency license");
  }
  packages["node_modules/@napi-rs/canvas-win32-x64-msvc"] = {
    version: "0.1.80",
    optional: true,
    os: ["win32"],
    cpu: ["x64"],
  };
  packages["node_modules/fsevents"] = { version: "2.3.3", optional: true, os: ["darwin"] };
  packages["node_modules/nodemon"] = { version: "3.1.14", dev: true };
  put(sidecar, "agent/node_modules/@napi-rs/canvas-win32-x64-msvc/skia.win32-x64-msvc.node", "native");
  put(sidecar, "agent/package-lock.json", JSON.stringify({ lockfileVersion: 3, packages }));
}

function fakeBuild(mutate = () => {}) {
  const build = async ({ out }) => {
    build.calls += 1;
    const sidecar = join(out, "sidecar");
    mkdirSync(sidecar, { recursive: true });
    writeSidecar(sidecar);
    mutate(sidecar);
    return out;
  };
  build.calls = 0;
  return build;
}

function stageWith(mutate) {
  return stagePayload({ out: join(tempDir(), "out"), build: fakeBuild(mutate) });
}

function lockWithout(sidecar, path) {
  const lockPath = join(sidecar, "agent", "package-lock.json");
  const lock = JSON.parse(readFileSync(lockPath, "utf8"));
  delete lock.packages[path];
  writeFileSync(lockPath, JSON.stringify(lock));
}

test("inventory_is_sorted_and_hashes_every_file_including_hidden", () => {
  const root = tempDir();
  put(root, "b/z.txt", "zed");
  put(root, "b/.hidden", "secret sauce");
  put(root, ".dot/inner", "inner");
  put(root, "B.txt", "upper");
  put(root, "a.txt", "");
  put(root, "b-c", "dash sorts before slash");

  const inventory = buildInventory(root);

  assert.deepEqual(inventory.map((file) => file.path), [
    ".dot/inner", "B.txt", "a.txt", "b-c", "b/.hidden", "b/z.txt",
  ]);
  const hidden = inventory.find((file) => file.path === "b/.hidden");
  assert.equal(hidden.size, 12);
  assert.equal(hidden.sha256, createHash("sha256").update("secret sauce").digest("hex"));
});

test("prune_removes_npm_tooling_maps_bins_and_unrelated_files", () => {
  const sidecar = join(tempDir(), "sidecar");
  writeSidecar(sidecar);
  const removed = [
    "node/npm", "node/npm.cmd", "node/npm.ps1", "node/npx", "node/npx.cmd", "node/corepack",
    "node/corepack.cmd", "node/node_modules/npm/.npmrc", "node/install_tools.bat",
    "node/nodevars.bat", "node/README.md", "node/CHANGELOG.md",
    "agent/index.js.map", "agent/node_modules/express/dist/a.js.MAP",
    "agent/node_modules/.bin/nodemon.cmd", "agent/node_modules/express/node_modules/.bin/debug",
    "agent/services/agent/Dockerfile", "agent/services/agent/.gitignore",
  ];
  const kept = [
    "node/node.exe", "node/LICENSE", "agent/node_modules/express/LICENSE",
    "agent/node_modules/express/NOTICE", "agent/node_modules/express/Dockerfile",
    "agent/node_modules/lodash.map/index.js", "agent/node_modules/express/.bin/keep.js",
  ];
  for (const relative of [...removed, ...kept]) {
    if (!existsSync(join(sidecar, relative))) put(sidecar, relative);
  }

  pruneStage(sidecar);

  for (const relative of removed) assert.equal(existsSync(join(sidecar, relative)), false, relative);
  for (const relative of kept) assert.equal(existsSync(join(sidecar, relative)), true, relative);
  assert.equal(existsSync(join(sidecar, "node", "node_modules")), false);
  assert.equal(existsSync(join(sidecar, "agent", "node_modules", ".bin")), false);
  assert.deepEqual(readdirSync(join(sidecar, "node")).sort(), ["LICENSE", "node.exe"]);
});

test("refuses_links", async () => {
  const outside = tempDir();
  put(outside, "keep.map", "sentinel");
  const link = (sidecar) => symlinkSync(outside, join(sidecar, "agent", "linked"), "junction");

  const sidecar = join(tempDir(), "sidecar");
  writeSidecar(sidecar);
  put(sidecar, "agent/index.js.map");
  link(sidecar);
  assert.throws(() => pruneStage(sidecar), /link/);
  assert.throws(() => buildInventory(sidecar), /link/);
  // Rejection happens before any pruning, and never follows the junction.
  assert.equal(existsSync(join(sidecar, "agent", "index.js.map")), true);

  const out = join(tempDir(), "out");
  await assert.rejects(stagePayload({ out, build: fakeBuild(link) }), /link/);
  assert.equal(existsSync(join(out, "inventory.json")), false);
  assert.equal(readFileSync(join(outside, "keep.map"), "utf8"), "sentinel");

  const replaced = join(tempDir(), "out");
  await assert.rejects(
    stagePayload({
      out: replaced,
      build: async () => {
        mkdirSync(replaced);
        symlinkSync(outside, join(replaced, "sidecar"), "junction");
      },
    }),
    /link/,
  );
  assert.equal(readFileSync(join(outside, "keep.map"), "utf8"), "sentinel");
});

test("refuses_env_and_key_files", async () => {
  for (const relative of [
    "agent/.env",
    "agent/services/agent/.ENV.local",
    "agent/node_modules/express/prod.env",
    "agent/.npmrc",
    "agent/x.pem",
    "agent/node_modules/express/test/x.key",
    "agent/identity.p12",
    "agent/identity.PFX",
    "agent/.netrc",
    "agent/.git-credentials",
  ]) {
    await assert.rejects(
      stageWith((sidecar) => put(sidecar, relative)),
      (error) => error.message.includes(`sidecar/${relative}`),
      relative,
    );
  }
});

test("refuses_service_account_json", async () => {
  const account = JSON.stringify({ type: "service_account", private_key: "synthetic-not-a-key" });
  for (const [relative, content] of [
    ["agent/serviceAccountKey.json", "{}"],
    ["agent/my-app-firebase-adminsdk-abc.json", "{}"],
    ["agent/services/agent/config/renamed.json", account],
    ["agent/node_modules/express/renamed.JSON", `\uFEFF${account}`],
  ]) {
    await assert.rejects(
      stageWith((sidecar) => put(sidecar, relative, content)),
      (error) => error.message.includes(`sidecar/${relative}`) && !error.message.includes("synthetic-not-a-key"),
      relative,
    );
  }
});

test("refuses_helper_executables", async () => {
  for (const relative of [
    "agent/node_modules/nodemon/bin/windows-kill.exe",
    "agent/helper.EXE",
    "agent/node.exe",
    "agent/node_modules/express/node/node.exe",
    "agent/node_modules/express/a.com",
    "agent/node_modules/express/a.scr",
    "agent/node_modules/express/a.Dll",
    "agent/node_modules/express/a.cpl",
    "agent/node_modules/express/a.sys",
    "agent/node_modules/express/a.msi",
    "agent/node_modules/express/a.msp",
    "agent/node_modules/express/a.bat",
    "agent/node_modules/express/a.CMD",
    "agent/node_modules/express/a.ps1",
    "agent/node_modules/express/a.psm1",
    "agent/node_modules/express/a.vbs",
    "agent/node_modules/express/a.vbe",
    "agent/node_modules/express/a.jse",
    "agent/node_modules/express/a.wsf",
    "agent/node_modules/express/a.wsh",
    "agent/node_modules/express/a.hta",
  ]) {
    await assert.rejects(
      stageWith((sidecar) => put(sidecar, relative)),
      (error) => /helper executable/.test(error.message) && error.message.endsWith(`sidecar/${relative}`),
      relative,
    );
  }
  // The runtime itself, native modules, build-removed shims and look-alike names stay allowed.
  await stageWith((sidecar) => {
    put(sidecar, "agent/node_modules/express/binding.node");
    put(sidecar, "agent/node_modules/express/index.cjs");
    put(sidecar, "agent/node_modules/express/example.com/index.js");
    put(sidecar, "agent/node_modules/.bin/nodemon.cmd");
    put(sidecar, "node/nodevars.bat");
  });
});

test("installed_development_package_is_refused", async () => {
  await assert.rejects(
    stageWith((sidecar) => put(sidecar, "agent/node_modules/nodemon/package.json", manifest("nodemon", "3.1.14"))),
    /not in the generated lockfile: node_modules\/nodemon$/,
  );
});

test("agent_lock_classifies_nodemon_as_development_only", () => {
  const backend = fileURLToPath(new URL("../../backend/", import.meta.url));
  const json = (path) => JSON.parse(readFileSync(join(backend, path), "utf8"));
  const agentPackage = json("services/agent/package.json");
  const lock = json("services/agent/package-lock.json");
  const root = lock.packages[""];

  for (const declared of [agentPackage, root]) {
    assert.equal(declared.dependencies.nodemon, undefined);
    assert.deepEqual(declared.devDependencies, { nodemon: "^3.1.14" });
  }
  assert.deepEqual(root.dependencies, agentPackage.dependencies);
  // The generated staging manifest keeps the classification that npm ci --omit=dev reads.
  const generated = withRuntimeDependencies(agentPackage, json("package-lock.json"));
  assert.deepEqual(generated.devDependencies, { nodemon: "^3.1.14" });
  assert.equal(generated.dependencies.nodemon, undefined);

  const resolveFrom = (from, name) => {
    for (let base = from; ; base = base.slice(0, Math.max(0, base.lastIndexOf("/node_modules/")))) {
      const path = `${base ? `${base}/` : ""}node_modules/${name}`;
      if (lock.packages[path] || !base) return lock.packages[path] ? path : null;
    }
  };
  const reachable = (names) => {
    const seen = new Set();
    const queue = names.map((name) => resolveFrom("", name));
    while (queue.length) {
      const path = queue.pop();
      if (!path || seen.has(path)) continue;
      seen.add(path);
      const { dependencies, optionalDependencies, peerDependencies } = lock.packages[path];
      for (const name of Object.keys({ ...dependencies, ...optionalDependencies, ...peerDependencies })) {
        queue.push(resolveFrom(path, name));
      }
    }
    return seen;
  };
  const production = reachable(Object.keys(root.dependencies));
  const development = reachable(Object.keys(root.devDependencies));
  assert.ok(development.has("node_modules/nodemon"));
  assert.equal(production.has("node_modules/nodemon"), false);
  for (const [path, entry] of Object.entries(lock.packages)) {
    if (!path) continue;
    assert.equal(Boolean(entry.dev), !production.has(path), path);
  }
});

test("requires_node_license_and_entry", async () => {
  for (const relative of ["node/node.exe", "node/LICENSE", "agent/index.js"]) {
    await assert.rejects(
      stageWith((sidecar) => rmSync(join(sidecar, relative))),
      (error) => error.message.includes(`sidecar/${relative}`),
      relative,
    );
  }
});

test("refuses_long_or_non_ascii_paths", async () => {
  const exact = `agent/${"a".repeat(70)}/${"b".repeat(88)}`;
  assert.equal(exact.length, 165);
  await stageWith((sidecar) => put(sidecar, exact));

  await assert.rejects(stageWith((sidecar) => put(sidecar, `${exact}c`)), /165 characters/);
  await assert.rejects(stageWith((sidecar) => put(sidecar, "agent/caf\u00e9.js")), /non-ASCII/);
  await assert.rejects(
    stageWith((sidecar) => mkdirSync(join(sidecar, "agent", "\u65e5"))),
    /non-ASCII/,
  );
});

test("existing_out_is_refused", async () => {
  const parent = tempDir();
  const directory = join(parent, "dir");
  put(directory, "sidecar/agent/index.js.map", "untouched");
  const file = put(parent, "file", "untouched");
  const build = fakeBuild();

  for (const out of [directory, file]) {
    await assert.rejects(stagePayload({ out, build }), /already exists/);
  }

  assert.equal(build.calls, 0);
  assert.equal(readFileSync(join(directory, "sidecar/agent/index.js.map"), "utf8"), "untouched");
  assert.equal(readFileSync(file, "utf8"), "untouched");
});

test("unsafe_or_redirected_out_is_refused_before_build", async () => {
  const parent = tempDir();
  const target = join(parent, "target");
  mkdirSync(target);
  symlinkSync(target, join(parent, "link"), "junction");
  symlinkSync(join(parent, "gone"), join(parent, "dangling"), "junction");
  const file = put(parent, "file");
  const build = fakeBuild();
  const refused = [
    [undefined, /Usage/],
    [join(parent, "link", "new"), /link/],
    [join(parent, "link", "deeper", "new"), /link/],
    [join(parent, "dangling"), /already exists/],
    [join(file, "new"), /not a directory/],
    [join(parent, "trailing."), /Unsafe/],
    [join(parent, "stream:name"), /Unsafe/],
    ["C:\\nexus-refused-destination\\new", /outside/],
    [`${STAGE_OUTPUT_ROOT}\\..\\nexus-refused-destination`, /outside/],
    [STAGE_OUTPUT_ROOT, /outside/],
    [realpathSync.native(tmpdir()), /outside/],
    ["\\\\localhost\\c$\\nexus-target\\stage7-out\\new", /outside/],
  ];

  for (const [out, expected] of refused) {
    await assert.rejects(stagePayload({ out, build }), expected, String(out));
  }

  assert.equal(build.calls, 0);
  assert.deepEqual(readdirSync(target), []);
});

test("real_build_is_limited_to_stage7_output", () => {
  // The guard the default (downloading) build uses: temp paths are only for substitutes.
  assert.throws(() => assertStageOutput(join(tempDir(), "out")), /outside/);
  assert.throws(() => assertStageOutput("C:\\nexus-target\\stage3\\not-an-output"), /outside/);
  assert.equal(STAGE_OUTPUT_ROOT, "C:\\nexus-target\\stage7-out");
});

test("dependencies_and_native_modules_are_recorded", async () => {
  const out = join(tempDir(), "out");
  const { root, inventory } = await stagePayload({ out, build: fakeBuild() });

  assert.equal(root, out);
  assert.deepEqual(inventory.node, { version: NODE_VERSION, archiveSha256: NODE_ARCHIVE_SHA256 });
  assert.deepEqual(inventory.dependencies, PACKAGES);
  assert.deepEqual(Object.keys(inventory.dependencies), Object.keys(PACKAGES).sort());
  assert.deepEqual(inventory.nativeModules, [
    "sidecar/agent/node_modules/@napi-rs/canvas-win32-x64-msvc/skia.win32-x64-msvc.node",
  ]);
  assert.ok(inventory.files.every((file) => file.path.startsWith("sidecar/")));
  assert.deepEqual(inventory.files, buildInventory(out).filter((file) => file.path !== "inventory.json"));
  assert.deepEqual(JSON.parse(readFileSync(join(out, "inventory.json"), "utf8")), inventory);
});

test("installed_packages_must_match_the_generated_lock", async () => {
  await assert.rejects(
    stageWith((sidecar) => lockWithout(sidecar, "node_modules/express")),
    /not in the generated lockfile: node_modules\/express$/,
  );
  await assert.rejects(
    stageWith((sidecar) => put(sidecar, "agent/node_modules/express/package.json", manifest("express", "9.9.9"))),
    /version differs from the generated lockfile: node_modules\/express$/,
  );
  await assert.rejects(
    stageWith((sidecar) => put(sidecar, "agent/node_modules/stray/index.js")),
    /without a manifest: node_modules\/stray$/,
  );
  await assert.rejects(
    stageWith((sidecar) => rmSync(join(sidecar, "agent/node_modules/ioredis"), { recursive: true })),
    /missing from the stage: node_modules\/ioredis$/,
  );
  // An optional Windows x64 binding is part of the runtime; other platforms are not.
  await assert.rejects(
    stageWith((sidecar) => rmSync(join(sidecar, "agent/node_modules/@napi-rs"), { recursive: true })),
    /missing from the stage: node_modules\/@napi-rs\/canvas-win32-x64-msvc$/,
  );
});

test("build_may_only_create_the_sidecar", async () => {
  await assert.rejects(
    stageWith((sidecar) => put(sidecar, "../stray.txt")),
    /only the sidecar directory/,
  );
});

test("npm_configuration_is_isolated_and_restored", async () => {
  const inherited = {
    npm_config_userconfig: "inherited-userconfig",
    "npm_config_//registry.invalid/:_authToken": "synthetic-token",
    npm_config_omit: "optional",
    NPM_TOKEN: "synthetic-token",
    NODE_AUTH_TOKEN: "synthetic-token",
  };
  const before = Object.fromEntries(Object.keys(inherited).map((key) => [key, process.env[key]]));
  Object.assign(process.env, inherited);
  try {
    for (const fail of [false, true]) {
      let seen;
      const build = fakeBuild(() => {
        seen = { ...process.env };
        for (const key of ["npm_config_userconfig", "npm_config_globalconfig"]) {
          assert.equal(readFileSync(seen[key], "utf8"), "", key);
        }
        assert.deepEqual(readdirSync(seen.npm_config_cache), []);
        if (fail) throw new Error("synthetic build failure");
      });
      const staging = stagePayload({ out: join(tempDir(), "out"), build });
      if (fail) await assert.rejects(staging, /synthetic build failure/);
      else await staging;

      const configured = Object.keys(seen).filter((key) => /^npm_config_|^(NPM_TOKEN|NODE_AUTH_TOKEN)$/i.test(key));
      assert.deepEqual(configured.sort(), ["npm_config_cache", "npm_config_globalconfig", "npm_config_userconfig"]);
      assert.equal(dirname(seen.npm_config_cache), dirname(seen.npm_config_userconfig));
      assert.equal(existsSync(dirname(seen.npm_config_cache)), false);
      for (const [key, value] of Object.entries(inherited)) assert.equal(process.env[key], value, key);
    }
  } finally {
    for (const [key, value] of Object.entries(before)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  }
});

test("staging_gets_an_explicit_environment_and_a_fresh_temp", async () => {
  const synthetic = {
    OPENROUTER_API_KEY: `sk-or-v1-${"0".repeat(64)}`,
    JWT_SECRET: "synthetic-secret",
    MONGO_URI: "mongodb://synthetic.invalid",
    NEXUS_CANARY_SECRET: "synthetic-canary",
    NODE_OPTIONS: "--max-old-space-size=4096",
  };
  const before = { ...process.env };
  Object.assign(process.env, synthetic);
  const parent = { ...process.env };
  try {
    for (const fail of [false, true]) {
      let seen;
      let temp;
      const build = fakeBuild(() => {
        seen = { ...process.env };
        temp = tmpdir();
        if (fail) throw new Error("synthetic build failure");
      });
      const staging = stagePayload({ out: join(tempDir(), "out"), build });
      if (fail) await assert.rejects(staging, /synthetic build failure/);
      else await staging;

      for (const key of Object.keys(synthetic)) assert.equal(key in seen, false, key);
      for (const value of Object.values(synthetic)) assert.ok(!Object.values(seen).includes(value));
      const names = Object.keys(seen).map((key) => key.toLowerCase());
      for (const name of ["path", "systemroot", "temp", "tmp"]) assert.ok(names.includes(name), name);
      assert.equal(temp, dirname(seen.npm_config_userconfig));
      assert.notEqual(temp.toLowerCase(), String(parent.TEMP).toLowerCase());
      assert.equal(existsSync(temp), false);
      assert.deepEqual({ ...process.env }, parent);
    }
  } finally {
    for (const key of Object.keys(synthetic)) delete process.env[key];
    Object.assign(process.env, before);
  }
});
