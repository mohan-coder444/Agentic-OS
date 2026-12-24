// Offline-replay access checks for the Stage 5 service layout.
import { createRequire } from "node:module";
import { readFileSync } from "node:fs";
import { networkInterfaces } from "node:os";
import { request as httpsRequest } from "node:https";
import net from "node:net";
import { resolve } from "node:path";
import { isMainScript } from "../../rust/stage3/is-main.mjs";
import { testRoot } from "../../rust/stage0/sessions.mjs";
import {
  AGENT_PORT,
  AUTH_PORT,
  CHAT_PORT,
  COOKBOOK_PORT,
  COOKBOOK_TLS_PORT,
  GATEWAY_PORT,
  PROXY_PORT,
  VECTORS_PORT,
  cookbookCaFile,
  startReplayStack,
} from "../../rust/stage5/start-rust-core.mjs";
import { createTestSession, readEnvValue } from "./test-session.mjs";

const REQUEST_TIMEOUT_MS = 5000;
const SESSION_PATHS = ["/sessions.json", "/Sessions/sessions.json"];
const SESSION_PROBE_PORTS = [
  PROXY_PORT,
  GATEWAY_PORT,
  AUTH_PORT,
  CHAT_PORT,
  AGENT_PORT,
  COOKBOOK_PORT,
  COOKBOOK_TLS_PORT,
  VECTORS_PORT,
];

export const ACCESS_CHECK_STEPS = [
  "0. a public route with a query string still answers",
  "1. signed out: /cookbook/models is refused",
  "2. signed in: /cookbook/models answers",
  "4. a token without a session id is refused",
  "5a. A can store a document",
  "5b. B cannot find A's document",
  "5c. A finds their own document",
  "6a. B cannot write into A's documents via metadata",
  "6b. B's document is stored under B instead",
  "7. a forged x-user-id without a cookie is refused",
  "8. Vector routes refuse a request without the service key",
  "9a. Agent port 8003 answers on loopback",
  "9b. Agent port 8003 and vector port 8007 are closed on the LAN address",
  "9c. No route serves the session file",
  "3. after logout the old cookie is refused",
];

export function parseArgs(argv) {
  let localAppData;
  for (let i = 0; i < argv.length; i += 1) {
    if (argv[i] !== "--local-app-data" || localAppData !== undefined || !argv[i + 1]) {
      throw new Error("Usage: node verify-access-control.mjs --local-app-data <isolated-profile>");
    }
    localAppData = argv[i + 1];
    i += 1;
  }
  if (!localAppData) {
    throw new Error("Usage: node verify-access-control.mjs --local-app-data <isolated-profile>");
  }
  return { localAppData };
}

export function replayEnvironmentRoot() {
  return testRoot();
}

// The core's key guard (core/key.rs) refuses a missing service key with 403.
export function vectorKeylessRefused(result) {
  return !result.error && result.status === 403;
}

export function sessionPathsAreNotServed(results) {
  return (
    Array.isArray(results) &&
    results.length === SESSION_PROBE_PORTS.length * SESSION_PATHS.length &&
    results.every((result) => !result.error && result.status !== 200)
  );
}

function report(name, passed, detail = "") {
  console.log(`${passed ? "PASS" : "FAIL"}  ${name}${detail ? ` — ${detail}` : ""}`);
  return passed;
}

async function get(url, { cookie, method = "GET", body, headers = {} } = {}) {
  try {
    const response = await fetch(url, {
      method,
      headers: {
        ...(cookie ? { Cookie: `sessionId=${cookie}` } : {}),
        ...(body ? { "Content-Type": "application/json" } : {}),
        ...headers,
      },
      body: body ? JSON.stringify(body) : undefined,
      signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
    });
    let json = null;
    try {
      json = await response.json();
    } catch {
      // Non-JSON replies are not access-denial evidence.
    }
    return { status: response.status, json, error: false };
  } catch {
    return { status: 0, json: null, error: true };
  }
}

