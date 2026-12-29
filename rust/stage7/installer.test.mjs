import assert from "node:assert/strict";
import { createHash, randomBytes } from "node:crypto";
import fs, {
  existsSync,
  linkSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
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
  cargoBuild,
  cargoEnv,
  checkAndPublish,
  checkBuildGuards,
  checkScript,
  copyBundleInputs,
  installManifest,
  installRootLimit,
  parseArguments,
  reportingLeftovers,
  signature,
  sourceState,
  tauriBundle,
  toolRecords,
} from "./build-installer.mjs";
import * as builder from "./build-installer.mjs";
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

// Setup binary-searches this list without regard to case. Any other order, or
// two names for one file, would let it miss a file or count one twice.
test("manifest_is_searchable_and_has_no_aliases", () => {
  assert.equal(
    installManifest(["sidecar/b_.js", "sidecar/Bz.js", "sidecar/a.js"]).split("\r\n").slice(2, 5).join(),
    "sidecar\\a.js,sidecar\\Bz.js,sidecar\\b_.js"
  );
  assert.throws(() => installManifest(["sidecar/A.js", "sidecar/a.js"]), /twice/);
  assert.throws(() => installManifest(["Uninstall.exe"]), /reserved/);
  for (const path of ["sidecar/x.", "sidecar/x /y", "sidecar/LONGNA~1.js", "a/b:c", "a/b?.js", "a/*", "a/CON", "a/nul.txt"]) {
    assert.throws(() => installManifest([path]), /relative/, path);
  }
  assert.throws(() => installManifest([`sidecar/${"x".repeat(240)}`]), /long/);
});

// NSIS is not long-path aware. A profile folder too long for the deepest file
// under "<install>.new" or ".old" has to be refused before anything is written.
test("long_profile_folders_are_refused_before_any_write", () => {
  const file = `sidecar\\${"f".repeat(163)}`;
  const directory = `${"d".repeat(129)}\\x`;
  // "<root>.new\<file>" may be 259 characters.
  assert.equal(installRootLimit([file]), 259 - 1 - file.length - 4);
  // "<root>.new\<directory>" may be 247 characters.
  assert.equal(installRootLimit([directory]), 247 - 1 - 129 - 4);
  const profile = (name) => `C:\\Users\\${name}\\AppData\\Local\\Programs\\Nexus AI Desktop`;
  assert.ok(profile("a".repeat(20)).length <= installRootLimit([file, directory]));
  assert.ok(profile("a".repeat(80)).length > installRootLimit([file, directory]));

  const onInit = body(template(), ".onInit");
  assert.match(onInit, /StrLen \$0 \$INSTDIR\n\s*\$\{If\} \$0 > \$\{NEXUS_MAX_INSTDIR\}\n\s*!insertmacro NexusFail 3 /);
});

