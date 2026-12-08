# Access Control and Private Data Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every non-public request carries a valid, revocable session checked once at the gateway; each user sees only their own documents; the Cookbook needs sign-in; Redis and ChromaDB are loopback-only and Redis needs a password.

**Architecture:** Sign-in writes `session:<sid>` to Redis and puts `sid` in the JWT. A new gateway middleware verifies the JWT and the session record on every non-public request, then forwards the user ID as `x-user-id`; the services stop verifying the JWT and trust that header. The vector store tags every write with its owner and filters every read by owner.

**Tech Stack:** Node 22 / Express 5, `jsonwebtoken` 9, `ioredis` (already in `backend/package.json`), ChromaDB JS client 3.5, FastAPI (Cookbook), React 18 + axios, Docker Compose, Node's built-in test runner (`node --test`).

**Spec:** `docs/superpowers/specs/2026-11-13-access-control-design.md`

## Global Constraints

- Work on branch `feature/access-control` in the main checkout `D:\MY PROJECTS\CLG projects\Multi Agentic platform\1.cortexAI`. Not a separate worktree: the secret `.env` files and the running compose project (`1cortexai`) live in this folder.
- Session key format: `session:<sid>`; value: JSON `{ "userId": "<id>", "createdAt": "<ISO time>" }`; TTL 7 days = `604800` seconds.
- Session ID: `crypto.randomUUID()`. JWT claims: existing `userId`, `name`, `email`, `avatar` plus `sid`.
- Public routes, exact method + path: `GET /api`, `POST /auth/google`, `POST /auth/logout`, `GET /auth/api`, `GET /chat/api`, `GET /agent/api`, `GET /cookbook/api`. Everything else needs a session.
- Error bodies: `401 { "message": "Not authenticated" }`; `503 { "message": "Session store unavailable" }`.
- Gateway middleware order: `cors` → `cookieParser` → `requireSession` → routes and proxies.
- Session reads and writes never fall back to an in-memory store.
- Document owner for the migration: `6a909b8f7438323b11ae7603` (`kadamatimoham@gmail.com`).
- Download cap: 2 concurrent download jobs; refusal `429` with `detail` exactly `Two downloads are already running. Wait for one to finish, then try again.`
- Redis published as `127.0.0.1:6379:6379`, ChromaDB as `127.0.0.1:8100:8000`. `REDIS_URL` = `redis://:${REDIS_PASSWORD}@redis:6379`. `REDIS_PASSWORD` is 32 lowercase hex characters, stored only in the root `.env`.
- No new frontend dependencies. New backend dependency only `jsonwebtoken` in `backend/gateway`.
- `ioredis` is NOT added to the gateway package. The shared session module resolves it the way the agent service already does: `backend/node_modules` on the host, `/shared/node_modules` in Docker (every Node Dockerfile installs it there). This deliberately deviates from spec §4.2's dependency note: with `ioredis` in the gateway's own `node_modules`, the Dockerfile's `cp -r node_modules/ioredis /shared/node_modules/` would succeed and copy the package without its hoisted dependencies.
- Never print or commit secret values (`JWT_SECRET`, `REDIS_PASSWORD`, `MONGO_URI`, API keys).
- Shared-module import paths (they resolve both on the host and in Docker, where `backend/shared` is copied to `/shared`): from `backend/gateway/index.js` use `../shared/redis/sessions.js`; from `backend/services/auth/config/*.js` and `backend/services/auth/controllers/*.js` use `../../../shared/redis/sessions.js`.

## Review Focus

1. **Redis restarted or flushed** → every session vanishes → the next request is 401 and the app returns to the sign-in screen, never a half-working app. Pinned by the missing-session unit case in Task 3 and the interceptor test in Task 9.
2. **Cookie signed with an old or wrong `JWT_SECRET`** → 401, never 500. Pinned by the bad-signature case in Task 3.
3. **Client-supplied `metadata.userId` on ingest** → the server overrides it with the caller's ID. Pinned by the owner-override case in Task 5 and live check 6 in Task 10.
4. **Path look-alikes of public routes** (`/auth/googlex`, `GET /auth/google`, `/api/`) → not public (unit cases in Task 3). A query string never changes the match, because Express's `req.path` excludes it: `GET /api?x=1` → public (live check 0 in Task 10).
5. **Logout with an expired cookie** → the session is still deleted; **logout with a forged cookie** → nothing is deleted. Pinned by the `endSession` cases in Task 2.

---

## File Structure

```
backend/shared/redis/sessions.js                  NEW  session store (create/get/remove), no fallback
backend/shared/redis/sessions.test.mjs            NEW
backend/services/auth/config/sessionToken.js      NEW  issueSessionToken / endSession
backend/services/auth/config/sessionToken.test.mjs NEW
backend/services/auth/controllers/authController.js MOD sign-in creates a session; logout ends it
backend/services/auth/package.json                MOD  "test" script
backend/gateway/middleware/requireSession.js      NEW  the session check
backend/gateway/middleware/requireSession.test.mjs NEW
backend/gateway/middleware/protect.js             DEL  unused predecessor
backend/gateway/index.js                          MOD  wire the check; forward x-user-id
backend/gateway/package.json, package-lock.json   MOD  jsonwebtoken; "test" script
backend/gateway/.env.example                      MOD  JWT_SECRET
backend/services/chat/controllers/chatController.js        MOD identity from x-user-id only
backend/services/chat/controllers/buildSessionController.js MOD identity from x-user-id only
backend/services/agent/controllers/agentController.js      MOD identity from x-user-id only
backend/services/agent/routes/agent.js                     MOD identity from x-user-id only; pass userId to the vector store
backend/services/agent/vector/vectorStore.js      MOD  owner on writes, owner filter on reads, no seeding
backend/services/agent/vector/vectorStore.test.mjs NEW
backend/services/agent/agents/pdf-rag.agent.js    MOD  pass state.userId
backend/services/agent/agents/search.agent.js     MOD  pass state.userId
backend/services/agent/package.json               MOD  "test" script
backend/services/agent/scripts/migrate-vector-owner.mjs NEW one-time owner migration
backend/services/cookbook/app.py                  MOD  download cap
backend/services/cookbook/test_download_cap.py    NEW
docker-compose.yml                                MOD  loopback ports, Redis password
.gitignore                                        MOD  agent backups folder
frontend/src/sessionInterceptor.js                NEW  sign out on 401
frontend/src/main.jsx                             MOD  install the interceptor
frontend/scripts/session-interceptor.test.mjs     NEW
frontend/scripts/test-session.mjs                 NEW  real session for test scripts
frontend/scripts/smoke.mjs                        MOD  use test-session.mjs
frontend/scripts/capture-paper-figures.mjs        MOD  use test-session.mjs
frontend/scripts/verify-access-control.mjs        NEW  live security checks
frontend/package.json                             MOD  "test:session", "verify:access"
SETUP.md, DEPLOY.md, paper/*, paper/update_deck_v12.py  MOD docs
```

---

### Task 1: Branch and shared session store

**Files:**
- Create: `backend/shared/redis/sessions.js`
- Test: `backend/shared/redis/sessions.test.mjs`

**Interfaces:**
- Produces: `SESSION_TTL_SECONDS` (number, `604800`); `createSessionStore(client)` → `{ create(userId): Promise<string sid>, get(sid): Promise<{userId, createdAt} | null>, remove(sid): Promise<number> }`; `getSessionStore()` → `Promise<store>` built from `process.env.REDIS_URL` (throws if unset). `client` is any object with ioredis-style `set(key, value, "EX", ttl)`, `get(key)`, `del(key)`.

- [ ] **Step 1: Create the branch**

Run in the main checkout:

```powershell
git status --short   # must print nothing
git switch -c feature/access-control
```

- [ ] **Step 2: Write the failing test**

`backend/shared/redis/sessions.test.mjs`:

```javascript
import { test } from "node:test";
import assert from "node:assert/strict";
import { createSessionStore, SESSION_TTL_SECONDS } from "./sessions.js";

function fakeClient() {
  const data = new Map();
  const ttls = new Map();
  return {
    data,
    ttls,
    async set(key, value, mode, ttl) {
      data.set(key, value);
      ttls.set(key, { mode, ttl });
      return "OK";
    },
    async get(key) {
      return data.has(key) ? data.get(key) : null;
    },
    async del(key) {
      return data.delete(key) ? 1 : 0;
    },
  };
}

test("create writes session:<sid> with the user and a 7-day TTL", async () => {
  const client = fakeClient();
  const store = createSessionStore(client);
  const sid = await store.create("user-1");
  assert.match(sid, /^[0-9a-f-]{36}$/);
  const raw = client.data.get(`session:${sid}`);
  assert.equal(JSON.parse(raw).userId, "user-1");
  assert.deepEqual(client.ttls.get(`session:${sid}`), { mode: "EX", ttl: SESSION_TTL_SECONDS });
  assert.equal(SESSION_TTL_SECONDS, 604800);
});

test("create refuses a missing userId", async () => {
  const store = createSessionStore(fakeClient());
  await assert.rejects(() => store.create(""), /userId/);
});

test("get returns the record, or null for an unknown or empty sid", async () => {
  const store = createSessionStore(fakeClient());
  const sid = await store.create("user-2");
  assert.equal((await store.get(sid)).userId, "user-2");
  assert.equal(await store.get("no-such-sid"), null);
  assert.equal(await store.get(""), null);
});

test("remove deletes the session", async () => {
  const store = createSessionStore(fakeClient());
  const sid = await store.create("user-3");
  assert.equal(await store.remove(sid), 1);
  assert.equal(await store.get(sid), null);
});

test("store errors propagate instead of falling back", async () => {
  const broken = { set: async () => { throw new Error("redis down"); }, get: async () => { throw new Error("redis down"); }, del: async () => 0 };
  const store = createSessionStore(broken);
  await assert.rejects(() => store.create("u"), /redis down/);
  await assert.rejects(() => store.get("sid"), /redis down/);
});
```

