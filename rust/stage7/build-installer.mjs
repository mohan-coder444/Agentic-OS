// Builds the per-user Windows installer and publishes it only if the extracted
// payload matches the inventory and carries no secret.
//
//   node rust/stage7/build-installer.mjs [--version X.Y.Z] [--out <dir>]
//     [--extra-file removed-later.txt] [--personal]
//
// --extra-file makes the earlier test package: version 1.0.0 with one synthetic
// file that the release does not have, in its own --out directory.
//
// NEXUS_TEST_ROOT must name this checkout's synthetic fixture, whose
// frontend/.env holds made-up Firebase web values. With --personal it must name
// the owner's folder instead, and only the six public Firebase web values of its
// frontend/.env are used. Nothing built here is run.
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import {
  appendFileSync,
  constants,
  copyFileSync,
  cpSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  statfsSync,
  writeFileSync,
} from "node:fs";
import { dirname, isAbsolute, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { PUBLIC_FIREBASE_VALUES, parseFirebaseEnv } from "../../desktop/build-tauri.mjs";
import { REQUIRED_FIREBASE_VALUES } from "../../desktop/build-guard.js";
import { STAGE_OUTPUT_ROOT, assertNoLinkedAncestors, assertStageOutput, stagePayload } from "./stage-payload.mjs";
import { toolEnv } from "./tool-env.mjs";
import { checkImages, listFiles, scanSecrets, sha256, verifyPayload } from "./verify-payload.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(here, "..", "..");
const TAURI_DIR = join(REPO_ROOT, "desktop", "src-tauri");
const TRIPLE = "x86_64-pc-windows-msvc";
const SHARED_TARGET = "C:\\nexus-target\\stage3";
const FIXTURE_ROOT = [".superpowers", "sdd", "2026-12-28-stage-7-installer", "fixture-root"];
export const STAGE7_TARGET = "C:\\nexus-target\\stage3\\stage7";
const RELEASE_DIR = join(STAGE7_TARGET, TRIPLE, "release");
const MIN_FREE = 8 * 1024 ** 3;
// What must stay free beside the checkout after the bundle inputs are copied.
const DRIVE_FLOOR = 1024 ** 3;
const PRODUCT = "Nexus AI Desktop";
export const MAIN_BINARY = "nexus-ai-desktop.exe";
export const MANIFEST = "install-manifest.txt";
export const SETUP = "Nexus-AI-Setup.exe";
export const ARTIFACTS = [SETUP, "payload-inventory.json", "SHA256SUMS", "build-record.json"];
export const EXTRA_FILE = "removed-later.txt";
export const EXTRA_CONTENT = "Stage 7 synthetic upgrade marker. The release does not contain this file.\n";
export const EARLIER_VERSION = "1.0.0";
export const SYNTHETIC_RECORD = {
  label: "LOCAL TEST BUILD: synthetic Firebase configuration, sign-in does not work",
  signIn: "synthetic",
};
export const PERSONAL_RECORD = {
  label: "PERSONAL BUILD: the owner's public Firebase web configuration, unsigned, not for distribution",
  signIn: "configured",
};
const CLI_VERSION = "2.11.4";
const SEVEN_ZIP = "C:\\Program Files\\7-Zip\\7z.exe";
export const BOOTSTRAPPER = "$PLUGINSDIR/MicrosoftEdgeWebview2Setup.exe";
// Setup extracts the payload here, and keeps its own copy of the file list here.
const STAGED = "$INSTDIR.new/";
export const EMBEDDED_LIST = "$PLUGINSDIR/nexus-new-manifest.txt";
const HOOKS = "install-safety.nsh";
// The longest list line safety.nsh accepts.
const MAX_LIST_PATH = 240;
const DEVICE_NAME = /^(?:CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(?:\..*)?$/i;

// What 7-Zip shows of the installer itself, beside the payload.
const INSTALLER_ENTRIES = [
  /^\$PLUGINSDIR\/(?:System|nsDialogs|NSISdl|LangDLL|nsis_tauri_utils)\.dll$/,
  /^\$PLUGINSDIR\/modern-(?:wizard|header)\.bmp$/,
  /^\$PLUGINSDIR\/(?:MicrosoftEdgeWebview2Setup\.exe|nexus-new-manifest\.txt)$/,
  /^\$INSTDIR\.new\/uninstall\.exe(?:\.nsis)?$/,
];

const ordinal = (a, b) => (a < b ? -1 : a > b ? 1 : 0);
const pathKey = (path) => resolve(path.replace(/^\\\\\?\\/, "")).toLowerCase();

// An explicit --target puts host artifacts in <target>/release, so the target
// directory must not be the shared one that holds the Stage 5 executable.
export function cargoEnv(env) {
  return {
    ...toolEnv(env),
    CARGO_TARGET_DIR: STAGE7_TARGET,
    CARGO_BUILD_BUILD_DIR: STAGE7_TARGET,
    CARGO_BUILD_JOBS: "2",
    CARGO_INCREMENTAL: "0",
    CARGO_PROFILE_RELEASE_DEBUG: "0",
    RUSTFLAGS: "-C target-feature=+crt-static",
  };
}

// `tauri bundle` reads cargo metadata and looks for the binary in the same place.
export const bundleEnv = (env) => cargoEnv(env);

function statOrNull(path) {
  try {
    return lstatSync(path);
  } catch (error) {
    if (error.code === "ENOENT") return null;
    throw error;
  }
}

// lstat on every component, the last one included. Nothing past a link is read.
const assertPlainDirectory = (directory) => assertNoLinkedAncestors(join(directory, "_"));

function assertPlainFile(file) {
  assertPlainDirectory(dirname(file));
  const stat = statOrNull(file);
  if (!stat) return;
  if (stat.isSymbolicLink() || !stat.isFile()) throw new Error(`Refusing a link or special file: ${file}`);
  if (stat.nlink > 1) throw new Error(`Refusing a hard link: ${file}`);
}

// A hard link is allowed only when all of its names are inside the tree, as
// cargo's own are.
function assertPlainTree(root) {
  assertPlainDirectory(root);
  if (!statOrNull(root)) return;
  const linked = new Map();
  const visit = (directory) => {
    for (const name of readdirSync(directory)) {
      const path = join(directory, name);
      const stat = lstatSync(path, { bigint: true });
      if (stat.isSymbolicLink()) throw new Error(`Refusing a link in a build destination: ${path}`);
      if (stat.isDirectory()) visit(path);
      else if (stat.nlink > 1n) {
        const key = `${stat.dev}:${stat.ino}`;
        const file = linked.get(key) ?? { path, unseen: stat.nlink };
        file.unseen -= 1n;
        linked.set(key, file);
      }
    }
  };
  visit(root);
  for (const { path, unseen } of linked.values()) {
    if (unseen > 0n) throw new Error(`Refusing a hard link that leaves a build destination: ${path}`);
  }
}

// Where Vite, cargo and the bundler write. A link there could carry a write,
// or Vite's emptying of dist, into the live release.
function assertBuildDestinations(repoRoot, targetRoot, outputRoot) {
  const inRepo = (path) => join(repoRoot, path);
  assertPlainTree(targetRoot);
  for (const tree of ["frontend/dist", "frontend/node_modules/.vite", "frontend/node_modules/.vite-temp",
    "desktop/src-tauri/gen"]) {
    assertPlainTree(inRepo(tree));
  }
  for (const directory of [outputRoot, inRepo("rust/stage7"), inRepo("frontend/node_modules")]) {
    assertPlainDirectory(directory);
  }
  for (const file of ["desktop/src-tauri/Cargo.toml", "desktop/src-tauri/Cargo.lock", "frontend/.env.desktop",
    "frontend/.env.example"]) {
    assertPlainFile(inRepo(file));
  }
}

// Only the synthetic fixture is ever read. The paths are compared as text
// first, so a foreign NEXUS_TEST_ROOT is refused without being looked at.
function readFixture(supplied, repoRoot) {
  const root = join(resolve(repoRoot), ...FIXTURE_ROOT);
  if (!supplied || !isAbsolute(supplied) || resolve(supplied).toLowerCase() !== root.toLowerCase()) {
    throw new Error(`NEXUS_TEST_ROOT must be the synthetic fixture: ${root}`);
  }
  const file = join(root, "frontend", ".env");
  assertPlainFile(file);
  if (!statOrNull(file)) throw new Error(`NEXUS_TEST_ROOT has no frontend/.env: ${root}`);
  const text = readFileSync(file, "utf8");
  if (!/^#.*SYNTHETIC FIXTURE/m.test(text)) {
    throw new Error("NEXUS_TEST_ROOT frontend/.env is not marked SYNTHETIC FIXTURE");
  }
  const parsed = parseFirebaseEnv(text);
  const values = Object.fromEntries(
    PUBLIC_FIREBASE_VALUES.filter((name) => parsed[name]).map((name) => [name, parsed[name]])
  );
  if (REQUIRED_FIREBASE_VALUES.some(({ env }) => !values[env])) {
    throw new Error("NEXUS_TEST_ROOT frontend/.env lacks the public Firebase web configuration");
  }
  return { root, values };
}

// The owner's own folder. Nothing but its frontend/.env is read, and no message
// here carries a value from it.
function readPersonal(supplied) {
  if (!supplied || !isAbsolute(supplied)) {
    throw new Error("--personal needs NEXUS_TEST_ROOT set to an absolute folder");
  }
  const root = resolve(supplied);
  const file = join(root, "frontend", ".env");
  assertPlainFile(file);
  if (!statOrNull(file)) throw new Error(`NEXUS_TEST_ROOT has no frontend/.env: ${root}`);
  const text = readFileSync(file, "utf8");
  if (/SYNTHETIC FIXTURE/.test(text)) {
    throw new Error("--personal refuses a frontend/.env marked SYNTHETIC FIXTURE");
  }
  const parsed = parseFirebaseEnv(text);
  const missing = PUBLIC_FIREBASE_VALUES.filter((name) => !parsed[name]);
  if (missing.length > 0) {
    throw new Error(`NEXUS_TEST_ROOT frontend/.env has no value for: ${missing.join(", ")}`);
  }
  return { root, values: Object.fromEntries(PUBLIC_FIREBASE_VALUES.map((name) => [name, parsed[name]])) };
}

export function checkBuildGuards(
  env,
  freeBytes,
  outDir,
  { repoRoot = REPO_ROOT, targetRoot = STAGE7_TARGET, outputRoot = STAGE_OUTPUT_ROOT, personal = false } = {}
) {
  const shared = [SHARED_TARGET, STAGE7_TARGET].map(pathKey);
  if (env.CARGO_TARGET_DIR && !shared.includes(pathKey(env.CARGO_TARGET_DIR))) {
    throw new Error(`Refusing inherited CARGO_TARGET_DIR: ${env.CARGO_TARGET_DIR}`);
  }
  for (const name of ["CARGO_BUILD_TARGET_DIR", "CARGO_BUILD_BUILD_DIR", "CARGO_BUILD_TARGET", "CARGO_ENCODED_RUSTFLAGS"]) {
    if (env[name]) throw new Error(`Refusing inherited ${name}`);
  }
  if (!(freeBytes >= MIN_FREE)) throw new Error("Less than 8 GiB is free on C:");

  const out = resolve(outDir);
  if (pathKey(out) !== pathKey(outputRoot)) {
    assertStageOutput(out);
    for (let parent = dirname(out); pathKey(parent) !== pathKey(STAGE_OUTPUT_ROOT); parent = dirname(parent)) {
      if (["inventory.json", "sidecar", "build-record.json"].some((name) => existsSync(join(parent, name)))) {
        throw new Error(`Output directory is inside an earlier stage: ${parent}`);
      }
    }
  }
  assertBuildDestinations(repoRoot, targetRoot, outputRoot);
  for (const name of ARTIFACTS) {
    if (statOrNull(join(out, name))) throw new Error(`Output already holds ${name}; refusing to overwrite`);
  }

  const localTarget = join(repoRoot, "desktop", "src-tauri", "target");
  if (statOrNull(localTarget)) throw new Error(`A local target directory exists: ${localTarget}`);

  // build-tauri.mjs falls back to another checkout when this is unset.
  return personal ? readPersonal(env.NEXUS_TEST_ROOT) : readFixture(env.NEXUS_TEST_ROOT, repoRoot);
}

// safety.nsh searches this list without regard to case, and refuses it unless
// every line is a plain path that names one file.
export function installManifest(sidecarFiles) {
  const seen = new Set();
  const lines = [...sidecarFiles, MAIN_BINARY, MANIFEST].map((path) => {
    if (/[^\x20-\x7e]/.test(path)) throw new Error(`Manifest paths must be ASCII: ${path}`);
    const parts = path.split(/[\\/]/);
    if (parts.some((part) => part === "" || part === "." || part === ".." || /[<>:"|?*~]|[ .]$/.test(part)
      || DEVICE_NAME.test(part))) {
      throw new Error(`Manifest paths must be plain relative paths: ${path}`);
    }
    if (path.length > MAX_LIST_PATH) throw new Error(`Manifest path is too long: ${path}`);
    const line = path.replaceAll("/", "\\");
    const key = line.toUpperCase();
    if (seen.has(key)) throw new Error(`Manifest names a file twice: ${path}`);
    if (key === "UNINSTALL.EXE") throw new Error(`Manifest path is reserved: ${path}`);
    seen.add(key);
    return line;
  });
  return `${lines.sort((a, b) => ordinal(a.toUpperCase(), b.toUpperCase())).join("\r\n")}\r\n`;
}

// The longest install directory under which every file (259 characters) and
// directory (247) still has a path NSIS can open, beside it as ".new" or ".old".
export function installRootLimit(paths) {
  let limit = 259;
  for (const path of paths) {
    const relativePath = path.replaceAll("/", "\\");
    const directory = relativePath.lastIndexOf("\\");
    limit = Math.min(limit, 259 - 1 - relativePath.length);
    if (directory >= 0) limit = Math.min(limit, 247 - 1 - directory);
  }
  return limit - ".new".length;
}

// The generated script must extract exactly the inventory, each file from the
// place it was reviewed in, into the staging directory and nowhere else.
export function checkScript(script, { mainBinary, sources, hooks }) {
  const seen = new Set();
  const count = { define: 0, main: 0, hooks: 0, list: 0, uninstaller: 0 };
  let staging = false;
  const needStaging = (line, ok = staging) => {
    if (!ok) throw new Error(`Instruction outside the staging directory: ${line}`);
  };
  for (const line of script.split(/\r?\n/).map((raw) => raw.trim())) {
    const define = /^!define MAINBINARYSRCPATH "(.*)"$/.exec(line);
    if (define) {
      if (pathKey(define[1]) !== pathKey(mainBinary)) throw new Error(`Unexpected main binary: ${define[1]}`);
      count.define += 1;
    }
    const include = /^!include "(.*)"$/.exec(line);
    if (include && pathKey(include[1]) === pathKey(hooks)) count.hooks += 1;
    if (/^SetOutPath\s/i.test(line)) staging = line === 'SetOutPath "$INSTDIR.new"';
    if (/^CreateDirectory "\$INSTDIR/i.test(line)) needStaging(line, line.startsWith('CreateDirectory "$INSTDIR.new\\'));
    if (/^WriteUninstaller\s/i.test(line)) {
      needStaging(line, line === 'WriteUninstaller "$INSTDIR.new\\uninstall.exe"');
      count.uninstaller += 1;
    }
    if (!/^File(?:\s|$)/i.test(line)) continue;
    if (line === 'File "${MAINBINARYSRCPATH}"') {
      needStaging(line);
      count.main += 1;
      continue;
    }
    if (line === 'File "/oname=$PLUGINSDIR\\nexus-new-manifest.txt" "${NEXUS_MANIFEST_SOURCE}"') {
      count.list += 1;
      continue;
    }
    if (/^File "\/oname=\$PLUGINSDIR\\MicrosoftEdgeWeb[Vv]iew2\w*\.exe" "\$\{WEBVIEW2\w+PATH\}"$/.test(line)) continue;
    const match = /^File \/a "\/oname=([^"]+)" "([^"]+)"$/.exec(line);
    if (!match) throw new Error(`Unexpected File instruction: ${line}`);
    const destination = match[1].replaceAll("$$", "$").replace(/\\+/g, "/");
    const source = match[2].replaceAll("$$", "$");
    if (!sources.has(destination)) throw new Error(`Script installs a file that is not in the inventory: ${destination}`);
    needStaging(line);
    if (seen.has(destination)) throw new Error(`Script installs a file twice: ${destination}`);
    if (pathKey(source) !== pathKey(sources.get(destination))) {
      throw new Error(`Unexpected source for ${destination}: ${source}`);
    }
    if (source.length >= 260) throw new Error(`Source path is too long for NSIS: ${source}`);
    seen.add(destination);
  }
  if (count.define !== 1 || count.main !== 1) throw new Error("Script must install the main binary exactly once");
  if (count.hooks !== 1) throw new Error("Script does not include the install safety rules");
  if (count.list !== 1) throw new Error("Script does not embed the file list");
  if (count.uninstaller !== 1) throw new Error("Script does not write the uninstaller in the staging directory");
  for (const destination of sources.keys()) {
    if (!seen.has(destination)) throw new Error(`Script does not install ${destination}`);
  }
}

// `tauri bundle` drops the drive letter from `bundle.resources` and
// `bundle.icon` and resolves them on the drive it runs from, so its inputs are
// copied into this checkout.
export function copyBundleInputs(parent, { sidecar, manifest, icon, extra }, { freeBytes = driveFree, created } = {}) {
  const sizes = [...listFiles(sidecar).map((file) => join(sidecar, file)), manifest, icon, ...(extra ? [extra] : [])];
  const needed = sizes.reduce((sum, file) => sum + statSync(file).size, 0) + DRIVE_FLOOR;
  if (freeBytes(parent) < needed) {
    throw new Error(`Not enough free space beside ${parent}: the bundle inputs need ${needed} bytes`);
  }
  const root = mkdtempSync(join(parent, ".bundle-"));
  created?.(root);
  const inputs = {
    root,
    sidecar: join(root, "sidecar"),
    manifest: join(root, MANIFEST),
    icon: join(root, "icon.ico"),
    hooks: join(root, HOOKS),
    ...(extra ? { extra: join(root, EXTRA_FILE) } : {}),
  };
  cpSync(sidecar, inputs.sidecar, { recursive: true, errorOnExist: true, force: false });
  copyFileSync(manifest, inputs.manifest, constants.COPYFILE_EXCL);
  copyFileSync(icon, inputs.icon, constants.COPYFILE_EXCL);
  if (extra) copyFileSync(extra, inputs.extra, constants.COPYFILE_EXCL);
  const listed = readFileSync(inputs.manifest, "utf8").split("\r\n").filter(Boolean);
  writeFileSync(
    inputs.hooks,
    [
      `!define NEXUS_MANIFEST_SOURCE "${inputs.manifest}"`,
      `!define NEXUS_MAX_INSTDIR ${installRootLimit(listed)}`,
      `!include "${join(here, "nsis", "safety.nsh")}"`,
      "",
    ].join("\r\n"),
    { flag: "wx" }
  );
  return inputs;
}

export function bundleConfig(version, { sidecar, manifest, icon, hooks, extra }) {
  const slashes = (path) => path.replaceAll("\\", "/");
  return {
    version,
    bundle: {
      resources: {
        [`${slashes(sidecar)}/`]: "sidecar/",
        [slashes(manifest)]: MANIFEST,
        ...(extra ? { [slashes(extra)]: EXTRA_FILE } : {}),
      },
      icon: [icon],
      windows: { nsis: { installerIcon: icon, installerHooks: hooks } },
    },
  };
}

function driveFree(path) {
  const { bavail, bsize } = statfsSync(path);
  return bavail * bsize;
}

// `needed` is what the step is about to write to C:.
function step(message, needed = 0) {
  const free = driveFree("C:\\");
  console.log(`== ${message} (C: ${(free / 1024 ** 3).toFixed(2)} GiB free)`);
  if (free - needed < MIN_FREE) throw new Error("Less than 8 GiB is free on C:");
}

// Replaces configuration values in a child's output. No value holds a newline,
// so passing on whole lines only also catches one split across chunks.
export function redactor(secrets, emit, found) {
  const needles = secrets
    .flatMap((value) => ["utf8", "utf16le"].map((encoding) => Buffer.from(value, encoding).toString("latin1")))
    .sort((a, b) => b.length - a.length);
  let pending = "";
  const pass = (text) => {
    for (const needle of needles) {
      if (!text.includes(needle)) continue;
      found();
      text = text.replaceAll(needle, "[redacted]");
    }
    if (text) emit(Buffer.from(text, "latin1"));
  };
  return {
    write(chunk) {
      pending += chunk.toString("latin1");
      const end = pending.lastIndexOf("\n") + 1;
      pass(pending.slice(0, end));
      pending = pending.slice(end);
    },
    end() {
      pass(pending);
      pending = "";
    },
  };
}

// Runs a child and keeps its output in a log that is scanned with the rest.
// None of `secrets` is shown, logged or returned, and a logged one fails the run.
export function run(
  command,
  args,
  { cwd = REPO_ROOT, env, log, quiet = false, secrets = [], stdout = process.stdout, stderr = process.stderr }
) {
  return new Promise((done, fail) => {
    const child = spawn(command, args, { cwd, env, stdio: ["ignore", "pipe", "pipe"], windowsHide: true });
    const chunks = [];
    let leaked = false;
    const filters = [[child.stdout, quiet ? null : stdout, chunks], [child.stderr, stderr, null]].map(
      ([stream, echo, keep]) => {
        const emit = (chunk) => {
          keep?.push(chunk);
          if (log) appendFileSync(log, chunk);
          echo?.write(chunk);
        };
        const filter = secrets.length > 0
          ? redactor(secrets, emit, () => (leaked = true))
          : { write: emit, end() {} };
        stream.on("data", (chunk) => filter.write(chunk));
        return filter;
      }
    );
    child.on("error", fail);
    child.on("close", (code) => {
      for (const filter of filters) filter.end();
      if (leaked && log) fail(new Error(`A configuration value was found in the output for ${log}`));
      else if (code === 0) done(Buffer.concat(chunks).toString("utf8"));
      else fail(new Error(`${command} exited with code ${code}`));
    });
  });
}

// The one child that is told where the configuration is.
export const frontendBuild = ({ env, root, log }, runner = run) =>
  runner(process.execPath, [join(REPO_ROOT, "desktop", "build-tauri.mjs"), "--frontend-only"], {
    env: { ...toolEnv(env), NEXUS_TEST_ROOT: root },
    log,
  });

function cargoArtifacts(output) {
  let executable;
  let outDir;
  for (const line of output.split("\n")) {
    if (!line.startsWith("{")) continue;
    const message = JSON.parse(line);
    if (message.reason === "compiler-artifact" && message.target.name === "nexus-ai-desktop"
      && message.target.kind.includes("bin")) executable = message.executable;
    if (message.reason === "build-script-executed" && message.package_id.includes("nexus-ai-desktop")) {
      outDir = message.out_dir;
    }
  }
  if (!executable || !outDir) throw new Error("cargo did not report the desktop executable and its out_dir");
  if (pathKey(executable) !== pathKey(join(RELEASE_DIR, MAIN_BINARY))) {
    throw new Error(`The executable is not in the isolated target: ${executable}`);
  }
  return { executable, icon: join(outDir, "icon.ico") };
}

// `tauri bundle` writes the bundle type into the executable while packaging and
// restores it afterwards, so the installed file differs from the built one.
function bundledExecutable(path) {
  const content = readFileSync(path);
  const marker = "__TAURI_BUNDLE_TYPE_VAR_UNK";
  const at = content.indexOf(marker);
  if (at < 0 || content.indexOf(marker, at + 1) >= 0) {
    throw new Error("The executable does not hold exactly one bundle type marker");
  }
  content.write("__TAURI_BUNDLE_TYPE_VAR_NSS", at, "latin1");
  return content;
}

function readScript(path) {
  const content = readFileSync(path);
  if (content[0] === 0xff && content[1] === 0xfe) return content.toString("utf16le", 2);
  return content.toString("utf8").replace(/^\uFEFF/, "");
}

export async function signature(file, env, log, runner = run) {
  const powershell = join(process.env.SystemRoot, "System32", "WindowsPowerShell", "v1.0", "powershell.exe");
  const output = await runner(
    powershell,
    [
      "-NoProfile",
      "-NonInteractive",
      "-Command",
      "$s = Get-AuthenticodeSignature -LiteralPath $env:NEXUS_SIGNED_FILE; " +
        "[Console]::Out.Write(\"$($s.Status)|$($s.SignerCertificate.Subject)\")",
    ],
    { env: { ...env, NEXUS_SIGNED_FILE: file }, log }
  );
  const [status, subject = ""] = output.trim().split("|");
  if (status !== "Valid" || !/(?:^|, )O=Microsoft Corporation(?:,|$)/.test(subject)) {
    throw new Error(`The WebView2 bootstrapper is not validly signed by Microsoft: ${status} ${subject}`);
  }
  return { status, subject };
}

const fileRecord = (path) => {
  const content = readFileSync(path);
  return { size: content.length, sha256: sha256(content) };
};

export function parseArguments(args) {
  const base = JSON.parse(readFileSync(join(TAURI_DIR, "tauri.conf.json"), "utf8"));
  const options = { version: base.version, out: STAGE_OUTPUT_ROOT };
  for (let index = 0; index < args.length; index += 2) {
    if (args[index] === "--personal") {
      options.personal = true;
      index -= 1;
      continue;
    }
    const name = { "--version": "version", "--out": "out", "--extra-file": "extraFile" }[args[index]];
    if (!name || !args[index + 1]) {
      throw new Error(
        "Usage: node rust/stage7/build-installer.mjs [--version X.Y.Z] [--out <dir>] [--extra-file removed-later.txt]"
          + " [--personal]"
      );
    }
    options[name] = args[index + 1];
  }
  if (!/^(?:0|[1-9]\d{0,4})(?:\.(?:0|[1-9]\d{0,4})){2}$/.test(options.version)) {
    throw new Error("--version must be X.Y.Z");
  }
  // A release must never carry the test file. checkBuildGuards then requires
  // that --out does not exist yet.
  if (options.extraFile !== undefined && (options.extraFile !== EXTRA_FILE || options.version !== EARLIER_VERSION
    || pathKey(options.out) === pathKey(STAGE_OUTPUT_ROOT))) {
    throw new Error(
      `--extra-file takes only ${EXTRA_FILE}, with --version ${EARLIER_VERSION} and its own --out directory`
    );
  }
  return options;
}

// The payload beyond the staged sidecar: the main binary, the file list and, in
// the earlier test package only, one file the release does not have.
export function describePayload({ work, stageFiles, main, extraFile }) {
  const extra = extraFile ? join(work, EXTRA_FILE) : undefined;
  if (extra) writeFileSync(extra, EXTRA_CONTENT, { flag: "wx" });
  const added = extra ? [{ path: EXTRA_FILE, ...fileRecord(extra) }] : [];
  const sidecar = [...stageFiles, ...added];
  const manifest = join(work, MANIFEST);
  writeFileSync(manifest, installManifest(sidecar.map((file) => file.path)), { flag: "wx" });
  const files = [
    ...sidecar,
    { path: MAIN_BINARY, size: main.length, sha256: sha256(main) },
    { path: MANIFEST, ...fileRecord(manifest) },
  ].sort((a, b) => ordinal(a.path, b.path));
  return { manifest, extra, files };
}

// Where the installer script must read each resource from.
export function payloadSources(stageFiles, inputs) {
  const sources = new Map(stageFiles.map((file) => [file.path, join(inputs.root, file.path)]));
  sources.set(MANIFEST, inputs.manifest);
  if (inputs.extra) sources.set(EXTRA_FILE, inputs.extra);
  return sources;
}

export const cargoBuild = ({ env, log }, runner = run) =>
  runner(
    "cargo",
    ["build", "--release", "--locked", "--target", TRIPLE, "--message-format=json-render-diagnostics"],
    { cwd: TAURI_DIR, env: cargoEnv(env), log, quiet: true }
  );

export const tauriBundle = ({ env, cliDir, config, log }, runner = run) =>
  runner(
    process.execPath,
    [
      join(cliDir, "tauri.js"), "bundle", "--bundles", "nsis", "--target", TRIPLE,
      "--config", join(here, "tauri.stage7.conf.json"), "--config", config, "--ci",
    ],
    { cwd: TAURI_DIR, env: bundleEnv(env), log }
  );

// git also needs the places its user configuration can live, or the dirty check
// would apply different ignore and line-ending rules.
export async function sourceState(env, runner = run) {
  const child = toolEnv(env);
  for (const name of ["HOME", "XDG_CONFIG_HOME"]) if (env[name]) child[name] = env[name];
  const git = async (...args) => (await runner("git", args, { env: child, quiet: true })).trim();
  return { commit: await git("rev-parse", "HEAD"), dirty: (await git("status", "--porcelain")) !== "" };
}

export async function toolRecords(
  { env, cliDir, node = process.execPath, sevenZip = SEVEN_ZIP, makensis },
  runner = run
) {
  const nativeDir = join(cliDir, "..", "cli-win32-x64-msvc");
  const [cli, native] = [cliDir, nativeDir].map(
    (dir) => JSON.parse(readFileSync(join(dir, "package.json"), "utf8")).version
  );
  if (cli !== CLI_VERSION || native !== CLI_VERSION) {
    throw new Error(`Run npm ci in rust/stage7: the CLI must be ${CLI_VERSION}`);
  }
  const options = { cwd: TAURI_DIR, env: toolEnv(env), quiet: true };
  const output = async (command, ...args) => (await runner(command, args, options)).trim();
  // rustup puts proxies on PATH, so the compiler and cargo are identified where
  // the toolchain that cargo build used keeps them.
  const sysroot = await output("rustc", "--print", "sysroot");
  const rustc = join(sysroot, "bin", "rustc.exe");
  const cargo = join(sysroot, "bin", "cargo.exe");
  return {
    node: process.version,
    tauriCli: cli,
    rustc: await output(rustc, "-V"),
    cargo: await output(cargo, "-V"),
    sevenZip: { version: /^7-Zip \S+/m.exec(await output(sevenZip, "i"))?.[0], ...fileRecord(sevenZip) },
    makensis: { version: await output(makensis, "/VERSION"), ...fileRecord(makensis) },
    hashes: {
      node: fileRecord(node),
      tauriCli: fileRecord(join(cliDir, "tauri.js")),
      tauriCliNative: fileRecord(join(nativeDir, "cli.win32-x64-msvc.node")),
      rustc: fileRecord(rustc),
      cargo: fileRecord(cargo),
    },
  };
}

// Everything that can withhold the package runs here, before `out` is created.
export async function checkAndPublish(release, runner = run) {
  const { version, commit, dirty, out, work, distDir, scriptDir, bundleDir, setup } = release;
  const { mainBinary, sources, hooks, inventory, env, canaries, allowed, tools, personal = false } = release;
  const log = (name) => join(work, "logs", `${name}.log`);
  const total = (files) => files.reduce((sum, file) => sum + file.size, 0);

  step("Compare the installer script and the extracted payload", total(inventory.files));
  checkScript(readScript(join(scriptDir, "installer.nsi")), { mainBinary, sources, hooks });
  // A short path inside this run's work directory.
  const extracted = join(work, "x");
  mkdirSync(extracted);
  await runner(SEVEN_ZIP, ["x", "-y", "-bd", `-o${extracted}`, setup], { env, log: log("extract") });
  const internal = (file) => INSTALLER_ENTRIES.some((pattern) => pattern.test(file));
  const entries = listFiles(extracted);
  const drift = verifyPayload(join(extracted, STAGED), inventory);
  drift.unexpected = [
    ...drift.unexpected.map((file) => STAGED + file),
    ...entries.filter((file) => !file.startsWith(STAGED)),
  ].filter((file) => !internal(file));
  if (drift.missing.length + drift.unexpected.length + drift.changed.length > 0) {
    throw new Error(`The extracted payload differs from the inventory: ${JSON.stringify(drift).slice(0, 4000)}`);
  }
  const installerEntries = entries.filter(internal).map((path) => ({ path, ...fileRecord(join(extracted, path)) }));
  const listed = inventory.files.find((file) => file.path === MANIFEST);
  if (installerEntries.find((entry) => entry.path === EMBEDDED_LIST)?.sha256 !== listed.sha256) {
    throw new Error("The installer does not embed the file list it installs");
  }

  step("PE headers and imports");
  const approved = [MAIN_BINARY, "sidecar/node/node.exe", ...inventory.nativeModules].map((file) => STAGED + file);
  const { images, problems } = checkImages(extracted, approved);
  const imageProblems = problems.filter((problem) => !internal(problem.file));
  if (imageProblems.length > 0) throw new Error(`PE check failed: ${JSON.stringify(imageProblems)}`);

  step("Bootstrapper signature");
  if (!installerEntries.some((entry) => entry.path === BOOTSTRAPPER)) {
    throw new Error("The installer does not embed the WebView2 bootstrapper");
  }
  const bootstrapper = {
    ...fileRecord(join(extracted, BOOTSTRAPPER)),
    ...(await signature(join(extracted, BOOTSTRAPPER), env, log("signature"), runner)),
  };

  step("Secret scan");
  // The general scan lets public Google keys through, and a log may hold none.
  if (personal) {
    const logs = join(work, "logs");
    const holding = scanSecrets(logs, allowed, { allowed })
      .filter((finding) => finding.rule === "known-value")
      .map((finding) => join(logs, finding.file));
    if (holding.length > 0) throw new Error(`A configuration value was found in a log: ${holding.join(", ")}`);
  }
  // `work` holds the stage, the logs and the extracted payload.
  const findings = [work, distDir, scriptDir, bundleDir].flatMap((dir) =>
    scanSecrets(dir, canaries, { allowed }).map((finding) => ({ dir, ...finding }))
  );
  if (findings.length > 0) throw new Error(`Secret scan failed: ${JSON.stringify(findings, null, 1)}`);

  step("Publish");
  mkdirSync(out, { recursive: true });
  copyFileSync(setup, join(out, SETUP), constants.COPYFILE_EXCL);
  const artifact = fileRecord(join(out, SETUP));
  const record = {
    ...(personal ? PERSONAL_RECORD : SYNTHETIC_RECORD),
    commit,
    dirty,
    version,
    target: TRIPLE,
    builtAt: new Date().toISOString(),
    artifact: { name: SETUP, ...artifact },
    payload: { files: inventory.files.length, bytes: total(inventory.files) },
    installerEntries,
    images: images.map((image) => ({ ...image, file: image.file.slice(STAGED.length) })),
    bootstrapper,
    tools: {
      ...tools,
      plugins: installerEntries.filter((entry) => /^\$PLUGINSDIR\/.*\.dll$/.test(entry.path)),
    },
  };
  const publish = (name, content) => writeFileSync(join(out, name), content, { flag: "wx" });
  publish("payload-inventory.json", `${JSON.stringify(inventory, null, 2)}\n`);
  publish("build-record.json", `${JSON.stringify(record, null, 2)}\n`);
  publish(
    "SHA256SUMS",
    [SETUP, "payload-inventory.json", "build-record.json"]
      .map((name) => `${fileRecord(join(out, name)).sha256}  ${name}\n`)
      .join("")
  );
  // This run's own scratch copy of the payload.
  rmSync(extracted, { recursive: true, force: true });
  return record;
}

// A failed run keeps its scratch for inspection and names it, with anything it
// had already written to `out`. The guards refused an `out` that held artifacts.
export async function reportingLeftovers({ scratch, out, log = console.error }, action) {
  try {
    return await action();
  } catch (error) {
    const left = [...scratch, ...ARTIFACTS.map((name) => join(out, name))].filter((path) => existsSync(path));
    if (left.length > 0) log(`Left in place by this failed run:\n${left.map((path) => `  ${path}`).join("\n")}`);
    throw error;
  }
}

async function build(args) {
  const { version, out, extraFile, personal = false } = parseArguments(args);
  const { root, values } = checkBuildGuards(process.env, driveFree("C:\\"), out, { personal });
  const cliDir = join(here, "node_modules", "@tauri-apps", "cli");
  const cli = JSON.parse(readFileSync(join(cliDir, "package.json"), "utf8"));
  if (cli.version !== CLI_VERSION) throw new Error(`Run npm ci in rust/stage7: the CLI must be ${CLI_VERSION}`);
  const scratch = [];
  await reportingLeftovers({ scratch, out }, () =>
    buildPackage({ version, out, extraFile, personal, root, values, cliDir, scratch })
  );
}

async function buildPackage({ version, out, extraFile, personal, root, values, cliDir, scratch }) {
  const secrets = personal ? Object.values(values) : [];
  const runner = (command, args, options) => run(command, args, { ...options, secrets });
  // Values no artifact may contain. A hit means the shell leaked into a build.
  const canaries = [
    "VITE_NEXUS_CANARY", "VITE_FIREBASE_PRIVATE_CANARY", "NEXUS_CANARY_SECRET", "NEXUS_CANARY_API_KEY",
  ].map((name) => (process.env[name] = `canary-${randomBytes(16).toString("hex")}`));

  mkdirSync(STAGE_OUTPUT_ROOT, { recursive: true });
  const work = mkdtempSync(join(STAGE_OUTPUT_ROOT, "w-"));
  scratch.push(work);
  const logs = join(work, "logs");
  mkdirSync(logs);
  const log = (name) => join(logs, `${name}.log`);
  const env = toolEnv(process.env);
  console.log(`Work directory: ${work}`);

  const { commit, dirty } = await sourceState(process.env, runner);

  step("Frontend");
  await frontendBuild({ env: process.env, root, log: log("frontend") }, runner);

  step("cargo build --release");
  const { executable, icon } = cargoArtifacts(await cargoBuild({ env: process.env, log: log("cargo") }, runner));

  step("Stage the sidecar");
  const stage = await stagePayload({ out: join(work, "stage") });

  const main = bundledExecutable(executable);
  const payload = describePayload({ work, stageFiles: stage.inventory.files, main, extraFile });
  const inventory = {
    node: stage.inventory.node,
    dependencies: stage.inventory.dependencies,
    nativeModules: stage.inventory.nativeModules,
    files: payload.files,
  };

  step("tauri bundle");
  const config = join(work, "tauri.bundle.json");
  const bundled = { sidecar: join(stage.root, "sidecar"), manifest: payload.manifest, icon, extra: payload.extra };
  const inputs = copyBundleInputs(here, bundled, { created: (path) => scratch.push(path) });
  writeFileSync(config, JSON.stringify(bundleConfig(version, inputs), null, 2), { flag: "wx" });
  const started = Date.now();
  await tauriBundle({ env: process.env, cliDir, config, log: log("bundle") }, runner);
  const bundleDir = join(RELEASE_DIR, "bundle", "nsis");
  const setup = join(bundleDir, `${PRODUCT}_${version}_x64-setup.exe`);
  if (statSync(setup).mtimeMs < started - 2000) throw new Error(`The bundler did not write ${setup}`);

  step("Tool versions");
  const tools = await toolRecords({
    env: process.env,
    cliDir,
    makensis: join(STAGE7_TARGET, ".tauri", "NSIS", "makensis.exe"),
  }, runner);

  const sources = payloadSources(stage.inventory.files, inputs);
  const record = await checkAndPublish({
    version,
    commit,
    dirty,
    out,
    work,
    distDir: join(REPO_ROOT, "frontend", "dist"),
    scriptDir: join(RELEASE_DIR, "nsis", "x64"),
    bundleDir,
    setup,
    mainBinary: executable,
    sources,
    hooks: inputs.hooks,
    inventory,
    env,
    canaries,
    allowed: Object.values(values),
    tools,
    personal,
  }, runner);
  // This run's own copy of the bundle inputs.
  rmSync(inputs.root, { recursive: true, force: true });

  step("Done");
  console.log(`${record.label}`);
  console.log(`${join(out, SETUP)} size=${record.artifact.size} sha256=${record.artifact.sha256}`);
  console.log(`payload files=${record.payload.files} bytes=${record.payload.bytes}`);
  console.log(`build tree: ${relative(REPO_ROOT, here)} commit=${commit}${dirty ? " (dirty)" : ""}`);
}
if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  build(process.argv.slice(2)).catch((error) => {
    console.error(error.message);
    process.exitCode = 1;
  });
}
