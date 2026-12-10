// Browser sign-in page.
//
// The desktop app opens this page in the user's real Chrome because Google
// refuses its account chooser inside Electron's embedded user agent. The page
// runs the normal Firebase popup flow and hands the resulting ID token back to
// the desktop process over the loopback callback.
//
// The capability that authorises the handoff arrives in the URL fragment. It
// is read once and the fragment is removed before anything else runs, so it
// never reaches history, a screenshot, or a reloaded page. The Firebase ID
// token is never put in a URL, a log line, or storage: it travels only in the
// POST body.
import { initializeApp } from "firebase/app";
import {
  GoogleAuthProvider,
  browserPopupRedirectResolver,
  inMemoryPersistence,
  initializeAuth,
  signInWithPopup,
} from "firebase/auth";
import { firebaseConfig } from "./firebaseConfig";
import "./desktop-sign-in.css";

const CALLBACK = "/desktop-sign-in/complete";
const STATE_PATTERN = /^[A-Za-z0-9_-]{43}$/;

const button = document.getElementById("continue");
const status = document.getElementById("status");

function say(message, tone = "") {
  status.textContent = message;
  if (tone) status.dataset.tone = tone;
  else delete status.dataset.tone;
}

function stop(message, tone = "error") {
  button.hidden = true;
  say(message, tone);
}

const state = location.hash.slice(1);
// Scrub first: the fragment is a one-time capability, and a reload must not
// be able to reuse it.
history.replaceState(null, "", location.pathname);

if (!STATE_PATTERN.test(state)) {
  stop("This sign-in link is incomplete or has already been used. Return to Nexus AI and try again.");
} else {
  let auth = null;
  try {
    // In-memory persistence: this page is a one-shot bridge, and it must not
    // leave a Firebase session behind in the browser.
    //
    // The popup resolver must be passed explicitly. `getAuth()` installs one
    // by default, but `initializeAuth()` does not, and `signInWithPopup()`
    // fails with `auth/argument-error` when no resolver is registered.
    const app = initializeApp(firebaseConfig, "desktop-sign-in");
    auth = initializeAuth(app, {
      persistence: inMemoryPersistence,
      popupRedirectResolver: browserPopupRedirectResolver,
    });
  } catch {
    stop("Sign-in could not start here. Return to Nexus AI and try again.");
  }

  button.addEventListener("click", async () => {
    if (!auth || button.disabled) return;
    button.disabled = true;
    say("Opening Google…");
    try {
      const result = await signInWithPopup(auth, new GoogleAuthProvider());
      const idToken = await result.user.getIdToken();
      if (!idToken) throw new Error("empty-id-token");

      const response = await fetch(CALLBACK, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ state, idToken }),
        cache: "no-store",
        credentials: "omit",
      });
      if (response.status !== 204) throw new Error(`handoff-${response.status}`);

      button.hidden = true;
      say("Signed in. Nexus AI is opening — you can close this tab.", "done");
      window.setTimeout(() => window.close(), 1500);
    } catch (error) {
      button.disabled = false;
      const code = error?.code;
      if (code === "auth/popup-closed-by-user" || code === "auth/cancelled-popup-request") {
        say("The Google window closed before sign-in finished. Try again.");
      } else if (code === "auth/popup-blocked") {
        say("Chrome blocked the Google window. Allow pop-ups for this page, then try again.");
      } else if (code === "auth/unauthorized-domain") {
        say("This address is not authorised for the Firebase project. Ask the operator to add localhost.");
      } else if (code === "auth/operation-not-allowed") {
        say("Google sign-in is not enabled for this Firebase project. Ask the operator to enable it.");
      } else if (code === "auth/network-request-failed") {
        say("The browser could not reach Google. Check the connection and try again.");
      } else if (code === "auth/access-denied" || code === "auth/user-disabled") {
        say("That account is not allowed to sign in to Nexus AI.");
      } else {
        // The code names the failing step without exposing any credential, and
        // it is the only way an operator can tell a policy refusal apart from a
        // network failure on a page that has no console open.
        say(`Sign-in did not finish${code ? ` (${code})` : ""}. Try again, or return to Nexus AI.`, "error");
      }
    }
  });
}