- [ ] **Step 3: Run it to verify it fails**

Run (from `backend/shared/redis`): `node --test sessions.test.mjs`
Expected: FAIL — `Cannot find module ... sessions.js`.

- [ ] **Step 4: Implement**

`backend/shared/redis/sessions.js`:

```javascript
import { randomUUID } from "node:crypto";

// Revocable sign-in sessions (spec §4.1). One record per sign-in, keyed
// session:<sid>; the JWT carries the sid. There is deliberately NO in-memory
// fallback: the gateway and the auth service are separate processes, so a
// per-process map would make sign-in and the session check disagree.
export const SESSION_TTL_SECONDS = 7 * 24 * 60 * 60;

const keyFor = (sid) => `session:${sid}`;

export function createSessionStore(client) {
  return {
    async create(userId) {
      if (!userId) throw new Error("A session needs a userId");
      const sid = randomUUID();
      const record = JSON.stringify({ userId: String(userId), createdAt: new Date().toISOString() });
      await client.set(keyFor(sid), record, "EX", SESSION_TTL_SECONDS);
      return sid;
    },
    async get(sid) {
      if (!sid) return null;
      const raw = await client.get(keyFor(sid));
      return raw ? JSON.parse(raw) : null;
    },
    async remove(sid) {
      if (!sid) return 0;
      return client.del(keyFor(sid));
    },
  };
}

let defaultStore = null;

// Lazy so REDIS_URL is read after the service's dotenv.config() has run.
export async function getSessionStore() {
  if (defaultStore) return defaultStore;
  const url = process.env.REDIS_URL;
  if (!url) throw new Error("REDIS_URL is not set: sessions need Redis");
  const { Redis } = await import("ioredis");
  const client = new Redis(url, { maxRetriesPerRequest: 2, connectTimeout: 3000 });
  client.on("error", (error) => console.warn("[sessions] Redis error:", error.message));
  defaultStore = createSessionStore(client);
  return defaultStore;
}
```

- [ ] **Step 5: Run the test to verify it passes**

Run (from `backend/shared/redis`): `node --test sessions.test.mjs`
Expected: 5 tests pass, 0 fail.

- [ ] **Step 6: Commit**

```powershell
git add backend/shared/redis/sessions.js backend/shared/redis/sessions.test.mjs
git commit -m "feat(shared): add a Redis-only revocable session store"
```

---

### Task 2: Auth service issues and ends sessions

**Files:**
- Create: `backend/services/auth/config/sessionToken.js`
- Test: `backend/services/auth/config/sessionToken.test.mjs`
- Modify: `backend/services/auth/controllers/authController.js` (sign-in and logout)
- Modify: `backend/services/auth/package.json` (add `"test": "node --test"`)

**Interfaces:**
- Consumes: `getSessionStore()`, `SESSION_TTL_SECONDS` from Task 1 via `../../../shared/redis/sessions.js`.
- Produces: `issueSessionToken({ user, store, secret })` → `Promise<string jwt>` (claims `userId`, `name`, `email`, `avatar`, `sid`); `endSession({ token, store, secret })` → `Promise<boolean>` (true when a session was removed).

- [ ] **Step 1: Write the failing test**

`backend/services/auth/config/sessionToken.test.mjs`:

```javascript
import { test } from "node:test";
import assert from "node:assert/strict";
import jwt from "jsonwebtoken";
import { issueSessionToken, endSession } from "./sessionToken.js";

const SECRET = "test-secret";
const user = { _id: { toString: () => "user-1" }, name: "Test", email: "t@example.com", avatar: "" };

function fakeStore() {
  const sessions = new Map();
  return {
    sessions,
    async create(userId) { const sid = `sid-${sessions.size + 1}`; sessions.set(sid, { userId }); return sid; },
    async get(sid) { return sessions.get(sid) || null; },
    async remove(sid) { return sessions.delete(sid) ? 1 : 0; },
  };
}

test("issueSessionToken records a session and puts its sid in the token", async () => {
  const store = fakeStore();
  const token = await issueSessionToken({ user, store, secret: SECRET });
  const payload = jwt.verify(token, SECRET);
  assert.equal(payload.userId, "user-1");
  assert.equal(payload.email, "t@example.com");
  assert.ok(payload.sid);
  assert.equal((await store.get(payload.sid)).userId, "user-1");
});

test("issueSessionToken fails when the store fails, so no token is issued", async () => {
  const store = { async create() { throw new Error("redis down"); } };
  await assert.rejects(() => issueSessionToken({ user, store, secret: SECRET }), /redis down/);
});

test("endSession removes the session named by a valid token", async () => {
  const store = fakeStore();
  const token = await issueSessionToken({ user, store, secret: SECRET });
  assert.equal(await endSession({ token, store, secret: SECRET }), true);
  assert.equal(store.sessions.size, 0);
});

test("endSession still works for an expired token", async () => {
  const store = fakeStore();
  const sid = await store.create("user-1");
  const expired = jwt.sign({ userId: "user-1", sid, exp: Math.floor(Date.now() / 1000) - 60 }, SECRET);
  assert.equal(await endSession({ token: expired, store, secret: SECRET }), true);
  assert.equal(store.sessions.size, 0);
});

test("endSession ignores a forged token and leaves the session alone", async () => {
  const store = fakeStore();
  const sid = await store.create("victim");
  const forged = jwt.sign({ userId: "attacker", sid }, "wrong-secret");
  assert.equal(await endSession({ token: forged, store, secret: SECRET }), false);
  assert.equal(store.sessions.size, 1);
});

test("endSession with no token or no sid does nothing", async () => {
  const store = fakeStore();
  assert.equal(await endSession({ token: undefined, store, secret: SECRET }), false);
  const noSid = jwt.sign({ userId: "user-1" }, SECRET);
  assert.equal(await endSession({ token: noSid, store, secret: SECRET }), false);
});
```

- [ ] **Step 2: Run it to verify it fails**

Run (from `backend/services/auth`): `node --test config/sessionToken.test.mjs`
Expected: FAIL — `Cannot find module ... sessionToken.js`.

- [ ] **Step 3: Implement the token helpers**

`backend/services/auth/config/sessionToken.js`:

```javascript
import jwt from "jsonwebtoken";
import { SESSION_TTL_SECONDS } from "../../../shared/redis/sessions.js";

// Sign-in: record the session first, then sign a token that names it.
// If the store fails, this throws and no token exists — a user is never
// signed in without a session record (spec §4.1).
export async function issueSessionToken({ user, store, secret }) {
  const userId = user._id.toString();
  const sid = await store.create(userId);
  return jwt.sign(
    { userId, name: user.name, email: user.email, avatar: user.avatar, sid },
    secret,
    { expiresIn: SESSION_TTL_SECONDS }
  );
}

// Logout: the signature must be genuine (otherwise a forged token could end
// someone else's session), but an expired token may still end its session.
export async function endSession({ token, store, secret }) {
  if (!token) return false;
  let payload;
  try {
    payload = jwt.verify(token, secret, { ignoreExpiration: true });
  } catch {
    return false;
  }
  if (!payload?.sid) return false;
  await store.remove(payload.sid);
  return true;
}
```

- [ ] **Step 4: Run the test to verify it passes**

Run (from `backend/services/auth`): `node --test config/sessionToken.test.mjs`
Expected: 6 tests pass.

- [ ] **Step 5: Use the helpers in the controller**

In `backend/services/auth/controllers/authController.js`:

Replace the import line `import jwt from "jsonwebtoken";` with:

```javascript
import jwt from "jsonwebtoken";
import { getSessionStore } from "../../../shared/redis/sessions.js";
import { issueSessionToken, endSession } from "../config/sessionToken.js";
```

In `googleLogin`, replace the block from `// Create JWT session` through `res.cookie("sessionId", sessionJwt, sessionCookieOptions());` with:

```javascript
    // Revocable session: the record lives in Redis and the token names it.
    let sessionJwt;
    try {
      const store = await getSessionStore();
      sessionJwt = await issueSessionToken({ user, store, secret: process.env.JWT_SECRET });
    } catch (err) {
      console.error("googleLogin session error:", err.message);
      return res.status(503).json({ message: "Session store unavailable" });
    }

    res.cookie("sessionId", sessionJwt, sessionCookieOptions());
```

