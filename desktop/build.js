import { spawn } from "node:child_process";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { checkFrontendConfig, ensureIcon } from "./build-guard.js";

const here = dirname(fileURLToPath(import.meta.url));
const FRONTEND_DIR = resolve(here, "..", "frontend");

function run(command, args, cwd) {
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawn(command, args, { cwd, shell: true, stdio: "inherit" });
    child.on("error", rejectPromise);
    child.on("close", (code) => {
      if (code === 0) resolvePromise();
      else rejectPromise(new Error(`${command} ${args.join(" ")} exited with code ${code}`));
    });
  });
}

async function main() {
  console.log("[1/3] Building the frontend for the desktop target…");
  await run("npm", ["run", "build", "--", "--mode", "desktop"], FRONTEND_DIR);

  // The check runs before anything is packaged, so a build with no usable
  // Firebase configuration produces no artifact at all rather than a broken
  // one.
  //
  // The same check runs again inside electron-builder's beforePack hook, so a
  // packaging run started any other way — `npx electron-builder` directly —
  // is guarded too. Both call the one implementation in build-guard.js, so
  // they cannot disagree.
  console.log("      Checking the Firebase configuration…");
  const check = await checkFrontendConfig();
  if (!check.ok) {
    throw new Error(check.message);
  }

  console.log("[2/3] Preparing the application icon…");
  const icon = await ensureIcon();
  if (icon.ok) {
    console.log(`      icon written to ${icon.path}`);
  } else {
    console.warn(`      ${icon.warning}`);
  }

  console.log("[3/3] Packaging Windows artifacts…");
  await run("npx", ["electron-builder", "--win", "--config", "electron-builder.yml"], here);
  console.log("Done. Artifacts are in desktop/release.");
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().catch((error) => {
    console.error(error.message);
    process.exit(1);
  });
}
