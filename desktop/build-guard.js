// The build guard: everything that decides whether a packaged artifact is
// allowed to exist.
//
// A frontend build with no Firebase configuration renders perfectly, still
// offers the sign-in button, and can never sign in. Nothing warns about it:
// the bundle simply carries `apiKey: undefined`. So the packaging step
// refuses to produce such an artifact.
//
// This lives in its own module because it has to hold on EVERY packaging
// route — the script's `npm run package` and a bare `npx electron-builder`
// alike — and because the script and the electron-builder hook have to agree
// on what "configured" means. Two copies of the rule would drift, and the
// drift would show up as a shipped app that cannot sign in.
//
// It also has no import-time side effects, so the hook can import it without
// running anything.

import { mkdir, readdir, readFile, stat } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const FRONTEND_DIR = resolve(here, "..", "frontend");

// Where Vite writes the built frontend.
export const FRONTEND_DIST = resolve(FRONTEND_DIR, "dist");

// Where the brand icon is rasterised. It is gitignored: it is a build
// artifact, not source.
export const ICON_TARGET = resolve(here, "icons", "icon.png");
export const ICON_SOURCE = resolve(FRONTEND_DIR, "public", "favicon.svg");

// The Firebase values the app cannot sign in without.
//
// frontend/src/firebase.js reads six of them. storageBucket and
// messagingSenderId belong to Storage and Messaging, which the sign-in flow
// does not use and which Firebase derives from the project id when they are
// absent, so they are not required here. The other four are what Firebase
// Auth needs, and a missing one produces an app that renders but can never
// authenticate.
export const REQUIRED_FIREBASE_VALUES = [
  { field: "apiKey", env: "VITE_FIREBASE_API_KEY" },
  { field: "authDomain", env: "VITE_FIREBASE_AUTH_DOMAIN" },
  { field: "projectId", env: "VITE_FIREBASE_PROJECT_ID" },
  { field: "appId", env: "VITE_FIREBASE_APP_ID" },
];

// The Firebase configuration is an object literal in the bundle whose
// property names are the Firebase config keys. The SDK's own code reads
// `apiKey` off a config object at runtime and never assigns all of them at
// once, so the literal that names every required value is the app's.
//
// A literal without nested braces is enough: the configuration holds only
// scalar values.
function findConfigLiterals(bundleSource) {
  const pattern = /\{[^{}]*\bapiKey\s*:[^{}]*\}/g;
  const found = [];
  for (const match of bundleSource.matchAll(pattern)) {
    const namesEveryValue = REQUIRED_FIREBASE_VALUES.every(({ field }) =>
      new RegExp(`\\b${field}\\s*:`).test(match[0])
    );
    if (namesEveryValue) found.push(match[0]);
  }
  return found;
}

// True when the literal assigns this field a non-empty string. Vite inlines
// an absent value as `void 0` and an empty one as `""`; both are missing as
// far as the app is concerned.
function hasValue(literal, field) {
  const match = new RegExp(`\\b${field}\\s*:\\s*(['"])(.*?)\\1`).exec(literal);
  return match !== null && match[2].length > 0;
}

// Reports whether a built bundle carries the Firebase configuration, and
// which values are missing when it does not.
//
// It reads the BUNDLE rather than the env file on purpose: it catches a
// missing .env and an .env whose values are empty with the same check, and it
// checks what actually ships rather than what was intended.
//
// It is a pure function of the bundle text, so it can be tested without
// running a build.
export function detectFirebaseConfig(bundleSource) {
  const source = String(bundleSource ?? "");
  const literals = findConfigLiterals(source);

  // No literal naming every value: the configuration is not in the bundle at
  // all, so every value is missing.
  if (literals.length === 0) {
    return { status: "missing", missing: REQUIRED_FIREBASE_VALUES.map(({ env }) => env) };
  }

  // More than one candidate is possible in principle. Any fully populated one
  // means the configuration is there; otherwise report the closest
  // candidate's gaps.
  let closest = null;
  for (const literal of literals) {
    const missing = REQUIRED_FIREBASE_VALUES.filter(({ field }) => !hasValue(literal, field)).map(
      ({ env }) => env
    );
    if (missing.length === 0) return { status: "present", missing: [] };
    if (closest === null || missing.length < closest.length) closest = missing;
  }
  return { status: "missing", missing: closest };
}