Replace the whole `logout` export with:

```javascript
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
```

Remove the now-unused `SESSION_TTL` from the `../config/cookies.js` import if nothing else uses it (`git grep -n SESSION_TTL backend/services/auth` to check).

- [ ] **Step 6: Add the test script and check the controller parses**

In `backend/services/auth/package.json` add to `"scripts"`: `"test": "node --test"`.

Run (from `backend/services/auth`): `npm test` → 6 pass. Then `node --check controllers/authController.js` → no output.

- [ ] **Step 7: Commit**

```powershell
git add backend/services/auth/config/sessionToken.js backend/services/auth/config/sessionToken.test.mjs backend/services/auth/controllers/authController.js backend/services/auth/package.json
git commit -m "feat(auth): record a session at sign-in and end it at logout"
```

---

### Task 3: Gateway session check

**Files:**
- Create: `backend/gateway/middleware/requireSession.js`
- Test: `backend/gateway/middleware/requireSession.test.mjs`
- Delete: `backend/gateway/middleware/protect.js`
- Modify: `backend/gateway/index.js:56-81`
- Modify: `backend/gateway/package.json`, `backend/gateway/package-lock.json`, `backend/gateway/.env.example`

**Interfaces:**
- Consumes: `getSessionStore()` from Task 1 via `../shared/redis/sessions.js`.
- Produces: `PUBLIC_ROUTES` (Set of `"METHOD /path"`); `createRequireSession({ getStore, secret, publicRoutes? })` → Express middleware that sets `req.user = { userId }`.

- [ ] **Step 1: Add the dependency and the test script**

Run (from `backend/gateway`): `npm install jsonwebtoken@^9.0.3 --save --no-audit --no-fund`
In `backend/gateway/package.json` add to `"scripts"`: `"test": "node --test"`.

- [ ] **Step 2: Write the failing test**

`backend/gateway/middleware/requireSession.test.mjs`:

```javascript
import { test } from "node:test";
import assert from "node:assert/strict";
import jwt from "jsonwebtoken";
import { createRequireSession } from "./requireSession.js";

const SECRET = "test-secret";

function storeWith(sessions) {
  return { async get(sid) { return sessions[sid] || null; } };
}

function run(middleware, { method = "GET", path = "/chat/conversations", cookie } = {}) {
  return new Promise((resolve) => {
    const req = { method, path, cookies: cookie ? { sessionId: cookie } : {} };
    const res = {
      statusCode: 200,
      status(code) { this.statusCode = code; return this; },
      json(body) { resolve({ req, status: this.statusCode, body, nextCalled: false }); return this; },
    };
    middleware(req, res, () => resolve({ req, status: 200, body: null, nextCalled: true }));
  });
}

const make = (sessions = {}, getStore) =>
  createRequireSession({ getStore: getStore || (async () => storeWith(sessions)), secret: SECRET });
const tokenFor = (claims, secret = SECRET) => jwt.sign(claims, secret, { expiresIn: 60 });

test("public routes pass without a cookie", async () => {
  const mw = make();
  for (const [method, path] of [["GET", "/api"], ["POST", "/auth/google"], ["POST", "/auth/logout"], ["GET", "/cookbook/api"]]) {
    assert.equal((await run(mw, { method, path })).nextCalled, true, `${method} ${path}`);
  }
});

test("look-alikes of public routes are not public", async () => {
  const mw = make();
  for (const [method, path] of [["POST", "/auth/googlex"], ["GET", "/auth/google"], ["GET", "/api/"], ["GET", "/cookbook/models"]]) {
    assert.equal((await run(mw, { method, path })).status, 401, `${method} ${path}`);
  }
});

test("OPTIONS always passes", async () => {
  assert.equal((await run(make(), { method: "OPTIONS", path: "/cookbook/models" })).nextCalled, true);
});

test("missing cookie, bad signature, expired token, missing sid are 401", async () => {
  const mw = make({ s1: { userId: "u1" } });
  assert.equal((await run(mw)).status, 401);
  assert.equal((await run(mw, { cookie: tokenFor({ userId: "u1", sid: "s1" }, "wrong") })).status, 401);
  const expired = jwt.sign({ userId: "u1", sid: "s1", exp: Math.floor(Date.now() / 1000) - 10 }, SECRET);
  assert.equal((await run(mw, { cookie: expired })).status, 401);
  assert.equal((await run(mw, { cookie: tokenFor({ userId: "u1" }) })).status, 401);
});

test("a session that is gone, or belongs to someone else, is 401", async () => {
  const mw = make({ s1: { userId: "someone-else" } });
  assert.equal((await run(mw, { cookie: tokenFor({ userId: "u1", sid: "missing" }) })).status, 401);
  assert.equal((await run(mw, { cookie: tokenFor({ userId: "u1", sid: "s1" }) })).status, 401);
});

test("a valid session passes and sets req.user", async () => {
  const result = await run(make({ s1: { userId: "u1" } }), { cookie: tokenFor({ userId: "u1", sid: "s1" }) });
  assert.equal(result.nextCalled, true);
  assert.deepEqual(result.req.user, { userId: "u1" });
});

test("a store failure is 503, never a pass", async () => {
  const mw = make({}, async () => ({ async get() { throw new Error("redis down"); } }));
  const result = await run(mw, { cookie: tokenFor({ userId: "u1", sid: "s1" }) });
  assert.equal(result.status, 503);
  assert.deepEqual(result.body, { message: "Session store unavailable" });
});

test("the 401 body is exactly Not authenticated", async () => {
  assert.deepEqual((await run(make())).body, { message: "Not authenticated" });
});

test("creating the middleware without a secret throws", () => {
  assert.throws(() => createRequireSession({ getStore: async () => storeWith({}), secret: "" }), /JWT_SECRET/);
});
```

- [ ] **Step 3: Run it to verify it fails**

Run (from `backend/gateway`): `npm test`
Expected: FAIL — `Cannot find module ... requireSession.js`.

- [ ] **Step 4: Implement the middleware**

`backend/gateway/middleware/requireSession.js`:

```javascript
import jwt from "jsonwebtoken";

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

const NOT_AUTHENTICATED = { message: "Not authenticated" };

export function createRequireSession({ getStore, secret, publicRoutes = PUBLIC_ROUTES }) {
  if (!secret) throw new Error("JWT_SECRET is not set for the gateway");

  return async function requireSession(req, res, next) {
    // CORS answers pre-flight before this runs; this is a second guard.
    if (req.method === "OPTIONS") return next();
    if (publicRoutes.has(`${req.method} ${req.path}`)) return next();

    const token = req.cookies?.sessionId;
    if (!token) return res.status(401).json(NOT_AUTHENTICATED);

    let payload;
    try {
      payload = jwt.verify(token, secret);
    } catch {
      return res.status(401).json(NOT_AUTHENTICATED);
    }
    if (!payload?.sid || !payload?.userId) return res.status(401).json(NOT_AUTHENTICATED);

    let record;
    try {
      const store = await getStore();
      record = await store.get(payload.sid);
    } catch (error) {
      console.error("[gateway] session store error:", error.message);
      return res.status(503).json({ message: "Session store unavailable" });
    }
    if (!record || String(record.userId) !== String(payload.userId)) {
      return res.status(401).json(NOT_AUTHENTICATED);
    }

    req.user = { userId: String(payload.userId) };
    return next();
  };
}
```

- [ ] **Step 5: Run the test to verify it passes**

Run (from `backend/gateway`): `npm test`
Expected: 9 tests pass.

- [ ] **Step 6: Wire it into the gateway and forward the identity**

In `backend/gateway/index.js`, add after the existing imports:

```javascript
import { createRequireSession } from "./middleware/requireSession.js";
import { getSessionStore } from "../shared/redis/sessions.js";
```

Replace `app.use(cookieParser());` with:

```javascript
app.use(cookieParser());

// Order is load-bearing: CORS ran above, so a 401 still carries
// Access-Control-Allow-Origin and the browser can read it.
app.use(createRequireSession({ getStore: getSessionStore, secret: process.env.JWT_SECRET }));
```

Replace the `sanitize` function with:

```javascript
const sanitize = (proxyReqOpts, srcReq) => {
  if (proxyReqOpts?.headers) {
    for (const name of INTERNAL_HEADERS) delete proxyReqOpts.headers[name];
    // Identity comes only from the verified session (spec §3).
    if (srcReq?.user?.userId) proxyReqOpts.headers["x-user-id"] = srcReq.user.userId;
  }
  return proxyReqOpts;
};
```

Delete the unused predecessor: `git rm backend/gateway/middleware/protect.js`.

In `backend/gateway/.env.example` add:

```
# Must equal JWT_SECRET in backend/services/auth/.env — the gateway verifies the session token.
JWT_SECRET=your_jwt_secret
```

- [ ] **Step 7: Give the running gateway its secret**

