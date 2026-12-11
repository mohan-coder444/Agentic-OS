# Stage 0: Record RC3 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A replayable recording of RC3's HTTP behavior and desktop proof, so every later stage can be checked against it.

**Architecture:** A separate, isolated copy of the RC3 Docker stack (own compose project, own ports, own volumes, a test database in the same Atlas cluster) runs behind a start script that `rust-anything app record --http` drives. A local model stub replaces Ollama and every paid provider, so model text is the same on every run. Fixed test sessions make the cookies the same on every run.

**Tech Stack:** Node 22 (`node:test`), Docker Compose v2, Rust Anything 5.3.0 (`app record`, `app replay`), PowerShell 7 for measurements.

**Spec:** `docs/superpowers/specs/2026-12-11-rust-migration-design.md`

## Global Constraints

- Work on branch `rust/stage-0-record` from `rust/migration-design`, in its own worktree.
- The real stack (project `1cortexai`, ports 8005/6379/8100) and its volumes are never touched.
- Recording project name: `nexus-record`. Host ports: recording entry point `127.0.0.1:18005` (an in-process proxy in `start-rc3.mjs`), gateway container `127.0.0.1:18006`, Redis `127.0.0.1:16379`, ChromaDB `127.0.0.1:18100`, model stub `0.0.0.0:18434`.
- Rust Anything stops the server with `taskkill /T /F` on Windows, so nothing may rely on a signal handler; teardown runs in `--db-reset`.
- No secret is exported in the shell that runs `rust-anything`; secrets reach only the `docker compose` child's environment.
- Test database name: `nexus_rust_record`. Every script that writes or drops data refuses any other name.
- All paid keys are blank in the recording stack: `AWS_BEARER_TOKEN_BEDROCK`, `OPENROUTER_API_KEY`, `OPENCODE_ZEN_API_KEY`, `MISTRAL_API_KEY`, `GROQ_API_KEY`, `TAVILY_API_KEY`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `HF_TOKEN`.
- Only synthetic users: `record-a` and `record-b`, emails `a@record.local`, `b@record.local`.
- Secrets are read from the original checkout's `.env` files at `NEXUS_TEST_ROOT` (default `D:\MY PROJECTS\CLG projects\Multi Agentic platform\1.cortexAI`) and never written to the recording, the repository, or logs.
- The Cookbook's Ollama store mount is replaced by an empty folder, so no recorded request can delete real models.

## Review Focus

- **A secret in the recording.** Recorded bodies, headers, dumps or effects contain the Atlas URI, `JWT_SECRET`, Redis password, or a paid key. Expected: none appear. Task 6 scans the recording for each secret value.
- **Writes outside the test database.** A misconfigured URI writes to the production database. Expected: the start script refuses to start unless the database name is exactly `nexus_rust_record`. Task 2's tests pin it.
- **The real stack disturbed.** Recording starts while the real stack runs, and ports or volumes collide. Expected: both run side by side. Task 3 checks `1cortexai` containers are unchanged after a recording run.
- **Unstable responses.** Timestamps, ObjectIds, session IDs or Cookbook hardware readings differ between the two record runs, making replay flaky. Expected: they are normalized or masked, and replay passes twice in a row. Task 6 runs replay twice.
- **Compose override syntax.** `!override` needs Docker Compose 2.24 or later. This machine has v5.4.0. Expected: `compose config` shows the recording ports only, not 8005, 6379 or 8100. Task 2 Step 4 checks it.
- **A request reaching a real model or the internet.** Expected: every model and embedding call lands on the stub. Task 1's tests and Task 6's stub request log pin it.

---

### Task 1: Model stub

**Files:**
- Create: `rust/stage0/model-stub.mjs`
- Test: `rust/stage0/model-stub.test.mjs`

**Interfaces:**
- Produces: `createModelStub({ port }) -> Promise<{ url: string, requests: () => Array<{method, path}>, close: () => Promise<void> }>`. Answers:
  - `GET /api/tags` → `{ models: [{ name: "qwen2.5-coder:3b" }, { name: "nomic-embed-text:latest" }] }`
  - `POST /v1/chat/completions` (stream false) → OpenAI chat completion whose `content` is `stub:` + the first 12 hex chars of sha256 of the request body's `messages` JSON
  - `POST /api/generate` → `{ response: <same rule over "prompt">, done: true }`
  - `POST /api/embed` → `{ embeddings: [...] }`, one 768-length vector per input, each value from the input's sha256 bytes scaled to `[-1, 1]`
  - anything else → 404
