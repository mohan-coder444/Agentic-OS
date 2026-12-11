// Fixed, synthetic sessions for recording. The same JWT_SECRET always gives the
// same tokens, so recorded requests can carry them unchanged across runs.
import { existsSync } from "node:fs";
import { resolve, dirname } from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

export const DEFAULT_TEST_ROOT = "D:/MY PROJECTS/CLG projects/Multi Agentic platform/1.cortexAI";
export const ISSUED_AT = 1796947200; // 2026-12-11T00:00:00Z
export const EXPIRES_AT = 1893456000; // 2030-01-01T00:00:00Z
export const SESSION_CREATED_AT = "2026-12-11T00:00:00.000Z";

const repo = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");

export function testRoot() {
  return process.env.NEXUS_TEST_ROOT || DEFAULT_TEST_ROOT;
}

// Dependencies live in the auth service's node_modules. A worktree may not
// have them installed, so fall back to the original checkout.
function loadAuthDependency(name, root) {
  const require = createRequire(import.meta.url);
  for (const base of [repo, root]) {
    const dir = resolve(base, "backend", "services", "auth", "node_modules", name);
    if (existsSync(dir)) return require(dir);
  }
  throw new Error(`${name} not found in this checkout or in NEXUS_TEST_ROOT`);
}

export function loadJwt(root = testRoot()) {
  return loadAuthDependency("jsonwebtoken", root);
}

export function loadMongoose(root = testRoot()) {
  return loadAuthDependency("mongoose", root);
}

export function fixedSessions() {
  return {
    a: { userId: "record-a", name: "Record A", email: "a@record.local", sid: "rec-session-a" },
    b: { userId: "record-b", name: "Record B", email: "b@record.local", sid: "rec-session-b" },
    logout: { userId: "record-logout", name: "Record Logout", email: "logout@record.local", sid: "rec-session-logout" },
  };
}

export function fixedToken({ userId, name, email, sid, secret }, jwt = loadJwt()) {
  return jwt.sign({ userId, name, email, avatar: "", sid, iat: ISSUED_AT, exp: EXPIRES_AT }, secret, { algorithm: "HS256" });
}

// A's claims with a valid signature but no sid: the gateway must reject it.
export function noSidToken(secret, jwt = loadJwt()) {
  const { userId, name, email } = fixedSessions().a;
  return jwt.sign({ userId, name, email, avatar: "", iat: ISSUED_AT, exp: EXPIRES_AT }, secret, { algorithm: "HS256" });
}

// Redis commands that store every fixed session with no expiry.
export function sessionCommands(sessions = fixedSessions()) {
  return Object.values(sessions).map(({ userId, sid }) => [
    "SET",
    `session:${sid}`,
    JSON.stringify({ userId, createdAt: SESSION_CREATED_AT }),
  ]);
}