Copy the value without printing it:

```powershell
$line = Get-Content backend/services/auth/.env | Where-Object { $_ -like "JWT_SECRET=*" } | Select-Object -First 1
if (-not (Select-String -Path backend/gateway/.env -Pattern "^JWT_SECRET=" -Quiet)) { Add-Content backend/gateway/.env "`n$line" }
"gateway JWT_SECRET set: " + [bool](Select-String -Path backend/gateway/.env -Pattern "^JWT_SECRET=.+" -Quiet)
```

Expected: `gateway JWT_SECRET set: True`. (`.env` is gitignored.)

- [ ] **Step 8: Check and commit**

Run (from `backend/gateway`): `node --check index.js` → no output; `npm test` → 9 pass.

```powershell
git add backend/gateway/middleware/requireSession.js backend/gateway/middleware/requireSession.test.mjs backend/gateway/index.js backend/gateway/package.json backend/gateway/package-lock.json backend/gateway/.env.example
git commit -m "feat(gateway): require a revocable session on every non-public route"
```

---

### Task 4: Services trust only the gateway's identity

**Files:**
- Modify: `backend/services/chat/controllers/chatController.js:1-17`
- Modify: `backend/services/chat/controllers/buildSessionController.js:1-16`
- Modify: `backend/services/agent/controllers/agentController.js:1-17`
- Modify: `backend/services/agent/routes/agent.js:10-18`

**Interfaces:**
- Consumes: the gateway now sets `x-user-id` (Task 3).
- Produces: each service's existing helper (`getUserFromSession` / `getUser`) keeps its name and returns `{ userId }` or `null`, from the header only.

- [ ] **Step 1: Replace the helper in both chat controllers**

In `chatController.js` and `buildSessionController.js`, delete `import jwt from "jsonwebtoken";` and replace the whole `getUserFromSession` function (and the comment above it) with:

```javascript
// Identity comes only from the gateway, which verifies the session and sets
// x-user-id (spec §3). This service is reachable only on the Docker network.
async function getUserFromSession(req) {
  const userId = req.headers["x-user-id"];
  return userId ? { userId: String(userId) } : null;
}
```

- [ ] **Step 2: Replace the helper in the agent controller and routes**

In `agentController.js`, delete `import jwt from "jsonwebtoken";` and replace `getUser` with:

```javascript
// Identity comes only from the gateway, which verifies the session and sets
// x-user-id (spec §3). This service is reachable only on the Docker network.
async function getUser(req) {
  const userId = req.headers["x-user-id"];
  return userId ? { userId: String(userId) } : null;
}
```

In `routes/agent.js`, delete `import jwt from "jsonwebtoken";` and replace `getUser` with the same function.

- [ ] **Step 3: Check nothing still verifies the JWT in these services**

```powershell
git grep -n -E "jwt\.verify|jsonwebtoken|req\.cookies" -- backend/services/chat backend/services/agent
foreach ($f in "backend/services/chat/controllers/chatController.js","backend/services/chat/controllers/buildSessionController.js","backend/services/agent/controllers/agentController.js","backend/services/agent/routes/agent.js") { node --check $f; "$f ok" }
```

Expected: the grep prints nothing; each file prints `ok`. The behaviour is verified live in Task 10 (checks 1, 2, 7).

- [ ] **Step 4: Commit**

```powershell
git add backend/services/chat/controllers backend/services/agent/controllers/agentController.js backend/services/agent/routes/agent.js
git commit -m "refactor(services): take identity only from the gateway's x-user-id"
```

---

### Task 5: Per-user document store

**Files:**
- Modify: `backend/services/agent/vector/vectorStore.js`
- Test: `backend/services/agent/vector/vectorStore.test.mjs`
- Modify: `backend/services/agent/routes/agent.js` (four call sites)
- Modify: `backend/services/agent/agents/pdf-rag.agent.js:11`, `backend/services/agent/agents/search.agent.js:38`
- Modify: `backend/services/agent/package.json` (add `"test": "node --test"`)

**Interfaces:**
- Produces: `addDocuments(docs, userId)` (throws without `userId`); `similaritySearch(query, k, userId)` → string (empty without `userId`); `listDocs(userId)` → `{ count }`; test hook `__setVectorBackendForTest({ collection, embed } | null)`.

- [ ] **Step 1: Write the failing test**

`backend/services/agent/vector/vectorStore.test.mjs`:

```javascript
import { test, beforeEach } from "node:test";
import assert from "node:assert/strict";
import { addDocuments, similaritySearch, listDocs, __setVectorBackendForTest } from "./vectorStore.js";

let calls;
function fakeCollection() {
  return {
    async add(args) { calls.add.push(args); },
    async query(args) { calls.query.push(args); return { documents: [["doc-a", "doc-b"]] }; },
    async get(args) { calls.get.push(args); return { ids: ["x", "y", "z"] }; },
  };
}

beforeEach(() => {
  calls = { add: [], query: [], get: [] };
  __setVectorBackendForTest({ collection: fakeCollection(), embed: async (texts) => texts.map(() => [0.1, 0.2]) });
});

test("addDocuments refuses a missing owner", async () => {
  await assert.rejects(() => addDocuments([{ content: "hello" }], undefined), /userId/);
  assert.equal(calls.add.length, 0);
});

test("addDocuments writes the owner last, overriding client metadata", async () => {
  await addDocuments([{ content: "hello", metadata: { userId: "attacker", source: "x.pdf" } }], "owner-1");
  const meta = calls.add[0].metadatas[0];
  assert.equal(meta.userId, "owner-1");
  assert.equal(meta.source, "x.pdf");
});

test("addDocuments gives every chunk a unique UUID id", async () => {
  await addDocuments([{ content: "a" }, { content: "b" }], "owner-1");
  const ids = calls.add[0].ids;
  assert.equal(new Set(ids).size, 2);
  for (const id of ids) assert.match(id, /^[0-9a-f-]{36}$/);
});

test("similaritySearch filters by the owner", async () => {
  const text = await similaritySearch("question", 4, "owner-1");
  assert.deepEqual(calls.query[0].where, { userId: "owner-1" });
  assert.equal(calls.query[0].nResults, 4);
  assert.equal(text, "doc-a\n---\ndoc-b");
});

test("similaritySearch without an owner returns nothing and never queries", async () => {
  assert.equal(await similaritySearch("question", 3, undefined), "");
  assert.equal(calls.query.length, 0);
});

test("listDocs counts only the owner's documents", async () => {
  assert.deepEqual(await listDocs("owner-1"), { count: 3 });
  assert.deepEqual(calls.get[0].where, { userId: "owner-1" });
  assert.deepEqual(await listDocs(undefined), { count: 0 });
});
```

- [ ] **Step 2: Run it to verify it fails**

Run (from `backend/services/agent`): `node --test vector/vectorStore.test.mjs`
Expected: FAIL — `__setVectorBackendForTest` is not exported.

- [ ] **Step 3: Implement**

In `backend/services/agent/vector/vectorStore.js`:

Add after the existing imports:

```javascript
import { randomUUID } from "node:crypto";

// Test seam: lets the unit tests replace the Chroma collection and the
// embedder without a network. Never set in production code.
let testBackend = null;
export function __setVectorBackendForTest(backend) {
  testBackend = backend;
}
```

At the top of `getCollection()`, add as the first line: `if (testBackend) return testBackend.collection;`

In `getCollection()`, delete the whole seeding block — from `const count = await collection.count();` through the closing `}` of `if (count === 0) { … }` — so the function ends with `return collection;`.

Replace `addDocuments`, `similaritySearch` and `listDocs` with:

```javascript
export async function addDocuments(newDocs, userId) {
  if (!userId) throw new Error("addDocuments needs the owner's userId");
  const col = await getCollection();
  const ids = newDocs.map(() => randomUUID());
  const docs = newDocs.map((d) => d.content || d.pageContent);
  const embeddings = await (testBackend?.embed || embed)(docs);
  // The owner is written LAST, so client-supplied metadata can never set it.
  const metadatas = newDocs.map((d) => ({ source: "ingest", ...(d.metadata || {}), userId: String(userId) }));
  await col.add({ ids, documents: docs, embeddings, metadatas });
  console.log(`[vector] Chroma added ${newDocs.length} docs`);
}

export async function similaritySearch(query, k = 3, userId) {
  if (!userId) {
    console.warn("[vector] search without a userId — returning nothing");
    return "";
  }
  const col = await getCollection();
  const results = await col.query({ queryTexts: [query], nResults: k, where: { userId: String(userId) } });
  const docs = results.documents?.[0] || [];
  return docs.length > 0 ? docs.join("\n---\n") : "";
}

