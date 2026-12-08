import jwt from "jsonwebtoken";
import { fail } from "../../shared/http/errors.mjs";

// The single place that decides whether a request is signed in (spec §4.2).
// Exact method + path; a query string does not change req.path.
export const PUBLIC_ROUTES = new Set([
  "GET /api",
  "POST /auth/google",
  "POST /auth/logout",
  "GET /auth/api",
  "GET /chat/api",
  "GET /agent/api",
  "GET /cookbook/api",
]);

export function createRequireSession({ getStore, secret, publicRoutes = PUBLIC_ROUTES }) {
  if (!secret) throw new Error("JWT_SECRET is not set for the gateway");

  return async function requireSession(req, res, next) {
    // CORS answers pre-flight before this runs; this is a second guard.
    if (req.method === "OPTIONS") return next();
    if (publicRoutes.has(`${req.method} ${req.path}`)) return next();

    const token = req.cookies?.sessionId;
    if (!token) return fail(res, "NOT_AUTHENTICATED");

    let payload;
    try {
      payload = jwt.verify(token, secret, { algorithms: ["HS256"] });
    } catch {
      return fail(res, "NOT_AUTHENTICATED");
    }
    if (!payload?.sid || !payload?.userId) return fail(res, "NOT_AUTHENTICATED");

    let record;
    try {
      const store = await getStore();
      record = await store.get(payload.sid);
    } catch (error) {
      console.error("[gateway] session store error:", error.message);
      return fail(res, "SERVICE_UNAVAILABLE", "Session store unavailable");
    }
    if (!record || String(record.userId) !== String(payload.userId)) {
      return fail(res, "NOT_AUTHENTICATED");
    }

    req.user = { userId: String(payload.userId) };
    return next();
  };
}
