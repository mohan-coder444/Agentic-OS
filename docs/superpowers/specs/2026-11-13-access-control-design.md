# Access Control and Private Data — Design Specification

**Date:** 2026-11-13
**Status:** Approved design (option 1), pending spec review
**Scope:** Sub-project 1 of the post-desktop roadmap. Closes security findings S3 (Cookbook open to anyone), S4 (shared document store) and S5 (logout does not end the session), and the residual part of S2 (Redis and ChromaDB reachable from the network, Redis without a password).

---

## 1. Goal and non-goals

### 1.1 Goal

- Every request that is not explicitly public must carry a valid, unrevoked session. The gateway is the single place that checks this.
- Logout ends the session immediately: an old cookie stops working at once, not after 7 days.
- Each user's uploaded documents are visible only to that user, in search, retrieval-augmented answers and counts.
- Redis and ChromaDB are reachable only from this machine, and Redis requires a password.

### 1.2 Non-goals

- Input validation on every route (S6) and the chat echo fallback. Both belong to sub-project 2.
- Roles or permissions. Every signed-in user is a trusted operator of this machine: any signed-in user can manage Cookbook models. This is recorded as a known limit, not fixed here.
- Rate limiting for the Cookbook beyond the download cap in §4.4.
- Changing the session cookie's attributes (`httpOnly`, `sameSite`, `secure`). They stay as they are.

### 1.3 What the user will notice

- Everyone must sign in once more after the change. Existing tokens carry no session ID and are refused.
- The 3 built-in demo documents and every document uploaded so far belong to one account afterwards (§4.3). Other accounts start with no documents.
- Starting a third Cookbook download while two are running is refused with a clear message.

---

## 2. Current state (measured 2026-11-13)

| Area | Finding |
|---|---|
| Cookbook | `GET /cookbook/models` and `GET /cookbook/downloads` return 200 with no cookie. Downloads, model deletion and serving are equally open. |
| Ledger, model list | `GET /agent/ledger` returns 200 with no cookie. `/agent/models` is public by design. |
| Documents | One Chroma collection, `cortex_docs`, for everyone. `similaritySearch` never filters. An empty collection is seeded with 3 demo documents. |
| Logout | `POST /auth/logout` clears the cookie only. The JWT inside stays valid for 7 days. |
| Sign-in checks | Five separate places verify the JWT (auth `/me`, chat controllers ×2, agent controller, agent routes). The gateway has an unused `protect.js`. |
| Redis | Published as `0.0.0.0:6379`, no password. |
| ChromaDB | Published as `0.0.0.0:8100`. Anyone on the LAN can read every document directly. |

---

## 3. Architecture

```
Browser / desktop app
        │  cookie: sessionId = JWT { userId, name, email, avatar, sid }
        ▼
Gateway :8005
  1. CORS (answers OPTIONS pre-flight itself — never reaches step 2)
  2. requireSession  ─────►  Redis  session:<sid>  →  { userId, ... }
       • public path?  → pass through
       • verify JWT signature and expiry
       • require a `sid` claim
       • require session:<sid> to exist and to belong to the same userId
       • on success: req.user = { userId }
       • on failure: 401 { message: "Not authenticated" }
       • on store failure: 503 { message: "Session store unavailable" }
  3. proxy: strip inbound x-user-id / x-from-agent / x-role,
            then set x-user-id from req.user
        ▼
auth · chat · agent · cookbook   (Docker-network only)
  trust x-user-id; no longer verify the JWT themselves
```

The services stop verifying the JWT. The `x-user-id` header becomes the single source of identity inside the stack: the gateway sets it for browser requests, and the services already set it for their calls to each other. Because the gateway strips any inbound copy first (S1), a browser can never set it. The chat and agent services answer 401 to a user-data request without `x-user-id`; that can only happen if something bypassed the gateway. The Cookbook holds no per-user data and keeps answering without the header, because the agent service calls its `/serve/models` internally without one. The gateway's session check and the Docker-only network are what protect it.

**Middleware order is load-bearing:** `cors` → `cookieParser` → `requireSession` → proxies. CORS must run first so that a 401 still carries `Access-Control-Allow-Origin`; without it the browser reports a network error instead of the 401, and the frontend cannot react to it. `cookieParser` must run before `requireSession`, which reads the cookie.

---

## 4. Components

### 4.1 Sessions (auth service + shared store)