export async function listDocs(userId) {
  if (!userId) return { count: 0 };
  try {
    const col = await getCollection();
    const result = await col.get({ where: { userId: String(userId) }, include: ["metadatas"] });
    return { count: result.ids.length };
  } catch (e) {
    console.warn("[vector] listDocs unavailable:", e.message);
    return { count: 0, error: e.message };
  }
}
```

- [ ] **Step 4: Run the test to verify it passes**

Run (from `backend/services/agent`): `node --test vector/vectorStore.test.mjs`
Expected: 6 tests pass. Add `"test": "node --test"` to `backend/services/agent/package.json` scripts; `npm test` → 6 pass.

- [ ] **Step 5: Pass the owner at every call site**

In `backend/services/agent/routes/agent.js`:
- upload: `if (docs.length) await addDocuments(docs);` → `if (docs.length) await addDocuments(docs, user.userId);`
- ingest: `await addDocuments(docs);` → `await addDocuments(docs, user.userId);` and `const info = await listDocs();` → `const info = await listDocs(user.userId);`
- docs: `res.json(await listDocs());` → `res.json(await listDocs(user.userId));`
- search: `similaritySearch(query, k || 3)` → `similaritySearch(query, k || 3, user.userId)`

In `agents/pdf-rag.agent.js`: `similaritySearch(prompt, 4)` → `similaritySearch(prompt, 4, state.userId)`.
In `agents/search.agent.js`: `similaritySearch(prompt, 2)` → `similaritySearch(prompt, 2, state.userId)`.

Check every caller passes an owner:

```powershell
git grep -n -F -e "addDocuments(" -e "similaritySearch(" -e "listDocs(" -- backend/services/agent ':!*.test.mjs'
```

Expected: every call (not the `export async function` lines) has a third or second argument naming the user.

- [ ] **Step 6: Commit**

```powershell
git add backend/services/agent/vector backend/services/agent/routes/agent.js backend/services/agent/agents/pdf-rag.agent.js backend/services/agent/agents/search.agent.js backend/services/agent/package.json
git commit -m "feat(agent): tag documents with their owner and filter every search by owner"
```

---

### Task 6: Owner migration for existing documents

**Files:**
- Create: `backend/services/agent/scripts/migrate-vector-owner.mjs`
- Modify: `.gitignore` (add `backend/services/agent/backups/`)

**Interfaces:**
- Usage: `node scripts/migrate-vector-owner.mjs --owner <userId> [--apply] [--chroma http://127.0.0.1:8100]`, run from `backend/services/agent`.

- [ ] **Step 1: Write the script**

`backend/services/agent/scripts/migrate-vector-owner.mjs`:

```javascript
// One-time migration (spec §4.3): give every document without an owner to
// the account named by --owner. Dry run by default; --apply writes.
// Always writes a full backup first, and refuses --apply without it.
import { ChromaClient } from "chromadb";
import { mkdirSync, writeFileSync, statSync } from "node:fs";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const args = process.argv.slice(2);
const valueOf = (flag, fallback) => {
  const i = args.indexOf(flag);
  return i >= 0 && args[i + 1] ? args[i + 1] : fallback;
};
const owner = valueOf("--owner", "");
const apply = args.includes("--apply");
const chromaUrl = valueOf("--chroma", "http://127.0.0.1:8100");
if (!/^[0-9a-f]{24}$/.test(owner)) {
  console.error("Usage: --owner <24-character MongoDB user id> [--apply]");
  process.exit(2);
}

const here = dirname(fileURLToPath(import.meta.url));
const backupDir = resolve(here, "..", "backups");
const client = new ChromaClient({ path: chromaUrl });
const collection = await client.getCollection({
  name: "cortex_docs",
  embeddingFunction: { generate: async () => { throw new Error("embeddings are not needed for this migration"); } },
});

// Read everything, in pages, with documents, metadata and embeddings.
const records = [];
for (let offset = 0; ; offset += 500) {
  const page = await collection.get({ limit: 500, offset, include: ["documents", "metadatas", "embeddings"] });
  page.ids.forEach((id, i) => {
    records.push({
      id,
      document: page.documents?.[i] ?? null,
      metadata: page.metadatas?.[i] ?? {},
      embedding: page.embeddings?.[i] ? Array.from(page.embeddings[i]) : null,
    });
  });
  if (page.ids.length < 500) break;
}

mkdirSync(backupDir, { recursive: true });
const backupFile = resolve(backupDir, `cortex_docs-${new Date().toISOString().replace(/[:.]/g, "-")}.json`);
writeFileSync(backupFile, JSON.stringify(records));
const backupBytes = statSync(backupFile).size;

const unowned = records.filter((r) => !r.metadata?.userId);
console.log(`records: ${records.length}  already owned: ${records.length - unowned.length}  unowned: ${unowned.length}`);
console.log(`backup: ${backupFile} (${backupBytes} bytes)`);

if (!apply) {
  console.log("dry run — nothing changed. Re-run with --apply to assign the unowned records.");
  process.exit(0);
}
if (backupBytes === 0) {
  console.error("backup is empty — refusing to apply");
  process.exit(1);
}

// Write the WHOLE metadata with userId added, so the result does not depend
// on whether Chroma merges or replaces metadata on update.
for (let i = 0; i < unowned.length; i += 100) {
  const batch = unowned.slice(i, i + 100);
  await collection.update({
    ids: batch.map((r) => r.id),
    metadatas: batch.map((r) => ({ ...(r.metadata || {}), userId: owner })),
  });
}
console.log(`assigned ${unowned.length} records to ${owner}`);
```

- [ ] **Step 2: Ignore the backups folder**

Append to `.gitignore`:

```
# Chroma backups written by the owner migration (contain document text)
backend/services/agent/backups/
```

- [ ] **Step 3: Dry-run against the live store (read-only)**

Run (from `backend/services/agent`): `node scripts/migrate-vector-owner.mjs --owner 6a909b8f7438323b11ae7603`
Expected: a `records: N  already owned: 0  unowned: N` line, a backup path with a non-zero size, and `dry run — nothing changed`. Do **not** use `--apply` yet — that happens in Task 10, after deployment.

- [ ] **Step 4: Commit**

```powershell
git add backend/services/agent/scripts/migrate-vector-owner.mjs .gitignore
git commit -m "feat(agent): add a backed-up, dry-run-first document owner migration"
```

---

### Task 7: Cookbook download cap

**Files:**
- Modify: `backend/services/cookbook/app.py:425-444`
- Test: `backend/services/cookbook/test_download_cap.py`

- [ ] **Step 1: Write the failing test**

`backend/services/cookbook/test_download_cap.py`:

```python
"""Concurrent download cap (spec §4.4).

Runs inside the cookbook container, where FastAPI and httpx are installed:
    docker compose exec cookbook python test_download_cap.py
"""
import app as cookbook
from fastapi.testclient import TestClient

# Never start a real download thread from this test.
cookbook._run_download = lambda *args, **kwargs: None
client = TestClient(cookbook.app)
MESSAGE = "Two downloads are already running. Wait for one to finish, then try again."


def job(job_id, kind="download", status="downloading"):
    return {"job_id": job_id, "repo_id": "org/model", "status": status, "kind": kind}


def check(name, ok, detail=""):
    print(("PASS  " if ok else "FAIL  ") + name + (f" - {detail}" if detail else ""))
    return ok


with cookbook._jobs_lock:
    cookbook._jobs.clear()
    cookbook._jobs["dl-1"] = job("dl-1")
    cookbook._jobs["dl-2"] = job("dl-2", status="queued")
    cookbook._jobs["sv-1"] = job("sv-1", kind="serve", status="uploading")
    cookbook._jobs["dl-old"] = job("dl-old", status="done")

results = []
r = client.post("/download", json={"repo_id": "org/model"})
results.append(check("a third running download is refused", r.status_code == 429, f"HTTP {r.status_code}"))
results.append(check("the refusal explains itself", r.json().get("detail") == MESSAGE, r.text[:160]))

with cookbook._jobs_lock:
    cookbook._jobs["dl-2"]["status"] = "error"
r = client.post("/download", json={"repo_id": "org/model"})
results.append(check("a download starts once a slot is free", r.status_code == 200, f"HTTP {r.status_code}"))
results.append(check("serve and finished jobs do not count", sum(1 for j in cookbook._jobs.values() if j["kind"] == "download" and j["status"] not in ("done", "error", "cancelled")) == 2))

raise SystemExit(0 if all(results) else 1)
```

- [ ] **Step 2: Run it to verify it fails**

Run: `docker compose build cookbook` then `docker compose run --rm --no-deps cookbook python test_download_cap.py`
Expected: FAIL on the first two checks (HTTP 200 instead of 429).

- [ ] **Step 3: Implement**

In `backend/services/cookbook/app.py`, add below `class DownloadRequest`:

```python
MAX_CONCURRENT_DOWNLOADS = 2
_TERMINAL_STATUSES = ("done", "error", "cancelled")
```

In `start_download`, replace the `with _jobs_lock:` block with:

```python
    with _jobs_lock:
        running = sum(
            1 for j in _jobs.values()
            if j.get("kind") == "download" and j.get("status") not in _TERMINAL_STATUSES
        )
        if running >= MAX_CONCURRENT_DOWNLOADS:
            raise HTTPException(429, "Two downloads are already running. Wait for one to finish, then try again.")
        _jobs[job_id] = {"job_id": job_id, "repo_id": req.repo_id, "status": "queued", "kind": "download",
                         "bytes_done": 0, "bytes_total": 0, "speed_bps": 0, "eta_s": None,
                         "started_at": time.time()}
```

The count and the insert happen under the same lock, so two simultaneous requests cannot both take the last slot.

- [ ] **Step 4: Run the test to verify it passes**

Run: `docker compose build cookbook` then `docker compose run --rm --no-deps cookbook python test_download_cap.py`
Expected: 4 PASS lines, exit 0.

- [ ] **Step 5: Commit**

```powershell
git add backend/services/cookbook/app.py backend/services/cookbook/test_download_cap.py
git commit -m "feat(cookbook): allow at most two concurrent downloads"
```

---

### Task 8: Lock down Redis and ChromaDB

**Files:**
- Modify: `docker-compose.yml` (redis, chromadb, and every `REDIS_URL`)
- Modify (gitignored, local only): root `.env`

- [ ] **Step 1: Edit the compose file**

`redis` service — replace its `ports:` block and add a command:

```yaml
  redis:
    image: redis:7-alpine
    # Loopback only: Redis holds sessions, memory and rate limits (spec §4.5).
    command: ["redis-server", "--requirepass", "${REDIS_PASSWORD:?Set REDIS_PASSWORD in the root .env}"]
    ports:
      - "127.0.0.1:6379:6379"
```

`chromadb` service — replace `- "8100:8000"` with `- "127.0.0.1:8100:8000"`.

Replace every `- REDIS_URL=redis://redis:6379` (gateway, auth, chat, agent) with:

```yaml
      - REDIS_URL=redis://:${REDIS_PASSWORD:?Set REDIS_PASSWORD in the root .env}@redis:6379
```

- [ ] **Step 2: Generate the password into the root `.env` without printing it**

```powershell
if (-not (Select-String -Path .env -Pattern "^REDIS_PASSWORD=" -Quiet)) {
  $bytes = New-Object byte[] 16
  [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($bytes)
  $pw = -join ($bytes | ForEach-Object { $_.ToString("x2") })
  Add-Content .env "`n# Redis password for the compose stack (spec §4.5). 32 hex chars, URL-safe.`nREDIS_PASSWORD=$pw"
}
"REDIS_PASSWORD set: " + [bool](Select-String -Path .env -Pattern "^REDIS_PASSWORD=[0-9a-f]{32}$" -Quiet)
```

Expected: `REDIS_PASSWORD set: True`.

- [ ] **Step 3: Verify the compose file**

```powershell
docker compose config --quiet
"valid with password: $($LASTEXITCODE -eq 0)"

