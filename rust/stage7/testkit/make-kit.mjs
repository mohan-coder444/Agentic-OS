// Assembles the clean-machine kit from two named builder outputs.
//
//   node rust/stage7/testkit/make-kit.mjs --out <dir> --release <name> --earlier <name>
//
// <name> is a folder directly under C:\nexus-target\stage7-out;
// NEXUS_KIT_RELEASE and NEXUS_KIT_EARLIER may name them instead. Nothing picks a
// package for you. <dir> must not exist and lies under the same output root (or
// the temp directory). Nothing is run, and the project folder written here holds
// only the made-up values below.
import { lstatSync, mkdirSync, readFileSync, readdirSync, realpathSync, writeFileSync } from "node:fs";
import { dirname, isAbsolute, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import {
  ARTIFACTS,
  BOOTSTRAPPER,
  EARLIER_VERSION,
  EMBEDDED_LIST,
  EXTRA_CONTENT,
  EXTRA_FILE,
  MAIN_BINARY,
  MANIFEST,
  SETUP,
  installManifest,
} from "../build-installer.mjs";
import { STAGE_OUTPUT_ROOT, assertNoLinkedAncestors, assertStageOutput } from "../stage-payload.mjs";
import { scanSecrets, sha256 } from "../verify-payload.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(here, "..", "..", "..");
const REQUIRED = [MAIN_BINARY, MANIFEST, "sidecar/node/node.exe", "sidecar/agent/index.js"];
const KIT_SOURCES = ["check-install.ps1", "CHECKLIST.md"];
const USAGE = "Usage: node rust/stage7/testkit/make-kit.mjs --out <dir> --release <name> --earlier <name>"
  + " (or NEXUS_KIT_RELEASE and NEXUS_KIT_EARLIER)";

// The project folder used on the disposable machine. Port 9 on loopback has no
// database behind it, so nothing can sign in or reach a real service.
export const PROJECT_FILES = {
  ".env": "# Made-up values for the clean-machine check. Nothing here is a secret.\n"
    + "NEXUS_SERVICE_KEY=nexus-kit-synthetic-service-key\n",
  "backend/gateway/.env": "JWT_SECRET=nexus-kit-synthetic-jwt-secret\n",
  "backend/services/auth/.env": "MONGO_URI=mongodb://127.0.0.1:9/nexus_kit\nFIREBASE_PROJECT_ID=nexus-kit-synthetic\n",
  "backend/services/agent/.env": "# No provider key.\nLOCAL_LLM_MODEL=nexus-kit-synthetic-model\n",
};

const require = (ok, message) => {
  if (!ok) throw new Error(message);
};

const describes = (entry, content) =>
  entry?.size === content.length && entry.sha256 === sha256(content);

// Reads one builder output and refuses it unless it is what checkAndPublish
// wrote for a clean synthetic build of the expected version.
function readPackage(packageRoot, name, { version, marker }) {
  require(/^[A-Za-z0-9](?:[A-Za-z0-9._-]*[A-Za-z0-9_-])?$/.test(name),
    `A source package is named by its folder name, not a path: ${name}`);
  const dir = join(resolve(packageRoot), name);
  assertNoLinkedAncestors(dir);
  require(lstatSync(dir).isDirectory() && realpathSync.native(dir).toLowerCase() === dir.toLowerCase(),
    `Not a plain directory: ${dir}`);
  require(readdirSync(dir).sort().join("|") === [...ARTIFACTS].sort().join("|"),
    `${dir} must hold exactly ${ARTIFACTS.join(", ")}`);
  const content = new Map(ARTIFACTS.map((file) => {
    const path = join(dir, file);
    const stat = lstatSync(path);
    require(stat.isFile() && stat.nlink === 1, `Not a plain file: ${path}`);
    return [file, readFileSync(path)];
  }));
  const findings = scanSecrets(dir);
  require(findings.length === 0, `Secret scan of ${dir} failed: ${JSON.stringify(findings)}`);

  const sums = [SETUP, "payload-inventory.json", "build-record.json"]
    .map((file) => `${sha256(content.get(file))}  ${file}\n`)
    .join("");
  require(content.get("SHA256SUMS").toString() === sums, `SHA256SUMS does not match the files in ${dir}`);
  const record = JSON.parse(content.get("build-record.json"));
  const inventory = JSON.parse(content.get("payload-inventory.json"));

  require(record.signIn === "synthetic" && record.label?.startsWith("LOCAL TEST BUILD") && record.dirty === false
    && /^[0-9a-f]{40}$/.test(record.commit) && record.target === "x86_64-pc-windows-msvc",
    `${name} is not a clean synthetic test build`);
  require(record.version === version, `${name} must be version ${version}`);
  require(record.artifact?.name === SETUP && describes(record.artifact, content.get(SETUP)),
    `The setup in ${name} does not match its build record`);

  const rows = inventory.files;
  require(Array.isArray(rows) && rows.every((row) => typeof row.path === "string"
    && Number.isSafeInteger(row.size) && /^[0-9a-f]{64}$/.test(row.sha256)), `Bad inventory in ${name}`);
  const byPath = new Map(rows.map((row) => [row.path, row]));
  // installManifest also refuses unsafe paths and names that differ only in case.
  const list = Buffer.from(installManifest(
    rows.map((row) => row.path).filter((path) => path !== MAIN_BINARY && path !== MANIFEST)
  ));
  for (const path of REQUIRED) require(byPath.has(path), `The inventory of ${name} lacks ${path}`);
  const extra = rows.filter((row) => row.path.toUpperCase() === EXTRA_FILE.toUpperCase());
  require(marker
    ? extra.length === 1 && extra[0].path === EXTRA_FILE && describes(extra[0], Buffer.from(EXTRA_CONTENT))
    : extra.length === 0, `Wrong upgrade marker (${EXTRA_FILE}) in ${name}`);
  require(describes(byPath.get(MANIFEST), list), `The file list of ${name} does not match its inventory`);
  require(describes(record.installerEntries?.find((entry) => entry.path === EMBEDDED_LIST), list),
    `The installer in ${name} does not embed the file list, so it lacks the install safety rules`);
  require(record.payload?.files === rows.length
    && record.payload.bytes === rows.reduce((sum, row) => sum + row.size, 0), `Payload count mismatch in ${name}`);

  const signed = record.bootstrapper;
  const embedded = record.installerEntries.find((entry) => entry.path === BOOTSTRAPPER);
  require(signed?.status === "Valid" && /(?:^|, )O=Microsoft Corporation(?:,|$)/.test(signed.subject)
    && /^[0-9a-f]{64}$/.test(signed.sha256) && embedded?.sha256 === signed.sha256 && embedded.size === signed.size,
    `No valid Microsoft signature is recorded for the WebView2 bootstrapper in ${name}`);
  return { dir, content, record };
}

// The only findings a kit may carry are the names of its own synthetic files,
// and only while their bytes are the ones above.
export function checkKitSecrets(dir) {
  const synthetic = new Map(Object.entries(PROJECT_FILES).map(([file, content]) => [`project/${file}`, content]));
  const findings = scanSecrets(dir).filter(({ file, rule }) => !(rule === "credential-file"
    && synthetic.has(file) && readFileSync(join(dir, file), "utf8") === synthetic.get(file)));
  require(findings.length === 0, `Kit secret check failed: ${JSON.stringify(findings)}`);
}

export function makeKit({ out, release, earlier, packageRoot = STAGE_OUTPUT_ROOT, repoRoot = REPO_ROOT }) {
  const target = assertStageOutput(out, { allowTemporary: true });
  const version = JSON.parse(readFileSync(join(repoRoot, "desktop", "src-tauri", "tauri.conf.json"), "utf8")).version;
  require(version !== EARLIER_VERSION, `The release version must differ from ${EARLIER_VERSION}`);
  const current = readPackage(packageRoot, release, { version, marker: false });
  const previous = readPackage(packageRoot, earlier, { version: EARLIER_VERSION, marker: true });
  require(current.record.commit === previous.record.commit,
    "Both packages must come from the same source revision");
  for (const { dir } of [current, previous]) {
    const inside = relative(dir, target);
    require(inside.startsWith("..") || isAbsolute(inside), `The kit would be inside a source package: ${dir}`);
  }

  const files = new Map();
  for (const [folder, source] of [["release", current], ["earlier", previous]]) {
    for (const [file, content] of source.content) files.set(`${folder}/${file}`, content);
  }
  for (const file of KIT_SOURCES) files.set(file, readFileSync(join(here, file)));
  for (const [file, content] of Object.entries(PROJECT_FILES)) files.set(`project/${file}`, Buffer.from(content));
  files.set("KIT-SHA256SUMS", [...files].map(([file, content]) => `${sha256(content)}  ${file}\n`).join(""));

  mkdirSync(dirname(target), { recursive: true });
  mkdirSync(target);
  for (const [file, content] of files) {
    mkdirSync(dirname(join(target, file)), { recursive: true });
    writeFileSync(join(target, file), content, { flag: "wx" });
  }
  checkKitSecrets(target);
  return {
    out: target,
    commit: current.record.commit,
    release: current.record.artifact,
    earlier: previous.record.artifact,
  };
}

export function parseKitArguments(args, env) {
  const options = { out: undefined, release: env.NEXUS_KIT_RELEASE, earlier: env.NEXUS_KIT_EARLIER };
  for (let index = 0; index < args.length; index += 2) {
    const name = { "--out": "out", "--release": "release", "--earlier": "earlier" }[args[index]];
    require(name && args[index + 1], USAGE);
    options[name] = args[index + 1];
  }
  require(options.out && options.release && options.earlier, USAGE);
  return options;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    const kit = makeKit(parseKitArguments(process.argv.slice(2), process.env));
    console.log(`Kit: ${kit.out}\ncommit=${kit.commit}`);
    console.log(`release sha256=${kit.release.sha256}\nearlier sha256=${kit.earlier.sha256}`);
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