**Sign-in** (`POST /auth/google`):
1. Verify the Google ID token (unchanged).
2. Create a session ID with `crypto.randomUUID()`.
3. Write `session:<sid>` = `{ userId, createdAt }` to Redis with a TTL of 7 days, matching the cookie's `maxAge`.
4. Sign the JWT with the existing claims plus `sid`, and set the cookie (unchanged name `sessionId`).
5. If step 3 fails, return 503 and set no cookie. A user is never signed in without a session record.

**Logout** (`POST /auth/logout`): verify the cookie's JWT signature (ignoring expiry only), delete `session:<sid>` if present, clear the cookie. The signature check matters: without it, a forged token naming someone else's `sid` could end their session. Logout stays public, so a stale or expired cookie can always be cleared.

**One session per sign-in.** Signing in on a second device creates a second session. Logging out ends only the session of the device that logged out.

**`GET /auth/me`**: reached only through the gateway's session check. It keeps returning the profile from the JWT.

**Store behaviour.** Session reads and writes must never fall back to the in-memory map when `REDIS_URL` is set. Today the shared Redis module switches to a per-process map on the first error and never switches back, which would split sessions between processes. Session functions live in a separate shared module that uses the same Redis client and throws when Redis is unavailable. Conversation memory and rate-limit counters keep their existing fallback.

Native (non-Docker) runs need `REDIS_URL` set, because the gateway and the auth service are separate processes and cannot share an in-memory map. `SETUP.md` says so.

### 4.2 Gateway session check

New middleware, `backend/gateway/middleware/requireSession.js`, replacing the unused `protect.js`.

**Public paths** (no session needed): `GET /api`, `POST /auth/google`, `POST /auth/logout`, `GET /auth/api`, `GET /chat/api`, `GET /agent/api`, `GET /cookbook/api`. The match is exact on method and path, so `/auth/googlefoo` or `GET /auth/google` are not public.

**Everything else needs a session**, including all of `/cookbook/*`, `/agent/ledger`, `/agent/models` and `/auth/me`.

**Dependencies.** The gateway gains `jsonwebtoken` and `ioredis` in its own `package.json`, and `JWT_SECRET` in its `.env` (the same value the auth service uses).

The middleware takes the session store as a parameter, so it can be unit-tested with an in-memory fake without Redis.

### 4.3 Private documents (agent service)

**Writes.** `addDocuments(docs, userId)` requires `userId` and throws without it. The owner is written server-side *after* any client-supplied metadata, so `POST /agent/vector/ingest` cannot write into another user's space by sending `metadata.userId`. Document IDs become `crypto.randomUUID()` instead of `doc_<timestamp>_<index>`, which could collide between two users uploading in the same millisecond.

**Reads.** `similaritySearch(query, k, userId)` queries with `where: { userId }`. A missing `userId` returns an empty result, never the whole collection. `listDocs(userId)` counts only that user's documents.

**Callers.** The upload, ingest and search routes pass the signed-in user's ID. The `pdf-rag` and `search` agents pass `state.userId`, which the agent controller already sets.

**Seeding.** The 3 demo documents are no longer added to an empty collection.

**Migration** (one-time, `backend/services/agent/scripts/migrate-vector-owner.mjs`). It runs on the host against `http://127.0.0.1:8100`, using the agent package's installed `chromadb` client:
1. Read every record in `cortex_docs`, including documents, embeddings and metadata, and write a backup to `backend/services/agent/backups/cortex_docs-<timestamp>.json`. That folder is gitignored.
2. For each record without a `userId`, write its full existing metadata with `userId` added. Writing the whole metadata, rather than only the new key, avoids depending on whether Chroma merges or replaces metadata on update.
3. Default is a dry run that prints counts; `--apply` performs the update. The script refuses `--apply` if the backup was not written.
4. Running it again changes nothing, because already-owned records are skipped.

The owner is `6a909b8f7438323b11ae7603` (`kadamatimoham@gmail.com`, Google name "Kadamati Satyanarayna"), as chosen on 2026-11-13. This includes the 3 demo documents.

### 4.4 Cookbook download cap

At most 2 download jobs run at once. A download job counts as running while its status is anything other than `done`, `error` or `cancelled`. Starting a third returns `429` with `detail: "Two downloads are already running. Wait for one to finish, then try again."`. The Cookbook page already shows `detail` from error responses. Serve jobs (registering a model with Ollama) are not capped.