$empty = New-TemporaryFile
docker compose --env-file $empty.FullName config --quiet 2>&1 | Select-String "REDIS_PASSWORD" | Select-Object -First 1
Remove-Item $empty

$cfg = docker compose config --format json | ConvertFrom-Json
foreach ($s in "redis", "chromadb") {
  "{0}: {1}" -f $s, (($cfg.services.$s.ports | ForEach-Object { "$($_.host_ip):$($_.published)->$($_.target)" }) -join ", ")
}
```

Expected: `valid with password: True`; then an error line containing `Set REDIS_PASSWORD in the root .env`; then `redis: 127.0.0.1:6379->6379` and `chromadb: 127.0.0.1:8100->8000`.

- [ ] **Step 4: Commit**

```powershell
git add docker-compose.yml
git commit -m "feat(compose): bind Redis and ChromaDB to loopback and require a Redis password"
```

---

### Task 9: Frontend sign-out on 401, and real sessions for the test scripts

**Files:**
- Create: `frontend/src/sessionInterceptor.js`
- Modify: `frontend/src/main.jsx`
- Test: `frontend/scripts/session-interceptor.test.mjs`
- Create: `frontend/scripts/test-session.mjs`
- Modify: `frontend/scripts/smoke.mjs`, `frontend/scripts/capture-paper-figures.mjs`
- Modify: `frontend/package.json`

**Interfaces:**
- Produces: `installSessionInterceptor(api, onSignedOut)`; `createTestSession({ root, userId, name, email, ttlSeconds? })` → `Promise<{ token, sid, close() }>`; `readEnvValue(file, name)` → string; `redisCommands(password, commands)` → `Promise<string[]>` (one reply line per command).

- [ ] **Step 1: Write the failing interceptor test**

`frontend/scripts/session-interceptor.test.mjs`:

```javascript
import { test } from "node:test";
import assert from "node:assert/strict";
import { installSessionInterceptor } from "../src/sessionInterceptor.js";

function fakeApi() {
  const api = { interceptors: { response: { use(onOk, onError) { api.onError = onError; return 7; } } } };
  return api;
}
const errorFor = (status, url) => ({ response: { status }, config: { url } });

test("a 401 from a normal request signs the app out and still rejects", async () => {
  const api = fakeApi();
  let signedOut = 0;
  installSessionInterceptor(api, () => { signedOut += 1; });
  await assert.rejects(api.onError(errorFor(401, "/chat/conversations")));
  assert.equal(signedOut, 1);
});

test("the boot probe /auth/me does not trigger sign-out", async () => {
  const api = fakeApi();
  let signedOut = 0;
  installSessionInterceptor(api, () => { signedOut += 1; });
  await assert.rejects(api.onError(errorFor(401, "/auth/me")));
  assert.equal(signedOut, 0);
});

test("other errors, and network errors with no response, do not sign out", async () => {
  const api = fakeApi();
  let signedOut = 0;
  installSessionInterceptor(api, () => { signedOut += 1; });
  await assert.rejects(api.onError(errorFor(503, "/agent/run")));
  await assert.rejects(api.onError({ message: "Network Error", config: { url: "/chat/builds" } }));
  assert.equal(signedOut, 0);
});
```

Add to `frontend/package.json` scripts: `"test:session": "node --test scripts/session-interceptor.test.mjs"`.

- [ ] **Step 2: Run it to verify it fails**

Run (from `frontend`): `npm run test:session`
Expected: FAIL — `Cannot find module ... sessionInterceptor.js`.

- [ ] **Step 3: Implement and install the interceptor**

`frontend/src/sessionInterceptor.js`:

```javascript
// Signs the app out when the gateway says the session is gone — logged out
// elsewhere, expired, or Redis restarted. Without this the app stays on the
// workspace and every action fails with an error (spec §4.6). The boot probe
// is excluded: App.jsx handles its own failure.
export function installSessionInterceptor(api, onSignedOut) {
  return api.interceptors.response.use(
    (response) => response,
    (error) => {
      const status = error?.response?.status;
      const url = error?.config?.url || "";
      if (status === 401 && !url.startsWith("/auth/me")) onSignedOut();
      return Promise.reject(error);
    }
  );
}
```

In `frontend/src/main.jsx`, add after the existing imports (keep the existing `store` import):

```javascript
import api from "./axios";
import { installSessionInterceptor } from "./sessionInterceptor";
import { clearUserData } from "./slices/userSlice";

installSessionInterceptor(api, () => store.dispatch(clearUserData()));
```

If `main.jsx` already imports `api` or `clearUserData`, do not import them twice.

- [ ] **Step 4: Run the tests to verify they pass**

Run (from `frontend`): `npm run test:session` → 3 pass; `npm run test:gate` → 5/5; `npm run build` → builds.

- [ ] **Step 5: Add the test-session helper**

`frontend/scripts/test-session.mjs`:

```javascript
// Real, revocable sessions for test scripts (spec §4.7). Writes session:<sid>
// straight to Redis over the wire protocol, so the frontend gains no Redis
// dependency. LOCAL ONLY: reads secrets from the backend .env files.
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { createRequire } from "node:module";
import { randomUUID } from "node:crypto";
import net from "node:net";

export function readEnvValue(file, name) {
  const line = readFileSync(file, "utf8").split(/\r?\n/).find((l) => l.startsWith(`${name}=`));
  if (!line) throw new Error(`${name} not found in ${file}`);
  return line.slice(name.length + 1).trim();
}

function encode(args) {
  return `*${args.length}\r\n` + args.map((a) => {
    const s = String(a);
    return `$${Buffer.byteLength(s)}\r\n${s}\r\n`;
  }).join("");
}

// Sends AUTH plus the given commands and resolves with one reply line per
// command. Every command used here answers with a single line (+OK, :1, -ERR).
export function redisCommands(password, commands, { host = "127.0.0.1", port = 6379 } = {}) {
  const all = password ? [["AUTH", password], ...commands] : commands;
  return new Promise((resolvePromise, rejectPromise) => {
    const socket = net.createConnection({ host, port });
    let buffer = "";
    const replies = [];
    const timer = setTimeout(() => { socket.destroy(); rejectPromise(new Error("Redis did not answer within 5 s")); }, 5000);
    socket.on("connect", () => socket.write(all.map(encode).join("")));
    socket.on("data", (chunk) => {
      buffer += chunk.toString("utf8");
      let index;
      while ((index = buffer.indexOf("\r\n")) !== -1) {
        replies.push(buffer.slice(0, index));
        buffer = buffer.slice(index + 2);
      }
      if (replies.length >= all.length) {
        clearTimeout(timer);
        socket.end();
        resolvePromise(replies);
      }
    });
    socket.on("error", (error) => { clearTimeout(timer); rejectPromise(error); });
  });
}