- CLI: `node rust/stage0/model-stub.mjs --port 18434` runs it until killed.

- [ ] **Step 1: Write the failing tests**

```js
test("the same chat request gets the same answer", async () => {
  const a = await chat(stub, [{ role: "user", content: "hi" }]);
  const b = await chat(stub, [{ role: "user", content: "hi" }]);
  assert.equal(a.choices[0].message.content, b.choices[0].message.content);
  assert.match(a.choices[0].message.content, /^stub:[0-9a-f]{12}$/);
});
test("different requests get different answers", async () => { /* "hi" vs "bye" differ */ });
test("embeddings are 768 values in [-1, 1] and repeatable", async () => { /* two calls equal */ });
test("tags lists the pinned model", async () => { /* includes qwen2.5-coder:3b */ });
test("unknown paths are 404 and every request is logged", async () => { /* requests() has both */ });
```

- [ ] **Step 2:** Run `node --test rust/stage0/model-stub.test.mjs`. Expected: FAIL, module not found.
- [ ] **Step 3:** Implement `createModelStub` with `node:http` and `node:crypto` only.
- [ ] **Step 4:** Run the same command. Expected: 5 pass.
- [ ] **Step 5:** Commit `feat(stage0): deterministic model stub`.

### Task 2: Recording environment

**Files:**
- Create: `docker-compose.record.yml`
- Create: `rust/stage0/record-env.mjs`
- Test: `rust/stage0/record-env.test.mjs`

**Interfaces:**
- Produces: `testMongoUri(uri: string) -> string` (replaces or adds the path database name with `nexus_rust_record`, keeps query options); `assertTestDb(uri: string) -> void` (throws unless the database name is exactly `nexus_rust_record`); `recordEnv(root: string) -> Record<string,string>` (variables for `docker compose`: `MONGO_URI_RECORD`, `REDIS_PASSWORD`, plus every paid key set to `""`).
- `docker-compose.record.yml` is used as `docker compose -p nexus-record -f docker-compose.yml -f docker-compose.record.yml`. With `!override`, it sets: gateway ports `["127.0.0.1:18005:8000"]`, Redis `["127.0.0.1:16379:6379"]`, ChromaDB `["127.0.0.1:18100:8000"]`; `MONGO_URI=${MONGO_URI_RECORD}` on auth, chat and agent; the paid keys blank on agent and cookbook; agent `LOCAL_LLM_URL=http://host.docker.internal:18434/v1` and `OLLAMA_EMBED_URL=http://host.docker.internal:18434`; Cookbook `/ollama-models` mounted from `./rust/stage0/empty-ollama` (git-kept empty folder) and `OLLAMA_URL=http://host.docker.internal:18434`.

- [ ] **Step 1: Write the failing tests**

```js
test("the database name is replaced, options kept", () => {
  assert.equal(testMongoUri("mongodb+srv://u:p@c.x.net/prod?retryWrites=true"),
    "mongodb+srv://u:p@c.x.net/nexus_rust_record?retryWrites=true");
});
test("a URI without a database gets one", () => {
  assert.equal(testMongoUri("mongodb+srv://u:p@c.x.net/"), "mongodb+srv://u:p@c.x.net/nexus_rust_record");
});
test("any other database name is refused", () => {
  assert.throws(() => assertTestDb("mongodb+srv://u:p@c.x.net/prod"), /nexus_rust_record/);
});
test("every paid key is blank", () => { /* the 9 keys from Global Constraints are "" */ });
```

- [ ] **Step 2:** Run `node --test rust/stage0/record-env.test.mjs`. Expected: FAIL.
- [ ] **Step 3:** Implement with `URL` parsing (no regex on secrets); read `.env` files with the existing `readEnvValue` from `frontend/scripts/test-session.mjs`.
- [ ] **Step 4:** Run the tests. Expected: 4 pass. Run `docker compose -p nexus-record -f docker-compose.yml -f docker-compose.record.yml config --quiet` with dummy variables. Expected: exit 0.
- [ ] **Step 5:** Commit `feat(stage0): isolated recording stack`.

### Task 3: Fixed sessions and the start script

**Files:**
- Create: `rust/stage0/sessions.mjs`, `rust/stage0/start-rc3.mjs`
- Modify: `docker-compose.record.yml` (gateway port `127.0.0.1:18006:8000`; cookbook `deploy: !reset` to drop the NVIDIA reservation, which fails on this AMD laptop)
- Test: `rust/stage0/sessions.test.mjs`