test("generated_script_must_install_exactly_the_inventory", () => {
  const mainBinary = "C:\\t\\release\\nexus-ai-desktop.exe";
  const hooks = "C:\\w\\install-safety.nsh";
  const sources = new Map([
    ["sidecar/agent/index.js", "C:\\s\\sidecar\\agent\\index.js"],
    ["install-manifest.txt", "C:\\w\\install-manifest.txt"],
  ]);
  const lines = [
    `!define MAINBINARYSRCPATH "${mainBinary}"`,
    `!include "${hooks}"`,
    '  File "/oname=$PLUGINSDIR\\nexus-new-manifest.txt" "${NEXUS_MANIFEST_SOURCE}"',
    '  File "/oname=$PLUGINSDIR\\MicrosoftEdgeWebview2Setup.exe" "${WEBVIEW2BOOTSTRAPPERPATH}"',
    '  SetOutPath "$INSTDIR.new"',
    '  File "${MAINBINARYSRCPATH}"',
    '  CreateDirectory "$INSTDIR.new\\sidecar\\agent"',
    '  File /a "/oname=sidecar\\\\agent\\index.js" "C:\\s\\sidecar/agent/index.js"',
    '  File /a "/oname=install-manifest.txt" "C:\\w\\install-manifest.txt"',
    '  WriteUninstaller "$INSTDIR.new\\uninstall.exe"',
    '  SetOutPath "$TEMP"',
  ];
  const check = (script) => checkScript(script.join("\n"), { mainBinary, sources, hooks });
  const without = (text) => lines.filter((line) => !line.includes(text));
  const plus = (...more) => [...lines.slice(0, -1), ...more, lines.at(-1)];
  check(lines);
  assert.throws(() => check(without("index.js")), /does not install/);
  assert.throws(() => check(plus('  File /a "/oname=helper.exe" "C:\\h.exe"')), /helper\.exe/);
  assert.throws(() => check(plus(lines[7])), /twice/);
  assert.throws(() => check(plus('  File /r "C:\\s\\*"')), /Unexpected File/);
  assert.throws(() => check(plus('  File "C:\\h.exe"')), /Unexpected File/);
  assert.throws(() => check(plus(lines[5])), /main binary exactly once/);
  assert.throws(() => check(without('MAINBINARYSRCPATH}"')), /main binary exactly once/);
  assert.throws(() => check(lines.map((line) => line.replace("C:\\w\\install-m", "C:\\other\\install-m"))), /source/);
  assert.throws(() => check(lines.map((line) => line.replace("C:\\t\\release", "C:\\x"))), /main binary/);
  // Anything written straight into the live directory would not be recoverable.
  assert.throws(() => check(lines.map((line) => line.replace('SetOutPath "$INSTDIR.new"', "SetOutPath $INSTDIR"))), /staging/);
  assert.throws(() => check([...lines, lines[7].replace("index.js", "late.js")]), /staging|inventory/);
  assert.throws(() => check(lines.map((line) => line.replace("$INSTDIR.new\\sidecar", "$INSTDIR\\sidecar"))), /staging/);
  assert.throws(() => check(lines.map((line) => line.replace("$INSTDIR.new\\uninstall", "$INSTDIR\\uninstall"))), /staging/);
  // The embedded list and the safety code are what Setup trusts.
  assert.throws(() => check(without("nexus-new-manifest")), /file list/);
  assert.throws(() => check(without("!include")), /safety/);
  assert.throws(() => check(lines.map((line) => line.replace(hooks, "C:\\other.nsh"))), /safety/);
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
  paths.push(config.bundle.windows.nsis.installerHooks);
  assert.equal(paths.length, 5);
  for (const path of paths) assert.ok(resolve(path).startsWith(inputs.root), path);
  assert.equal(
    readFileSync(inputs.hooks, "utf8"),
    `!define NEXUS_MANIFEST_SOURCE "${inputs.manifest}"\r\n` +
      `!define NEXUS_MAX_INSTDIR ${installRootLimit(["manifest"])}\r\n` +
      `!include "${resolve(here, "nsis/safety.nsh")}"\r\n`
  );
  assert.deepEqual(Object.values(config.bundle.resources), ["sidecar/", "install-manifest.txt"]);
  assert.match(read("rust/stage7/build-installer.mjs"), /copyBundleInputs\(here, /);
});

// Records each child instead of starting it.
function fakeRunner(reply = () => "") {
  const calls = [];
  const runner = async (command, args, options) => {
    calls.push({ command, args, options });
    return reply(command, args, options);
  };
  return { calls, runner };
}

const SECRET_ENV = {
  Path: "C:\\tools",
  SystemRoot: "C:\\Windows",
  USERPROFILE: "C:\\Users\\someone",
  OPENAI_API_KEY: "canary",
  VITE_SECRET: "canary",
  TAURI_SIGNING_PRIVATE_KEY: "canary",
  GIT_DIR: "canary",
  RUSTFLAGS: "canary",
};

test("cargo_and_bundle_get_the_triple_and_the_isolated_env", async () => {
  const { calls, runner } = fakeRunner();
  await cargoBuild({ env: SECRET_ENV, log: "cargo.log" }, runner);
  await tauriBundle({ env: SECRET_ENV, cliDir: "C:\\cli", config: "C:\\w\\bundle.json", log: "b.log" }, runner);

  const [cargo, bundle] = calls;
  assert.equal(cargo.command, "cargo");
  assert.deepEqual(cargo.args.slice(0, 5), ["build", "--release", "--locked", "--target", "x86_64-pc-windows-msvc"]);
  assert.equal(bundle.command, process.execPath);
  assert.equal(bundle.args[0], join("C:\\cli", "tauri.js"));
  assert.equal(bundle.args[bundle.args.indexOf("--target") + 1], "x86_64-pc-windows-msvc");
  assert.equal(bundle.args[bundle.args.indexOf("--bundles") + 1], "nsis");
  assert.ok(bundle.args.includes("C:\\w\\bundle.json"));
  for (const { options } of calls) {
    assert.deepEqual(options.env, cargoEnv(SECRET_ENV));
    assert.equal(options.cwd, resolve(repo, "desktop/src-tauri"));
    assert.ok(!Object.values(options.env).includes("canary"));
  }
});

test("git_runs_with_the_restricted_env_and_its_config_locations", async () => {
  const env = { ...SECRET_ENV, HOME: "C:\\home", XDG_CONFIG_HOME: "C:\\xdg" };
  for (const [status, dirty] of [["", false], [" M file\n", true]]) {
    const { calls, runner } = fakeRunner((command, args) => (args[0] === "status" ? status : "abc123\n"));
    assert.deepEqual(await sourceState(env, runner), { commit: "abc123", dirty });
    assert.equal(calls.length, 2);
    for (const { command, options } of calls) {
      assert.equal(command, "git");
      assert.equal(options.env.HOME, "C:\\home");
      assert.equal(options.env.XDG_CONFIG_HOME, "C:\\xdg");
      assert.equal(options.env.USERPROFILE, env.USERPROFILE);
      assert.ok(!Object.values(options.env).includes("canary"));
    }
  }
});

test("scan_finds_the_app_provider_tokens_without_echoing_them", () => {
  const root = tempDir();
  const tokens = {
    "openrouter.js": `sk-or-v1-${"0a".repeat(32)}`,
    "huggingface.js": `hf_${"Ab".repeat(17)}`,
    "tavily.js": `tvly-${"Cd".repeat(16)}`,
    "tavily-dev.js": `tvly-dev-${"Ef".repeat(16)}`,
  };
  for (const [name, token] of Object.entries(tokens)) put(root, name, `const key = "${token}";`);
  put(root, "names.js", "hf_hub_download(); hf_xxx; 'sk-or-v1-...'; 'tvly-YOUR_API_KEY';");

  const findings = scanSecrets(root);

  assert.deepEqual(findings.map((f) => `${f.file} ${f.rule}`), Object.keys(tokens).sort().map((n) => `${n} provider-token`));
  for (const token of Object.values(tokens)) assert.ok(!JSON.stringify(findings).includes(token));
});

// Adds a delay-load table (data directory 13) to an image from peImage.
function delayLoads(image, dlls) {
  image.writeUInt32LE(0x1200, 0x98 + 112 + 13 * 8);
  dlls.forEach((name, index) => {
    image.writeUInt32LE(0x1300 + index * 32, 0x400 + index * 32 + 4);
    image.write(`${name}\0`, 0x500 + index * 32);
  });
  return image;
}

test("delay_loaded_dynamic_crt_is_refused", () => {
  const root = tempDir();
  put(root, "app.exe", delayLoads(peImage(["KERNEL32.dll"]), ["USER32.dll", "MSVCP140.dll"]));

  const { images, problems } = checkImages(root, ["app.exe"]);

  assert.deepEqual(images[0].imports, ["kernel32.dll", "user32.dll", "msvcp140.dll"]);
  assert.deepEqual(problems, [{ file: "app.exe", rule: "dynamic-crt" }]);
});

const MICROSOFT = "Valid|CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US";

test("bootstrapper_signature_must_be_valid_and_from_microsoft", async () => {
  const file = "C:\\w\\x\\$TEMP\\boot'; strap.exe";
  const env = { SystemRoot: "C:\\Windows" };
  const check = (reply) => {
    const { calls, runner } = fakeRunner(() => reply);
    return signature(file, env, "s.log", runner).finally(() => {
      assert.equal(calls[0].options.env.NEXUS_SIGNED_FILE, file);
      assert.ok(!calls[0].args.join(" ").includes(file), "the path is not part of the command text");
    });
  };
  assert.equal((await check(MICROSOFT)).status, "Valid");
  for (const reply of [
    "NotSigned|",
    MICROSOFT.replace("Valid", "HashMismatch"),
    "Valid|CN=Microsoft Corporation, O=Other, C=US",
    "Valid|CN=x, O=Microsoft Corporation Impostor",
    "",
  ]) {
    await assert.rejects(check(reply), /not validly signed by Microsoft/, reply);
  }
});

// A synthetic finished bundle. `files` is what the installer would install.
function releaseWorld(files = {}) {
  const base = tempDir();
  const dir = (name) => {
    mkdirSync(join(base, name), { recursive: true });
    return join(base, name);
  };
  const payload = {
    "install-manifest.txt": "install-manifest.txt\r\n",
    "nexus-ai-desktop.exe": peImage(["KERNEL32.dll"]),
    "sidecar/node/node.exe": peImage(["KERNEL32.dll"]),
    "sidecar/agent/index.js": "export {};\n",
    ...files,
  };
  const internal = {
    "$PLUGINSDIR/MicrosoftEdgeWebview2Setup.exe": "bootstrapper",
    "$PLUGINSDIR/nexus-new-manifest.txt": payload["install-manifest.txt"],
    "$PLUGINSDIR/System.dll": "plugin",
    "$INSTDIR.new/uninstall.exe": "uninstaller",
  };
  const mainBinary = join(base, "target", "nexus-ai-desktop.exe");
  const sources = new Map(
    Object.keys(payload).filter((path) => path !== "nexus-ai-desktop.exe").map((path) => [path, join(base, "in", path)])
  );
  const hooks = join(base, "in", "install-safety.nsh");
  const script = [
    `!define MAINBINARYSRCPATH "${mainBinary}"`,
    `!include "${hooks}"`,
    'File "/oname=$PLUGINSDIR\\nexus-new-manifest.txt" "${NEXUS_MANIFEST_SOURCE}"',
    'SetOutPath "$INSTDIR.new"',
    'File "${MAINBINARYSRCPATH}"',
    ...[...sources].map(([to, from]) => `File /a "/oname=${to.replaceAll("/", "\\")}" "${from}"`),
    'WriteUninstaller "$INSTDIR.new\\uninstall.exe"',
  ];
  const world = { payload, internal, script, reply: MICROSOFT };
  const release = {
    version: "1.0.1",
    commit: "abc123",
    dirty: false,
    out: join(base, "out"),
    work: dir("work"),
    distDir: dir("dist"),
    scriptDir: dir("nsis"),
    bundleDir: dir("bundle"),
    setup: put(base, "bundle/setup.exe", "setup bytes"),
    mainBinary,
    sources,
    hooks,
    inventory: {
      nativeModules: [],
      files: Object.entries(payload).map(([path, content]) => ({
        path,
        size: Buffer.from(content).length,
        sha256: digest(content),
      })),
    },
    env: { SystemRoot: "C:\\Windows" },
    canaries: ["synthetic-canary-value"],
    allowed: [],
    tools: { node: "v0.0.0" },
  };
  mkdirSync(join(release.work, "logs"));
  const { calls, runner } = fakeRunner((command, args) => {
    if (args[0] !== "x") return world.reply;
    const target = args.find((arg) => arg.startsWith("-o")).slice(2);
    const staged = Object.entries(world.payload).map(([path, content]) => [`$INSTDIR.new/${path}`, content]);
    for (const [path, content] of [...staged, ...Object.entries(world.internal)]) put(target, path, content);
    return "";
  });
  const publish = () => {
    put(release.scriptDir, "installer.nsi", world.script.join("\n"));
    return checkAndPublish(release, runner);
  };
  return Object.assign(world, { release, calls, publish });
}

test("checked_release_is_published_with_its_record", async () => {
  const world = releaseWorld();
  const { release } = world;

  await world.publish();

  assert.deepEqual(readdirSync(release.out).sort(), [
    "Nexus-AI-Setup.exe", "SHA256SUMS", "build-record.json", "payload-inventory.json",
  ]);
  const record = JSON.parse(readFileSync(join(release.out, "build-record.json"), "utf8"));
  assert.match(record.label, /^LOCAL TEST BUILD/);
  assert.equal(record.commit, "abc123");
  assert.equal(record.tools.node, "v0.0.0");
  assert.deepEqual(record.tools.plugins.map((file) => file.path), ["$PLUGINSDIR/System.dll"]);
  assert.equal(record.artifact.sha256, digest("setup bytes"));
  for (const line of readFileSync(join(release.out, "SHA256SUMS"), "utf8").trim().split("\n")) {
    const [hash, name] = line.split("  ");
    assert.equal(hash, digest(readFileSync(join(release.out, name))), name);
  }
  // Extracted inside this run's work directory, and removed after publication.
  const extract = world.calls.find((call) => call.args[0] === "x");
  assert.ok(extract.args.includes(`-o${join(release.work, "x")}`));
  assert.equal(existsSync(join(release.work, "x")), false);
});

test("a_failed_check_writes_nothing_to_the_output", async () => {
  const canary = "synthetic-canary-value";
  const cases = {
    script: [(w) => w.script.push('File /a "/oname=extra.txt" "C:\\extra.txt"'), /not in the inventory/],
    drift: [(w) => (w.payload["sidecar/agent/index.js"] = "tampered"), /differs from the inventory/],
    stray: [(w) => (w.internal["stray.txt"] = "x"), /differs from the inventory/],
    "a file outside the staging directory": [
      (w) => (w.internal["sidecar/agent/index.js"] = "x"), /differs from the inventory/],
    "stray in the staging directory": [(w) => (w.internal["$INSTDIR.new/stray.txt"] = "x"), /differs from the inventory/],
    "another file list": [(w) => (w.internal["$PLUGINSDIR/nexus-new-manifest.txt"] = "other"), /file list/],
    "no file list": [(w) => delete w.internal["$PLUGINSDIR/nexus-new-manifest.txt"], /file list/],
    bootstrapper: [(w) => delete w.internal["$PLUGINSDIR/MicrosoftEdgeWebview2Setup.exe"], /does not embed/],
    signature: [(w) => (w.reply = "NotSigned|"), /not validly signed/],
    "secret in the installer": [(w) => (w.internal["$INSTDIR.new/uninstall.exe"] = canary), /Secret scan failed/],
    "secret in a log": [(w) => put(w.release.work, "logs/cargo.log", canary), /Secret scan failed/],
    "secret in dist": [(w) => put(w.release.distDir, "a.js", canary), /Secret scan failed/],
    "secret in the script folder": [(w) => put(w.release.scriptDir, "a.nsh", canary), /Secret scan failed/],
    "secret beside the bundle": [(w) => put(w.release.bundleDir, "a.log", canary), /Secret scan failed/],
  };
  for (const [name, [mutate, expected]] of Object.entries(cases)) {
    const world = releaseWorld();
    mutate(world);
    await assert.rejects(world.publish(), expected, name);
    assert.equal(existsSync(world.release.out), false, name);
  }
  const image = releaseWorld({ "nexus-ai-desktop.exe": "not an image" });
  await assert.rejects(image.publish(), /PE check failed/);
  assert.equal(existsSync(image.release.out), false);
});

test("bundle_inputs_need_room_on_the_checkout_drive", () => {
  const work = tempDir();
  put(work, "sidecar/agent/index.js", "x".repeat(1000));
  const files = {
    sidecar: join(work, "sidecar"),
    manifest: put(work, "install-manifest.txt", "y".repeat(100)),
    icon: put(work, "icon.ico", "z".repeat(10)),
  };
  const parent = tempDir();
  const needed = 1110 + 1024 ** 3;
  const asked = [];
  const created = [];
  const freeBytes = (free) => (path) => (asked.push(path), free);

  assert.throws(
    () => copyBundleInputs(parent, files, { freeBytes: freeBytes(needed - 1), created: (r) => created.push(r) }),
    /free space/
  );
  assert.deepEqual(readdirSync(parent), []);
  assert.deepEqual(created, []);
  const inputs = copyBundleInputs(parent, files, { freeBytes: freeBytes(needed), created: (r) => created.push(r) });
  assert.deepEqual(created, [inputs.root]);
  assert.deepEqual(asked, [parent, parent]);
});

test("failed_build_names_what_it_left_behind", async () => {
  const base = tempDir();
  const work = put(base, "work/file", "x");
  const out = join(base, "out");
  const lines = [];
  const scratch = [];

  await assert.rejects(
    reportingLeftovers({ scratch, out, log: (line) => lines.push(line) }, async () => {
      scratch.push(dirname(work), join(base, "never-created"));
      put(out, "Nexus-AI-Setup.exe", "partial");
      throw new Error("synthetic failure");
    }),
    /synthetic failure/
  );

  const report = lines.join("\n");
  assert.ok(report.includes(dirname(work)));
  assert.ok(report.includes(join(out, "Nexus-AI-Setup.exe")));
  assert.ok(!report.includes("never-created"));
  assert.equal(existsSync(work), true, "nothing is removed");

  lines.length = 0;
  await reportingLeftovers({ scratch: [], out, log: (line) => lines.push(line) }, async () => {});
  assert.deepEqual(lines, []);
});

test("tool_records_hash_the_toolchain_not_the_rustup_proxy", async () => {
  const base = tempDir();
  const cliDir = join(base, "node_modules", "@tauri-apps", "cli");
  put(cliDir, "package.json", '{"version":"2.11.4"}');
  put(cliDir, "tauri.js", "cli entry");
  put(base, "node_modules/@tauri-apps/cli-win32-x64-msvc/package.json", '{"version":"2.11.4"}');
  put(base, "node_modules/@tauri-apps/cli-win32-x64-msvc/cli.win32-x64-msvc.node", "cli native");
  const sysroot = join(base, "toolchain");
  const rustc = put(sysroot, "bin/rustc.exe", "real rustc");
  const cargo = put(sysroot, "bin/cargo.exe", "real cargo");
  const paths = {
    env: SECRET_ENV,
    cliDir,
    node: put(base, "node.exe", "node bytes"),
    sevenZip: put(base, "7z.exe", "7z bytes"),
    makensis: put(base, "makensis.exe", "makensis bytes"),
  };
  const { calls, runner } = fakeRunner((command, args) => {
    if (args[0] === "--print") return `${sysroot}\r\n`;
    if (command === rustc) return "rustc 1.0.0\n";
    if (command === cargo) return "cargo 1.0.0\n";
    if (command === paths.sevenZip) return "\r\n7-Zip 1.00 (x64)\r\n";
    return "v3.11\r\n";
  });

  const tools = await toolRecords(paths, runner);

  const record = (content) => ({ size: content.length, sha256: digest(content) });
  assert.equal(tools.node, process.version);
  assert.equal(tools.tauriCli, "2.11.4");
  assert.equal(tools.rustc, "rustc 1.0.0");
  assert.equal(tools.cargo, "cargo 1.0.0");
  assert.deepEqual(tools.sevenZip, { version: "7-Zip 1.00", ...record("7z bytes") });
  assert.deepEqual(tools.makensis, { version: "v3.11", ...record("makensis bytes") });
  assert.deepEqual(tools.hashes, {
    node: record("node bytes"),
    tauriCli: record("cli entry"),
    tauriCliNative: record("cli native"),
    rustc: record("real rustc"),
    cargo: record("real cargo"),
  });
  const print = calls.find((call) => call.args[0] === "--print");
  // The same directory as the build, so a toolchain override resolves alike.
  assert.equal(print.options.cwd, resolve(repo, "desktop/src-tauri"));
  assert.ok(calls.every((call) => !Object.values(call.options.env).includes("canary")));

  put(base, "node_modules/@tauri-apps/cli-win32-x64-msvc/package.json", '{"version":"2.0.0"}');
  await assert.rejects(toolRecords(paths, runner), /npm ci/);
});

const safety = () => read("rust/stage7/nsis/safety.nsh");
// Instructions only: comments are not behaviour.
const code = (text) => text.split("\n").filter((line) => !/^\s*[;#]/.test(line)).join("\n");
// The body of a Function or Section, from either file. `${un}Name` is a shared one.
function body(text, name, kind = "Function") {
  const escaped = name.replaceAll(".", "\\.");
  const match = new RegExp(`^${kind} (?:\\$\\{un\\})?${escaped}\\n([\\s\\S]*?)^${kind}End$`, "m").exec(code(text));
  assert.ok(match, `${kind} ${name}`);
  return match[1];
}
// Each pattern is found after the one before it.
function inOrder(text, patterns) {
  let from = 0;
  for (const pattern of patterns) {
    const found = pattern.exec(text.slice(from));
    assert.ok(found, `${pattern} is missing or out of order`);
    from += found.index + found[0].length;
  }
}
const WRITES = /^\s*(?:File |SetOutPath|CreateDirectory|Delete|DeleteReg\w+|WriteReg\w+|WriteUninstaller|Rename|RMDir|CreateShortcut|Call (?:un\.)?(?:RecoverInterrupted|NexusBeginTransaction|CheckOwnedInstall|SwapPayload|RemoveByManifest))/m;

// The owner's live app has this image name and data identifier.
test("never_kills_or_offers_data_deletion", () => {
  for (const text of [template(), safety()]) {
    assert.doesNotMatch(
      code(text),
      /KillProcess|CheckIfAppIsRunning|taskkill|TerminateProcess|RmDir\s+\/r|\$APPDATA\\\$\{BUNDLEID\}|\$LOCALAPPDATA\\\$\{BUNDLEID\}|DeleteAppData|deleteAppData/i
    );
    // Shared with the live app: removing it would remove that app's jump list.
    assert.doesNotMatch(code(text), /DeleteAppUserModelId/);
    assert.doesNotMatch(code(text), /REBOOTOK|\/REBOOT\b/);
    // No data folder is named at all: per-user paths stay under Programs.
    assert.equal(code(text).match(/\$(?:APPDATA|LOCALAPPDATA)(?!\\Programs\b|")[^\n]*/g), null);
    assert.doesNotMatch(code(text), /com\.nexusai|Nexus AI\\/i);
  }
});

test("running_check_precedes_any_write", () => {
  const script = template();
  for (const [name, call] of [[".onInit", "Call RefuseIfRunning"], ["un.onInit", "Call un.RefuseIfRunning"]]) {
    const before = body(script, name).split(call);
    assert.equal(before.length, 2, `${name} checks`);
    assert.doesNotMatch(before[0], WRITES);
  }
  for (const [name, call] of [
    ["EarlyChecks", "Call RefuseIfRunning"],
    ["Install", "Call RefuseIfRunning"],
    ["Uninstall", "Call un.RefuseIfRunning"],
  ]) {
    const section = body(script, name, "Section");
    assert.ok(section.includes(call), name);
    assert.doesNotMatch(section.split(call)[0], WRITES, name);
  }
  // No section that writes comes before the first check.
  assert.equal(/^Section (\w+)/m.exec(script)[1], "EarlyChecks");
  // The plugin returns 0 for running and 1 for absent. Only 1 may proceed, and
  // a failed enumeration is backed by trying to open the image for writing.
  inOrder(body(safety(), "NexusDetectRunning"), [
    /FindProcessCurrentUser "\$\{MAINBINARYNAME\}\.exe"\n\s*Pop \$0/,
    /StrCpy \$NexusRunning 1/,
    /StrCmp \$0 1 0 done/,
    /CreateFileW\(w r1, i 0x40000000/,
    /StrCpy \$NexusRunning 0/,
  ]);
  assert.match(body(safety(), "RefuseIfRunning"), /!insertmacro NexusFail 2 /);
  // And again after extraction, before the live directory is renamed.
  inOrder(body(script, "Install", "Section"), [/WriteUninstaller/, /Call NexusDetectRunning/, /Call SwapPayload/]);
});

test("no_reinstall_page_runs_the_old_uninstaller", () => {
  const script = code(template());
  assert.doesNotMatch(script, /PageReinstall|PageLeaveReinstall|Page custom|WixMode|msiexec|_\?=/);
  assert.doesNotMatch(script + code(safety()), /ExecWait[^\n]*(?:UninstallString|\$R1')|Exec(?:Shell)?[^\n]*uninstall/i);
  assert.doesNotMatch(script, /OldMainBinaryName/);
});

test("payload_is_extracted_beside_then_swapped", () => {
  const install = body(template(), "Install", "Section");
  inOrder(install, [
    /Call NexusBeginTransaction/,
    /ClearErrors/,
    /SetOutPath "\$INSTDIR\.new"/,
    /File "\$\{MAINBINARYSRCPATH\}"/,
    /CreateDirectory "\$INSTDIR\.new\\\\\{\{this\}\}"/,
    /File \/a/,
    /WriteUninstaller "\$INSTDIR\.new\\uninstall\.exe"/,
    // A working directory inside the payload would block the rename.
    /SetOutPath "\$TEMP"/,
    /\$\{If\} \$\{Errors\}\n\s*Call NexusAbandon/,
    /Call CheckComplete/,
    /Call NexusAbandon/,
    /Call SwapPayload/,
    /Call NexusRegister\n\s*\$\{If\} \$\{Errors\}\n\s*!insertmacro NexusFail 4 /,
    /StrCpy \$0 "committed"\n\s*Call NexusSetPhase/,
    /Call NexusRetireOld/,
    /Call NexusEndTransaction/,
  ]);
  // Nothing in the install section addresses the live directory itself.
  assert.doesNotMatch(install.split("Call SwapPayload")[0], /\$INSTDIR\\|SetOutPath \$INSTDIR\b/);
  inOrder(body(safety(), "SwapPayload"), [
    /StrCpy \$0 "swap"\n\s*Call NexusSetPhase/,
    /StrCpy \$0 "\$INSTDIR"\n\s*StrCpy \$1 "\$\{NEXUS_OLD\}"\n\s*Call NexusRename/,
    /Call NexusAbandon/,
    /StrCpy \$0 "\$\{NEXUS_NEW\}"\n\s*StrCpy \$1 "\$INSTDIR"\n\s*Call NexusRename/,
    /Call NexusAbandon/,
  ]);
  // A failed swap goes through the same recovery as an interrupted one.
  inOrder(body(safety(), "NexusAbandon"), [
    /StrCpy \$0 "extract"\n\s*Call NexusSetPhase/,
    /Call RecoverInterrupted/,
    /!insertmacro NexusFail 4 /,
  ]);
  inOrder(body(template(), ".onInstFailed"), [/Call RecoverInterrupted/, /SetErrorLevel 4/]);
});

test("the_transaction_is_recorded_before_extraction_and_cleared_last", () => {
  // The values first, as they show ".setup" is ours; then the lists, on disk;
  // and the phase last: a phase implies both.
  inOrder(body(safety(), "NexusBeginTransaction"), [
    // Someone else's files are neither overwritten nor later taken for ours.
    /\$\{FileExists\} "\$\{NEXUS_SETUP\}\\new\.manifest"\n\s*\$\{OrIf\} \$\{FileExists\} "\$\{NEXUS_SETUP\}\\old\.manifest"\n\s*!insertmacro NexusFail 3 /,
    /"NewVersion"/,
    /"OldVersion" "\$NexusOwnedVersion"/,
    /"NewDigest"/,
    /"OldDigest"/,
    /RegFlushKey/,
    /CreateDirectory "\$\{NEXUS_SETUP\}"/,
    /new\.manifest"\n\s*System::Call 'kernel32::CopyFileW\(w r0, w r1, i 1\)/,
    /StrCpy \$0 \$1\n\s*Call NexusFlush/,
    /old\.manifest"\n\s*System::Call 'kernel32::CopyFileW\(w r0, w r1, i 1\)/,
    /StrCpy \$0 \$1\n\s*Call NexusFlush/,
    /StrCpy \$0 "extract"\n\s*Call NexusSetPhase/,
  ]);
  inOrder(body(safety(), "NexusFlush"), [/SetFileAttributes \$0 NORMAL/, /CreateFileW\(w r0, i 0x40000000/, /FlushFileBuffers/, /!insertmacro NexusFail 4 /]);
  inOrder(body(safety(), "NexusSetPhase"), [/WriteRegStr HKCU "\$\{NEXUS_TXKEY\}" "Phase" \$0/, /RegFlushKey/]);
  inOrder(body(safety(), "NexusEndTransaction"), [
    /ReadRegStr \$0 HKCU "\$\{NEXUS_TXKEY\}" "NewVersion"\n\s*\$\{If\} \$0 == ""\n\s*Return/,
    /DeleteRegValue HKCU "\$\{NEXUS_TXKEY\}" "Phase"/,
    /RegFlushKey/,
    /new\.manifest/,
    /RMDir "\$\{NEXUS_SETUP\}"/,
    /DeleteRegKey HKCU "\$\{NEXUS_TXKEY\}"/,
  ]);
  const recover = body(safety(), "RecoverInterrupted");
  inOrder(recover, [
    /ReadRegStr \$0 HKCU "\$\{NEXUS_TXKEY\}" "Phase"/,
    // Without a record, a .new or .old directory is someone else's.
    /!insertmacro NexusFail 3 /,
    // Both trees are checked against authenticated lists before either changes.
    /old\.manifest[\s\S]*?Call \$\{un\}NexusCheckTree/,
    /new\.manifest[\s\S]*?Call \$\{un\}NexusCheckTree/,
    /Call \$\{un\}NexusRename/,
    /Call \$\{un\}NexusRegister/,
    /Call \$\{un\}NexusRetireOld/,
    /Call \$\{un\}NexusEndTransaction/,
  ]);
  assert.match(body(safety(), "NexusTryOpenList"), /Call \$\{un\}NexusHash\n\s*\$\{If\} \$1 == ""\n\s*\$\{OrIf\} \$1 != \$3/);
  inOrder(body(safety(), "NexusOpenList"), [/Call \$\{un\}NexusTryOpenList/, /!insertmacro NexusFail 3 /]);
});

test("downgrade_is_refused", () => {
  const owned = body(safety(), "CheckOwnedInstall");
  inOrder(owned, [
    // The plugin reads a malformed installed version as older than any.
    /Call NexusValidVersion\n\s*\$\{If\} \$1 != 1\n\s*!insertmacro NexusFail 3 /,
    /nsis_tauri_utils::SemverCompare "\$\{VERSION\}" \$NexusOwnedVersion\n\s*Pop \$0\n\s*\$\{If\} \$0 == "-1"\n\s*!insertmacro NexusFail 3 /,
  ]);
  assert.doesNotMatch(template() + safety(), /ALLOWDOWNGRADES/);
  // Recovery may finish a newer install first, so the version is read after it.
  inOrder(body(template(), "EarlyChecks", "Section"), [/Call RecoverInterrupted/, /Call CheckOwnedInstall/]);
});

test("only_an_owned_and_unchanged_tree_is_replaced", () => {
  inOrder(body(safety(), "CheckOwnedInstall"), [
    /Call \$\{un\}NexusCheckLocations/,
    /Call \$\{un\}NexusReadRegistration\n\s*\$\{If\} \$R2 == "foreign"\n\s*!insertmacro NexusFail 3 /,
    /\$\{If\} \$R2 != "ours"\n\s*!insertmacro NexusFail 3 /,
    /ReadRegStr \$3 HKCU "\$\{UNINSTKEY\}" "ManifestSha256"/,
    /Call \$\{un\}NexusOpenList/,
    /Call \$\{un\}NexusCheckTree/,
  ]);
  const walk = body(safety(), "NexusWalk");
  // Links are refused in both modes, before anything is read through one.
  inOrder(walk, [/GetFileAttributesW/, /& 0x400\n\s*IntCmp \$2 0 0 bad bad/, /Call \$\{un\}NexusWalk/]);
  assert.match(walk, /FindFirst \$R0 \$9 "\$NexusRoot\\\$8\*\.\*"\n\s*StrCmp \$9 "" unreadable/);
  inOrder(body(safety(), "NexusLoadList"), [/StrCSpnW/, /CompareStringOrdinal/, /IntCmp \$4 1 0 invalid invalid/]);
});

test("silent_mode_never_prompts", () => {
  for (const text of [template(), safety()]) {
    for (const line of code(text).split("\n").filter((line) => /\bMessageBox\b/.test(line))) {
      assert.match(line, /\/SD ID[A-Z]+/, line);
    }
  }
});

test("uninstall_removes_only_manifest_entries", () => {
  const section = body(template(), "Uninstall", "Section");
  assert.doesNotMatch(section, /\{\{#each resources(?:_ancestors)?\}\}|RMDir[^\n]*\$INSTDIR\\|Delete "\$INSTDIR\\(?!uninstall\.exe)/);
  inOrder(section, [
    /Call un\.RefuseIfRunning/,
    /Call un\.RecoverInterrupted/,
    /Call un\.CheckOwnedInstall/,
    /Call un\.RemoveByManifest\n\s*\$\{If\} \$NexusBad != ""\n\s*!insertmacro NexusFail 4 /,
    /IsShortcutTarget "\$SMPROGRAMS/,
    /IsShortcutTarget "\$DESKTOP/,
    /DeleteRegKey HKCU "\$\{UNINSTKEY\}"/,
  ]);
  const remove = body(safety(), "RemoveByManifest");
  const targets = remove.split("\n").filter((line) => /^\s*(?:Delete|RMDir)\b/.test(line)).map((line) => line.trim());
  assert.deepEqual(targets, [
    "Delete $0",
    'RMDir "$NexusRoot\\$8"',
    'Delete "$NexusRoot\\install-manifest.txt"',
    'Delete "$NexusRoot\\uninstall.exe"',
    'RMDir "$NexusRoot"',
  ]);
  // No recursive or wildcard removal anywhere.
  for (const text of [template(), safety()]) assert.doesNotMatch(code(text), /(?:Delete|RMDir)[^\n]*\*|RMDir \/r/i);
});

test("shortcuts_that_are_not_ours_are_left_alone", () => {
  for (const [name, path] of [
    ["CreateOrUpdateStartMenuShortcut", "$SMPROGRAMS\\${PRODUCTNAME}.lnk"],
    ["CreateOrUpdateDesktopShortcut", "$DESKTOP\\${PRODUCTNAME}.lnk"],
  ]) {
    const create = body(template(), name);
    assert.ok(create.includes(`\${If} \${FileExists} "${path}"\n`), name);
    inOrder(create, [/Return/, /SetOutPath \$INSTDIR/, /CreateShortcut/]);
  }
});

test("safety_code_adds_no_files_and_the_template_requires_it", () => {
  assert.doesNotMatch(code(safety()), /^\s*(?:File|ReserveFile|!include|!system|!execute|!addplugindir|Exec\w*)\b/m);
  inOrder(template(), [/!define ESTIMATEDSIZE/, /\{\{#if installer_hooks\}\}\n!include "\{\{installer_hooks\}\}"\n\{\{else\}\}\n\s*!error/]);
  // The private plugin folder, not a name anyone can plant a file under.
  assert.doesNotMatch(template(), /\$TEMP\\MicrosoftEdge/);
});

// Static text and ordering checks, like the rest of the NSIS tests here.
test("an_incomplete_replacement_is_not_committed", () => {
  inOrder(body(safety(), "RecoverInterrupted"), [
    /StrCpy \$NexusRoot "\$INSTDIR"\n/,
    /Call \$\{un\}NexusCheckTree\n\s*Call \$\{un\}CheckComplete\n/,
    /\$\{If\} \$NexusBad != ""\n\s*\$\{OrIf\} \$1 != \$NexusNewDigest\n/,
    /\$\{IfNot\} \$\{FileExists\} "\$\{NEXUS_OLD\}\\\*\.\*"\n\s*\$\{AndIf\} \$1 != \$NexusNewDigest\n\s*\$\{If\} \$NexusOldDigest != ""\n\s*\$\{OrIf\} \$1 != ""\n\s*!insertmacro NexusFail 3 /,
    // Back to ".new" when there is a version to restore or none was installed.
    /\$\{If\} \$\{FileExists\} "\$\{NEXUS_OLD\}\\\*\.\*"\n\s*\$\{OrIf\} \$NexusOldDigest == ""\n\s*StrCpy \$0 "\$INSTDIR"\n\s*StrCpy \$1 "\$\{NEXUS_NEW\}"/,
    /Call \$\{un\}NexusRegister\n/,
  ]);
  assert.match(body(safety(), "CheckComplete"), /StrCpy \$0 "\$NexusRoot\\\$8"/);
  inOrder(body(template(), "Install", "Section"), [/StrCpy \$NexusRoot "\$INSTDIR\.new"\n\s*Call CheckComplete/, /Call SwapPayload/]);
});

test("a_restored_version_is_registered_again", () => {
  inOrder(body(safety(), "RecoverInterrupted"), [
    /StrCpy \$0 "\$\{NEXUS_OLD\}"\n\s*StrCpy \$1 "\$INSTDIR"\n\s*Call \$\{un\}NexusRename/,
    /\$\{If\} \$NexusOldDigest != ""\n\s*Call \$\{un\}NexusRegisterPrevious/,
    /\$\{ElseIfNot\} \$\{FileExists\} "\$INSTDIR"[\s\S]*?\$R2 != "foreign"\n\s*DeleteRegKey HKCU "\$\{UNINSTKEY\}"/,
    /Call \$\{un\}RemoveByManifest/,
  ]);
  inOrder(body(safety(), "NexusRegisterPrevious"), [
    /ReadRegStr \$NexusNewVersion HKCU "\$\{NEXUS_TXKEY\}" "OldVersion"/,
    // Only over our own entry, and only when the restored list is the old one.
    /\$\{If\} \$1 != \$NexusOldDigest\n\s*\$\{OrIf\} \$R2 == "foreign"\n\s*Return/,
    /StrCpy \$NexusNewDigest \$NexusOldDigest\n\s*Call \$\{un\}NexusRegister/,
  ]);
});

test("an_empty_old_digest_matches_nothing", () => {
  assert.match(
    body(safety(), "RecoverInterrupted"),
    /\$\{If\} \$1 == \$NexusOldDigest\n\s*\$\{AndIf\} \$NexusOldDigest != ""\n\s*\$\{AndIf\} \$1 != \$NexusNewDigest/
  );
});

test("a_leftover_after_the_commit_does_not_block_uninstall", () => {
  const recover = body(safety(), "RecoverInterrupted");
  assert.match(
    recover,
    /\$\{If\} \$NexusPhase != "committed"\n\s*\$\{AndIf\} \$\{FileExists\} "\$\{NEXUS_OLD\}\\\*\.\*"\n\s*StrCpy \$0 "\$\{NEXUS_SETUP\}\\old\.manifest"/
  );
  inOrder(recover, [
    /Call \$\{un\}NexusRetireOld\n\s*\$\{If\} \$NexusBad != ""\n\s*!if "\$\{un\}" == ""\n\s*!insertmacro NexusFail 4 /,
    /!else\n\s*DetailPrint [^\n]*\n\s*Return\n\s*!endif/,
    /Call \$\{un\}NexusEndTransaction/,
  ]);
});

test("cleanup_after_the_commit_cannot_report_that_nothing_changed", () => {
  for (const name of ["NexusRetireOld", "NexusTryOpenList", "NexusLoadList", "NexusWalk", "RemoveByManifest"]) {
    assert.doesNotMatch(body(safety(), name), /NexusFail|Quit|NexusOpenList|NexusCheckTree|NexusRequirePlainDir/, name);
  }
  inOrder(body(safety(), "NexusRetireOld"), [
    /Call \$\{un\}NexusTryOpenList/,
    /& 0x410/,
    /Call \$\{un\}NexusWalk/,
    /Call \$\{un\}RemoveByManifest/,
  ]);
});

test("one_lock_is_taken_before_anything_is_changed", () => {
  for (const [name, lock] of [[".onInit", "Call NexusLock"], ["un.onInit", "Call un.NexusLock"]]) {
    const before = body(template(), name).split(lock);
    assert.equal(before.length, 2, name);
    assert.doesNotMatch(before[0], WRITES, name);
  }
  inOrder(body(safety(), "NexusLock"), [
    /CreateMutexW\(p 0, i 0, w "Global\\NexusAIDesktopSetup"\)/,
    /\$1 = 183\n\s*!insertmacro NexusFail 2 /,
  ]);
});

test("foreign_folders_registrations_and_links_are_refused", () => {
  inOrder(body(safety(), "NexusClearRemnant"), [
    /StrCmp \$9 "uninstall\.exe" 0 foreign\n\s*ReadRegStr \$1 HKCU "\$\{MANUPRODUCTKEY\}" ""\n\s*StrCmp \$1 "\$INSTDIR" 0 foreign/,
    /foreign:\n\s*!insertmacro NexusFail 3 /,
    /Delete "\$INSTDIR\\uninstall\.exe"\n\s*RMDir "\$INSTDIR"/,
  ]);
  inOrder(body(safety(), "NexusReadRegistration"), [
    /StrCpy \$R2 "foreign"/,
    /\$3 != "\$\{PRODUCTNAME\}"\n\s*Goto done/,
    /\$4 != '"\$INSTDIR"'\n\s*Goto done/,
    /\$5 != '"\$INSTDIR\\uninstall\.exe"'\n\s*Goto done/,
    /StrCpy \$R2 "partial"/,
  ]);
  const checked = body(safety(), "NexusCheckLocations").matchAll(/StrCpy \$0 "([^"]+)"\n\s*Call \$\{un\}NexusRequirePlainDir/g);
  assert.deepEqual(
    [...checked].map((match) => match[1]),
    ["$LOCALAPPDATA", "$LOCALAPPDATA\\Programs", "$INSTDIR", "${NEXUS_NEW}", "${NEXUS_OLD}", "${NEXUS_SETUP}"]
  );
});

test("shortcuts_and_the_run_value_are_removed_only_when_ours", () => {
  const section = body(template(), "Uninstall", "Section").split("\n").map((line) => line.trim()).join("\n");
  for (const path of ["$SMPROGRAMS\\${PRODUCTNAME}.lnk", "$DESKTOP\\${PRODUCTNAME}.lnk"]) {
    const guarded = [
      `!insertmacro IsShortcutTarget "${path}" "$INSTDIR\\\${MAINBINARYNAME}.exe"`,
      "Pop $0",
      "${If} $0 = 1",
      `!insertmacro UnpinShortcut "${path}"`,
      `Delete "${path}"`,
      "${EndIf}",
    ].join("\n");
    assert.ok(section.includes(guarded), path);
  }
  assert.equal(section.match(/^Delete /gm).length, 2);
  const run = '"Software\\Microsoft\\Windows\\CurrentVersion\\Run" "${PRODUCTNAME}"';
  assert.ok(
    section.includes(
      [`ReadRegStr $0 HKCU ${run}`, "StrCpy $1 '\"$INSTDIR\\'", "StrLen $2 $1", "StrCpy $3 $0 $2", "${If} $3 == $1", `DeleteRegValue HKCU ${run}`, "${EndIf}"].join("\n")
    )
  );
  assert.equal(section.match(/^DeleteRegValue /gm).length, 1);
});

test("recovery_renames_back_never_forward", () => {
  const renames = body(safety(), "RecoverInterrupted").matchAll(/StrCpy \$0 "([^"]+)"\n\s*StrCpy \$1 "([^"]+)"\n\s*Call \$\{un\}NexusRename/g);
  assert.deepEqual(
    [...renames].map((match) => [match[1], match[2]]),
    [["$INSTDIR", "${NEXUS_NEW}"], ["${NEXUS_OLD}", "$INSTDIR"]]
  );
});

// System::Call names registers r0-r19, so a wrong one still compiles.
test("file_attributes_are_always_read_from_the_path_in_$0", () => {
  const calls = code(safety()).match(/GetFileAttributesW\([^)]*\)/g);
  assert.deepEqual([...new Set(calls)], ["GetFileAttributesW(w r0)"]);
  assert.match(body(safety(), "NexusRetireOld"), /StrCpy \$0 \$NexusRoot\n\s*System::Call 'kernel32::GetFileAttributesW\(w r0\)/);
});

test("a_refusal_that_would_repeat_says_what_to_move", () => {
  assert.match(body(safety(), "RecoverInterrupted"), /!insertmacro NexusFail 3 "[^\n]*file list is damaged[^\n]*[Mm]ove this folder away[^\n]*\$INSTDIR"/);
});

// A rollback before the swap changed nothing in the uninstall key. Rewriting it
// would put the new build's size and links on the old version.
test("a_correct_registration_is_not_rewritten_on_rollback", () => {
  inOrder(body(safety(), "NexusRegisterPrevious"), [
    /\$\{OrIf\} \$R2 == "foreign"\n\s*Return\n/,
    /ReadRegStr \$3 HKCU "\$\{UNINSTKEY\}" "DisplayVersion"\n\s*ReadRegStr \$4 HKCU "\$\{UNINSTKEY\}" "ManifestSha256"\n/,
    // All three, so that a partly overwritten entry is still repaired.
    /\$\{If\} \$R2 == "ours"\n\s*\$\{AndIf\} \$3 == \$NexusNewVersion\n\s*\$\{AndIf\} \$4 == \$NexusOldDigest\n\s*Return\n/,
    /Call \$\{un\}NexusRegister\n/,
  ]);
  // The version is written before the digest, so half a write never passes.
  inOrder(body(safety(), "NexusRegister"), [/"DisplayVersion"/, /"ManifestSha256"/]);
});

// The list may not name the uninstaller, so completeness has to ask for it.
test("a_replacement_without_its_uninstaller_is_not_complete", () => {
  assert.match(code(safety()), /^Function \$\{un\}CheckComplete$/m);
  inOrder(body(safety(), "CheckComplete"), [
    /StrCpy \$0 "\$NexusRoot\\uninstall\.exe"\n\s*System::Call 'kernel32::GetFileAttributesW\(w r0\) i \.r1'\n\s*IntCmp \$1 -1 absent\n\s*IntOp \$2 \$1 & 0x410\n\s*IntCmp \$2 0 0 absent absent\n/,
    /entry:\n/,
    /absent:\n\s*StrCpy \$NexusBad \$0\n/,
  ]);
  assert.match(body(safety(), "NexusTryOpenList"), /\$\{AndIf\} \$R4 <> 1/);
  // Both the staging tree and the tree that already has the live name.
  inOrder(body(template(), "Install", "Section"), [/StrCpy \$NexusRoot "\$INSTDIR\.new"\n\s*Call CheckComplete/]);
  inOrder(body(safety(), "RecoverInterrupted"), [/StrCpy \$NexusRoot "\$INSTDIR"\n/, /Call \$\{un\}CheckComplete/]);
});

// The personal build. Every value below is made up; no real .env is read.
const PERSONAL = {
  VITE_FIREBASE_API_KEY: `AIza${"z".repeat(35)}`,
  VITE_FIREBASE_AUTH_DOMAIN: "made-up-4821.example.invalid",
  VITE_FIREBASE_PROJECT_ID: "made-up-4821",
  VITE_FIREBASE_STORAGE_BUCKET: "made-up-4821.bucket.invalid",
  VITE_FIREBASE_MESSAGING_SENDER_ID: "482100009999",
  VITE_FIREBASE_APP_ID: "1:482100009999:web:abcdef4821",
};
const PERSONAL_VALUES = Object.values(PERSONAL);
const OTHER = "made-up-private-7733";
const envText = (values) => Object.entries(values).map(([name, value]) => `${name}=${value}\n`).join("");
const PERSONAL_ENV = `${envText(PERSONAL)}VITE_FIREBASE_MEASUREMENT_ID=${OTHER}\nSERVER_SECRET=${OTHER}\n`;
const holdsNoValue = (text, where) => {
  for (const value of PERSONAL_VALUES) assert.ok(!String(text).includes(value), `${where} holds a value`);
};

function personalRoot(text = PERSONAL_ENV) {
  const root = tempDir();
  put(root, "frontend/.env", text);
  return root;
}

function personalGuard() {
  const world = guardWorld();
  const { repoRoot, targetRoot, outputRoot } = world;
  const check = (root, changes = {}, free = enough) =>
    checkBuildGuards({ NEXUS_TEST_ROOT: root, ...changes }, free, outputRoot,
      { repoRoot, targetRoot, outputRoot, personal: true });
  return { ...world, check };
}

test("personal_is_an_explicit_flag", () => {
  assert.equal(parseArguments(["--personal"]).personal, true);
  assert.equal(parseArguments(["--version", "2.0.0", "--personal"]).version, "2.0.0");
  assert.equal("personal" in parseArguments([]), false);
  assert.throws(() => parseArguments(["--personal", "yes"]), /Usage/);
  // Without the flag a real configuration is still refused.
  const { check } = guardWorld();
  assert.throws(() => check({ NEXUS_TEST_ROOT: personalRoot() }), /must be the synthetic fixture/);
});

test("personal_guards_need_an_explicit_real_root", (t) => {
  const { check, root: fixture } = personalGuard();
  const good = personalRoot();
  put(good, "backend/gateway/.env", "JWT_SECRET=x");
  let result;
  const touched = touchedPaths(t, () => (result = check(good)));
  assert.deepEqual(result, { root: good, values: PERSONAL });
  assert.deepEqual(touched.filter((path) => path.startsWith("readFileSync") && path.includes(good.toLowerCase())),
    [`readFileSync ${join(good, "frontend", ".env").toLowerCase()}`]);

  const refuses = (root, expected) => assert.throws(() => check(root), (error) => {
    assert.match(error.message, expected);
    holdsNoValue(error.message, "error");
    return true;
  });
  refuses(undefined, /NEXUS_TEST_ROOT/);
  refuses("", /NEXUS_TEST_ROOT/);
  refuses("relative/root", /NEXUS_TEST_ROOT/);
  refuses(tempDir(), /frontend\/\.env/);
  refuses(fixture, /SYNTHETIC FIXTURE/);
  refuses(personalRoot(`# SYNTHETIC FIXTURE\n${PERSONAL_ENV}`), /SYNTHETIC FIXTURE/);
  for (const name of Object.keys(PERSONAL)) {
    const { [name]: dropped, ...rest } = PERSONAL;
    refuses(personalRoot(envText(rest)), new RegExp(name));
    refuses(personalRoot(envText({ ...PERSONAL, [name]: "" })), new RegExp(name));
    refuses(personalRoot(envText({ ...PERSONAL, [name]: '""' })), new RegExp(name));
  }
  const linked = tempDir();
  junction(join(linked, "frontend"), join(good, "frontend"));
  refuses(linked, /link/);

  // The other guards are the same as for a local test build.
  assert.throws(() => check(good, {}, enough - 1), /8 GiB/);
  assert.throws(() => check(good, { CARGO_BUILD_TARGET: "x" }), /CARGO_BUILD_TARGET/);
});

test("only_the_frontend_step_receives_the_personal_root", async () => {
  const root = personalRoot();
  const env = { ...SECRET_ENV, NEXUS_TEST_ROOT: root, ...PERSONAL };
  const { calls, runner } = fakeRunner(() => "abc123");
  await builder.frontendBuild({ env, root, log: "f.log" }, runner);
  await sourceState(env, runner);
  await cargoBuild({ env, log: "c.log" }, runner);
  await tauriBundle({ env, cliDir: "C:\\cli", config: "C:\\w\\b.json", log: "b.log" }, runner);

  const [frontend, ...others] = calls;
  assert.equal(frontend.command, process.execPath);
  assert.deepEqual(frontend.args, [resolve(repo, "desktop/build-tauri.mjs"), "--frontend-only"]);
  assert.equal(frontend.options.env.NEXUS_TEST_ROOT, root);
  holdsNoValue(JSON.stringify(frontend), "frontend step");
  for (const { options } of others) {
    assert.equal("NEXUS_TEST_ROOT" in options.env, false);
    holdsNoValue(JSON.stringify(options.env), "child environment");
    assert.ok(!JSON.stringify(options.env).includes(JSON.stringify(root).slice(1, -1)));
  }

  // What the frontend step then hands to Vite.
  const frontendDir = tempDir();
  const vite = [];
  await buildFrontend({
    env: frontend.options.env, frontendDir, run: async (...args) => vite.push(args), guardDist: async () => {},
    log: () => {},
  });
  const passed = Object.entries(vite[0][3]).filter(([name]) => name.startsWith("VITE_"));
  assert.deepEqual(Object.fromEntries(passed), PERSONAL);
  assert.ok(!JSON.stringify(vite[0][3]).includes(OTHER));
});

test("redactor_catches_a_value_split_at_any_point", () => {
  const value = PERSONAL.VITE_FIREBASE_APP_ID;
  const text = `before ${value} after\nlast ${PERSONAL.VITE_FIREBASE_AUTH_DOMAIN}`;
  const cases = [Buffer.from(text), Buffer.from(text, "utf16le")];
  for (const whole of cases) {
    for (let at = 0; at <= whole.length; at += 1) {
      const out = [];
      let found = 0;
      const filter = builder.redactor(PERSONAL_VALUES, (chunk) => out.push(chunk), () => (found += 1));
      filter.write(whole.subarray(0, at));
      filter.write(whole.subarray(at));
      filter.end();
      const bytes = Buffer.concat(out);
      for (const encoding of ["utf8", "utf16le"]) {
        for (const part of [value, PERSONAL.VITE_FIREBASE_MESSAGING_SENDER_ID, PERSONAL.VITE_FIREBASE_PROJECT_ID]) {
          assert.equal(bytes.includes(Buffer.from(part, encoding)), false, `split at ${at}`);
        }
      }
      assert.ok(found > 0);
    }
  }
});

// A real child (this Node) writing a value in two pieces to each stream.
async function runPrinting(script, { log, quiet = false } = {}) {
  const printed = [];
  const sink = { write: (chunk) => printed.push(Buffer.from(chunk)) };
  const result = await builder.run(process.execPath, ["-e", script], {
    env: { SystemRoot: process.env.SystemRoot }, log, quiet, secrets: PERSONAL_VALUES, stdout: sink, stderr: sink,
  }).then((output) => ({ output }), (error) => ({ error }));
  return { ...result, console: Buffer.concat(printed).toString("utf8") };
}

test("a_child_that_prints_a_value_fails_the_build_without_showing_it", async () => {
  const key = PERSONAL.VITE_FIREBASE_API_KEY;
  const half = JSON.stringify(key.slice(0, 20));
  const rest = JSON.stringify(key.slice(20));
  const split = (stream) => `process.${stream}.write("a " + ${half}); `
    + `setTimeout(() => process.${stream}.write(${rest} + " b\\n"), 100);`;

  for (const [stream, code] of [["stdout", 0], ["stderr", 0], ["stdout", 3]]) {
    const log = join(tempDir(), "frontend.log");
    const run = await runPrinting(`${split(stream)} process.exitCode = ${code};`, { log });
    assert.equal(run.error?.message, `A configuration value was found in the output for ${log}`);
    assert.equal(readFileSync(log, "utf8"), "a [redacted] b\n");
    assert.equal(run.console, "a [redacted] b\n");
  }

  // Without a log there is nothing to fail for, but nothing is shown either.
  const quiet = await runPrinting(split("stdout"), { quiet: true });
  assert.equal(quiet.output, "a [redacted] b\n");
  assert.equal(quiet.console, "");

  const log = join(tempDir(), "clean.log");
  const clean = await runPrinting('process.stdout.write("built\\nno newline")', { log });
  assert.equal(clean.output, "built\nno newline");
  assert.equal(readFileSync(log, "utf8"), "built\nno newline");
});

test("every_child_of_a_personal_build_is_redacted", () => {
  const source = read("rust/stage7/build-installer.mjs");
  const build = source.slice(source.indexOf("async function buildPackage("));
  assert.match(build, /const secrets = personal \? Object\.values\(values\) : \[\];/);
  assert.match(build, /run\(command, args, \{ \.\.\.options, secrets \}\)/);
  for (const call of [/sourceState\(process\.env, runner\)/, /frontendBuild\([^;]*, runner\)/,
    /cargoBuild\([^;]*, runner\)/, /tauriBundle\([^;]*, runner\)/, /toolRecords\([\s\S]*?\}, runner\)/,
    /checkAndPublish\([\s\S]*?\}, runner\)/]) {
    assert.match(build, call);
  }
  assert.doesNotMatch(build, /await run\(/);
});

function personalRelease(files) {
  const world = releaseWorld(files);
  Object.assign(world.release, { personal: true, allowed: PERSONAL_VALUES });
  return world;
}

test("personal_record_says_what_it_is_and_holds_no_value_or_source", async () => {
  const root = personalRoot();
  const world = personalRelease();
  // The frontend is meant to carry the public values.
  put(world.release.distDir, "app.js", `const config = ${JSON.stringify(PERSONAL_VALUES)};`);
  await world.publish();

  const record = readFileSync(join(world.release.out, "build-record.json"), "utf8");
  const parsed = JSON.parse(record);
  assert.equal(parsed.signIn, "configured");
  assert.equal(parsed.label,
    "PERSONAL BUILD: the owner's public Firebase web configuration, unsigned, not for distribution");
  for (const name of readdirSync(world.release.out)) {
    const text = readFileSync(join(world.release.out, name), "utf8");
    holdsNoValue(text, name);
    assert.ok(!text.includes(basename(root)), name);
  }

  const synthetic = releaseWorld();
  await synthetic.publish();
  const plain = JSON.parse(readFileSync(join(synthetic.release.out, "build-record.json"), "utf8"));
  assert.equal(plain.signIn, "synthetic");
  assert.equal(plain.label, "LOCAL TEST BUILD: synthetic Firebase configuration, sign-in does not work");
});

test("a_value_in_a_log_withholds_a_personal_package", async () => {
  for (const value of PERSONAL_VALUES) {
    const world = personalRelease();
    const log = put(world.release.work, "logs/cargo.log", `warning: ${value}\n`);
    await assert.rejects(world.publish(), (error) => {
      assert.equal(error.message, `A configuration value was found in a log: ${log}`);
      return true;
    });
    assert.equal(existsSync(world.release.out), false);
  }
});
