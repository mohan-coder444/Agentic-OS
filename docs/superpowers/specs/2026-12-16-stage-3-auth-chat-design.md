# Nexus AI Stage 3: auth and chat in the Rust core — design

Date: 2026-12-16 · Base: `rust/migration-design` at `3fa8a84` · Branch: `rust/stage-3-auth-chat`
Parent spec: `docs/superpowers/specs/2026-12-11-rust-migration-design.md` (Stage 3). Roadmap row 3: "Auth and chat in the core; sessions in memory; auth and chat recordings replay at 100%; access checks pass."

## Why

Stage 2 put the gateway inside the app. Stage 3 moves the two services that hold the user's account and saved work, auth (sign-in, sign-out, "who am I") and chat (conversations, messages, build sessions), out of their Node containers and into the same Rust process. That removes two of the six containers (auth about 43 MB, chat about 37 MB by the design baseline), two images, and one more reason to run Docker. Docker itself stays until Stage 5.

## What exists today (RC3 code, unchanged since Stage 2)

About 700 lines of Node, plus shared helpers:

- **Auth** (`backend/services/auth`): `POST /google` (Firebase ID token in, session cookie and user out), `POST /logout`, `GET /me`, `GET /api`. User in MongoDB Atlas collection `users` (unique `firebaseUID`). Session = HS256 JWT in cookie `sessionId` plus Redis record `session:<uuid>` (7 days).
- **Chat** (`backend/services/chat`): conversations (list, create, delete with messages), messages (list; add, agent-only), build sessions (list without `files`, create, get, delete). Collections `conversations`, `messages`, `buildsessions`. Identity comes only from the `x-user-id` header the gateway sets.
- **Shared**: one JSON error vocabulary (`errors.mjs`, `errorHandler.mjs`), request validation with Zod (`validate.mjs`, `schemas.js`), the service-key check (Stage 2).
- **Callers**: the browser through the gateway; the agent container writes messages and build sessions to chat (`agentController.js:120,176,195`) at `CHAT_SERVICE_URL`.
- **Atlas** is used with `mongodb+srv`, no database in the URI path, so Mongoose uses its default database `test`. Indexes: `users.firebaseUID` unique, `conversations.userId`, `buildsessions.userId`, `messages.conversationId`.

## Goals

- Auth and chat run inside the Tauri app and their Docker containers are retired. Six containers become four (redis, chromadb, agent, cookbook).
- The same HTTP behavior as RC3: paths, status codes, bodies including key order, headers, cookies, and the same MongoDB effects, proven by replaying recordings of RC3 at 100% (case 103 stays the one approved, hardware-bound Cookbook exception, which this stage does not touch).
- Data written by the Rust build is readable by the Node build and the other way round, so the way back to the previous build loses nothing.
- Net memory (app plus containers) measured and reported against Stage 2. The expectation is lower; if it is not, stop and tell the owner.

## Non-goals

- Moving data off Atlas, or changing collections, indexes or document shapes.
- Moving sessions out of Redis (see Decisions, call 2). Rate limits and conversation memory stay with the agent (Stage 5).
- The agent, Cookbook, the frontend, or the key server (Stage 6).
- New features or error-message rewording.

## Anti-goals (a failure even if it runs)

- A request that did not pass the gateway's session check acting as a user, or any path to auth/chat that skips the service key.
- The service key, `JWT_SECRET`, the Redis password, the Atlas URI or any ID token printed, logged, committed, or sent to the renderer.
- Rust keeping, logging or using the Firebase service account's private key. Rust takes only the key file's `project_id` field and drops the rest.
- Lost or rewritten user data in Atlas, or a recording or replay touching production data (replays use the `nexus_rust_record` database and `nexus-record` resources only).
- The way back to the previous build no longer working.

## Constraints

- Windows x64; no OpenSSL and no native dependency beyond what the MSVC toolchain already builds. `ring` (rustls's crypto, pulled by the `mongodb` crate's `rustls-tls` feature) is accepted: the Stage 2 build already compiles C through `cc` for Tauri's Windows resources (ruling 2026-12-17). TLS is rustls.
- Original checkout, RC3 branch, `archive/web-rc3` and the original `.env` files are not touched. D: has about 3.9 GB free: Stage 3 builds use `CARGO_TARGET_DIR` on C: (34 GB free). Nothing is deleted to make room.
- Frontend, cookies and response shapes unchanged. Synthetic data only in tests.

## Approaches