### 4.5 Redis and ChromaDB exposure

- `docker-compose.yml` publishes Redis as `127.0.0.1:6379:6379` and ChromaDB as `127.0.0.1:8100:8000`.
- Redis starts with `--requirepass ${REDIS_PASSWORD}`.
- Every service's `REDIS_URL` becomes `redis://:${REDIS_PASSWORD}@redis:6379`, using compose's `${REDIS_PASSWORD:?...}` form so the stack refuses to start if the password is missing.
- The password is 32 random hex characters (URL-safe), stored in the root `.env`, which is gitignored.

### 4.6 Frontend

One addition: an axios response interceptor. A `401` from any request except the boot `GET /auth/me` clears the signed-in user, which returns the app to the sign-in screen. Without it, a session revoked elsewhere leaves the app half-working with error messages.

### 4.7 Test and figure scripts

`frontend/scripts/smoke.mjs` and `frontend/scripts/capture-paper-figures.mjs` mint a JWT directly today. They gain a shared helper that also writes `session:<sid>` to Redis (on `127.0.0.1:6379`, with the password from the root `.env`) and deletes it afterwards. The helper speaks the Redis protocol directly over a TCP socket (`AUTH`, `SET … EX`, `DEL`), so the frontend gains no Redis dependency. The Electron smoke test does not sign in and is unaffected.

---

## 5. Error handling

| Condition | Response |
|---|---|
| No cookie, malformed or expired JWT | 401 `Not authenticated` |
| JWT without `sid` (issued before this change) | 401 `Not authenticated` |
| `session:<sid>` missing (logged out or expired) | 401 `Not authenticated` |
| Session belongs to a different user than the JWT | 401 `Not authenticated` |
| Redis unreachable during the check | 503 `Session store unavailable` — never a silent sign-in or sign-out |
| Redis unreachable during sign-in | 503 from `/auth/google`, no cookie set |
| Third concurrent Cookbook download | 429 with the message in §4.4 |
| Vector search without a user ID | empty result, logged |

---

## 6. Testing

**Unit (Node built-in test runner, no new dependencies):** the gateway middleware with a fake store — public paths pass; missing cookie, bad signature, missing `sid`, missing session and mismatched user are 401; store errors are 503; OPTIONS never reaches the middleware; a successful check sets `req.user`.

**Live checks against the running stack:**
1. Signed out: `GET /cookbook/models` → 401.
2. Signed in: `GET /cookbook/models` → 200.
3. After logout, replaying the old cookie → 401.
4. A token without `sid` → 401.
5. User B's search returns none of user A's documents; `listDocs` counts only the caller's.
6. Ingest with `metadata.userId` set to another user stores the document under the caller.
7. A forged `x-user-id` header is still refused (S1 regression).
8. Redis refuses commands without the password.
9. Redis (6379) and ChromaDB (8100) are unreachable on the LAN address and reachable on `127.0.0.1`.
10. A third concurrent download → 429.
11. The migration's dry run reports the counts; `--apply` assigns them; a second `--apply` changes 0 records; the backup file exists.

**Regression:** `npm run smoke` (8/8), `npm run smoke:electron` (14/14), the desktop unit suite and `npm run test:gate` still pass.

---

## 7. Rollout and rollback

**Order:** take the Chroma backup → deploy the code and compose changes → set `REDIS_PASSWORD` and the gateway's `JWT_SECRET` → recreate the stack → run the migration with `--apply` → run the live checks.

**Rollback:** revert the commits and recreate the stack. The Chroma backup restores the documents if needed. Sessions need no rollback: old-style tokens work again once the gateway check is removed.

**Data touched:** only Chroma metadata (adding `userId`), after a full backup. Redis data is kept; adding a password does not change it.

---

## 8. Documentation and follow-ups

- `SETUP.md`: `REDIS_PASSWORD` in the root `.env`, `JWT_SECRET` in the gateway `.env`, native runs need `REDIS_URL`. The `GET /agent/ledger` example now needs a signed-in session.
- `DEPLOY.md`: Redis and ChromaDB are loopback-only.
- Paper and deck: S3, S4 and S5 become verified remediated; S2's residual Redis exposure is closed; S6 stays open.
- `D:\NexusAI-Share` is rebuilt afterwards, because the root `.env` gains `REDIS_PASSWORD` and the gateway `.env` gains `JWT_SECRET`.
