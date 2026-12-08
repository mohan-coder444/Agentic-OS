import { admin, getAuth } from "../config/firebase.js";
import jwt from "jsonwebtoken";
import { getSessionStore } from "../../../shared/redis/sessions.js";
import { issueSessionToken, endSession } from "../config/sessionToken.js";
import User from "../models/User.js";
import { sessionCookieOptions, clearCookieOptions } from "../config/cookies.js";
import { fail } from "../../../shared/http/errors.mjs";

const REJECTED_ID_TOKEN_CODES = new Set([
  "auth/argument-error",
  "auth/invalid-id-token",
  "auth/id-token-expired",
  "auth/id-token-revoked",
  "auth/user-disabled",
]);

// POST /google  (reachable as /auth/google through the gateway)
// Body: { idToken }  — the Google ID token from "Continue with Google" on the frontend
export const googleLogin = async (req, res) => {
  const { idToken } = req.valid.body;
  let decoded;
  try {
    decoded = await getAuth(admin).verifyIdToken(idToken);
  } catch (err) {
    console.warn("googleLogin token verification failed:", err?.code ?? err?.name);
    if (REJECTED_ID_TOKEN_CODES.has(err?.code)) {
      return fail(res, "NOT_AUTHENTICATED", "Invalid or expired token");
    }
    return fail(res, "SERVICE_UNAVAILABLE", "Sign-in service unavailable");
  }

  const { uid, email, name, picture } = decoded;
  let user;
  try {
    // Find existing user, or create a new one (Google-only auth -> no password)
    user = await User.findOne({ firebaseUID: uid });
    if (!user) {
      user = await User.create({
        firebaseUID: uid,
        email: email || "",
        name: name || "",
        avatar: picture || "",
      });
    }

  } catch (err) {
    console.error("googleLogin database error:", err.code ?? err.name);
    return fail(res, "SERVICE_UNAVAILABLE", "Account database unavailable");
  }

  // Revocable session: the record lives in Redis and the token names it.
  let sessionJwt;
  try {
    const store = await getSessionStore();
    sessionJwt = await issueSessionToken({ user, store, secret: process.env.JWT_SECRET });
  } catch (err) {
    console.error("googleLogin session error:", err.message);
    return fail(res, "SERVICE_UNAVAILABLE", "Session store unavailable");
  }

  res.cookie("sessionId", sessionJwt, sessionCookieOptions());
  res.status(200).json({ user });
};

// POST /logout  (reachable as /auth/logout) — ends the session, then clears the cookie
export const logout = async (req, res) => {
  try {
    const store = await getSessionStore();
    await endSession({ token: req.cookies?.sessionId, store, secret: process.env.JWT_SECRET });
  } catch (err) {
    // The cookie is still cleared below; the session then expires on its TTL.
    console.warn("logout: could not end the session:", err.message);
  }
  res.clearCookie("sessionId", clearCookieOptions());
  res.status(200).json({ message: "Logged out" });
};

// GET /me  (reachable as /auth/me) — returns the current user from the session cookie (JWT)
export const me = async (req, res) => {
  try {
    const token = req.cookies?.sessionId;
    if (!token) return fail(res, "NOT_AUTHENTICATED");
    const session = jwt.verify(token, process.env.JWT_SECRET);
    res.status(200).json({
      user: {
        _id: session.userId,
        name: session.name,
        email: session.email,
        avatar: session.avatar,
      },
    });
  } catch (err) {
    console.log("me error:", err.message);
    return fail(res, "NOT_AUTHENTICATED");
  }
};
