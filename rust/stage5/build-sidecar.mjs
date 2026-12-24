import { createHash } from "node:crypto";
import {
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";

export const NODE_VERSION = "v22.24.0";
export const NODE_ARCHIVE_SHA256 = "4263b6f719b291ceec663d4416100e745429f3981e76eb97d362409e635e3366";

const here = dirname(fileURLToPath(import.meta.url));
const repoRoot = resolve(here, "../..");
const defaultTemp = join(tmpdir(), "opencode");
const SHARED_ENTRY = `import "./services/agent/index.js";\n`;

export function verifyArchiveHash(archive, expectedHash = NODE_ARCHIVE_SHA256) {
  const actual = createHash("sha256").update(archive).digest("hex");
  if (actual !== expectedHash) {
    throw new Error(`Node archive SHA-256 mismatch (expected ${expectedHash}, got ${actual})`);
  }
  return actual;
}

export function withRuntimeDependencies(agentPackage, backendLock) {
  const ioredis = backendLock.packages?.["node_modules/ioredis"]?.version;
  if (!ioredis) throw new Error("Backend lockfile does not pin the shared ioredis dependency");
  return {
    ...agentPackage,
    dependencies: { ...agentPackage.dependencies, ioredis },
  };
}

function shouldExclude(relativePath, name, isDirectory) {
  if (/^\.env/i.test(name) || /^\.npmrc$/i.test(name)) return true;
  if (/\.test\.[^.]+$/i.test(name)) return true;
  if (!isDirectory && /\.(?:pem|key|log)$/i.test(name)) return true;
  if (isDirectory && /^(?:__tests__|tests?|fixtures?|temp|uploads|node_modules)$/i.test(name)) return true;
  if (relativePath.replaceAll("\\", "/") === "scripts/migrate-vector-owner.mjs") return true;
  return false;
}

export function assertRuntimeDependencies(agentRoot) {
  if (!existsSync(join(agentRoot, "node_modules", "ioredis", "package.json"))) {
    throw new Error("ioredis must be present in the sidecar runtime");
  }
  if (existsSync(join(agentRoot, "node_modules", "chromadb"))) {
    throw new Error("chromadb must not be present in the sidecar runtime");
  }
}

function copyFiltered(source, destination, relative = "") {
  mkdirSync(destination, { recursive: true });
  for (const entry of readdirSync(source, { withFileTypes: true })) {
    const rel = relative ? join(relative, entry.name) : entry.name;
    if (shouldExclude(rel, entry.name, entry.isDirectory())) continue;
    const from = join(source, entry.name);
    const to = join(destination, entry.name);
    if (entry.isDirectory()) copyFiltered(from, to, rel);
    else if (entry.isFile()) cpSync(from, to);
  }
}

// Copies only production agent/shared files and preserves the original relative
// import topology under <sidecar>/agent.
export function copyAgentSources(backendRoot, sidecarRoot) {
  const agentRoot = join(sidecarRoot, "agent");
  const servicesRoot = join(agentRoot, "services", "agent");
  mkdirSync(servicesRoot, { recursive: true });
  copyFiltered(join(backendRoot, "services", "agent"), servicesRoot);
  copyFiltered(join(backendRoot, "shared"), join(agentRoot, "shared"));
  const packageJson = JSON.parse(readFileSync(join(backendRoot, "services", "agent", "package.json"), "utf8"));
  const backendLock = JSON.parse(readFileSync(join(backendRoot, "package-lock.json"), "utf8"));
  writeFileSync(join(agentRoot, "package.json"), `${JSON.stringify(withRuntimeDependencies(packageJson, backendLock), null, 2)}\n`);
  cpSync(join(backendRoot, "services", "agent", "package-lock.json"), join(agentRoot, "package-lock.json"));
  writeFileSync(join(agentRoot, "index.js"), SHARED_ENTRY);
  return agentRoot;
}

async function downloadNodeArchive(tempRoot) {
  mkdirSync(tempRoot, { recursive: true });
  const scratch = mkdtempSync(join(tempRoot, "nexus-node22-"));
  const archivePath = join(scratch, `node-${NODE_VERSION}-win-x64.zip`);
  try {
    const url = `https://nodejs.org/dist/${NODE_VERSION}/node-${NODE_VERSION}-win-x64.zip`;
    const response = await fetch(url);
    if (!response.ok) throw new Error(`Node download failed with HTTP ${response.status}`);
    const bytes = Buffer.from(await response.arrayBuffer());
    verifyArchiveHash(bytes);
    writeFileSync(archivePath, bytes, { flag: "wx" });
    return { archivePath, scratch };
  } catch (error) {
    rmSync(scratch, { recursive: true, force: true });
    throw error;
  }
}

function extractNode(archivePath, nodeDir) {
  mkdirSync(nodeDir, { recursive: true });
  const result = spawnSync("tar.exe", ["-xf", archivePath, "-C", nodeDir, "--strip-components=1"], {
    windowsHide: true,
    encoding: "utf8",
  });
  if (result.status !== 0) throw new Error("Node archive extraction failed");
}

function runNpm(agentRoot, args, label) {
  const npm = process.platform === "win32" ? "npm.cmd" : "npm";
  const result = process.platform === "win32"
    ? spawnSync(process.env.ComSpec ?? "cmd.exe", ["/d", "/s", "/c", `${npm} ${args.join(" ")}`], {
        cwd: agentRoot,
        windowsHide: true,
        encoding: "utf8",
        stdio: "inherit",
      })
    : spawnSync(npm, args, {
        cwd: agentRoot,
        windowsHide: true,
        encoding: "utf8",
        stdio: "inherit",
      });
  if (result.status !== 0) throw new Error(`${label} failed (${result.status ?? result.error?.message})`);
}

function installProductionDependencies(agentRoot) {
  runNpm(agentRoot, ["install", "--package-lock-only", "--ignore-scripts", "--no-audit", "--no-fund"], "npm lockfile generation");
  runNpm(agentRoot, ["ci", "--omit=dev", "--no-audit", "--no-fund"], "npm ci --omit=dev");
  assertRuntimeDependencies(agentRoot);
}

export async function buildSidecar({ out, backendRoot = join(repoRoot, "backend"), tempRoot = defaultTemp }) {
  if (!out) throw new Error("Usage: node rust/stage5/build-sidecar.mjs --out <dir>");
  const outputRoot = resolve(out);
  if (existsSync(outputRoot)) throw new Error("Output directory already exists; refusing to overwrite");
  const scratchRoot = mkdtempSync(join(tmpdir(), "nexus-sidecar-build-"));
  const staged = join(scratchRoot, "sidecar");
  let archive;
  let outputCreated = false;
  try {
    mkdirSync(staged, { recursive: true });
    const { archivePath, scratch } = await downloadNodeArchive(tempRoot);
    archive = scratch;
    extractNode(archivePath, join(staged, "node"));
    const agentRoot = copyAgentSources(backendRoot, staged);
    installProductionDependencies(agentRoot);
    mkdirSync(dirname(outputRoot), { recursive: true });
    // Claim the destination before copying so a concurrent user's directory is
    // never treated as ours or removed on failure.
    mkdirSync(outputRoot);
    outputCreated = true;
    cpSync(staged, join(outputRoot, "sidecar"), { recursive: true, errorOnExist: true, force: false });
  } catch (error) {
    if (outputCreated) rmSync(outputRoot, { recursive: true, force: true });
    throw error;
  } finally {
    rmSync(scratchRoot, { recursive: true, force: true });
    if (archive) rmSync(archive, { recursive: true, force: true });
  }
  return outputRoot;
}

async function main(args) {
  const outIndex = args.indexOf("--out");
  if (outIndex < 0 || !args[outIndex + 1] || args[outIndex + 1].startsWith("--")) {
    throw new Error("Usage: node rust/stage5/build-sidecar.mjs --out <dir>");
  }
  await buildSidecar({ out: args[outIndex + 1] });
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).catch((error) => {
    console.error(error.message);
    process.exitCode = 1;
  });
}
