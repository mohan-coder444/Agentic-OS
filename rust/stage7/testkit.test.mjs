import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  existsSync,
  linkSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, test } from "node:test";
import {
  EXTRA_FILE,
  bundleConfig,
  checkScript,
  copyBundleInputs,
  describePayload,
  installManifest,
  parseArguments,
  payloadSources,
} from "./build-installer.mjs";
import { STAGE_OUTPUT_ROOT } from "./stage-payload.mjs";
import { listFiles, scanSecrets } from "./verify-payload.mjs";
import { PROJECT_FILES, checkKitSecrets, makeKit, parseKitArguments } from "./testkit/make-kit.mjs";

// Synthetic packages under the temp directory only. No installer, application or
// host check is run; PowerShell only parses the script and runs its file helpers
// against temp folders.
const here = dirname(fileURLToPath(import.meta.url));
const repo = resolve(here, "..", "..");
const read = (path) => readFileSync(resolve(repo, path), "utf8").replace(/\r\n/g, "\n");
const digest = (content) => createHash("sha256").update(content).digest("hex");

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

const RELEASE = "current-abc1234-00000001";
const EARLIER = "earlier-abc1234-00000002";
const COMMIT = "abc1234".padEnd(40, "0");
const MARKER = "Stage 7 synthetic upgrade marker. The release does not contain this file.\n";
const PROJECT = ["project/.env", "project/backend/gateway/.env",
  "project/backend/services/agent/.env", "project/backend/services/auth/.env"];
const REPO_SECRET = "repo-secret-canary-0123456789";
const PERSONAL_RECORD = {
  label: "PERSONAL BUILD: the owner's public Firebase web configuration, unsigned, not for distribution",
  signIn: "configured",
};

// A builder output folder as checkAndPublish leaves it.
function writePackage(root, name, { version, marker, personal }, mutate = () => {}) {
  const payload = {
    "nexus-ai-desktop.exe": "main",
    "sidecar/node/node.exe": "node",
    "sidecar/agent/index.js": "agent",
    ...(marker ? { [EXTRA_FILE]: MARKER } : {}),
  };
  const sidecar = Object.keys(payload).filter((path) => path !== "nexus-ai-desktop.exe");
  payload["install-manifest.txt"] = installManifest(sidecar);
  const row = (path, content) => ({ path, size: Buffer.from(content).length, sha256: digest(content) });
  const inventory = { files: Object.entries(payload).map(([path, content]) => row(path, content)) };
  const setup = `setup ${version}`;
  const bootstrapper = row("$PLUGINSDIR/MicrosoftEdgeWebview2Setup.exe", "bootstrapper");
  const record = {
    label: "LOCAL TEST BUILD: synthetic Firebase configuration, sign-in does not work",
    signIn: "synthetic",
    commit: COMMIT,
    dirty: false,
    version,
    target: "x86_64-pc-windows-msvc",
    artifact: row("Nexus-AI-Setup.exe", setup),
    payload: { files: inventory.files.length, bytes: inventory.files.reduce((sum, file) => sum + file.size, 0) },
    installerEntries: [bootstrapper, row("$PLUGINSDIR/nexus-new-manifest.txt", payload["install-manifest.txt"])],
    bootstrapper: {
      size: bootstrapper.size,
      sha256: bootstrapper.sha256,
      status: "Valid",
      subject: "CN=Microsoft Corporation, O=Microsoft Corporation, C=US",
    },
  };
  record.artifact = { name: "Nexus-AI-Setup.exe", size: record.artifact.size, sha256: record.artifact.sha256 };
  if (personal) Object.assign(record, PERSONAL_RECORD);
  const world = { record, inventory, setup };
  mutate(world);
  const dir = join(root, name);
  put(dir, "Nexus-AI-Setup.exe", world.setup);
  put(dir, "payload-inventory.json", JSON.stringify(world.inventory));
  put(dir, "build-record.json", JSON.stringify(world.record));
  put(dir, "SHA256SUMS", ["Nexus-AI-Setup.exe", "payload-inventory.json", "build-record.json"]
    .map((file) => `${digest(readFileSync(join(dir, file)))}  ${file}\n`).join(""));
  return dir;
}

function world({ release, earlier, personalRelease, personalEarlier } = {}) {
  const packageRoot = tempDir();
  writePackage(packageRoot, RELEASE, { version: "1.0.1", marker: false, personal: personalRelease }, release);
  writePackage(packageRoot, EARLIER, { version: "1.0.0", marker: true, personal: personalEarlier }, earlier);
  const repoRoot = tempDir();
  put(repoRoot, "desktop/src-tauri/tauri.conf.json", JSON.stringify({ version: "1.0.1" }));
  for (const file of [".env", "backend/gateway/.env", "backend/services/auth/.env", "backend/services/agent/.env",
    "frontend/.env", "backend/services/auth/serviceAccountKey.json"]) {
    put(repoRoot, file, `JWT_SECRET=${REPO_SECRET}\n`);
  }
  const out = join(tempDir(), "kit");
  return { packageRoot, repoRoot, out, release: RELEASE, earlier: EARLIER };
}

