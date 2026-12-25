# Stage 5 design: agent sidecar, embedded vectors, no Redis

Status: approved by the owner on 2026-12-24, including the replacement of access steps 8, 9a and 9b. Branch `rust/stage-5-agent` (from `rust/migration-design` at `b07db27`).
Inputs: `rust/HANDOFF-STAGE5.md`, `docs/superpowers/specs/2026-12-11-rust-migration-design.md`,
`docs/superpowers/plans/2026-12-11-rust-migration-roadmap.md`, `rust/stage4/RESULTS.md`.

## Intent

Remove the last three Nexus containers from normal use. After Stage 5 the desktop app runs
the agent itself, keeps vectors in its own store and needs no Redis. Docker is needed only
to verify an attendance build. Behaviour seen by the user stays the same as RC3.

Roadmap done condition: the recorded agent suite replays at 100%, the Chroma export is
imported, and access checks 5a-6b pass (`frontend/scripts/verify-access-control.mjs`).

## What exists today (facts checked 2026-12-24)

- **Agent** (`backend/services/agent`, Node 22 in Docker, port 8003): 29 source files.
  Routes in `routes/agent.js`: `GET /api`, `/agents`, `/models`, `/ledger`, `/vector/docs`;
  `POST /run`, `/upload`, `/vector/ingest`, `/vector/search`. No delete route exists.
  No native npm modules (only the optional macOS `fsevents`), so `node.exe` plus
  `node_modules` runs on Windows as is.
- **Vectors** (`vector/vectorStore.js`): one Chroma collection `cortex_docs`, 35 records,
  1024 dimensions (Mistral), L2 distance, HNSW `ef_search` 100. Embeddings are made by the
  agent (Mistral first, then Ollama `nomic-embed-text`, chosen once per process) and passed
  to Chroma. Search: top `k` (default 3) filtered by `metadata.userId`, results joined with
  `"\n---\n"`; distances are never returned. `listDocs` returns the count for a user.
- **Redis users left:**
  1. The Rust core's auth sessions (`desktop/src-tauri/src/core/auth.rs`,
     `gateway::session::RedisClient`), 7-day TTL. Redis keeps `/data` on a volume, so
     sessions survive restarts today.
  2. Agent conversation memory (`config/memory.js`): a cache of the last 20 messages,
     24 h TTL. Chat is authoritative; a miss reloads from chat.
  3. Agent rate limits (`config/agentLimits.js`): per user and agent, 60 s window.
  `backend/shared/redis/redis.js` already falls back to an in-process map when
  `REDIS_URL` is unset.
- **Other data in the same Chroma container:** `odysseus_memories` (3), `odysseus_rag` (0)
  and `odysseus_tool_index` (59), 384-dim cosine. They come from Odysseus
  (`D:\AI\odysseus`), whose native default is port 8100; its own Compose files define their
  own ChromaDB service. Last file change there: 2026-06-07. No Nexus code uses them.
- **Design conflict resolved:** the migration design says "re-index" at line 130 and
  "import as-is, no re-embedding" at line 169. The handoff and roadmap follow line 169, and
  so does this design.

## Goals

1. The agent runs as a bundled Node sidecar that the app starts, watches and stops.
2. Vectors live in an embedded store in the Rust core, imported from Chroma without
   re-embedding; search returns the same documents in the same order as RC3.
3. Auth sessions move from Redis into the core and survive an app restart.
4. Agent memory and rate limits run without Redis.
5. Agent, Redis and ChromaDB containers are no longer started by the app.

## Non-goals

- Porting agent features to Rust (LangChain chains, PDF/PPT generation, Bedrock stay in
  Node). The open item in the migration design is answered: all agent features stay in the
  sidecar for Stage 5.
- Key server, per-user keys, Credential Manager (Stage 6). The sidecar gets its keys from
  the same `.env` files the app already reads.
- Installer and Node packaging for friends (Stage 7). Stage 5 packages for the owner's
  machine and runtime folder only.
- Deleting the ChromaDB container, its volume, the Redis volume or Odysseus data.

## Anti-goals

- Any silent fallback that makes search look healthy while wrong (no hash vectors, no
  empty in-memory store when the vector file is missing or corrupt).
- Re-embedding or changing the embedder order.
- Writing to production Atlas collections from tests or replays.
- Depending on the user's PATH to find Node (Stage 4 lesson 10).

## Approaches considered

### Vector store

| Option | Trade-off |
|---|---|
| **A. Exact search in the Rust core over a JSON file (chosen)** | No new database crate, short build on C:. Scanning every vector is exact, so ranking equals Chroma's at this size (35 records, ~140 KB of floats). Fine up to tens of thousands of records. |
| B. LanceDB or `sqlite-vec` in the core | Approximate or indexed search we do not need yet; large compile and disk cost on C:. |
| C. Vector store inside the Node sidecar | Least work now, but moves away from the design (store in the core) and is redone when the agent is ported. |