**Interfaces:**
- Consumes: `createModelStub` (Task 1), `recordEnv`, `assertTestDb` (Task 2), `redisCommands` from `frontend/scripts/test-session.mjs`.
- Produces: `fixedToken({ userId, name, email, sid, secret }) -> string`, a JWT with `iat` 1796947200 and `exp` 1893456000, payload `{ userId, name, email, avatar: "", sid }`. Sessions: `record-a` with sid `rec-session-a`, `record-b` with sid `rec-session-b`, and a throwaway `record-logout` with sid `rec-session-logout` (used only by the logout case, so logout never ends A's or B's session).
- `start-rc3.mjs` sequence:
  1. Set `NEXUS_ENV_ROOT` from `NEXUS_TEST_ROOT` (forward slashes) and the `recordEnv` variables **only in the environment of the `docker compose` child**, never in its own `process.env`.
  2. Start the stub on 18434.
  3. Run `compose up -d --build` for `nexus-record`, with the gateway published on `127.0.0.1:18006` (not 18005).
  4. Wait for `GET http://127.0.0.1:18006/api` = 200 (180 s max), then write the three sessions to Redis on 16379 with `SET session:<sid> {"userId","createdAt":"2026-12-11T00:00:00.000Z"}` and no expiry.
  5. Only then open an HTTP proxy on `127.0.0.1:18005` that forwards every request and response byte for byte to 18006, and print `ready`.
  6. Stay in the foreground. Rust Anything stops it on Windows with `taskkill /T /F`, so no signal handler runs; killing it frees 18005 because the proxy is in-process. A SIGINT handler that runs `compose down -v` is still added for manual runs.
- Teardown is owned by `reset-test-db.mjs` (Task 4), which `--db-reset` runs before every server start while the stack is down.

- [ ] **Step 1: Write the failing tests**

```js
test("the same inputs give the same token", () => {
  assert.equal(fixedToken(a), fixedToken(a));
});
test("the token carries the session id and fixed times", () => {
  const p = jwt.verify(fixedToken(a), "s");
  assert.deepEqual([p.sid, p.iat, p.exp], ["rec-session-a", 1796947200, 1893456000]);
});
```

- [ ] **Step 2:** Run `node --test rust/stage0/sessions.test.mjs`. Expected: FAIL.
- [ ] **Step 3:** Implement both files. `start-rc3.mjs` takes no secrets on its command line.
- [ ] **Step 4:** Run the tests. Expected: 2 pass. Then run `node rust/stage0/start-rc3.mjs`, wait for `ready`, call `GET http://127.0.0.1:18005/auth/me` with `Cookie: sessionId=<token a>`. Expected: 200 with `record-a`. Hard-kill it the way Rust Anything does: `taskkill /T /F /PID <pid>`. Expected: 18005 refuses connections at once; then `docker compose -p nexus-record ... down -v` removes the stack, `docker compose -p nexus-record ps -a` lists nothing, and `docker compose -p 1cortexai ps` is unchanged.
- [ ] **Step 5:** Commit `feat(stage0): fixed sessions and start script`.

### Task 4: Test database reset and dump

**Files:**
- Create: `rust/stage0/reset-test-db.mjs`, `rust/stage0/dump-test-db.mjs`

**Interfaces:**
- Consumes: `testMongoUri`, `assertTestDb` (Task 2). Uses `mongoose` from `backend/services/auth/node_modules`.
- Produces: `reset-test-db.mjs` runs with the stack **down**: first `docker compose -p nexus-record -f docker-compose.yml -f docker-compose.record.yml down -v --remove-orphans` (tolerates "nothing to stop", finishes under 300 s), then drops every collection in `nexus_rust_record` over Atlas directly. `dump-test-db.mjs` prints, for collections `users`, `conversations`, `messages`, `buildsessions` in that order, every document as one JSON line with keys sorted, `_id` and ObjectId references replaced by their order of first appearance (`id1`, `id2`, …), and `createdAt`/`updatedAt` replaced by `"<date>"`.

- [ ] **Step 1:** Run `node rust/stage0/reset-test-db.mjs` with a URI whose database is `prod`. Expected: exits 1 with the refusal message and drops nothing.
- [ ] **Step 2:** Run reset with the real test URI, then dump. Expected: an empty dump.
- [ ] **Step 3:** Commit `feat(stage0): test database reset and dump`.

### Task 5: Request inputs