test("kit_config_is_synthetic_and_offline", () => {
  const kit = world();
  makeKit(kit);
  const project = (file) => readFileSync(join(kit.out, "project", file), "utf8");
  const settings = (file) => Object.fromEntries(
    project(file).split("\n").filter((line) => line && !line.startsWith("#")).map((line) => line.split(/=(.*)/s, 2))
  );
  assert.equal(settings("backend/services/auth/.env").MONGO_URI, "mongodb://127.0.0.1:9/nexus_kit");
  assert.match(settings("backend/services/auth/.env").FIREBASE_PROJECT_ID, /^nexus-kit-synthetic/);
  assert.match(settings("backend/gateway/.env").JWT_SECRET, /^nexus-kit-synthetic-/);
  assert.match(settings(".env").NEXUS_SERVICE_KEY, /^nexus-kit-synthetic-/);
  for (const [file, content] of Object.entries(PROJECT_FILES)) {
    for (const [name, value] of Object.entries(settings(file))) {
      assert.doesNotMatch(name, /API_KEY|TOKEN|ACCESS_KEY|SECRET_ACCESS/, `${file} holds a provider setting`);
      assert.match(value, /nexus[-_]kit/, `${file}:${name} is not a synthetic value`);
    }
    assert.equal(project(file), content);
  }
});

test("kit_has_no_real_secret_or_env_from_the_repo", () => {
  const kit = world();
  makeKit(kit);
  assert.deepEqual(scanSecrets(kit.out, [REPO_SECRET]).sort((a, b) => a.file.localeCompare(b.file)),
    PROJECT.map((file) => ({ file, rule: "credential-file" })));

  // Only the exact synthetic bytes at the exact paths pass.
  checkKitSecrets(kit.out);
  put(kit.out, "project/backend/gateway/.env", "JWT_SECRET=changed\n");
  assert.throws(() => checkKitSecrets(kit.out), /Kit secret check failed/);
  put(kit.out, "project/backend/gateway/.env", PROJECT_FILES["backend/gateway/.env"]);
  put(kit.out, "release/.env", "");
  assert.throws(() => checkKitSecrets(kit.out), /Kit secret check failed/);
  rmSync(join(kit.out, "release", ".env"));
  put(kit.out, "CHECKLIST.md", "mongodb+srv://user:password@cluster.abc12.mongodb.net/x");
  assert.throws(() => checkKitSecrets(kit.out), /Kit secret check failed/);
});

test("kit_holds_only_the_known_files_from_the_named_packages", () => {
  const kit = world();
  writePackage(kit.packageRoot, "current-abc1234-99999999", { version: "1.0.1", marker: false },
    (w) => (w.setup = "another build"));
  makeKit(kit);
  const packaged = (dir) => ["Nexus-AI-Setup.exe", "SHA256SUMS", "build-record.json", "payload-inventory.json"]
    .map((file) => `${dir}/${file}`);
  const expected = [...packaged("release"), ...packaged("earlier"), "check-install.ps1", "CHECKLIST.md",
    "KIT-RECORD.json", "KIT-SHA256SUMS", ...PROJECT].sort();
  assert.deepEqual(listFiles(kit.out), expected);
  for (const [to, from] of [["release", RELEASE], ["earlier", EARLIER]]) {
    for (const file of ["Nexus-AI-Setup.exe", "SHA256SUMS", "build-record.json", "payload-inventory.json"]) {
      assert.deepEqual(readFileSync(join(kit.out, to, file)), readFileSync(join(kit.packageRoot, from, file)));
    }
  }
  const sums = readFileSync(join(kit.out, "KIT-SHA256SUMS"), "utf8").trim().split("\n").map((l) => l.split("  "));
  assert.deepEqual(sums.map(([, file]) => file).sort(), expected.filter((file) => file !== "KIT-SHA256SUMS"));
  for (const [hash, file] of sums) assert.equal(hash, digest(readFileSync(join(kit.out, file))), file);
});