### Agent runtime

| Option | Trade-off |
|---|---|
| **A. Bundled `node.exe` (22 LTS, as the container) plus the agent folder with production `node_modules` (chosen)** | Same code as RC3, no bundler step, no PATH use. Larger folder (~80 MB Node plus modules). |
| B. Node single-executable application | ESM plus many dependencies needs a bundler; more risk, little gain before Stage 7. |
| C. System Node from PATH | Rejected: PATH was dropped for Explorer-launched programs in Stage 4. |

### Sessions

| Option | Trade-off |
|---|---|
| **A. Core session store persisted to a file in app data (chosen)** | Users stay signed in across restarts, as with Redis today. Small atomic writes. |
| B. Memory only | Signs the user out on every app restart: a visible regression from RC3. |

## Design

### Embedded vector store (core)

- Module `core::vectors`. One collection `cortex_docs`, stored at
  `%LOCALAPPDATA%\Nexus AI\Vectors\cortex_docs.json` (version, embedder name, dimension,
  distance `l2`, records `{id, document, metadata, embedding: [f32]}`), written by temp
  file plus atomic rename, with a SHA-256 sidecar file checked on load.
- Search: squared L2 in `f32` (what Chroma's HNSW computes), filter `metadata.userId`
  equal to the caller, sort ascending by distance, ties broken by insertion order, take `k`.
- Dimension is fixed by the first record or the import; a mismatched add is refused
  (matches Chroma's error). Metadata values stay flat (string, number, bool), as now.
- Keyed loopback routes on the core (service key required, both loopbacks), used only by
  the sidecar: add records with embeddings, query by embedding with `userId` and `k`, count
  by `userId`. The agent keeps embedding the text, so embedder choice and the ledger
  records stay unchanged. Only `vector/vectorStore.js`'s Chroma calls change; the public
  agent routes and their answers do not.
- Missing or corrupt file: the routes answer 503 `VECTOR_UNAVAILABLE` exactly where RC3
  answers it today for a missing Chroma.

### Chroma export and import

- `rust/stage5/export-chroma.mjs` (read-only): reads `cortex_docs` through the Chroma HTTP
  API with documents, embeddings and metadatas, and writes an export file plus manifest
  (count, dimension, embedder `mistral`, SHA-256). It also writes a backup of the three
  `odysseus_*` collections, so nothing in the container depends on its volume afterwards.
  The export files hold user documents: they stay outside the repo, in the runtime folder.
- Import (Rust, one command, like the Stage 4 Cookbook import): validates the manifest,
  refuses a conflicting existing store (exit 3, nothing changed), writes the store.
- Proof: a fixed set of query vectors taken from the exported embeddings is run against
  Chroma and the imported store. Report strict ordered top-3 ID matches for every
  user. The owner approved a narrow exception on 2026-12-24 for duplicate text:
  `--verify-equivalence` must confirm ownership, identical ordered document text
  from both services matching the export, and an absolute difference below
  0.00001 in squared L2 distance for each differing pair (f32 arithmetic).
  Record strict matches, equivalent results and failures separately in
  `rust/stage5/RESULTS.md` with counts only, no document text.

### Agent sidecar

- Layout: `<app dir>\sidecar\node\node.exe` and `<app dir>\sidecar\agent\` (agent source,
  `backend/shared`, production `node_modules`). Found relative to the exe, never via PATH.
- The app starts it as a fourth owned service in the existing lifecycle
  (`desktop/src-tauri/src/services.rs`), in a Windows Job Object so it dies with the app,
  and health-checks `GET /api` on `127.0.0.1:8003`. Shutdown has an overall time bound
  (Stage 4 issue 4 is not repeated here).
- Environment: built from the same `.env` files the app reads for Compose today, minus
  `REDIS_URL` and `CHROMA_URL`, plus the core vector URL. `CHAT_SERVICE_URL` becomes
  `http://127.0.0.1:8002`; `COOKBOOK_SERVICE_URL` becomes `http://127.0.0.1:8004`;
  `LOCAL_LLM_URL` and `OLLAMA_EMBED_URL` use `127.0.0.1:11434`. The 8006 TLS listener stays
  while a rollback to Stage 4 is possible.
- Logs: captured to a size-capped file in app data; only fixed diagnostic labels are shown
  in the UI (agent output can contain user data).

### Memory and rate limits

The sidecar runs with `REDIS_URL` unset, so `backend/shared/redis/redis.js` uses its
in-process maps. Memory is a cache that reloads from chat, and rate-limit windows are
60 s, so losing both on restart matches what a Redis restart does today. The "dev only"
warning text is changed to describe the desktop mode.

### Sessions in the core

`RedisClient` is replaced behind the same session interface by a store in memory plus a
file in app data (`Sessions\sessions.json`, atomic writes, expired entries pruned on load
and hourly). TTL stays 7 days. Existing Redis sessions are not imported: the owner signs in
once after the transition (a session id is a credential; copying it adds risk for no gain).

### Compose and live state

The app stops starting `agent`, `redis` and `chromadb`. The attendance proof Compose pair is
untouched. At the live transition (owner-authorized) the old agent is stopped first
(Stage 4 lesson), then Redis and ChromaDB are stopped, not removed. Volumes stay.

### Odysseus

Odysseus is not a Nexus dependency. The export keeps a backup of its collections. The
ChromaDB container is stopped, not deleted, at the transition; if Odysseus is used again it
can run its own ChromaDB from `D:\AI\odysseus\docker-compose.yml` or the stopped container
can be started by hand. Deleting the container or volume needs owner approval later.

### Rollback

`rollback\stage5` holds the Stage 4 release exe and Compose pair. Rolling back restarts
Redis, ChromaDB and the agent container. Vectors added after the transition are not in
Chroma; the rollback note gives a reverse export (store file to Chroma) and says the
owner must sign in again. The exercise needs separate owner authorization.

## Verification

- New RC3 recording `rust/app-cases-stage5`, made in the isolated `nexus-record` stack with
  synthetic users and documents (stub embedder returning fixed vectors, so ranking is
  deterministic): agent routes above, vector ingest/search/docs including the 503 path,
  rate-limit 429 shape, memory reuse across two runs, upload of a synthetic PDF, and the
  access checks 5a-6b.
- All gates from the handoff: originals 98/98, Stage 3 25/25, Stage 4 10/10 and the new
  suite, each twice with zero skipped; Rust and Node suites; fmt; strict Clippy; release
  build and hash; secret scans; attendance proof and desktop smoke in an isolated window;
  two measurement runs compared with Stage 4.

### Access checks after Redis and Chroma are gone

`frontend/scripts/verify-access-control.mjs` and `test-session.mjs` assume the old stack:
`createTestSession` writes `session:<sid>` into Redis, and steps 8, 9a and 9b check that
Redis and ChromaDB refuse commands and are closed on the LAN.

- Test sessions are seeded into the session file of an isolated profile before the app
  starts. No test-only route is added to the core.
- Steps 5a-6b stay unchanged in meaning and must pass.
- Steps 8, 9a and 9b are replaced (owner approved), by checks on what now holds
  the data: the core vector routes refuse requests without the service key, the sidecar
  on 8003 answers on loopback only and is closed on the LAN, and the session file is not
  readable through any route. The RC3 originals of 8, 9a and 9b stay recorded as the
  Stage 4 baseline.
- The script runs only against an isolated profile with its own vector and session files,
  never the live app data, so its marker documents never reach the real store. No delete
  route is needed.

## Calls made after the builder check

- **Sidecar bind:** both loopbacks (`127.0.0.1` and `::1`), like every other service. The
  agent's `app.listen(port)` binds all interfaces today, so `index.js` gets a `HOST` list.
- **Uploads:** go to `%LOCALAPPDATA%\Nexus AI\Agent\uploads` through an env variable, since
  the app folder may be read-only. Stored file names (`Date.now()-<name>`) are masked in
  the recording.
- **Health after start:** the app reports a crashed sidecar and offers Start, as it does
  for the agent container today. No automatic restart in Stage 5.
- **Port 8003 already taken** (for example the old agent container still running): the
  app does not start the sidecar and shows the fixed label "Agent port 8003 is already in use, probably by the old
Nexus AI agent container. Stop that container (for example with docker stop),
then start again". (The shorter "Agent port 8003 is in use" was replaced after
the whole-branch review.)
- **Attendance proof:** the proof window stops the app's sidecar together with the other
  live services, then starts the same set again. The proof scripts change accordingly.
- **Paths for tests:** the vector, session and upload locations all derive from
  `LOCALAPPDATA`, so `isolated-cargo.ps1` and the replay starter isolate them without new
  settings.

## Left to the builder

- Internal module layout, route paths of the core vector API, JSON field names.
- How the sidecar folder is assembled for the release build (script or Tauri resources).
- Session file format details.

## Owner gates

Live transition, rollback exercise, merge, push, any deletion, and any use of Docker for
recording (isolated `nexus-record` stack) each need separate approval.