| Approach | Trade-off | Decision |
|---|---|---|
| **A. Auth and chat as loopback services inside the app, on 127.0.0.1:8001 and :8002, behind the existing Stage 2 gateway and key** | One extra loopback hop (about 0.2 ms) already measured as negligible. Keeps the Stage 2 proxy, key check and rollback profile unchanged. The agent container reaches chat by the same HTTP contract. | **Chosen** |
| B. Handlers called inside the gateway process, no HTTP | Saves the hop, but the agent in Docker still needs chat over HTTP, so the HTTP surface must exist anyway. Two code paths. | Rejected |
| C. Drop the service key for auth/chat since they are in-process | Removes a check that protects the agent's calls to chat. | Rejected |

## Decisions (my calls; the owner can override)

1. **Same ports, same key, same paths.** Auth listens on `127.0.0.1` and `::1` port 8001, chat on 8002, bound after their containers are gone (same background-retry bind as the gateway). Every route except each service's own `GET /api` requires `x-nexus-service-key`. The gateway's upstream list does not change.
2. **Sessions stay in Redis in Stage 3.** The parent design proposed moving sessions into memory with auth. Redis keeps running until Stage 5, so memory sessions save nothing now, and they would cost the user a Google sign-in after every app restart and force a session-seeding hook into the replay. Sessions move to memory in Stage 5, when Redis goes. Side benefit: a session created by Rust still works after rolling back to the Node containers, and the reverse. This is the one user-visible difference from the parent design; it is the owner's call to keep or reverse.
3. **Agent reaches chat at `http://host.docker.internal:8002`.** Verified live on this machine on 2026-12-16: from inside the agent container, a listener bound only to `127.0.0.1` on the host was reached. So chat does not need to listen on the LAN. The agent's `CHAT_SERVICE_URL` and its Compose `depends_on: chat` change. The change goes in `docker-compose.yml`, and the replay stack gets the same.
4. **Compose.** `auth` and `chat` join `gateway` under the existing `legacy-gateway` profile, so the rollback command the owner already knows (close the app, run `docker compose --profile legacy-gateway up -d`) brings back all three Node services. (Changed during planning: a second profile would make the legacy gateway fail to start alone, because it depends on auth and chat.) `start_services` retires `gateway`, `auth` and `chat` with the same narrow "no such service" ignore as today. The agent keeps reaching chat at `host.docker.internal:8002`, which works in both modes because the legacy chat container also publishes `127.0.0.1:8002`. The owner's runtime folder `D:\AisOS-projects\Nexus-Stage2-Runtime` gets the matching change.
5. **One MongoDB client for both services**, official `mongodb` crate (3.11 at time of writing), small pool. Database name is the URI's path when present, else `test` (Mongoose's default; the crate returns none, so this must be explicit). The four indexes (`firebaseUID_1` unique, `userId_1` on conversations and buildsessions, `conversationId_1`) are checked at start and created only when missing, with Mongoose's names and options; see Decision 12. Rust never drops or rebuilds an index.
6. **Firebase ID tokens are verified with Google's public certificates**, which is exactly what `firebase-admin`'s `verifyIdToken` does without revocation checking (certificate URL `googleapis.com/robot/v1/metadata/x509/securetoken@system.gserviceaccount.com`, issuer `https://securetoken.google.com/<project>`). Rust needs only the project ID, never the private key. Order: `FIREBASE_PROJECT_ID` in `backend/services/auth/.env` if set; otherwise the `project_id` field of `backend/services/auth/serviceAccountKey.json` in the project folder (the file already sits on disk and is mounted into the auth container today; Rust parses it, keeps only that field and never logs the rest). The owner's runtime folder has no key file today (the Compose override mounts the original), so Stage 3 adds a link to it there, the same way the `.env` files are linked. Certificates are cached by their max-age. The certificate source is injectable only in the standalone replay binary, never in the app, so tests can sign with a local key. Bad token: 401 "Invalid or expired token". Certificates unreachable or unparseable: also 401 "Invalid or expired token" (amended 2026-12-17: in RC3 firebase-admin maps a key-fetch failure to `auth/argument-error`, which `authController.js` answers with 401). Database down: 503 "Account database unavailable"; Redis down: 503 "Session store unavailable". Checks are exactly firebase-admin's: alg RS256, kid, signature, exp, sub, aud, iss, plus jsonwebtoken's nbf rule; no iat or auth_time checks.
7. **Validation messages come from the Node oracle, not memory.** The Zod 4 message text for every rule in `schemas.js` is generated by running the real schemas on a table of inputs and stored as fixtures; Rust tests compare against them.
8. **Extra recordings first.** Before porting, about 25 more cases reachable through the gateway are recorded from RC3: oversized bodies (auth 64 KB, chat 5 MB limits), too-long title and prompt, 51 files, urlencoded and wrong content-type bodies, unknown fields, two-item list ordering, unicode titles, artifacts without `files`. The Stage 0 98 stay immutable; new cases are added beside them.
9. **Deliberate differences are allowed only when recorded and listed**, as with case 103 and the Stage 2 OPTIONS answer. Request-body forms the frontend never sends (compressed bodies, exotic charsets): match what is cheap, list the rest.
10. **Checkpoints.** Auth first (replay, retire its container, merge point), then chat. Each checkpoint leaves a working app.
11. **Lifecycle, same as the gateway.** The window never waits for these services. They bind in the background (both loopbacks or neither, retry every 2 s, stop on exit). Auth and chat read their configuration (Atlas URI, `JWT_SECRET`, service key, Redis password, project ID) from the project folder after the Stage 2 loader has it, and a project-folder change reloads all of them together, clearing them if the new folder cannot load. If Atlas is unreachable they keep retrying the connection every 3 s as RC3 does; requests meanwhile answer RC3's 503 (sign-in) or 500 (chat routes). While the old containers still hold 8001 or 8002 (before the owner clicks Start services), the app says so, and the gateway keeps working through the old containers because the key and contract are identical.