test("kit_refuses_a_wrong_or_tampered_package", () => {
  const drop = (path) => (w) => {
    w.inventory.files = w.inventory.files.filter((file) => file.path !== path);
    w.record.payload = { files: w.inventory.files.length, bytes: w.inventory.files.reduce((s, f) => s + f.size, 0) };
  };
  const cases = {
    "dirty source": [{ release: (w) => (w.record.dirty = true) }, /clean synthetic test build/],
    "real sign-in": [{ release: (w) => (w.record.signIn = "firebase") }, /clean synthetic test build/],
    "another revision": [{ earlier: (w) => (w.record.commit = "f".repeat(40)) }, /same source revision/],
    "release version": [{ release: (w) => (w.record.version = "1.0.2") }, /version 1\.0\.1/],
    "earlier version": [{ earlier: (w) => (w.record.version = "1.0.1") }, /version 1\.0\.0/],
    "changed setup": [{ release: (w) => (w.setup = "tampered") }, /does not match its build record/],
    "no file list embedded": [{ release: (w) => w.record.installerEntries.pop() }, /embed the file list/],
    "altered file list": [
      { release: (w) => (w.inventory.files.find((f) => f.path === "install-manifest.txt").sha256 = "0".repeat(64)) },
      /file list/],
    "missing required file": [{ release: drop("sidecar/agent/index.js") }, /lacks sidecar\/agent\/index\.js/],
    "foreign path": [
      { release: (w) => w.inventory.files.push({ path: "../x", size: 0, sha256: digest("") }) }, /plain relative/],
    "no marker in earlier": [{ earlier: drop(EXTRA_FILE) }, /upgrade marker/],
    "marker in release": [
      { release: (w) => w.inventory.files.push({ path: EXTRA_FILE, size: 1, sha256: digest("x") }) },
      /upgrade marker/],
    "unsigned bootstrapper": [{ release: (w) => (w.record.bootstrapper.status = "NotSigned") }, /bootstrapper/],
    "foreign bootstrapper signer": [
      { release: (w) => (w.record.bootstrapper.subject = "O=Microsoft Corporation Ltd") }, /bootstrapper/],
    "swapped bootstrapper": [{ release: (w) => (w.record.bootstrapper.sha256 = "1".repeat(64)) }, /bootstrapper/],
  };
  for (const [name, [mutations, expected]] of Object.entries(cases)) {
    const kit = world(mutations);
    assert.throws(() => makeKit(kit), expected, name);
    assert.equal(existsSync(kit.out), false, name);
  }

  const onDisk = {
    "extra file": [(dir) => put(dir, "notes.txt"), /exactly/],
    "missing checksum list": [(dir) => rmSync(join(dir, "SHA256SUMS")), /exactly/],
    "wrong checksum list": [(dir) => put(dir, "SHA256SUMS", "0\n"), /SHA256SUMS/],
    "hard-linked setup": [
      (dir) => linkSync(join(dir, "Nexus-AI-Setup.exe"), join(tempDir(), "other.exe")), /plain file/],
  };
  for (const [name, [mutate, expected]] of Object.entries(onDisk)) {
    const kit = world();
    mutate(join(kit.packageRoot, RELEASE));
    assert.throws(() => makeKit(kit), expected, name);
    assert.equal(existsSync(kit.out), false, name);
  }
});

test("kit_refuses_redirected_missing_or_overlapping_folders", () => {
  const kit = world();
  const linked = "current-abc1234-0000000a";
  symlinkSync(join(kit.packageRoot, RELEASE), join(kit.packageRoot, linked), "junction");
  assert.throws(() => makeKit({ ...kit, release: linked }), /plain directory/);
  assert.throws(() => makeKit({ ...kit, release: "current-abc1234-ffffffff" }), /ENOENT|plain directory/);
  for (const name of ["..", `..\\${RELEASE}`, `x/${RELEASE}`, join(kit.packageRoot, RELEASE), ""]) {
    assert.throws(() => makeKit({ ...kit, release: name }), /folder name/, name);
  }
  assert.throws(() => makeKit({ ...kit, out: join(kit.packageRoot, RELEASE, "kit") }), /inside a source package/);
  assert.throws(() => makeKit({ ...kit, out: join(repo, "kit-output") }), /outside/);

  const taken = put(kit.out, "keep.txt", "mine");
  assert.throws(() => makeKit(kit), /already exists/);
  assert.equal(readFileSync(taken, "utf8"), "mine");
  assert.equal(existsSync(join(kit.out, "release")), false);
});

test("kit_packages_are_named_explicitly", () => {
  const env = { NEXUS_KIT_RELEASE: "a", NEXUS_KIT_EARLIER: "b" };
  assert.deepEqual(parseKitArguments(["--out", "k"], env), { out: "k", release: "a", earlier: "b" });
  assert.deepEqual(parseKitArguments(["--out", "k", "--release", "c", "--earlier", "d"], env),
    { out: "k", release: "c", earlier: "d" });
  for (const args of [["--out", "k"], ["--release", "a", "--earlier", "b"], ["--out", "k", "--latest", "x"],
    ["--out"]]) {
    assert.throws(() => parseKitArguments(args, {}), /Usage/, args.join(" "));
  }
});

