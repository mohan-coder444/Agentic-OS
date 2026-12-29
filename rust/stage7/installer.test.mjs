import assert from "node:assert/strict";
import { createHash, randomBytes } from "node:crypto";
import fs, {
  linkSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { syncBuiltinESMExports } from "node:module";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, test } from "node:test";
import { assertFrontendEnvFiles, buildFrontend } from "../../desktop/build-tauri.mjs";
import {
  STAGE7_TARGET,
  bundleConfig,
  bundleEnv,
  cargoEnv,
  checkBuildGuards,
  checkScript,
  copyBundleInputs,
  installManifest,
} from "./build-installer.mjs";
import { STAGE_OUTPUT_ROOT } from "./stage-payload.mjs";
import { checkImages, scanSecrets, verifyPayload } from "./verify-payload.mjs";

// Synthetic files under the temp directory only. Nothing is built, downloaded or
// started, and nothing is written under the real output or target directories.
const here = dirname(fileURLToPath(import.meta.url));
const repo = resolve(here, "..", "..");
const read = (path) => readFileSync(resolve(repo, path), "utf8").replace(/\r\n/g, "\n");
const template = () => read("rust/stage7/nsis/installer.nsi");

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

const digest = (content) => createHash("sha256").update(content).digest("hex");

const PUBLIC_ENV = [
  "VITE_FIREBASE_API_KEY=fake-api-key",
  "VITE_FIREBASE_AUTH_DOMAIN=fake.example.invalid",
  "VITE_FIREBASE_PROJECT_ID=fake-project",
  "VITE_FIREBASE_APP_ID=1:000:web:000",
  "",
].join("\n");

function fixtureRoot(extra = "") {
  const root = tempDir();
  put(root, "frontend/.env", PUBLIC_ENV + extra);
  return root;
}

test("overlay_pins_names_and_nsis", () => {
  const overlay = JSON.parse(read("rust/stage7/tauri.stage7.conf.json"));
  assert.equal(overlay.productName, "Nexus AI Desktop");
  assert.equal("identifier" in overlay, false);
  assert.equal("app" in overlay, false);
  assert.deepEqual(overlay.bundle.targets, ["nsis"]);
  assert.equal(overlay.bundle.useLocalToolsDir, true);
  assert.equal(overlay.bundle.windows.webviewInstallMode.type, "embedBootstrapper");
  assert.equal(overlay.bundle.windows.nsis.installMode, "currentUser");
  assert.equal(
    resolve(repo, "desktop/src-tauri", overlay.bundle.windows.nsis.template),
    resolve(here, "nsis/installer.nsi")
  );
  const base = JSON.parse(read("desktop/src-tauri/tauri.conf.json"));
  assert.equal(base.identifier, "com.nexusai.desktop");
  assert.equal(JSON.parse(read("rust/stage7/package.json")).devDependencies["@tauri-apps/cli"], "2.11.4");
});