12. **Indexes on the owner's real database: verify, do not write, unless missing.** At start Rust lists the existing indexes of the four collections. It creates an index only when none with that key exists (a fresh database, or the replay's emptied one), using Mongoose's name and options. If an index exists with the same key but different options, Rust logs the collection and index name and leaves it alone. On the owner's real Atlas data all four exist already, so Stage 3 writes nothing there. The check is one read per collection.
13. **Database name in replays.** The replay stack's `MONGO_URI` is built by `rust/stage0/record-env.mjs`, which puts `nexus_rust_record` in the URI path and refuses any other name (`assertTestDb`). Rust reads the database from the URI path, the same as Mongoose; `test` only applies when the path is empty. The replay and the reset script therefore never see `test`. The Rust standalone binary refuses to start in replay mode (`--replay`) unless the database is `nexus_rust_record`.
14. **New recordings need the RC3 Docker stack and the test database, which the owner's machine already has.** The builder uses the Stage 0 harness (`rust/stage0`, project `nexus-record`, the `nexus_rust_record` database, model stub, ports 18005 and 18101-18104). It never touches the real `1cortexai` stack or the real database. If Atlas or the stack is not reachable, the builder stops and reports; it does not skip the recordings.
15. **The 40 MB limit is a hard gate for the spike only.** Task 1 stops and reports if the driver misses 3 s cold connect or 40 MB added working set. After Task 1 the memory numbers are measured and reported, not gated; the owner decides what to do with a disappointing figure.
16. **The owner's runtime folder is changed by the controller, not by a task implementer.** `D:\AisOS-projects\Nexus-Stage2-Runtime` (Compose copy, override, links) is edited only in the final integration task, after the Compose change has passed a dry run. Implementers work in the Stage 3 worktree and temporary folders. The runtime-folder edit is announced to the owner before it is made, and the old files are kept as `*.stage2` copies for rollback.