**Files:**
- Create: `rust/stage0/inputs.jsonl`, `rust/stage0/upload.pdf` (one page, synthetic text "Stage 0 recording sample", made with `pdf-lib`, already a frontend dependency; run `npm ci` in `frontend` first, then commit the PDF so recording doesn't depend on it), `rust/stage0/EXCLUDED.md`

**Interfaces:**
- Consumes: tokens from Task 3 (written into `headers.Cookie` as `sessionId=<token>`).
- Produces: one request per line in the `app record --inputs` format, named `NN-service-what` so they run in order, with `flow` captures for created IDs. Cover:
  - gateway: `GET /api`, unknown route, CORS preflight from `http://localhost:4321`
  - auth: `GET /auth/api`; `/auth/me` signed out, as A, and with a token without a sid; `POST /auth/google` with an invalid body (400); `POST /auth/logout` as B, then `/auth/me` as B (401)
  - chat, as A: list, create, get messages, add message, delete conversation; build session create, list, get, delete; forged `x-user-id` with no cookie (401)
  - agent, as A: `/agent/api`, `/agent/agents`, `/agent/models`, `/agent/ledger`, `POST /agent/run` with a local-model chat prompt, `POST /agent/upload` of `upload.pdf` (accepted) and of a `.txt` file (rejected), vector ingest, docs, search; vector search as B for A's marker (not found)
  - cookbook, as A: `/cookbook/api`, `/cookbook/system`, `/cookbook/models` with `limit=5` and `gpu_count=0`, `/cookbook/cached`, `/cookbook/downloads`, `/cookbook/serve/models`, `/cookbook/serve/active`, `/cookbook/serve/options/schema`; signed out (401)
- `EXCLUDED.md` lists each route not recorded and why: `POST /auth/google` with a real token (needs a live Google sign-in), Cookbook download, delete, serve start/stop/config writes (change real model files or start real servers), and agent requests that need a paid provider.

- [ ] **Step 1:** Validate: every line parses as JSON, names are unique and sorted, and every route in `backend/*/routes/*.js` and `backend/services/cookbook/app.py` appears in `inputs.jsonl` or `EXCLUDED.md`.
- [ ] **Step 2:** Commit `feat(stage0): recording inputs`.

### Task 6: Record and replay

**Files:**
- Create: `rust/app-cases/` (written by Rust Anything), `rust/stage0/RESULTS.md`

- [ ] **Step 1:** Record:

```powershell
rust-anything app record . --http --port 18005 --no-traps --inputs rust/stage0/inputs.jsonl `
  --ready "GET /api" --ready-timeout 180 `
  --db-reset "node rust/stage0/reset-test-db.mjs" --db-dump "node rust/stage0/dump-test-db.mjs" `
  --normalize timestamps --normalize uuids --normalize "objectid=[0-9a-f]{24}" `
  --normalize "upload=\d{13}-" `
  -- node rust/stage0/start-rc3.mjs
```

Expected: every input recorded, no dropped cases.
- [ ] **Step 2:** Run `rust-anything app replay .` twice. Expected: 100% both times.
- [ ] **Step 3:** Scan `rust/app-cases/` for each secret value read from the `.env` files. Expected: zero matches. Check the stub log. Expected: only stub paths, no other outbound host.
- [ ] **Step 4:** Write `RESULTS.md`: case count, replay results, excluded routes, normalizers. Commit `test(stage0): RC3 recording`.

### Task 7: Desktop proof and measurement baseline

**Files:**
- Create: `rust/stage0/measure.ps1`, `rust/stage0/desktop-baseline.json`

**Interfaces:**
- Produces: `measure.ps1 -App <exe> -Gateway <url>` prints JSON `{ dockerIdleMb, containersMb, appWorkingSetMb, appStartSeconds, gatewayMedianMs, gatewayP90Ms, ollamaWarmSeconds, freeMbAllRunning }`, using the method in the vault note "2026-12-11 - Rust Migration Baseline".

- [ ] **Step 1:** Run `node frontend/scripts/verify-desktop-attendance.mjs` against RC3 with `NEXUS_TEST_ROOT` set. Expected: 29 steps and 12 verifier checks pass. Save its JSON result as `desktop-baseline.json`.
- [ ] **Step 2:** Run `measure.ps1` on RC3. Expected: within 15% of the vault baseline numbers. Copy the JSON into the vault baseline note.
- [ ] **Step 3:** Commit `test(stage0): desktop proof and measurement baseline`.

## Done when

- RC3 replays at 100% against its own recording, twice in a row.
- No secret appears in the recording; no request left the machine except to Atlas.
- The desktop proof passes and its result is saved.
- `measure.ps1` reproduces the baseline.
- The plan, `RESULTS.md`, and the measurements are copied to `D:\AisOS\atlas\agentic-tools\Nexus Ai`.