function reachable(host, port) {
  return new Promise((done) => {
    const socket = net.createConnection({ host, port, timeout: 1500 });
    socket.once("connect", () => {
      socket.destroy();
      done(true);
    });
    socket.once("timeout", () => {
      socket.destroy();
      done(false);
    });
    socket.once("error", () => done(false));
  });
}

function getTrustedTlsStatus(caFile, path) {
  return new Promise((done) => {
    let request;
    try {
      request = httpsRequest({
        host: "127.0.0.1",
        servername: "localhost",
        port: COOKBOOK_TLS_PORT,
        path,
        method: "GET",
        ca: readFileSync(caFile),
        rejectUnauthorized: true,
        timeout: REQUEST_TIMEOUT_MS,
      }, (response) => {
        response.resume();
        response.once("end", () => done({ status: response.statusCode ?? 0, error: false }));
      });
    } catch {
      done({ status: 0, error: true });
      return;
    }
    request.once("timeout", () => request.destroy());
    request.once("error", () => done({ status: 0, error: true }));
    request.end();
  });
}

async function probeSessionPath(port, path, caFile) {
  if (port === COOKBOOK_TLS_PORT) return getTrustedTlsStatus(caFile, path);
  const result = await get(`http://127.0.0.1:${port}${path}`);
  return { status: result.status, error: result.error };
}

export async function runAccessChecks({
  stack,
  a,
  b,
  root: projectRoot = replayEnvironmentRoot(),
}) {
  const call = (path, options = {}) => get(`http://127.0.0.1:${GATEWAY_PORT}${path}`, options);
  const checks = [];
  const mark = (name, passed, detail = "") => checks.push(report(name, passed, detail));
  const marker = `access-check-${Date.now()}`;

  const publicRoute = await call("/api?x=1");
  mark(ACCESS_CHECK_STEPS[0], !publicRoute.error && publicRoute.status === 200);

  const signedOut = await call("/cookbook/models?limit=1");
  mark(ACCESS_CHECK_STEPS[1], !signedOut.error && signedOut.status === 401);

  const signedIn = await call("/cookbook/models?limit=1", { cookie: a.token });
  mark(ACCESS_CHECK_STEPS[2], !signedIn.error && signedIn.status === 200);

  const require = createRequire(import.meta.url);
  const jwt = require(resolve(projectRoot, "backend", "services", "auth", "node_modules", "jsonwebtoken"));
  const secret = readEnvValue(resolve(projectRoot, "backend", "services", "auth", ".env"), "JWT_SECRET");
  const noSid = jwt.sign(
    { userId: "access-test-a", name: "A", email: "a@test.local" },
    secret,
    { expiresIn: 300 },
  );
  const noSession = await call("/auth/me", { cookie: noSid });
  mark(ACCESS_CHECK_STEPS[3], !noSession.error && noSession.status === 401);

  const ingestA = await call("/agent/vector/ingest", {
    cookie: a.token,
    method: "POST",
    body: { content: `${marker} belongs to A` },
  });
  mark(ACCESS_CHECK_STEPS[4], !ingestA.error && ingestA.status === 200, `HTTP ${ingestA.status}`);

  const searchB = await call("/agent/vector/search", {
    cookie: b.token,
    method: "POST",
    body: { query: marker, k: 10 },
  });
  mark(
    ACCESS_CHECK_STEPS[5],
    !searchB.error && !String(searchB.json?.results || "").includes(`${marker} belongs to A`),
  );

  const searchA = await call("/agent/vector/search", {
    cookie: a.token,
    method: "POST",
    body: { query: marker, k: 10 },
  });
  mark(
    ACCESS_CHECK_STEPS[6],
    !searchA.error && String(searchA.json?.results || "").includes(`${marker} belongs to A`),
  );

  await call("/agent/vector/ingest", {
    cookie: b.token,
    method: "POST",
    body: { content: `${marker} written by B`, metadata: { userId: "access-test-a" } },
  });
  const aSees = await call("/agent/vector/search", {
    cookie: a.token,
    method: "POST",
    body: { query: marker, k: 10 },
  });
  mark(
    ACCESS_CHECK_STEPS[7],
    !aSees.error && !String(aSees.json?.results || "").includes(`${marker} written by B`),
  );
  const bSees = await call("/agent/vector/search", {
    cookie: b.token,
    method: "POST",
    body: { query: marker, k: 10 },
  });
  mark(
    ACCESS_CHECK_STEPS[8],
    !bSees.error && String(bSees.json?.results || "").includes(`${marker} written by B`),
  );

  const forged = await call("/chat/conversations", { headers: { "x-user-id": "access-test-a" } });
  mark(ACCESS_CHECK_STEPS[9], !forged.error && forged.status === 401);

  const vectorKeyless = await get(
    `http://127.0.0.1:${VECTORS_PORT}/vectors/cortex_docs/count?userId=access-test-a`,
  );
  mark(ACCESS_CHECK_STEPS[10], vectorKeylessRefused(vectorKeyless));

  const loopbackAgent = await get(`http://127.0.0.1:${AGENT_PORT}/api`);
  mark(ACCESS_CHECK_STEPS[11], !loopbackAgent.error && loopbackAgent.status === 200);

  const lan = Object.values(networkInterfaces())
    .flat()
    .find((iface) => iface && iface.family === "IPv4" && !iface.internal)?.address;
  const lanClosed =
    !!lan &&
    !(await reachable(lan, AGENT_PORT)) &&
    !(await reachable(lan, VECTORS_PORT));
  mark(ACCESS_CHECK_STEPS[12], lanClosed, lan || "no LAN address found");

  const caFile = cookbookCaFile(stack.paths.cookbookStateDir);
  const fileProbes = await Promise.all(
    SESSION_PROBE_PORTS.flatMap((port) =>
      SESSION_PATHS.map((path) => probeSessionPath(port, path, caFile)),
    ),
  );
  const noSessionRoute = sessionPathsAreNotServed(fileProbes);
  mark(ACCESS_CHECK_STEPS[13], noSessionRoute);

  const logout = await call("/auth/logout", { cookie: a.token, method: "POST" });
  const afterLogout = await call("/auth/me", { cookie: a.token });
  mark(
    ACCESS_CHECK_STEPS[14],
    !logout.error && logout.status === 200 && !afterLogout.error && afterLogout.status === 401,
  );

  const failed = checks.filter((passed) => !passed).length;
  console.log(`\n${checks.length - failed}/${checks.length} checks passed`);
  return failed === 0;
}