export async function createTestSession({ root, userId, name, email, ttlSeconds = 3600 }) {
  const secret = readEnvValue(resolve(root, "backend", "services", "auth", ".env"), "JWT_SECRET");
  const password = readEnvValue(resolve(root, ".env"), "REDIS_PASSWORD");
  const require = createRequire(import.meta.url);
  const jwt = require(resolve(root, "backend", "services", "auth", "node_modules", "jsonwebtoken"));

  const sid = randomUUID();
  const key = `session:${sid}`;
  const record = JSON.stringify({ userId, createdAt: new Date().toISOString() });
  const replies = await redisCommands(password, [["SET", key, record, "EX", String(ttlSeconds)]]);
  const refused = replies.find((r) => r.startsWith("-"));
  if (refused) throw new Error(`Redis refused the test session: ${refused.slice(1)}`);

  const token = jwt.sign({ userId, name, email, avatar: "", sid }, secret, { expiresIn: ttlSeconds });
  return {
    token,
    sid,
    async close() {
      await redisCommands(password, [["DEL", key]]).catch(() => {});
    },
  };
}
```

- [ ] **Step 6: Use it in the smoke and figure scripts**

In `frontend/scripts/smoke.mjs`, replace the `/* ── session cookie ── */` section (the `secret()` function, the `jwt` require and the `jwt.sign(...)` call) with:

```javascript
/* ── session cookie: a real, revocable session (spec §4.7) ── */

const { createTestSession } = await import("./test-session.mjs");
const session = await createTestSession({
  root,
  userId: "smoke-test-user",
  name: "Smoke Test",
  email: "smoke@test.local",
});
const token = session.token;
```

Then, immediately before the final `process.exit(...)` of the browser-mode run, add `await session.close();`. Leave the `--electron` branch near the top untouched — it exits before this section runs. Remove the `jwt`/`readFileSync`/`createRequire` imports only if nothing else in the file still uses them.

In `frontend/scripts/capture-paper-figures.mjs`, replace the lines that read `JWT_SECRET` and call `jwt.sign(...)` (around lines 14–20) with:

```javascript
const { createTestSession } = await import("./test-session.mjs");
const session = await createTestSession({
  root,
  userId: "paper-figure-user",
  name: "Nexus AI Demo",
  email: "demo@nexus.local",
});
const token = session.token;
```

and add `await session.close();` at the end of its existing `finally` block.

- [ ] **Step 7: Check and commit**

Run (from `frontend`): `node --check scripts/smoke.mjs; node --check scripts/capture-paper-figures.mjs; node --check scripts/test-session.mjs` → no output; `npm run test:session` → 3 pass.

```powershell
git add frontend/src/sessionInterceptor.js frontend/src/main.jsx frontend/scripts/session-interceptor.test.mjs frontend/scripts/test-session.mjs frontend/scripts/smoke.mjs frontend/scripts/capture-paper-figures.mjs frontend/package.json
git commit -m "feat(frontend): sign out on 401 and give test scripts real sessions"
```

---

### Task 10: Deploy, migrate, and verify live

**Files:**
- Create: `frontend/scripts/verify-access-control.mjs`
- Modify: `frontend/package.json` (add `"verify:access": "node scripts/verify-access-control.mjs"`)

- [ ] **Step 1: Write the live check script**

`frontend/scripts/verify-access-control.mjs`:

```javascript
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
```

Add to `frontend/package.json` scripts: `"verify:access": "node scripts/verify-access-control.mjs"`.

- [ ] **Step 2: Rebuild and restart the stack**

Run in the main checkout: `docker compose up -d --build`
Then: `docker compose ps --format "{{.Name}} {{.Status}} {{.Ports}}"`
Expected: 7 containers up; redis shows `127.0.0.1:6379->6379/tcp`; chromadb `127.0.0.1:8100->8000/tcp`.
Check the gateway log has no `JWT_SECRET is not set`: `docker logs 1cortexai-gateway-1 2>&1 | Select-Object -Last 15`.

- [ ] **Step 3: Migrate the existing documents**

Run (from `backend/services/agent`):

```powershell
node scripts/migrate-vector-owner.mjs --owner 6a909b8f7438323b11ae7603 --apply
node scripts/migrate-vector-owner.mjs --owner 6a909b8f7438323b11ae7603
```

Expected: the first assigns N records; the second (dry run) reports `unowned: 0`. Both print a non-empty backup path.

- [ ] **Step 4: Run the live checks**

Run (from `frontend`): `npm run verify:access`
Expected: every line PASS, ending `N/N checks passed`.

Run: `docker compose exec cookbook python test_download_cap.py` → 4 PASS.

- [ ] **Step 5: Make sure the smoke tests run this branch's code**

A Vite dev server started from the old worktree `D:\AisOS\nexus-desktop` may still hold port 5173 and would serve stale code. Check what owns the port:

```powershell
Get-NetTCPConnection -LocalPort 5173 -State Listen -ErrorAction SilentlyContinue | ForEach-Object { Get-CimInstance Win32_Process -Filter "ProcessId = $($_.OwningProcess)" | Select-Object ProcessId, CommandLine }
```

If its command line is not under `...\1.cortexAI\frontend`, stop that process (`Stop-Process -Id <ProcessId>`), then start `npm run dev` from the main checkout's `frontend/` in a separate terminal. Build the frontend (`npm run build` in `frontend/`, the Electron app serves `frontend/dist`) and install the desktop package (`npm install` in `desktop/`, it is not installed in the main checkout yet).

- [ ] **Step 6: Run the regression suites**

```powershell
cd backend/gateway; npm test; cd ../services/auth; npm test; cd ../agent; npm test; cd ../../shared/redis; node --test sessions.test.mjs
cd ../../../desktop; npm test
cd ../frontend; npm run test:gate; npm run test:session; npm run smoke; npm run smoke:electron
```

Expected: all unit suites green; `npm run smoke` 8/8; `npm run smoke:electron` 14/14.

- [ ] **Step 7: Manual check, recorded not assumed**

In the browser app: sign in with Google, open a chat, sign out, sign back in. Expected: sign-in works, and after signing out the app shows the sign-in screen.

- [ ] **Step 8: Commit**

```powershell
git add frontend/scripts/verify-access-control.mjs frontend/package.json
git commit -m "test: add live access-control checks"
```

---

### Task 11: Documentation, paper, and deck

**Files:**
- Modify: `SETUP.md`, `DEPLOY.md`
- Modify: `paper/paper.tex`, `paper/paper.md`
- Modify: `paper/update_deck_v12.py`, regenerated `paper/Nexus_AI_Second_Review_v1.2.pptx`

- [ ] **Step 1: SETUP.md**

In the `## Run the full stack` → `### Docker (recommended)` section, after the paragraph about port 8005, add:

```markdown
Two secrets are required before `docker compose up`:

- `REDIS_PASSWORD` in the root `.env` — 32 hex characters. The stack refuses to
  start without it. Generate one in PowerShell:
  `$b = New-Object byte[] 16; [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($b); -join ($b | ForEach-Object { $_.ToString("x2") })`
- `JWT_SECRET` in `backend/gateway/.env` — the same value as in
  `backend/services/auth/.env`. The gateway checks every request's session.

Redis (6379) and ChromaDB (8100) listen on `127.0.0.1` only. Every route except
`/api`, `/auth/google`, `/auth/logout` and each service's `/api` needs a signed-in
session — including the Cookbook and `/agent/ledger`.
```

In `### Native services (alternative)`, add: `Native runs need REDIS_URL set for the gateway and the auth service (they are separate processes and share sessions through Redis).`

In `## Token ledger`, change `` `GET http://localhost:8005/agent/ledger` `` to `` `GET http://localhost:8005/agent/ledger` (signed in) ``.

- [ ] **Step 2: DEPLOY.md**

In `## Known limits`, add a bullet:

```markdown
- **Sessions live in Redis.** Restarting Redis or deleting its volume signs
  everyone out. Redis and ChromaDB are loopback-only; a tunnel exposes only
  the gateway.
```

- [ ] **Step 3: Paper — find the exact strings first**

```powershell
foreach ($s in "S2 & Application ports published", "S3 & Model manager unauthenticated", "S4 & Vector collection global", "S5 & Token valid until expiry", "isolate the vector collection", "Redis and ChromaDB remain host-published") { "{0,-45} tex:{1} md:{2}" -f $s, [bool](Select-String -Path paper/paper.tex -Pattern $s -SimpleMatch -Quiet), [bool](Select-String -Path paper/paper.md -Pattern ($s -replace " & ", " | ") -SimpleMatch -Quiet) }
```

If any `tex` value is False, stop and report the missing string instead of guessing.

- [ ] **Step 4: Paper — apply the updates to `paper.tex`**

Replace these four table rows:

```latex
S2 & Application ports published & Verified remediated & Services internal-only; Redis and ChromaDB loopback-only, Redis password required \\
S3 & Model manager unauthenticated & Verified remediated & Gateway requires a session; at most two concurrent downloads \\
S4 & Vector collection global & Verified remediated & Every write tagged with its owner; every query filtered by owner \\
S5 & Token valid until expiry & Verified remediated & Session record in Redis; logout deletes it and the old cookie is refused \\
```

Replace the sentence beginning `Redis and ChromaDB remain host-published for local operations` (to the end of that paragraph) with: `Redis and ChromaDB are published on the loopback interface only, and Redis requires a password.`

At the end of the Identity Boundary subsection's last paragraph, add: `Since then the gateway also verifies a revocable session on every non-public request: sign-in records a session in Redis, the token names it, and logout deletes it, so a replayed cookie is refused at once.`

In the abstract, replace `validates ingress-header stripping, internal-only application services, and isolated generated-page previews` with `validates ingress-header stripping, a gateway-enforced revocable session, per-user document isolation, loopback-only data stores, and isolated generated-page previews`.

In contribution C5, replace `including three verified boundary remediations and four remaining work items` with `including six verified remediations and one remaining work item, route-level input validation`.

Replace the Limitations bullet `\item \textbf{Security debt remains.} …` with `\item \textbf{Security debt remains.} Route-level input validation (S6) is open; the other six findings are verified locally.`

In the Conclusion, replace `isolate the vector collection, close or authenticate Redis, add model-manager access control and route validation, and either stop` with `validate every route's input, and either stop`.

- [ ] **Step 5: Paper — mirror the same changes in `paper.md`**

Apply the equivalent edits: the same four rows in the markdown table (columns separated by ` | `), the same Deployment Exposure sentence, Identity Boundary sentence, abstract phrase, Limitations bullet and Conclusion phrase.

`paper.md`'s C5 line is older than the `.tex` one and does not contain the phrase replaced in Step 4. Replace the whole line instead:

```markdown
- **C5.** An analysed threat model with seven enumerated security findings, including six verified remediations and one remaining work item, route-level input validation (Section VII).
```

- [ ] **Step 6: Recompile**

```powershell
cd paper
$tex = 'C:\Users\mohan\AppData\Local\texlive\TinyTeX\bin\windows'
& "$tex\pdflatex.exe" -interaction=nonstopmode paper.tex *> $null; & "$tex\bibtex.exe" paper *> $null
& "$tex\pdflatex.exe" -interaction=nonstopmode paper.tex *> $null; & "$tex\pdflatex.exe" -interaction=nonstopmode paper.tex 2>&1 | Select-String "Output written"
"issues: " + (Select-String -Path paper.log -Pattern "Undefined references|Overfull|LaTeX Error" | Measure-Object).Count
git checkout -- paper.aux paper.bbl paper.blg paper.out 2>$null
```

Expected: 9 or 10 pages; `issues: 0`.

- [ ] **Step 7: Deck — every slide that still calls S3, S4 or S5 open**

`paper/update_deck_v12.py` has two tables. `INDEX_REPLACEMENTS[slide][i]` sets text node `i`. `REPLACEMENTS[slide]` maps a node's **original v1.1 text** to its new text. Edit both as follows: replace a value where the key already exists, add the key otherwise.

`INDEX_REPLACEMENTS[16]` (security register):

```python
        2: "Seven findings: S1–S5 and S7 fixed; S6 open.",
        18: "Fixed",
        19: "Redis loopback + password",
        23: "Fixed",
        24: "Session required; 2 downloads max",
        28: "Fixed",
        29: "Per-user filter on every query",
        33: "Fixed",
        34: "Logout deletes the session",
        49: "S1 header",
        51: "S2 ports",
        53: "S3 Cookbook",
        55: "S4 RAG",
        57: "S5 logout",
        59: "S6 next",
```

`INDEX_REPLACEMENTS[32]` (security findings):

```python
        2: "S1–S5 and S7 verified locally. S6 remains open.",
        10: "401",
        11: "curl :8005/cookbook/models",
        12: "no session → refused",
        14: "PER USER",
        16: "every query filtered by its owner",
        30: "GET :8005/cookbook/models → 401",
        32: "verified locally",
        34: "query filtered by userId",
        35: "per-user metadata filter",
        36: "verified locally",
        38: "logout deletes the session",
        39: "session record in Redis",
        40: "replay → 401 verified",
        45: "S1–S5 and S7 verified locally. S6 open.",
```

`INDEX_REPLACEMENTS[28]`: `23: "S1–S5 and S7 verified locally",`
`INDEX_REPLACEMENTS[33]`: `23: "S1–S5 and S7 remediations verified",` and `38: "security register S6",`

`REPLACEMENTS` — add these slides, keyed by the original v1.1 text:

```python
    9: {
        "A seven-day JWT in an httpOnly cookie. Chat and Agent verify it independently; no service trusts another service's database.":
            "A seven-day JWT naming a Redis session. The gateway verifies both on every request and forwards the user id; logout deletes the session.",
    },
    14: {
        "KNOWN CORRECTNESS DEFECT · S4": "FIXED · S4",
        "The Chroma collection is global, not per user. An empty collection also seeds three demo documents. Per-user namespacing is the fix.":
            "Every chunk carries its owner's user id and every query filters by it. The demo seed documents are gone.",
    },
    15: {
        "global — S4 defect": "per user — S4 fixed",
    },
```

and add or update these keys in the slides that already have an entry:

```python
    # REPLACEMENTS[20]
        "none — S5": "logout deletes the session",
    # REPLACEMENTS[25] — add this key
        "Global Chroma collection · PDF renderer stub · chat echo fallback · in-memory ledger · no test suite. Each has an owner and a next step.":
            "PDF renderer stub · chat echo fallback · in-memory ledger · route input validation (S6). Each has an owner and a next step.",
    # REPLACEMENTS[35]
        "S1–S3 open; no deploy": "S6 open; no deploy",
        "The fastest gain is a test suite and the S1–S3 fixes, not more features.": "The fastest gain is broader automated coverage and the S6 fix, not more features.",
    # REPLACEMENTS[36]
        "S2 / S3 close the edge": "DONE · S3 Cookbook auth",
        "Internal ports; Cookbook session gate + quota.": "Cookbook needs a session; 2 downloads max.",
        "gate: 401 on every public path": "gate: anonymous Cookbook → 401 verified",
        "Adding an agent before S1 is fixed adds attack surface.": "Adding an agent before S6 is fixed adds attack surface.",
    # REPLACEMENTS[38] — the footer value, plus the stale limitations row
        "Two of these are release blockers for any real user: S1 identity and the chat echo fallback. Both are in the 0–4 week horizon.":
            "Two release blockers remain for real users: the chat echo fallback and route input validation (S6). Both are in the 0–4 week horizon.",
        "Global Chroma + 3 seed docs": "Sessions live only in Redis",
        "Privacy": "Availability",
        "Cross-user document leakage": "A Redis restart signs everyone out",
        "Per-user namespace": "Redis persistence (AOF)",
```

Run (from `paper`): `python update_deck_v12.py`. Then confirm every new string landed, because a text key that does not match its slide exactly is silently skipped:

```powershell
python -c "from zipfile import ZipFile; from xml.etree import ElementTree as ET; import sys; sys.stdout.reconfigure(encoding='utf-8'); ns={'a':'http://schemas.openxmlformats.org/drawingml/2006/main'}; z=ZipFile('Nexus_AI_Second_Review_v1.2.pptx'); want={9:'gateway verifies both',14:'FIXED · S4',15:'per user — S4 fixed',16:'S1–S5 and S7 fixed',20:'logout deletes the session',25:'route input validation (S6)',28:'S1–S5 and S7 verified locally',32:'S6 remains open',33:'security register S6',35:'S6 open; no deploy',36:'DONE · S3 Cookbook auth',38:'Sessions live only in Redis'}; [print(s, 'OK' if any(w in (n.text or '') for n in ET.fromstring(z.read(f'ppt/slides/slide{s}.xml')).findall('.//a:t',ns)) else 'MISSING', w) for s,w in want.items()]"
```

Expected: 12 lines, all `OK`. Then render slides 9, 14, 15, 16, 25, 32, 36 and 38 to PNG with PowerPoint (as done for slide 18) and check that no text overflows its box; shorten any string that does.

- [ ] **Step 8: Commit**

```powershell
git add SETUP.md DEPLOY.md paper/paper.tex paper/paper.md paper/paper.pdf paper/update_deck_v12.py paper/Nexus_AI_Second_Review_v1.2.pptx
git commit -m "docs: record the access-control remediations (S2–S5)"
```

---

## After the plan (handoff, not a task)

When the branch is merged into `main`, rebuild `D:\NexusAI-Share` from `main`: the root `.env` now carries `REDIS_PASSWORD` and the gateway `.env` carries `JWT_SECRET`, and the new laptop needs both.
