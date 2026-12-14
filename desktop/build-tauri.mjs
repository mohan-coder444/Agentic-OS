// Builds the frontend that the Tauri shell embeds, and guards it.
//
//   node desktop/build-tauri.mjs --frontend-only   build frontend/dist for the desktop
//   node desktop/build-tauri.mjs --check-dist DIR  run the build guard on DIR
//   node desktop/build-tauri.mjs                   both, then cargo build --release
//
// The frontend needs the public Firebase web configuration. It is read from
// $NEXUS_TEST_ROOT/frontend/.env, and only its VITE_FIREBASE_* lines reach the
// Vite child. Nothing is written to disk and no value is ever printed.
//
// The guard is the same checkFrontendConfig RC3's packaging uses, plus the
// app's own entry page. desktop/src-tauri/build.rs calls --check-dist on every
// release build, so a direct `cargo build --release` is guarded too.

import { spawn } from "node:child_process";
import { readFile, stat } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { FRONTEND_DIST, REQUIRED_FIREBASE_VALUES, checkFrontendConfig } from "./build-guard.js";

const here = dirname(fileURLToPath(import.meta.url));
const FRONTEND_DIR = resolve(here, "..", "frontend");
const TAURI_DIR = resolve(here, "src-tauri");
const DEFAULT_ROOT = "D:/MY PROJECTS/CLG projects/Multi Agentic platform/1.cortexAI";
const FIREBASE_LINE = /^\s*(?:export\s+)?(VITE_FIREBASE_[A-Z0-9_]+)\s*=\s*(.*?)\s*$/;

export function parseFirebaseEnv(text) {
  const values = {};
  for (const line of String(text).split(/\r?\n/)) {
    const match = FIREBASE_LINE.exec(line);
    if (!match) continue;
    let value = match[2];
    const quoted = /^(['"])(.*)\1$/.exec(value);
    if (quoted) value = quoted[2];
    else value = value.replace(/\s+#.*$/, "");
    values[match[1]] = value;
  }
  return values;
}

async function readFirebaseEnv() {
  const root = process.env.NEXUS_TEST_ROOT || DEFAULT_ROOT;
  const file = resolve(root, "frontend", ".env");
  let text;
  try {
    text = await readFile(file, "utf8");
  } catch {
    text = null;
  }
  const values = text === null ? {} : parseFirebaseEnv(text);
  const missing = REQUIRED_FIREBASE_VALUES.map(({ env }) => env).filter((env) => !values[env]);
  if (missing.length > 0) {
    const where = text === null ? `${file} could not be read.` : `${file} has no value for them.`;
    throw new Error(
      [
        "The desktop frontend cannot be built without its Firebase configuration.",
        `Missing: ${missing.join(", ")}.`,
        where,
        "Set NEXUS_TEST_ROOT to the checkout whose frontend/.env holds the public Firebase web values.",
      ].join("\n")
    );
  }
  return values;
}

function run(command, args, cwd, env) {
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawn(command, args, { cwd, env, stdio: "inherit" });
    child.on("error", rejectPromise);
    child.on("close", (code) => {
      if (code === 0) resolvePromise();
      else rejectPromise(new Error(`${command} ${args.join(" ")} exited with code ${code}`));
    });
  });
}

export async function checkDist(distDir) {
  const index = await stat(resolve(distDir, "index.html")).catch(() => null);
  if (!index?.isFile() || index.size === 0) {
    return { ok: false, message: `The app page ${resolve(distDir, "index.html")} is missing.` };
  }
  return checkFrontendConfig(distDir);
}

async function guard(distDir) {
  const result = await checkDist(distDir);
  if (!result.ok) throw new Error(result.message);
}

async function buildFrontend() {
  const firebase = await readFirebaseEnv();
  // Inherited VITE_FIREBASE_* values are dropped so only the configured root
  // decides what is baked in.
  const env = Object.fromEntries(
    Object.entries(process.env).filter(([key]) => !key.toUpperCase().startsWith("VITE_FIREBASE_"))
  );
  Object.assign(env, firebase);
  const vite = resolve(FRONTEND_DIR, "node_modules", "vite", "bin", "vite.js");
  console.log("Building the frontend for the desktop target.");
  await run(process.execPath, [vite, "build", "--mode", "desktop"], FRONTEND_DIR, env);
  await guard(FRONTEND_DIST);
  console.log("frontend/dist passed the build guard.");
}

async function main(args) {
  if (args[0] === "--check-dist") {
    if (!args[1]) throw new Error("usage: build-tauri.mjs --check-dist DIR");
    await guard(resolve(args[1]));
    return;
  }
  await buildFrontend();
  if (args[0] === "--frontend-only") return;
  await run("cargo", ["build", "--release"], TAURI_DIR, process.env);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).catch((error) => {
    console.error(error.message);
    process.exit(1);
  });
}
