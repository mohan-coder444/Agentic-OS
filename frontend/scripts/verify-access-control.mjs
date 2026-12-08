// Live security checks for sub-project 1 (spec §6). Needs the stack running.
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { createRequire } from "node:module";
import { networkInterfaces } from "node:os";
import net from "node:net";
import { createTestSession, readEnvValue, redisCommands } from "./test-session.mjs";

const root = resolve(fileURLToPath(new URL(".", import.meta.url)), "..", "..");
const GATEWAY = "http://127.0.0.1:8005";
const steps = [];
const step = (name, ok, detail = "") => {
  steps.push(ok);
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${detail ? ` — ${detail}` : ""}`);
};
const call = async (path, { cookie, method = "GET", body, headers = {} } = {}) => {
  const res = await fetch(`${GATEWAY}${path}`, {
    method,
    headers: { ...(cookie ? { Cookie: `sessionId=${cookie}` } : {}), ...(body ? { "Content-Type": "application/json" } : {}), ...headers },
    body: body ? JSON.stringify(body) : undefined,
  });
  let json = null;
  try { json = await res.json(); } catch { /* not JSON */ }
  return { status: res.status, json };
};
const reachable = (host, port) => new Promise((done) => {
  const s = net.createConnection({ host, port, timeout: 1500 });
  s.on("connect", () => { s.destroy(); done(true); });
  s.on("timeout", () => { s.destroy(); done(false); });
  s.on("error", () => done(false));
});

const a = await createTestSession({ root, userId: "access-test-a", name: "A", email: "a@test.local" });
const b = await createTestSession({ root, userId: "access-test-b", name: "B", email: "b@test.local" });
const marker = `access-check-${Date.now()}`;

try {
  step("0. a public route with a query string still answers", (await call("/api?x=1")).status === 200);
  step("1. signed out: /cookbook/models is refused", (await call("/cookbook/models?limit=1")).status === 401);
  step("2. signed in: /cookbook/models answers", (await call("/cookbook/models?limit=1", { cookie: a.token })).status === 200);

  const require = createRequire(import.meta.url);
  const jwt = require(resolve(root, "backend", "services", "auth", "node_modules", "jsonwebtoken"));
  const secret = readEnvValue(resolve(root, "backend", "services", "auth", ".env"), "JWT_SECRET");
  const noSid = jwt.sign({ userId: "access-test-a", name: "A", email: "a@test.local" }, secret, { expiresIn: 300 });
  step("4. a token without a session id is refused", (await call("/auth/me", { cookie: noSid })).status === 401);

  const ingestA = await call("/agent/vector/ingest", { cookie: a.token, method: "POST", body: { content: `${marker} belongs to A` } });
  step("5a. A can store a document", ingestA.status === 200, `HTTP ${ingestA.status}`);
  const searchB = await call("/agent/vector/search", { cookie: b.token, method: "POST", body: { query: marker, k: 10 } });
  step("5b. B cannot find A's document", !String(searchB.json?.results || "").includes(`${marker} belongs to A`));
  const searchA = await call("/agent/vector/search", { cookie: a.token, method: "POST", body: { query: marker, k: 10 } });
  step("5c. A finds their own document", String(searchA.json?.results || "").includes(`${marker} belongs to A`));

  await call("/agent/vector/ingest", { cookie: b.token, method: "POST", body: { content: `${marker} written by B`, metadata: { userId: "access-test-a" } } });
  const aSees = await call("/agent/vector/search", { cookie: a.token, method: "POST", body: { query: marker, k: 10 } });
  step("6a. B cannot write into A's documents via metadata", !String(aSees.json?.results || "").includes(`${marker} written by B`));
  // Guards 6a against passing only because B's write failed.
  const bSees = await call("/agent/vector/search", { cookie: b.token, method: "POST", body: { query: marker, k: 10 } });
  step("6b. B's document is stored under B instead", String(bSees.json?.results || "").includes(`${marker} written by B`));

  step("7. a forged x-user-id without a cookie is refused", (await call("/chat/conversations", { headers: { "x-user-id": "access-test-a" } })).status === 401);

  const noAuth = await redisCommands("", [["PING"]]);
  step("8. Redis refuses commands without the password", noAuth[0].startsWith("-NOAUTH"), noAuth[0]);

  const lan = Object.values(networkInterfaces()).flat().find((i) => i && i.family === "IPv4" && !i.internal)?.address;
  step("9a. Redis and ChromaDB answer on loopback", (await reachable("127.0.0.1", 6379)) && (await reachable("127.0.0.1", 8100)));
  step("9b. Redis and ChromaDB are closed on the LAN address", lan ? !(await reachable(lan, 6379)) && !(await reachable(lan, 8100)) : false, lan || "no LAN address found");

  const logout = await call("/auth/logout", { cookie: a.token, method: "POST" });
  step("3. after logout the old cookie is refused", logout.status === 200 && (await call("/auth/me", { cookie: a.token })).status === 401);
} finally {
  await a.close();
  await b.close();
}

const failed = steps.filter((ok) => !ok).length;
console.log(`\n${steps.length - failed}/${steps.length} checks passed`);
console.log("note: the two marker documents stay in Chroma, owned by the test users access-test-a / access-test-b.");
process.exit(failed ? 1 : 0);
