import { spawn } from "node:child_process";
import { randomBytes, timingSafeEqual } from "node:crypto";
import { statSync } from "node:fs";
import { win32 } from "node:path";
import { performance } from "node:perf_hooks";

export const SIGN_IN_PAGE = "/desktop-sign-in.html";
export const SIGN_IN_CALLBACK = "/desktop-sign-in/complete";
export const MAX_HANDOFF_BYTES = 8192;
const STATE = /^[A-Za-z0-9_-]{43}$/;
const TOKEN = /^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/;

export function isSignInSender(event, contents, appUrl) {
  if (!contents || event.sender !== contents || contents.isDestroyed() || contents.isCrashed()) {
    return false;
  }
  const frame = event.senderFrame;
  return !!frame && frame === contents.mainFrame && frame.url === appUrl;
}

// Only the initiating IPC's own promise can receive the token. No lookup,
// polling, broadcast, disk persistence, or retry queue.
export function createBrowserSignIn({ port, openBrowser, ttlMs = 180_000 }) {
  let current = null;

  function finish(attempt, result) {
    if (!attempt || attempt !== current) return false;
    current = null;
    clearTimeout(attempt.timer);
    attempt.resolve(result);
    return true;
  }

  return {
    start(owner, isOwnerActive) {
      finish(current, { ok: false, code: "cancelled" });
      const state = randomBytes(32).toString("base64url");
      let resolve;
      const result = new Promise((done) => { resolve = done; });
      const attempt = { owner, isOwnerActive, state, resolve, expires: performance.now() + ttlMs };
      const expire = () => finish(attempt, { ok: false, code: "expired" });
      current = attempt;
      attempt.timer = setTimeout(expire, ttlMs);

      const isCurrent = () => {
        if (current !== attempt) return false;
        if (performance.now() < attempt.expires) return true;
        expire();
        return false;
      };
      const failure = () => finish(attempt, { ok: false, code: "browser-unavailable" });
      try {
        const url = `http://localhost:${port}${SIGN_IN_PAGE}#${state}`;
        Promise.resolve(openBrowser(url, isCurrent)).catch(failure);
      } catch {
        failure();
      }
      return result;
    },
    cancel(owner) {
      return current?.owner === owner && finish(current, { ok: false, code: "cancelled" });
    },
    complete(payload) {
      const attempt = current;
      if (!attempt) return false;
      if (performance.now() >= attempt.expires) {
        finish(attempt, { ok: false, code: "expired" });
        return false;
      }
      if (attempt.isOwnerActive && !attempt.isOwnerActive()) {
        finish(attempt, { ok: false, code: "cancelled" });
        return false;
      }
      if (!payload || Object.keys(payload).length !== 2) return false;
      const { state, idToken } = payload;
      if (typeof state !== "string" || !STATE.test(state) ||
          typeof idToken !== "string" || idToken.length > MAX_HANDOFF_BYTES || !TOKEN.test(idToken)) {
        return false;
      }
      if (!timingSafeEqual(Buffer.from(state), Buffer.from(attempt.state))) return false;
      // Only syntax is checked here; the existing gateway verifies the Firebase
      // token, applies access controls and sets the Electron session cookie.
      return finish(attempt, { ok: true, idToken });
    },
  };
}

function isFile(path) {
  return statSync(path, { throwIfNoEntry: false })?.isFile() === true;
}

function startChrome(executable, args) {
  return new Promise((resolve, reject) => {
    const child = spawn(executable, args, { shell: false, detached: true, stdio: "ignore", windowsHide: true });
    child.on("error", reject);
    child.once("spawn", () => {
      child.unref();
      resolve();
    });
  });
}

export async function openSignInBrowser(url, {
  port, openDefault, isCurrent = () => true, platform = process.platform, env = process.env,
  isFile: checkFile = isFile, startChrome: launch = startChrome,
}) {
  // Defense in depth: never accept any URL other than the generated local
  // handoff page with its fragment, even if a future caller misuses this helper.
  const prefix = `http://localhost:${port}${SIGN_IN_PAGE}#`;
  if (!Number.isInteger(port) || port < 1 || port > 65535 ||
      !url.startsWith(prefix) || !STATE.test(url.slice(prefix.length))) {
    throw new Error("Invalid local sign-in URL");
  }
  if (!isCurrent()) return;

  if (platform === "win32") {
    for (const root of new Set([env.ProgramFiles, env["ProgramFiles(x86)"], env.LOCALAPPDATA])) {
      // Only normal Chrome install locations, never PATH, a relative path or UNC.
      if (typeof root !== "string" || !/^[a-z]:[\\/]/i.test(root)) continue;
      const exe = win32.join(root, "Google", "Chrome", "Application", "chrome.exe");
      try {
        if (!checkFile(exe)) continue;
        if (!isCurrent()) return;
        await launch(exe, [url]);
        return;
      } catch {
        // A stale or inaccessible installation shouldn't block browser sign-in.
      }
    }
  }
  if (isCurrent()) await openDefault(url);
}