test("extra_file_is_only_for_the_earlier_test_package", () => {
  const out = join(STAGE_OUTPUT_ROOT, "earlier-test");
  const valid = ["--version", "1.0.0", "--extra-file", "removed-later.txt", "--out", out];
  assert.deepEqual(parseArguments(valid), { version: "1.0.0", out, extraFile: "removed-later.txt" });
  assert.equal(parseArguments([]).extraFile, undefined);
  const refused = {
    "release version": ["--extra-file", "removed-later.txt", "--out", out],
    "default output": ["--version", "1.0.0", "--extra-file", "removed-later.txt"],
    "shared output": ["--version", "1.0.0", "--extra-file", "removed-later.txt", "--out", `${STAGE_OUTPUT_ROOT}\\`],
  };
  for (const name of ["other.txt", "..\\removed-later.txt", "sidecar/removed-later.txt", "Removed-Later.txt",
    "nexus-ai-desktop.exe", ".env", ""]) {
    refused[`name ${name}`] = ["--version", "1.0.0", "--extra-file", name, "--out", out];
  }
  for (const [name, args] of Object.entries(refused)) {
    assert.throws(() => parseArguments(args), /--extra-file|Usage/, name);
  }
});

test("extra_file_reaches_the_payload_inventory_manifest_and_installer", () => {
  const stage = tempDir();
  put(stage, "sidecar/agent/index.js", "agent");
  const icon = put(stage, "icon.ico", "icon");
  const stageFiles = [{ path: "sidecar/agent/index.js", size: 5, sha256: digest("agent") }];

  const build = (extraFile) => {
    const work = tempDir();
    const payload = describePayload({ work, stageFiles, main: Buffer.from("main"), extraFile });
    const inputs = copyBundleInputs(tempDir(),
      { sidecar: join(stage, "sidecar"), manifest: payload.manifest, icon, extra: payload.extra });
    return { payload, inputs, sources: payloadSources(stageFiles, inputs) };
  };

  const { payload, inputs, sources } = build(EXTRA_FILE);
  assert.deepEqual(payload.files.map((file) => file.path),
    ["install-manifest.txt", "nexus-ai-desktop.exe", "removed-later.txt", "sidecar/agent/index.js"]);
  assert.deepEqual(payload.files[2], { path: EXTRA_FILE, size: MARKER.length, sha256: digest(MARKER) });
  assert.match(readFileSync(payload.manifest, "utf8"), /\r\nremoved-later\.txt\r\n/);
  assert.equal(payload.files[0].sha256, digest(readFileSync(payload.manifest)));
  assert.equal(readFileSync(inputs.extra, "utf8"), MARKER);
  assert.equal(dirname(inputs.extra), inputs.root);
  assert.equal(bundleConfig("1.0.0", inputs).bundle.resources[inputs.extra.replaceAll("\\", "/")], EXTRA_FILE);

  // The generated script has to install it from the reviewed copy.
  const mainBinary = "C:\\t\\nexus-ai-desktop.exe";
  const lines = [
    `!define MAINBINARYSRCPATH "${mainBinary}"`,
    `!include "${inputs.hooks}"`,
    'File "/oname=$PLUGINSDIR\\nexus-new-manifest.txt" "${NEXUS_MANIFEST_SOURCE}"',
    'SetOutPath "$INSTDIR.new"',
    'File "${MAINBINARYSRCPATH}"',
    ...[...sources].map(([to, from]) => `File /a "/oname=${to.replaceAll("/", "\\")}" "${from}"`),
    'WriteUninstaller "$INSTDIR.new\\uninstall.exe"',
  ];
  const check = (script) => checkScript(script.join("\n"), { mainBinary, sources, hooks: inputs.hooks });
  check(lines);
  assert.throws(() => check(lines.filter((line) => !line.includes(EXTRA_FILE))), /does not install removed-later/);

  const release = build(undefined);
  assert.equal(release.payload.extra, undefined);
  assert.equal(release.payload.files.some((file) => file.path === EXTRA_FILE), false);
  assert.doesNotMatch(readFileSync(release.payload.manifest, "utf8"), /removed-later/);
  assert.equal(release.sources.has(EXTRA_FILE), false);
  assert.equal(Object.values(bundleConfig("1.0.1", release.inputs).bundle.resources).includes(EXTRA_FILE), false);
});

const CHECK_SCRIPT = join(here, "testkit", "check-install.ps1");

// Windows PowerShell 5.1 with no profile. The script itself is only read.
function powershell(source, env = {}) {
  const prelude = [
    "$ErrorActionPreference='Stop'", "$ProgressPreference='SilentlyContinue'",
    "$tokens=$null; $errors=$null",
    "$ast=[System.Management.Automation.Language.Parser]::ParseFile($env:KIT_SCRIPT,[ref]$tokens,[ref]$errors)",
  ];
  const output = execFileSync(
    join(process.env.SystemRoot, "System32", "WindowsPowerShell", "v1.0", "powershell.exe"),
    ["-NoProfile", "-NonInteractive", "-EncodedCommand",
      Buffer.from([...prelude, source].join("\n"), "utf16le").toString("base64")],
    { env: { ...process.env, KIT_SCRIPT: CHECK_SCRIPT, ...env }, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }
  );
  return JSON.parse(output);
}