17. **Cookies are local mode only** (`SameSite=Lax`, no `Secure`). RC3's `CROSS_SITE_COOKIES=true` mode exists for the retired web deployment; the Rust auth ignores it and the desktop app does not support it. The Node code keeps it for the rollback.
18. **Two different length rules, matching RC3 exactly** (corrected 2026-12-17 after Task 1 measured Zod 4.6.7). Validation limits (`max`/`min` in `schemas.js`) count **Unicode code points**: Zod uses `.length` only as a fast path and falls back to a code-point count (`zod/v4/core/checks.js:273,297`), which is Rust's `chars().count()`. Derived titles (`prompt.slice(0, 60)`, `content.slice(0, 50)`) and the retitle rule's `content.length < 50` count **UTF-16 code units**, as JavaScript strings do, and `slice` can cut an emoji in half; Rust reproduces that (encode to UTF-16, cut, decode lossily the way JavaScript's JSON serialization emits a lone surrogate as `\ud83d`). Tests pin an emoji at each limit for both rules.

## Mongoose behaviors the Rust code must reproduce

Not visible in the schemas, all pinned by tests against the Node oracle and the replay's database dump:

- `__v: 0` on create; `createdAt`/`updatedAt` as millisecond dates, serialized with milliseconds; ObjectIds as 24-hex strings.
- JSON key order as recorded: created documents are schema fields, then `_id`, then timestamps, then `__v`; documents read back keep their stored order.
- Array defaults: a message artifact stored without `files` gets `files: []`; `files` and `artifacts` sub-documents have no `_id`.
- Build list excludes `files`. List order: conversations and builds by `updatedAt` descending, messages by `createdAt` ascending.
- Adding a message touches the conversation's `updatedAt`, and retitles it only when the title is still "New chat", the content is under 50 characters and the role is user.
- A database failure in chat routes ends as RC3's 500 `INTERNAL` (handlers do not catch), while sign-in answers 503; keep both.
- Cookies: exact Express attribute order (`Max-Age`, `Path`, `Expires`, `HttpOnly`, `SameSite`); logout clear string as recorded; JWT claim order `userId, name, email, avatar, sid, iat, exp`, header `{"alg":"HS256","typ":"JWT"}`.

## Architecture after Stage 3

```
Nexus.exe (Tauri)
 ├─ WebView2 → React (unchanged) → http://localhost:8005
 ├─ 4321 interface server (Stage 1)
 ├─ gateway 8005 (Stage 2)  ── keyed ──▶ auth 8001, chat 8002   (new, in-process)
 │                           └─ keyed ──▶ agent 8003, cookbook 8004 (Docker)
 ├─ one MongoDB client ──▶ Atlas
 └─ Redis client (sessions: SET, GET, DEL) ──▶ 127.0.0.1:6379
Docker: redis, chromadb, agent ──▶ http://host.docker.internal:8002 (chat), cookbook
```

## Done when

1. Recorded RC3 replays at 100% with auth and chat in Rust, original cases and the new ones, twice (Atlas test database effects included). Case 103 remains the only accepted exception, in the Cookbook, and is not touched.
2. Differential fixtures (validation messages, Mongoose shapes) pass.
3. The 29-step desktop proof and 12 attendance checks pass through the Rust auth and chat. Real Google sign-in checked by the owner.
4. Access checks: user B cannot read or delete A's conversations or builds; a browser cannot forge `x-user-id`, `x-from-agent` or `x-role`; a direct request to 8001/8002 without the key is 403; Rust and Node sessions work against each other (rollback).
5. `docker ps` shows four containers; measurements taken with the Stage 1 and 2 method and written to the results note and the vault.
6. Independent review of every task and of the whole branch; results in `rust/stage3/RESULTS.md` and the vault.

## Risks

- **MongoDB driver on this machine and network** (builds on Windows, Atlas `mongodb+srv` DNS stalls of about 2 s seen in Stage 0, pool memory, binary growth). Task 1 is a spike that connects to the test database, creates the four indexes, round-trips a document, and reports build time, connect time and memory. If it cannot meet "connects within 3 s from cold and adds under 40 MB of working set" (my numbers, chosen so the two Node containers' 80 MB are clearly beaten), stop and bring the owner a re-plan; do not fall back silently.
- **Firebase certificate handling** (x509 parsing, RS256, clock skew). The happy path has no RC3 recording, because real Google tokens cannot be recorded. It is covered by locally signed tokens in tests and by the owner's real sign-in.
- **Compose migration order**: removing `auth` and `chat` while the agent still points at them. Handled in one change and verified with `docker compose config` and a dry run before the owner clicks Start services.
- **Disk**: D: is tight; builds go to C:.

## Needs the owner

1. **Sessions stay in Redis in Stage 3** (Decision 2), against the parent design's "sessions in memory". Keep, or move them now?
2. ~~Which model builds and reviews Stage 3.~~ Answered 2026-12-16: the free Muse Ember 1.1 routes were blocked (usage limit on opencode, missing at Kilo), so the owner chose `kiro/claude-haiku-5-5` at its highest variant (`high`; the model has no `max`) for implementation and reviews. The design's independent builder check ran on it; its five questions are answered in Decisions 12-16.

## Left to the builder

- Crates for BSON handling, x509/RSA verification and RESP writes (hand-written or crate), provided no OpenSSL or C build step.
- Module layout inside the Rust core.
- The exact list of the 25 new recorded cases and the fixture table.
- How `start_services` and the app's background bind generalize from one port to three.
