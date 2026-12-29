// Stages the pinned Node runtime and the production agent for the installer, and
// records what was staged in <out>/inventory.json.
import { createHash } from "node:crypto";
import {
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { isAbsolute, join, parse, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { NODE_ARCHIVE_SHA256, NODE_VERSION, buildSidecar } from "../stage5/build-sidecar.mjs";
import { toolEnv } from "./tool-env.mjs";

export const STAGE_OUTPUT_ROOT = "C:\\nexus-target\\stage7-out";

const MAX_PATH = 165;
const NODE_FILES = new Set(["node.exe", "LICENSE"]);
const REQUIRED_FILES = ["node/node.exe", "node/LICENSE", "agent/index.js"];
const UNRELATED_FILES = new Set(["agent/services/agent/Dockerfile", "agent/services/agent/.gitignore"]);
const PRIVATE_NAMES = /^\.env/i;
const PRIVATE_FILES = [
  /\.env$/i,
  /^\.npmrc$/i,
  /\.(?:pem|key|p12|pfx)$/i,
  /^[._]netrc$/i,
  /^\.git-credentials$/i,
  /(?:service[-_]?account|firebase-adminsdk).*\.json$/i,
];
const EXECUTABLE = /\.(?:exe|com|scr|dll|cpl|sys|msi|msp|bat|cmd|ps1|psm1|vbs|vbe|jse|wsf|wsh|hta)$/i;
const PACKAGE_DIR = /^node_modules\/(?:@[^/]+\/[^/]+|[^@./][^/]*)(?:\/node_modules\/(?:@[^/]+\/[^/]+|[^@./][^/]*))*$/;

const ordinal = (a, b) => (a < b ? -1 : a > b ? 1 : 0);

function statOrNull(path) {
  try {
    return lstatSync(path);
  } catch (error) {
    if (error.code === "ENOENT") return null;
    throw error;
  }
}

// Lists a tree without following links: every entry is checked with lstat before
// anything descends into it.
function walk(root) {
  if (lstatSync(root).isSymbolicLink()) throw new Error(`Refusing link in stage: ${root}`);
  const entries = [];
  const visit = (directory, prefix) => {
    for (const name of readdirSync(directory)) {
      const path = join(directory, name);
      const rel = prefix ? `${prefix}/${name}` : name;
      const stat = lstatSync(path);
      if (stat.isSymbolicLink()) throw new Error(`Refusing link in stage: ${rel}`);
      if (!stat.isDirectory() && !stat.isFile()) throw new Error(`Refusing special file in stage: ${rel}`);
      entries.push({ rel, path, name, directory: stat.isDirectory(), size: stat.size });
      if (stat.isDirectory()) visit(path, rel);
    }
  };
  visit(root, "");
  return entries;
}

function isInside(root, path) {
  const rel = relative(root, path);
  return rel !== "" && !rel.startsWith("..") && !isAbsolute(rel);
}

export function assertNoLinkedAncestors(path) {
  let current = parse(path).root;
  let existing = current;
  for (const segment of path.slice(current.length).split(sep).slice(0, -1)) {
    current = join(current, segment);
    const stat = statOrNull(current);
    if (!stat) break;
    if (stat.isSymbolicLink()) throw new Error(`Output path goes through a link: ${current}`);
    if (!stat.isDirectory()) throw new Error(`Output ancestor is not a directory: ${current}`);
    existing = current;
  }
  // Catches redirections lstat does not report, such as substituted drives.
  if (realpathSync.native(existing).toLowerCase() !== existing.toLowerCase()) {
    throw new Error(`Output path is redirected (link or alias): ${existing}`);
  }
}

// Returns the resolved output path. Only substitute builds may use the temp
// directory; the lexical checks run before anything on disk is looked at.
export function assertStageOutput(out, { allowTemporary = false } = {}) {
  if (!out) throw new Error("Usage: node rust/stage7/stage-payload.mjs --out <dir>");
  const path = resolve(out);
  const allowed = [STAGE_OUTPUT_ROOT];
  if (allowTemporary) allowed.push(realpathSync.native(tmpdir()));
  const root = allowed.find((candidate) => isInside(candidate, path));
  if (!root) throw new Error(`Output directory is outside ${STAGE_OUTPUT_ROOT}: ${path}`);
  if (relative(root, path).split(sep).some((segment) => /[:*?"<>|]|[. ]$/.test(segment))) {
    throw new Error(`Unsafe output directory name: ${path}`);
  }
  assertNoLinkedAncestors(path);
  if (statOrNull(path)) throw new Error("Output directory already exists; refusing to overwrite");
  return path;
}

function isUnwanted({ rel, name, directory }) {
  const parts = rel.split("/");
  if (parts[0] === "node" && parts.length === 2) return !NODE_FILES.has(name);
  if (directory) return name === ".bin" && parts.at(-2) === "node_modules";
  return /\.map$/i.test(name) || UNRELATED_FILES.has(rel);
}

export function pruneStage(sidecarRoot) {
  // The full walk rejects any link before the first removal.
  for (const entry of walk(sidecarRoot)) {
    if (isUnwanted(entry)) rmSync(entry.path, { recursive: true, force: true });
  }
}

export function buildInventory(root) {
  return walk(root)
    .filter((entry) => !entry.directory)
    .sort((a, b) => ordinal(a.rel, b.rel))
    .map(({ rel, path }) => {
      const content = readFileSync(path);
      return { path: rel, size: content.length, sha256: createHash("sha256").update(content).digest("hex") };
    });
}

function isServiceAccount(path) {
  const text = readFileSync(path, "utf8");
  return /"type"\s*:\s*"service_account"/.test(text) && text.includes('"private_key"');
}

function validateEntries(entries) {
  const files = new Set(entries.filter((entry) => !entry.directory).map((entry) => entry.rel));
  for (const required of REQUIRED_FILES) {
    if (!files.has(required)) throw new Error(`Required file is missing: sidecar/${required}`);
  }
  for (const { rel, path, name, directory } of entries) {
    if (/[^\x00-\x7f]/.test(rel)) throw new Error(`Refusing non-ASCII path: sidecar/${rel}`);
    if (rel.length > MAX_PATH) throw new Error(`Path is longer than ${MAX_PATH} characters: sidecar/${rel}`);
    const privateFile = !directory
      && (PRIVATE_FILES.some((pattern) => pattern.test(name))
        || (/\.json$/i.test(name) && isServiceAccount(path)));
    if (PRIVATE_NAMES.test(name) || privateFile) {
      throw new Error(`Refusing private configuration or credential file: sidecar/${rel}`);
    }
    if (!directory && rel !== "node/node.exe" && EXECUTABLE.test(name)) {
      throw new Error(`Refusing helper executable: sidecar/${rel}`);
    }
  }
}

// npm skips an optional package only when its platform does not match.
function runsHere(list, value) {
  if (!list) return true;
  if (list.includes(`!${value}`)) return false;
  const wanted = list.filter((item) => !item.startsWith("!"));
  return wanted.length === 0 || wanted.includes(value);
}

// Lists the packages that are really in the stage and checks them against the
// lockfile npm installed from.
function shippedDependencies(agentRoot, entries) {
  const lock = JSON.parse(readFileSync(join(agentRoot, "package-lock.json"), "utf8"));
  const dependencies = {};
  const directories = entries
    .filter((entry) => entry.directory && entry.rel.startsWith("agent/"))
    .map((entry) => entry.rel.slice("agent/".length))
    .filter((path) => PACKAGE_DIR.test(path))
    .sort(ordinal);
  for (const path of directories) {
    const manifest = join(agentRoot, path, "package.json");
    if (!statOrNull(manifest)) {
      if (walk(join(agentRoot, path)).every((entry) => entry.directory)) continue;
      throw new Error(`Package directory without a manifest: ${path}`);
    }
    const locked = lock.packages?.[path];
    if (!locked || locked.dev) throw new Error(`Package is not in the generated lockfile: ${path}`);
    const { version } = JSON.parse(readFileSync(manifest, "utf8"));
    if (version !== locked.version) {
      throw new Error(`Package version differs from the generated lockfile: ${path}`);
    }
    dependencies[path] = version;
  }
  for (const [path, locked] of Object.entries(lock.packages ?? {})) {
    if (!path || locked.dev || Object.hasOwn(dependencies, path)) continue;
    if (runsHere(locked.os, "win32") && runsHere(locked.cpu, "x64")) {
      throw new Error(`Locked runtime package is missing from the stage: ${path}`);
    }
  }
  return dependencies;
}

function replaceEnvironment(entries) {
  for (const key of Object.keys(process.env)) delete process.env[key];
  for (const [key, value] of entries) process.env[key] = value;
}

// npm and its install scripts inherit this process's environment. They get only
// the build-tool variables, a fresh temp directory and empty npm files, so no
// token reaches them and nothing downloaded comes from an existing cache.
async function withStagingEnvironment(action) {
  const inherited = Object.entries(process.env);
  const tempRoot = join(tmpdir(), "opencode");
  mkdirSync(tempRoot, { recursive: true });
  // Short, because the sidecar is built below it.
  const scratch = mkdtempSync(join(tempRoot, "s7n-"));
  try {
    const env = { ...toolEnv(process.env), TEMP: scratch, TMP: scratch };
    for (const key of ["userconfig", "globalconfig"]) {
      writeFileSync(join(scratch, key), "");
      env[`npm_config_${key}`] = join(scratch, key);
    }
    mkdirSync(join(scratch, "cache"));
    env.npm_config_cache = join(scratch, "cache");
    replaceEnvironment(Object.entries(env));
    return await action();
  } finally {
    replaceEnvironment(inherited);
    rmSync(scratch, { recursive: true, force: true });
  }
}

// A stage that fails a check is left where it is, without an inventory.json.
export async function stagePayload({ out, build = buildSidecar } = {}) {
  const root = assertStageOutput(out, { allowTemporary: build !== buildSidecar });
  await withStagingEnvironment(() => build({ out: root }));

  assertNoLinkedAncestors(root);
  if (lstatSync(root).isSymbolicLink()) throw new Error(`Refusing link in stage: ${root}`);
  if (readdirSync(root).join() !== "sidecar") {
    throw new Error("The build output must contain only the sidecar directory");
  }
  const sidecar = join(root, "sidecar");
  pruneStage(sidecar);

  const entries = walk(sidecar);
  validateEntries(entries);
  const inventory = {
    node: { version: NODE_VERSION, archiveSha256: NODE_ARCHIVE_SHA256 },
    dependencies: shippedDependencies(join(sidecar, "agent"), entries),
    nativeModules: entries
      .filter((entry) => !entry.directory && /\.node$/i.test(entry.name))
      .map((entry) => `sidecar/${entry.rel}`)
      .sort(ordinal),
    files: buildInventory(root),
  };
  writeFileSync(join(root, "inventory.json"), `${JSON.stringify(inventory, null, 2)}\n`, { flag: "wx" });
  return { root, inventory };
}

async function main(args) {
  if (args.length !== 2 || args[0] !== "--out" || args[1].startsWith("--")) {
    throw new Error("Usage: node rust/stage7/stage-payload.mjs --out <dir>");
  }
  const { root, inventory } = await stagePayload({ out: args[1] });
  const bytes = inventory.files.reduce((total, file) => total + file.size, 0);
  const longest = Math.max(...inventory.files.map((file) => file.path.length - "sidecar/".length));
  console.log(`Staged ${root}`);
  console.log(`files=${inventory.files.length} bytes=${bytes} packages=${Object.keys(inventory.dependencies).length}`);
  console.log(`longest relative path=${longest}`);
  console.log(`native modules: ${inventory.nativeModules.join(", ") || "none"}`);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).catch((error) => {
    console.error(error.message);
    process.exitCode = 1;
  });
}