// Defines only the named functions; the script body never runs.
const load = (...names) => [
  `$wanted = ${names.map((name) => `'${name}'`).join(",")}`,
  "$ast.FindAll({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] }, $true) |",
  "  Where-Object { $wanted -contains $_.Name } | ForEach-Object { Invoke-Expression $_.Extent.Text }",
];

test("check_script_parses", () => {
  const result = powershell(
    "ConvertTo-Json @{ errors = @($errors | ForEach-Object { $_.Message }); version = $PSVersionTable.PSVersion.Major }"
  );
  assert.equal(result.version, 5);
  assert.deepEqual(result.errors, []);
  // PowerShell 5.1 reads a file without a byte order mark in the ANSI code page.
  assert.match(readFileSync(CHECK_SCRIPT, "latin1"), /^[\x09\x0a\x0d\x20-\x7e]*$/);
});

test("check_script_only_reads_the_machine", () => {
  const { commands } = powershell([
    "$found = $ast.FindAll({ param($n) $n -is [System.Management.Automation.Language.CommandAst] }, $true)",
    "$names = $found | ForEach-Object {",
    "  if ($_.InvocationOperator -ne 'Unknown' -or -not $_.GetCommandName()) { '<dynamic> ' + $_.Extent.Text }",
    "  else { $_.GetCommandName() } }",
    "ConvertTo-Json @{ commands = @($names | Sort-Object -Unique) }",
  ].join("\n"));
  const allowed = [
    "Compare-Payload", "Compare-Tree", "Get-FileFacts", "Get-Sha256", "Get-Tree", "Get-Registration",
    "Get-Shortcut", "Get-Listeners", "Get-AgentHealth", "Add-Check",
    "Get-PortChecks", "Get-Configuration", "Compare-Configuration", "Get-Verdict",
    "ConvertFrom-Json", "ConvertTo-Json", "ForEach-Object", "Get-ChildItem", "Get-Command", "Get-Content",
    "Get-Item", "Get-ItemProperty", "Get-NetTCPConnection", "Get-Process", "Join-Path", "New-Object",
    "Sort-Object", "Split-Path", "Test-Path", "Where-Object", "Write-Output",
  ];
  assert.deepEqual(commands.filter((name) => !allowed.includes(name)), []);
  const script = read("rust/stage7/testkit/check-install.ps1");
  assert.doesNotMatch(script, /\.(?:Save|Delete|MoveTo|CopyTo|SetValue|Kill|Start|SetAccessControl)\s*\(/i);
  assert.doesNotMatch(script, /\[(?:System\.)?IO\.(?:File|Directory)\]::(?:Write|Append|Delete|Move|Copy|Create|Replace|Set)/i);
  assert.equal(script.match(/CreateNew/g).length, 1, "exactly one new result file");
  assert.equal(script.match(/New-Object[^\n]*-ComObject/g).length, 1);
});

test("check_script_compares_files_without_following_links", () => {
  const dir = tempDir();
  const installed = join(dir, "installed");
  put(installed, "a.txt", "same");
  put(installed, "sub/b.txt", "changed");
  put(installed, "uninstall.exe", "un");
  put(installed, "left.txt", "extra");
  put(dir, "outside/private.txt", "outside");
  symlinkSync(join(dir, "outside"), join(installed, "link"), "junction");
  const inventory = [["a.txt", "same"], ["sub/b.txt", "original"], ["gone.txt", "gone"]]
    .map(([path, content]) => ({ path, size: content.length, sha256: digest(content) }));
  const json = put(dir, "inventory.json", JSON.stringify({ files: inventory }));

  const result = powershell([
    ...load("Get-Sha256", "Get-FileFacts", "Get-Tree", "Compare-Payload", "Compare-Tree"),
    "$files = (Get-Content -Raw -LiteralPath $env:KIT_INVENTORY | ConvertFrom-Json).files",
    "$before = Get-Tree $env:KIT_DIR",
    "$payload = Compare-Payload $before $files",
    "$saved = ConvertTo-Json $before -Depth 6 | ConvertFrom-Json",
    "[IO.File]::WriteAllText((Join-Path $env:KIT_DIR 'a.txt'), 'edited')",
    "[IO.File]::Delete((Join-Path $env:KIT_DIR 'left.txt'))",
    "[IO.File]::WriteAllText((Join-Path $env:KIT_DIR 'new.txt'), 'new')",
    "$absent = Get-Tree (Join-Path $env:KIT_DIR 'nothing')",
    "ConvertTo-Json -Depth 6 @{ payload = $payload; changes = (Compare-Tree $saved (Get-Tree $env:KIT_DIR));",
    "  absent = $absent; linked = (Get-Tree (Join-Path $env:KIT_DIR 'link'));",
    "  gone = (Compare-Tree $saved $absent) }",
  ].join("\n"), { KIT_DIR: installed, KIT_INVENTORY: json });

  assert.deepEqual(result.payload, {
    matched: 1, missing: ["gone.txt"], changed: ["sub/b.txt"], extra: ["left.txt"],
    unverified: [], links: ["link"],
  });
  // A link's contents are never hashed, so it cannot be reported unchanged.
  assert.deepEqual(result.changes, { added: ["new.txt"], removed: ["left.txt"], changed: ["a.txt"], unverified: ["link"] });
  assert.equal(result.absent.state, "absent");
  assert.equal(result.linked.state, "link");
  assert.deepEqual(result.linked.entries, []);
  assert.equal(result.gone.removed.length, 5);
});

const PORTS = [8001, 8002, 8003, 8004, 8005, 8006, 8007];
const listener = (port, address, owner = "installed") => ({ port, address, owner });
const both = (port, owner) => [listener(port, "127.0.0.1", owner), listener(port, "::1", owner)];

test("check_script_judges_every_port_on_both_loopbacks", () => {
  const cases = {
    "one loopback only": [listener(8001, "127.0.0.1"), listener(8002, "::1")],
    "foreign owner": [listener(8001, "127.0.0.1", "other"), ...both(8002, "other"),
      listener(8003, "127.0.0.1"), listener(8003, "::1", "other")],
    "beyond loopback": [...both(8001), listener(8001, "0.0.0.0"), listener(8002, "::"),
      listener(8003, "192.168.1.20")],
    "unknown owner": [...both(8001, "unknown"), listener(8002, "127.0.0.1", "unknown")],
    "only the agent": both(8003),
    "auth up, chat down": both(8001),
    "exited": [],
    "agent stopped": PORTS.filter((port) => port !== 8003).flatMap((port) => both(port)),
    "healthy": PORTS.flatMap((port) => both(port)),
  };
  const input = Object.fromEntries(
    Object.entries(cases).map(([name, listeners]) => [name, { state: "read", listeners }]));
  input["table unreadable"] = { state: "unverified", listeners: [] };
  const file = put(tempDir(), "cases.json", JSON.stringify(input));

  const result = powershell([
    ...load("Get-PortChecks"),
    "$cases = Get-Content -Raw -LiteralPath $env:KIT_CASES | ConvertFrom-Json",
    "$out = @{}",
    "foreach ($case in $cases.PSObject.Properties) { $out[$case.Name] = Get-PortChecks $case.Value }",
    "ConvertTo-Json -Depth 4 $out",
  ].join("\n"), { KIT_CASES: file });

  const seven = (fallback, named = {}) =>
    Object.fromEntries(PORTS.map((port) => [`port-${port}`, named[port] ?? fallback]));
  const expected = {
    "one loopback only": seven("absent", { 8001: "mismatch", 8002: "mismatch" }),
    "foreign owner": seven("absent", { 8001: "mismatch", 8002: "mismatch", 8003: "mismatch" }),
    "beyond loopback": seven("absent", { 8001: "mismatch", 8002: "mismatch", 8003: "mismatch" }),
    "unknown owner": seven("absent", { 8001: "unverified", 8002: "mismatch" }),
    "only the agent": seven("absent", { 8003: "match" }),
    "auth up, chat down": seven("absent", { 8001: "match" }),
    "exited": seven("absent"),
    "agent stopped": seven("match", { 8003: "absent" }),
    "healthy": seven("match"),
    "table unreadable": seven("unverified"),
  };
  for (const [name, checks] of Object.entries(expected)) assert.deepEqual(result[name], checks, name);

  const script = read("rust/stage7/testkit/check-install.ps1");
  assert.match(script, /\(Get-PortChecks \$ports\)\.GetEnumerator\(\)/);
  assert.doesNotMatch(script, /port-owners/);
});

test("check_script_never_reads_a_wrong_folder_as_preserved", () => {
  const dir = tempDir();
  const project = (name) => {
    for (const [file, content] of Object.entries(PROJECT_FILES)) put(dir, `${name}/${file}`, content);
    return join(dir, name);
  };
  const folders = {
    KIT_PROJECT: project("project"),
    KIT_COPY: project("copy"),
    KIT_CHANGED: project("changed"),
    KIT_REMOVED: project("removed"),
    KIT_EMPTY: join(dir, "empty"),
    KIT_WRONG: join(dir, "wrong"),
  };
  mkdirSync(folders.KIT_EMPTY);
  put(folders.KIT_WRONG, ".env", "OTHER=1\n");

  const result = powershell([
    ...load("Get-Sha256", "Get-FileFacts", "Compare-Tree", "Get-Configuration", "Compare-Configuration",
      "Get-Verdict"),
    // A baseline is a record read back from its snapshot file.
    "function Save($record) { ConvertTo-Json $record -Depth 6 | ConvertFrom-Json }",
    "function Judge($before, $after) { Get-Verdict (Compare-Configuration (Save $before) $after) }",
    "function Again($folder) { Judge (Get-Configuration $folder) (Get-Configuration $folder) }",
    "$full = Get-Configuration $env:KIT_PROJECT",
    "$old = Save $full; $old.PSObject.Properties.Remove('folder')",
    "$out = [ordered]@{ none = Again ''; empty = Again $env:KIT_EMPTY; wrong = Again $env:KIT_WRONG",
    "  copy = Judge $full (Get-Configuration $env:KIT_COPY)",
    "  oldEvidence = Judge $old $full",
    "  same = Judge $full (Get-Configuration $env:KIT_PROJECT)",
    "  respelled = Judge $full (Get-Configuration ($env:KIT_PROJECT + '\\backend\\..\\')) }",
    "foreach ($pair in @(@('changed', $env:KIT_CHANGED), @('removed', $env:KIT_REMOVED))) {",
    "  $before = Get-Configuration $pair[1]",
    "  $env = Join-Path $pair[1] 'backend\\gateway\\.env'",
    "  if ($pair[0] -eq 'changed') { [IO.File]::WriteAllText($env, 'JWT_SECRET=other') } else { [IO.File]::Delete($env) }",
    "  $out[$pair[0]] = Judge $before (Get-Configuration $pair[1]) }",
    "$out.folder = $full.folder; $out.state = $full.state; $out.wrongState = (Get-Configuration $env:KIT_WRONG).state",
    "ConvertTo-Json $out",
  ].join("\n"), folders);

  assert.deepEqual(result, {
    none: "unverified", empty: "unverified", wrong: "unverified", copy: "unverified", oldEvidence: "unverified",
    same: "match", respelled: "match", changed: "mismatch", removed: "mismatch",
    folder: folders.KIT_PROJECT, state: "present", wrongState: "unverified",
  });
  const script = read("rust/stage7/testkit/check-install.ps1");
  assert.match(script, /\$data\['configuration'\] = Get-Configuration \$ConfigFolder/);
  assert.match(script, /Compare-Configuration \$pairs\[\$name\]\[0\] \$pairs\[\$name\]\[1\]/);
});

const section = (text, from, to) => {
  const start = text.indexOf(from);
  const end = text.indexOf(to, start + from.length);
  assert.ok(start >= 0 && end > start, `no section ${from}`);
  return text.slice(start, end);
};

test("checklist_leftover_case_registers_as_a_commit_would", () => {
  const leftover = section(read("rust/stage7/testkit/CHECKLIST.md"), "- **G.", "Also hold a file");
  const steps = ["Set-ItemProperty $entry DisplayVersion '1.0.1'",
    "Set-ItemProperty $entry ManifestSha256 (Get-ItemProperty $key).NewDigest",
    "Set-ItemProperty $key Phase 'committed'"].map((step) => leftover.indexOf(step));
  assert.ok(steps[0] >= 0 && steps[0] < steps[1] && steps[1] < steps[2], `registration order: ${steps}`);
  assert.match(leftover, /`setup-leftovers present`/);
  assert.match(leftover, /`\$h\.Close\(\)`[^.]*exits 0/);
});

test("checklist_names_the_expected_result_of_each_port", () => {
  const checklist = read("rust/stage7/testkit/CHECKLIST.md");
  assert.doesNotMatch(checklist, /port-owners/);
  const lifecycle = section(checklist, "## 2. Start, Stop and exit", "## 3.");
  assert.match(lifecycle, /`port-8001` to `port-8007` `match`/);
  assert.match(lifecycle, /`port-8003 absent`/);
  assert.match(lifecycle, /`port-8001` to `port-8007` `absent`/);
  for (const port of PORTS) {
    const conflict = section(`${checklist}\n## end`, `### Port ${port}\n`, port === 8007 ? "## 8." : `### Port ${port + 1}\n`);
    assert.match(conflict, new RegExp(`\`port-${port} mismatch\``), `conflict ${port}`);
  }
});

test("guides_test_scrolling_at_the_smallest_window", () => {
  const checklist = read("rust/stage7/testkit/CHECKLIST.md");
  const guide = read("rust/stage7/SETUP.md");
  for (const text of [checklist, guide]) assert.doesNotMatch(text, /does not scroll|no fix yet|Maximise/i);
  const smallest = section(checklist, "### Smallest window", "## 2.");
  assert.match(smallest, /960x640/);
  assert.match(smallest, /mouse wheel only[^.]*without pressing Tab/);
  assert.match(smallest, /Then, separately,[\s\S]*Tab/);
  assert.match(smallest, /Never click \*\*Continue with Google\*\*/);
  assert.match(smallest, /alert[\s\S]*wheel/);
});

test("checklist_covers", () => {
  const checklist = read("rust/stage7/testkit/CHECKLIST.md");
  const headings = checklist.split("\n").filter((line) => /^#{2,3} /.test(line)).join("\n");
  const required = [
    /offline first run/i, /Start, Stop and exit/i, /agent health/i, /database unavailable/i,
    /spaces and Unicode/i, /port conflicts?/i, /repair/i, /upgrade that removes a file/i,
    /running app.*\/S|refusal while the app is running/i, /interrupted during the copy/i,
    /between the two renames/i, /uninstall/i, /reinstall/i, /data comparison/i, /missing WebView2/i,
  ];
  for (const heading of required) assert.match(headings, heading);
  for (const port of [8001, 8002, 8003, 8004, 8005, 8006, 8007]) assert.match(checklist, new RegExp(`\\b${port}\\b`));
  assert.match(checklist, /\/S\b/);
  assert.doesNotMatch(checklist, /- \[[xX]\]/, "no check is marked as done");
});

// The setup guide must follow the settings and names the app reads.
test("setup_guide_matches_the_app", () => {
  const guide = read("rust/stage7/SETUP.md");
  for (const path of [".env", "backend/gateway/.env", "backend/services/auth/.env",
    "backend/services/agent/.env", "backend/services/cookbook/.env"]) {
    assert.ok(guide.includes(`\`${path}\``), path);
  }
  for (const name of ["NEXUS_SERVICE_KEY", "JWT_SECRET", "MONGO_URI", "FIREBASE_PROJECT_ID", "HF_TOKEN"]) {
    assert.ok(guide.includes(name), name);
  }
  const image = /IMAGE: &str = "([^"]+)"/.exec(read("desktop/src-tauri/src/attendance/verify.rs"))[1];
  const model = /WORKER_NAME: &str = "([^"]+)"/.exec(read("desktop/src-tauri/src/attendance/worker.rs"))[1];
  assert.ok(guide.includes(`docker build -t ${image} desktop/attendance-runner`));
  assert.ok(guide.includes(`ollama pull ${model}`));
  assert.match(guide, /SmartScreen/);
  assert.match(guide, /Stage 5/);
});

