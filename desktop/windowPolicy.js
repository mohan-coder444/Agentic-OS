// The window policy: what happens when the app is asked to open a window,
// and where a window may navigate.
//
// This module is pure — it decides, it does not act — so the rules can be
// tested without launching Electron and so the main process has exactly one
// place where the decision is made.

// The origins that may open a window of their own inside the app.
//
// The list is a pattern rather than one hard-coded origin: the frontend
// reads its Firebase auth domain from VITE_FIREBASE_AUTH_DOMAIN at build
// time, and a copy of that value here could drift with nothing in the repo
// to catch it — a drift reproduces exactly the symptom this policy exists to
// prevent (the popup opens, the credential never reaches the opener).
//
// A window on one of these origins is created WITHOUT the preload, so it
// gains no bridge access. Only the app's own origin ever receives the
// preload, which is what makes the allowlist safe to be slightly broad.
const THIRD_PARTY_HOST_SUFFIX = ".firebaseapp.com";
const THIRD_PARTY_HOSTS = new Set(["accounts.google.com"]);

// Decides what happens when the app tries to open a window.
//
// Returns one of:
//   { kind: "app" }         — our own origin; the child keeps the preload bridge
//   { kind: "third-party" } — an allowed auth origin; the child gets NO preload
//   { kind: "external" }    — anything else; opens in the system browser
//
// The "external" result also says whether the operating system may be asked
// to open it: only an http(s) URL is ever handed to the OS, so a `file:` or
// custom-scheme URL cannot be launched that way.
export function resolveWindowOpen(url, { appOrigin }) {
  const parsed = parseUrl(url);
  if (!parsed) return { kind: "external", launchExternally: false };

  if (parsed.origin === appOrigin) return { kind: "app" };

  if (isThirdPartyOrigin(parsed)) return { kind: "third-party" };

  return {
    kind: "external",
    launchExternally: parsed.protocol === "http:" || parsed.protocol === "https:",
  };
}

// True when the window may navigate to the given URL. The app's own origin
// only — a window that navigates elsewhere would hand the preload bridge to
// a foreign page.
export function isAllowedNavigation(url, { appOrigin }) {
  const parsed = parseUrl(url);
  return parsed !== null && parsed.origin === appOrigin;
}

// The preload a window of this kind receives.
//
// The bridge is the privilege boundary: it lets a page ask the main process
// to start and stop Docker and to open a folder picker. Only a window of the
// app's own origin may hold it — a third-party page that held it could run
// `docker compose` in the user's project folder.
export function preloadForKind(kind, preloadPath) {
  return kind === "app" ? preloadPath : undefined;
}

// True when a created window holds the preload bridge.
//
// A window that holds it must not be allowed to navigate to a foreign origin:
// the bridge stays attached to the window. One that does not hold it — the
// third-party auth popup — is free to navigate, which the Google sign-in
// flow needs: it moves between firebaseapp.com and accounts.google.com.
export function holdsBridge(details) {
  const preload = details?.options?.webPreferences?.preload;
  return typeof preload === "string" && preload.length > 0;
}

// An auth origin: https, and a host that ends in ".firebaseapp.com" or is
// accounts.google.com.
function isThirdPartyOrigin(parsed) {
  if (parsed.protocol !== "https:") return false;
  const host = parsed.hostname.toLowerCase();
  return (
    host.endsWith(THIRD_PARTY_HOST_SUFFIX) || THIRD_PARTY_HOSTS.has(host)
  );
}

function parseUrl(url) {
  try {
    return new URL(url);
  } catch {
    return null;
  }
}