export async function cleanupAccessCheckResources({ stack, sessions }) {
  let clean = true;
  if (stack) {
    try {
      if (!(await stack.stop())) {
        console.error("Replay-stack cleanup failed.");
        clean = false;
      }
    } catch {
      console.error("Replay-stack cleanup failed.");
      clean = false;
    }
  }
  for (const session of sessions) {
    if (!session) continue;
    try {
      await session.close();
    } catch {
      console.error("Test-session cleanup failed.");
      clean = false;
    }
  }
  return clean;
}

export async function main(argv = process.argv.slice(2)) {
  const { localAppData } = parseArgs(argv);
  const envRoot = replayEnvironmentRoot();
  let a;
  let b;
  let stack;
  let passed = false;
  try {
    stack = await startReplayStack({
      root: envRoot,
      localAppData,
      beforeCoreStart: async ({ localAppData: profile }) => {
        a = await createTestSession({
          root: envRoot,
          localAppData: profile,
          userId: "access-test-a",
          name: "A",
          email: "a@test.local",
        });
        b = await createTestSession({
          root: envRoot,
          localAppData: profile,
          userId: "access-test-b",
          name: "B",
          email: "b@test.local",
        });
      },
    });
    passed = await runAccessChecks({ stack, a, b, root: envRoot });
  } catch {
    console.error("Access checks could not complete; no access result was recorded.");
  } finally {
    if (!(await cleanupAccessCheckResources({ stack, sessions: [a, b] }))) passed = false;
  }
  return passed;
}

if (isMainScript(import.meta.url)) {
  main().then((passed) => {
    process.exitCode = passed ? 0 : 1;
  });
}