test("template_installs_no_helper_binaries", () => {
  assert.doesNotMatch(template(), /\{\{#each binaries\}\}/);
});

test("template_has_fixed_directory_and_no_launch", () => {
  const script = template();
  const fixed = 'StrCpy $INSTDIR "$LOCALAPPDATA\\Programs\\Nexus AI Desktop"';
  for (const name of [".onInit", "un.onInit"]) {
    const body = script.split(`\nFunction ${name}\n`)[1].split("\nFunctionEnd")[0];
    assert.ok(body.includes(fixed), `${name} fixes the directory`);
    // An unconditional assignment is what discards /D= and _?=.
    assert.doesNotMatch(body, /\$INSTDIR ==/);
  }
  assert.doesNotMatch(script, /RestorePreviousInstallLocation/);
  assert.doesNotMatch(script, /MUI_PAGE_DIRECTORY/);
  assert.doesNotMatch(script, /RunMainBinary|MUI_FINISHPAGE_RUN|RunAsUser|\.onInstSuccess/);
});

test("desktop_binary_is_declared_as_main", () => {
  const bins = read("desktop/src-tauri/Cargo.toml").split("[[bin]]").slice(1);
  const main = bins.find((block) => /^\s*name = "nexus-ai-desktop"$/m.test(block));
  assert.ok(main, "the Tauri CLI needs an explicit [[bin]] to find the main binary");
  assert.match(main, /^path = "src\/main\.rs"$/m);
});

const FIXTURE = ".superpowers/sdd/2026-12-28-stage-7-installer/fixture-root";
const MARKED_ENV = `# SYNTHETIC FIXTURE\n${PUBLIC_ENV}`;
const enough = 8 * 1024 ** 3;

// A temp checkout, target and output root for the guard. Nothing real is read.
function guardWorld() {
  const base = tempDir();
  const repoRoot = join(base, "repo");
  const targetRoot = join(base, "target");
  const outputRoot = join(base, "out");
  const root = join(repoRoot, FIXTURE);
  put(root, "frontend/.env", MARKED_ENV);
  const check = (changes = {}, free = enough, dir = outputRoot) =>
    checkBuildGuards({ NEXUS_TEST_ROOT: root, ...changes }, free, dir, { repoRoot, targetRoot, outputRoot });
  return { base, repoRoot, targetRoot, outputRoot, root, check };
}

// Every path the action hands to the file system.
function touchedPaths(t, action) {
  const seen = [];
  const spy = (owner, name) => {
    const real = owner[name];
    t.mock.method(owner, name, (path, ...rest) => {
      seen.push(`${name} ${String(path).toLowerCase()}`);
      return real(path, ...rest);
    });
  };
  spy(fs.realpathSync, "native");
  for (const name of ["existsSync", "lstatSync", "openSync", "readFileSync", "readdirSync", "statSync"]) spy(fs, name);
  syncBuiltinESMExports();
  try {
    action();
  } finally {
    t.mock.restoreAll();
    syncBuiltinESMExports();
  }
  return seen;
}

const junction = (path, target) => {
  mkdirSync(dirname(path), { recursive: true });
  symlinkSync(target, path, "junction");
};

test("guards_refuse_stage5_output_low_disk_and_local_target", () => {
  const { repoRoot, check } = guardWorld();

  check();
  check({ CARGO_TARGET_DIR: "C:\\nexus-target\\stage3" });
  check({ CARGO_TARGET_DIR: STAGE7_TARGET });

  for (const dir of ["C:\\nexus-target\\stage3\\release", "C:\\nexus-target\\stage3\\stage7", tempDir()]) {
    assert.throws(() => check({}, enough, dir), /outside/);
  }
  assert.ok(!STAGE_OUTPUT_ROOT.startsWith(tmpdir()));
  for (const target of ["C:\\nexus-target\\stage3\\release", join(repoRoot, "target")]) {
    assert.throws(() => check({ CARGO_TARGET_DIR: target }), /CARGO_TARGET_DIR/);
  }
  for (const name of [
    "CARGO_BUILD_TARGET_DIR",
    "CARGO_BUILD_BUILD_DIR",
    "CARGO_BUILD_TARGET",
    "CARGO_ENCODED_RUSTFLAGS",
  ]) {
    assert.throws(() => check({ [name]: "x" }), new RegExp(name));
  }
  assert.throws(() => check({}, enough - 1), /8 GiB/);
  assert.throws(() => check({ NEXUS_TEST_ROOT: undefined }), /NEXUS_TEST_ROOT/);
  assert.throws(() => check({ NEXUS_TEST_ROOT: "relative/root" }), /NEXUS_TEST_ROOT/);
  assert.throws(() => check({ NEXUS_TEST_ROOT: tempDir() }), /NEXUS_TEST_ROOT/);
  mkdirSync(join(repoRoot, "desktop/src-tauri/target"), { recursive: true });
  assert.throws(() => check(), /desktop[\\/]src-tauri[\\/]target/);
});

test("guards_accept_only_the_synthetic_fixture_root", (t) => {
  const { base, root, check } = guardWorld();
  const touched = touchedPaths(t, () => assert.equal(check().root, root));
  assert.ok(touched.includes(`readFileSync ${join(root, "frontend", ".env").toLowerCase()}`), "the spy sees reads");
  assert.equal(check({ NEXUS_TEST_ROOT: `${root.toUpperCase()}\\` }).root, root);

  // Same content and marker as the fixture, so only its path can refuse it.
  for (const name of ["foreign-root", "fixture-root-copy"]) {
    const foreign = join(base, name);
    put(foreign, "frontend/.env", MARKED_ENV);
    const seen = touchedPaths(t, () =>
      assert.throws(() => check({ NEXUS_TEST_ROOT: foreign }), /NEXUS_TEST_ROOT must be the synthetic fixture/)
    );
    assert.deepEqual(seen.filter((path) => path.includes(basename(foreign).toLowerCase())), []);
  }
});

test("guards_refuse_a_linked_or_unmarked_fixture", (t) => {
  const refuses = (arrange, expected) => {
    const world = guardWorld();
    const sentinel = join(world.base, "sentinel");
    put(sentinel, "frontend/.env", MARKED_ENV);
    put(sentinel, ".env", MARKED_ENV);
    arrange(world, sentinel);
    const seen = touchedPaths(t, () => assert.throws(() => world.check(), expected));
    assert.deepEqual(seen.filter((path) => path.startsWith("readFileSync") && path.endsWith(".env")), []);
  };
  refuses(({ root }, sentinel) => {
    rmSync(root, { recursive: true });
    junction(root, sentinel);
  }, /link/);
  refuses(({ root }, sentinel) => {
    rmSync(join(root, "frontend"), { recursive: true });
    junction(join(root, "frontend"), join(sentinel, "frontend"));
  }, /link/);
  refuses(({ root }, sentinel) => {
    rmSync(join(root, "frontend", ".env"));
    junction(join(root, "frontend", ".env"), sentinel);
  }, /link/);
  refuses(({ root }, sentinel) => {
    rmSync(join(root, "frontend", ".env"));
    linkSync(join(sentinel, ".env"), join(root, "frontend", ".env"));
  }, /hard link/);

  const { root, check } = guardWorld();
  put(root, "frontend/.env", PUBLIC_ENV);
  assert.throws(() => check(), /NEXUS_TEST_ROOT .*SYNTHETIC FIXTURE/);
  rmSync(join(root, "frontend", ".env"));
  assert.throws(() => check(), /NEXUS_TEST_ROOT/);
});

test("guards_refuse_redirected_build_destinations", (t) => {
  const release = "x86_64-pc-windows-msvc/release";
  const places = [
    ["targetRoot", ""],
    ["targetRoot", "release"],
    ["targetRoot", "release/build/deep/er"],
    ["targetRoot", release],
    ["targetRoot", `${release}/deps`],
    ["targetRoot", `${release}/nexus-ai-desktop.exe`],
    ["targetRoot", `${release}/bundle/nsis`],
    ["targetRoot", `${release}/nsis/x64`],
    ["targetRoot", ".tauri/NSIS"],
    ["repoRoot", "frontend/dist"],
    ["repoRoot", "frontend/dist/assets"],
    ["repoRoot", "frontend/node_modules"],
    ["repoRoot", "frontend/node_modules/.vite"],
    ["repoRoot", "frontend/node_modules/.vite-temp"],
    ["repoRoot", "frontend/.env.desktop"],
    ["repoRoot", "desktop/src-tauri/Cargo.toml"],
    ["repoRoot", "desktop/src-tauri/gen/schemas"],
    ["repoRoot", "desktop/src-tauri/target"],
    ["repoRoot", "rust/stage7"],
    ["outputRoot", ""],
    ["outputRoot", "Nexus-AI-Setup.exe"],
  ];
  for (const [base, path] of places) {
    const world = guardWorld();
    const sentinel = join(world.base, "sentinel");
    put(sentinel, "nexus-ai-desktop.exe", "live");
    const link = resolve(world[base], path);
    junction(link, sentinel);
    const seen = touchedPaths(t, () =>
      assert.throws(() => world.check(), /link|already holds|local target/, `${base}/${path}`)
    );
    const below = `${link}${sep}`.toLowerCase();
    assert.deepEqual(seen.filter((entry) => entry.includes(below)), [], `${base}/${path} was followed`);
  }

  // A dangling link must not pass as an absent file.
  const world = guardWorld();
  junction(join(world.outputRoot, "SHA256SUMS"), join(world.base, "gone"));
  assert.throws(() => world.check(), /already holds SHA256SUMS/);
});

test("guards_refuse_hard_links_that_leave_a_destination", () => {
  const exe = "x86_64-pc-windows-msvc/release/nexus-ai-desktop.exe";
  for (const [base, path] of [
    ["targetRoot", exe],
    ["repoRoot", "frontend/dist/index.html"],
    ["repoRoot", "desktop/src-tauri/Cargo.toml"],
  ]) {
    const world = guardWorld();
    const live = put(world.base, "sentinel/live.bin", "live");
    mkdirSync(dirname(join(world[base], path)), { recursive: true });
    linkSync(live, join(world[base], path));
    assert.throws(() => world.check(), /hard link/, path);
  }
  // cargo hard-links its own outputs inside the target.
  const { targetRoot, check } = guardWorld();
  const built = put(targetRoot, "release/deps/tool.exe", "tool");
  linkSync(built, join(targetRoot, "release/tool.exe"));
  check();
});

test("child_envs_are_allowlisted_and_isolate_the_target", () => {
  const inherited = {
    Path: "C:\\tools",
    SystemRoot: "C:\\Windows",
    USERPROFILE: "C:\\Users\\someone",
    CARGO_TARGET_DIR: "C:\\nexus-target\\stage3",
    RUSTFLAGS: "-C debuginfo=2",
    VITE_SECRET: "canary",
    OPENAI_API_KEY: "canary",
    TAURI_SIGNING_PRIVATE_KEY: "canary",
  };
  for (const env of [cargoEnv(inherited), bundleEnv(inherited)]) {
    assert.equal(env.CARGO_TARGET_DIR, STAGE7_TARGET);
    assert.equal(env.CARGO_BUILD_BUILD_DIR, STAGE7_TARGET);
    assert.equal(env.CARGO_BUILD_JOBS, "2");
    assert.equal(env.CARGO_INCREMENTAL, "0");
    assert.equal(env.CARGO_PROFILE_RELEASE_DEBUG, "0");
    assert.equal(env.RUSTFLAGS, "-C target-feature=+crt-static");
    assert.equal(env.PATH, `${dirname(process.execPath)};C:\\tools`);
    assert.equal(env.SystemRoot, "C:\\Windows");
    assert.ok(!Object.values(env).includes("canary"));
  }
  assert.equal(STAGE7_TARGET, "C:\\nexus-target\\stage3\\stage7");
});

test("frontend_build_rejects_env_files_and_drops_vite_vars", async () => {
  const frontend = tempDir();
  put(frontend, ".env.example", "VITE_SERVER_URL=\nANYTHING=1\n");
  put(frontend, ".env.desktop", "# comment\nVITE_SERVER_URL=http://localhost:8005\n");
  assertFrontendEnvFiles(frontend);

  const canary = `canary-${randomBytes(8).toString("hex")}`;
  const root = fixtureRoot(`VITE_FIREBASE_PRIVATE_KEY=${canary}\nSERVER_SECRET=${canary}\n`);
  const calls = [];
  const logs = [];
  await buildFrontend({
    env: {
      NEXUS_TEST_ROOT: root,
      VITE_SECRET: canary,
      vite_lower: canary,
      VITE_FIREBASE_APP_ID: canary,
      KEPT: "yes",
    },
    frontendDir: frontend,
    run: async (...args) => calls.push(args),
    guardDist: async () => {},
    log: (line) => logs.push(line),
  });
  assert.equal(calls.length, 1);
  const env = calls[0][3];
  assert.deepEqual(
    Object.keys(env).filter((key) => key.toUpperCase().startsWith("VITE_")).sort(),
    ["VITE_FIREBASE_API_KEY", "VITE_FIREBASE_APP_ID", "VITE_FIREBASE_AUTH_DOMAIN", "VITE_FIREBASE_PROJECT_ID"]
  );
  assert.equal(env.VITE_FIREBASE_APP_ID, "1:000:web:000");
  assert.equal(env.KEPT, "yes");
  assert.ok(!JSON.stringify([env, calls[0].slice(0, 3), logs]).includes(canary));

  for (const name of [".env", ".env.local", ".env.desktop.local", ".env.production"]) {
    const directory = tempDir();
    put(directory, name, "VITE_X=1\n");
    assert.throws(() => assertFrontendEnvFiles(directory), new RegExp(name.replaceAll(".", "\\.")));
  }
  for (const content of [
    "VITE_SERVER_URL=http://localhost:8005\nVITE_OTHER=1\n",
    "export VITE_OTHER=1\n",
    "VITE_SERVER_URL=http://${OPENAI_API_KEY}\n",
  ]) {
    const directory = tempDir();
    put(directory, ".env.desktop", content);
    assert.throws(() => assertFrontendEnvFiles(directory), /\.env\.desktop/);
  }
});

test("verify_payload_reports_drift", () => {
  const root = tempDir();
  put(root, "a.txt", "same");
  put(root, "sidecar/b.txt", "changed!");
  put(root, "sidecar/extra.txt", "extra");
  put(root, "$PLUGINSDIR/x.dll", "plugin");
  const entry = (path, content) => ({ path, size: content.length, sha256: digest(content) });
  const inventory = {
    files: [entry("a.txt", "same"), entry("sidecar/b.txt", "original"), entry("sidecar/c.txt", "gone")],
  };
  assert.deepEqual(verifyPayload(root, inventory), {
    missing: ["sidecar/c.txt"],
    unexpected: ["$PLUGINSDIR/x.dll", "sidecar/extra.txt"],
    changed: ["sidecar/b.txt"],
  });
});

test("scan_finds_known_values_and_private_keys", () => {
  const root = tempDir();
  const canary = `canary-${randomBytes(12).toString("hex")}`;
  const body = "A".repeat(64);
  const publicKey = `AIza${"b".repeat(35)}`;
  put(root, "plain.bin", `x${canary}y`);
  put(root, "wide.bin", Buffer.from(`x${canary}y`, "utf16le"));
  put(root, "key.js", `const k = "-----BEGIN PRIVATE KEY-----\\n${body}\\n-----END PRIVATE KEY-----";`);
  put(root, "parser.js", 'const HEADER = "-----BEGIN PRIVATE KEY-----";');
  put(root, "atlas.js", "mongodb+srv://admin:hunter22@cluster0.ab1cd.mongodb.net/db");
  put(root, "readme.md", "mongodb+srv://<user>:<password>@cluster0.example.mongodb.net");
  put(root, "token.js", `ghp_${"a".repeat(36)}`);
  // The documentation key AWS publishes, which @aws-sdk ships in its typings.
  put(root, "aws-docs.d.ts", 'AccessKeyId: "AKIAIOSFODNN7EXAMPLE"');
  put(root, "aws.js", `"AKIA${"Q".repeat(16)}"`);
  put(root, "google.js", `"AIza${"c".repeat(35)}"`);
  put(root, "public.js", `"${publicKey}"`);
  put(root, "account.json", '{"type":"service_account","private_key":"x"}');
  put(root, "nested/credentials.json", "{}");
  put(root, "nested/.env", "A=1");
  put(root, "nested/id_ed25519", "x");

  const findings = scanSecrets(root, [canary], { allowed: [publicKey] });
  assert.deepEqual(
    findings.map(({ file, rule }) => `${file} ${rule}`),
    [
      "account.json service-account",
      "atlas.js atlas-credential",
      "aws.js provider-token",
      "google.js google-api-key",
      "key.js private-key",
      "nested/.env credential-file",
      "nested/credentials.json credential-file",
      "nested/id_ed25519 credential-file",
      "plain.bin known-value",
      "token.js provider-token",
      "wide.bin known-value",
    ]
  );
  assert.ok(findings.every((finding) => Object.keys(finding).join() === "file,rule"));
  assert.ok(!JSON.stringify(findings).includes(canary));
});

// The smallest PE32+ image with one section and an import table.
function peImage(dlls) {
  const image = Buffer.alloc(0x600);
  image.write("MZ");
  image.writeUInt32LE(0x80, 0x3c);
  image.write("PE\0\0", 0x80);
  image.writeUInt16LE(0x8664, 0x84);
  image.writeUInt16LE(1, 0x86);
  image.writeUInt16LE(240, 0x94);
  const optional = 0x98;
  image.writeUInt16LE(0x20b, optional);
  image.writeUInt32LE(16, optional + 108);
  image.writeUInt32LE(0x1000, optional + 120);
  const section = optional + 240;
  image.writeUInt32LE(0x400, section + 8);
  image.writeUInt32LE(0x1000, section + 12);
  image.writeUInt32LE(0x400, section + 16);
  image.writeUInt32LE(0x200, section + 20);
  dlls.forEach((name, index) => {
    image.writeUInt32LE(0x1100 + index * 32, 0x200 + index * 20 + 12);
    image.write(`${name}\0`, 0x300 + index * 32);
  });
  return image;
}

test("pe_imports_reject_dynamic_crt_and_unapproved_images", () => {
  const root = tempDir();
  put(root, "app.exe", peImage(["KERNEL32.dll"]));
  put(root, "addon.node", peImage(["KERNEL32.dll", "VCRUNTIME140_1.dll", "MSVCP140.dll"]));
  put(root, "hidden.dat", peImage(["KERNEL32.dll"]));
  put(root, "text.node", "not an image");
  const { images, problems } = checkImages(root, ["app.exe", "addon.node", "text.node", "gone.exe"]);
  assert.deepEqual(problems, [
    { file: "addon.node", rule: "dynamic-crt" },
    { file: "gone.exe", rule: "missing-image" },
    { file: "hidden.dat", rule: "unapproved-image" },
    { file: "text.node", rule: "not-a-pe64-image" },
  ]);
  assert.deepEqual(images.find((image) => image.file === "app.exe").imports, ["kernel32.dll"]);
});

test("install_manifest_lists_every_payload_file", () => {
  assert.equal(
    installManifest(["sidecar/node/node.exe", "sidecar/agent/index.js"]),
    "install-manifest.txt\r\nnexus-ai-desktop.exe\r\nsidecar\\agent\\index.js\r\nsidecar\\node\\node.exe\r\n"
  );
  assert.throws(() => installManifest(["sidecar/é.js"]), /ASCII/);
  assert.throws(() => installManifest(["sidecar/../x"]), /relative/);
});

test("generated_script_must_install_exactly_the_inventory", () => {
  const mainBinary = "C:\\t\\release\\nexus-ai-desktop.exe";
  const sources = new Map([
    ["sidecar/agent/index.js", "C:\\s\\sidecar\\agent\\index.js"],
    ["install-manifest.txt", "C:\\w\\install-manifest.txt"],
  ]);
  const lines = [
    `!define MAINBINARYSRCPATH "${mainBinary}"`,
    '  File "${MAINBINARYSRCPATH}"',
    '  File /a "/oname=sidecar\\\\agent\\index.js" "C:\\s\\sidecar/agent/index.js"',
    '  File /a "/oname=install-manifest.txt" "C:\\w\\install-manifest.txt"',
    '  File "/oname=$TEMP\\MicrosoftEdgeWebview2Setup.exe" "${WEBVIEW2BOOTSTRAPPERPATH}"',
  ];
  const check = (script) => checkScript(script.join("\n"), { mainBinary, sources });
  check(lines);
  assert.throws(() => check(lines.slice(0, -2)), /does not install/);
  assert.throws(() => check([...lines, '  File /a "/oname=helper.exe" "C:\\h.exe"']), /helper\.exe/);
  assert.throws(() => check([...lines, lines[2]]), /twice/);
  assert.throws(() => check([...lines, '  File /r "C:\\s\\*"']), /Unexpected File/);
  assert.throws(() => check([...lines, '  File "C:\\h.exe"']), /Unexpected File/);
  assert.throws(() => check(lines.map((line) => line.replace("C:\\w\\", "C:\\other\\"))), /source/);
  assert.throws(() => check(lines.map((line) => line.replace("C:\\t\\release", "C:\\x"))), /main binary/);
});

// `tauri bundle` drops the drive letter of resource and icon paths.
test("bundle_inputs_are_copied_beside_the_tauri_project", () => {
  const source = tempDir();
  const parent = tempDir();
  put(source, "sidecar/agent/index.js", "agent");
  const manifest = put(source, "install-manifest.txt", "manifest");
  const icon = put(source, "out/icon.ico", "icon");
  const inputs = copyBundleInputs(parent, { sidecar: join(source, "sidecar"), manifest, icon });
  assert.equal(dirname(inputs.root), parent);
  assert.equal(readFileSync(join(inputs.root, "sidecar", "agent", "index.js"), "utf8"), "agent");
  const config = bundleConfig("1.2.3", inputs);
  const paths = [...Object.keys(config.bundle.resources), ...config.bundle.icon, config.bundle.windows.nsis.installerIcon];
  assert.equal(paths.length, 4);
  for (const path of paths) assert.ok(resolve(path).startsWith(inputs.root), path);
  assert.deepEqual(Object.values(config.bundle.resources), ["sidecar/", "install-manifest.txt"]);
  assert.match(read("rust/stage7/build-installer.mjs"), /copyBundleInputs\(here, /);
});