// Reads the built frontend's JavaScript chunks.
//
// The result distinguishes the ways this can go wrong, because they are
// different problems with different fixes:
//   "ok"          — the chunks were read;
//   "no-assets"   — there is no assets directory, so the frontend build did
//                   not run or produced nothing;
//   "unreadable"  — a chunk exists but could not be read.
export async function readBuiltBundle(distDir = FRONTEND_DIST) {
  const assetsDir = resolve(distDir, "assets");

  let entries = [];
  try {
    entries = await readdir(assetsDir);
  } catch {
    return { status: "no-assets", bundle: "" };
  }

  const chunks = entries.filter((name) => name.endsWith(".js"));
  if (chunks.length === 0) {
    return { status: "no-assets", bundle: "" };
  }

  const sources = await Promise.all(
    chunks.map(async (name) => {
      try {
        return { source: await readFile(resolve(assetsDir, name), "utf8"), failed: false };
      } catch {
        return { source: "", failed: true };
      }
    })
  );
  if (sources.some((entry) => entry.failed)) {
    return { status: "unreadable", bundle: "" };
  }
  return { status: "ok", bundle: sources.map((entry) => entry.source).join("\n") };
}

// The frontend build produced nothing to package. This is a BUILD problem,
// not a configuration one, and the two must not be reported as the same
// thing.
export function noAssetsMessage(distDir) {
  return [
    "The frontend build produced no assets.",
    "",
    `${resolve(distDir, "assets")} does not exist or holds no JavaScript, so there is nothing to package.`,
    "Build the frontend first:  cd frontend && npm run build -- --mode desktop",
  ].join("\n");
}

// A chunk exists but could not be read. Also a build problem, and a
// different one.
export function unreadableAssetsMessage(distDir) {
  return [
    "The frontend build's assets could not be read.",
    "",
    `A chunk under ${resolve(distDir, "assets")} could not be read, so the build cannot be verified.`,
    "Delete frontend/dist and build the frontend again.",
  ].join("\n");
}

// The build ran, but the Firebase configuration is not in it. This is a
// CONFIGURATION problem: the message names the exact values that are missing,
// because "some of your Firebase values are empty" gives the reader nothing
// to act on.
export function missingFirebaseConfigMessage(missing) {
  return [
    "The frontend build has no usable Firebase configuration.",
    "",
    `Missing from the built bundle: ${missing.join(", ")}.`,
    "frontend/.env is missing (it is gitignored) or those values are empty.",
    "Copy your .env into frontend/ and build again — the packaged app cannot sign in without them.",
  ].join("\n");
}

// Runs every check the packaging step has to make.
//
// Returns { ok: true } when the frontend is fit to package, and otherwise a
// message naming the problem and its fix.
export async function checkFrontendConfig(distDir = FRONTEND_DIST) {
  const read = await readBuiltBundle(distDir);
  if (read.status === "no-assets") {
    return { ok: false, kind: "no-assets", message: noAssetsMessage(distDir) };
  }
  if (read.status === "unreadable") {
    return { ok: false, kind: "unreadable", message: unreadableAssetsMessage(distDir) };
  }
  const detected = detectFirebaseConfig(read.bundle);
  if (detected.status === "missing") {
    return {
      ok: false,
      kind: "missing-config",
      message: missingFirebaseConfigMessage(detected.missing),
    };
  }
  const signInPage = await stat(resolve(distDir, "desktop-sign-in.html")).catch(() => null);
  if (!signInPage?.isFile() || signInPage.size === 0) {
    return {
      ok: false,
      kind: "missing-sign-in-page",
      message: "The desktop sign-in page is missing. In frontend/, run npm run build -- --mode desktop.",
    };
  }
  return { ok: true, kind: "ok", message: "" };
}

// Rasterises the brand mark for the installer icon.
//
// If sharp is missing or the SVG will not rasterise, this continues with the
// default Electron icon and says so — an icon is not worth a failed build.
export async function ensureIcon({ target = ICON_TARGET, source = ICON_SOURCE } = {}) {
  try {
    const { default: sharp } = await import("sharp");
    await mkdir(dirname(target), { recursive: true });
    await sharp(source, { density: 384 }).resize(512, 512, { fit: "contain" }).png().toFile(target);
    return { ok: true, path: target, warning: undefined };
  } catch (error) {
    return {
      ok: false,
      path: null,
      warning: `Icon generation skipped (${error.message}). Using the default Electron icon.`,
    };
  }
}

// The electron-builder hook.
//
// `beforePack` is the earliest hook that runs on every packaging route, and
// it runs before a single byte of the app is assembled — so failing here
// leaves no half-built artifact behind. (`afterPack` would run later, after
// the app directory has been populated.)
//
// The script's own check runs earlier still — it stops the run before
// electron-builder downloads anything — so this hook is the backstop for a
// packaging run started any other way. Both call the same check, so they
// cannot disagree, and a failure caught by the script never reaches the hook
// at all.
//
// Throwing fails the packaging run: electron-builder propagates the error and
// exits non-zero. A warning would not, and a broken artifact would ship.
export async function beforePack() {
  const result = await checkFrontendConfig();
  if (!result.ok) {
    throw new Error(result.message);
  }
}
