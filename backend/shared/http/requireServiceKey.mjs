// Shared-secret gate for the backend services (auth, chat, agent). Every
// request must carry the local service key except the service's own
// `GET /api`. The key is never accepted from a browser: the gateway strips
// any client-sent copy and sets its own, so a direct hit on a published
// loopback port without the key is refused. Fail closed: when no key is
// configured, everything except the open routes is refused.
import crypto from "node:crypto";
import { fail } from "./errors.mjs";

export const SERVICE_KEY_HEADER = "x-nexus-service-key";

export function requireServiceKey({ key = process.env.NEXUS_SERVICE_KEY, open = ["GET /api"] } = {}) {
  const expected = key ? Buffer.from(String(key), "utf8") : null;
  return (req, res, next) => {
    if (open.includes(`${req.method} ${req.path}`)) return next();
    if (!expected) return fail(res, "FORBIDDEN");
    const provided = req.headers?.[SERVICE_KEY_HEADER];
    if (typeof provided !== "string") return fail(res, "FORBIDDEN");
    const actual = Buffer.from(provided, "utf8");
    if (actual.length !== expected.length) return fail(res, "FORBIDDEN");
    if (!crypto.timingSafeEqual(actual, expected)) return fail(res, "FORBIDDEN");
    return next();
  };
}