test("kit_flag_and_package_kind_must_agree", () => {
  const record = (kit) => JSON.parse(readFileSync(join(kit.out, "KIT-RECORD.json"), "utf8"));
  const accepted = [
    [{}, false, "synthetic", "synthetic"],
    [{ personalRelease: true }, true, "personal", "synthetic"],
    [{ personalRelease: true, personalEarlier: true }, true, "personal", "personal"],
  ];
  for (const [packages, personal, kind, earlier] of accepted) {
    const kit = world(packages);
    const made = makeKit({ ...kit, personal });
    assert.equal(made.kind, kind);
    assert.deepEqual(record(kit), { kind, commit: COMMIT, release: kind, earlier });
    assert.match(readFileSync(join(kit.out, "KIT-SHA256SUMS"), "utf8"), /  KIT-RECORD\.json\n/);
  }

  const refused = {
    "personal release without the flag": [{ personalRelease: true }, false, /clean synthetic test build/],
    "personal earlier without the flag": [{ personalEarlier: true }, false, /clean synthetic test build/],
    "synthetic release with the flag": [{}, true, /clean personal build/],
    "synthetic release, personal earlier": [{ personalEarlier: true }, true, /clean personal build/],
    "label of the other kind": [
      { personalRelease: true, release: (w) => (w.record.label = "LOCAL TEST BUILD: x") }, true, /personal build/],
    "sign-in of the other kind": [
      { personalRelease: true, release: (w) => (w.record.signIn = "synthetic") }, true, /personal build/],
    "dirty personal release": [
      { personalRelease: true, release: (w) => (w.record.dirty = true) }, true, /clean personal build/],
    "unknown earlier kind": [
      { personalRelease: true, earlier: (w) => (w.record.signIn = "firebase") }, true,
      /clean synthetic test build or personal build/],
    "a key in a personal package": [
      { personalRelease: true, release: (w) => (w.record.note = `AIza${"z".repeat(35)}`) }, true, /Secret scan/],
  };
  for (const [name, [packages, personal, expected]] of Object.entries(refused)) {
    const kit = world(packages);
    assert.throws(() => makeKit({ ...kit, personal }), expected, name);
    assert.equal(existsSync(kit.out), false, name);
  }
});

test("kit_personal_mode_is_an_explicit_flag", () => {
  assert.deepEqual(parseKitArguments(["--personal", "--out", "k", "--release", "a", "--earlier", "b"], {}),
    { out: "k", release: "a", earlier: "b", personal: true });
  assert.equal("personal" in parseKitArguments(["--out", "k", "--release", "a", "--earlier", "b"], {}), false);
  assert.throws(() => parseKitArguments(["--out", "k", "--personal", "yes"], {}), /Usage/);
});

test("kit_guides_are_true_for_both_kinds_of_package", () => {
  const checklist = read("rust/stage7/testkit/CHECKLIST.md").replace(/\s+/g, " ");
  const guide = read("rust/stage7/SETUP.md").replace(/\s+/g, " ");
  assert.doesNotMatch(checklist, /The two setups are local test builds/);
  assert.match(checklist, /KIT-RECORD\.json/);
  assert.match(checklist, /personal build/i);
  assert.match(checklist, /No check here covers sign-in/);
  assert.match(guide, /personal build/i);
  assert.match(guide, /not for distribution/);
});
