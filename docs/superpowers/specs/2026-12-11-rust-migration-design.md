# Nexus AI: Rust migration design

Date: 2026-12-11 · Base: `main` at `4e9dfd3` (RC3, v1.0.1) · Branch: `rust/migration-design`

## Why

The owner wants lower memory use, a single installer, faster responses, and better overall
performance and efficiency. The measured baseline (below) shows that memory and installation are
dominated by Docker Desktop and Electron, not by the services' own code. The model's answer time
is dominated by Ollama, which this migration does not change.

## Measured baseline

Measured 2026-12-11 on the development laptop: Ryzen 7 8845HS, 15.3 GB RAM, Windows, Docker
Desktop 4.88.1, RC3 portable build, `qwen2.5-coder:3b` on the GPU.

| What | Result |
|---|---|
| Docker Desktop, idle (Linux VM + Docker app) | ~3.4 GB (VM 2.9–3.1 GB, app 0.74 GB) |
| 7 containers | 294 MB: agent 137, auth 43, Cookbook 39, chat 37, gateway 20, ChromaDB 12, Redis 6 |
| Desktop app, Electron, 5 processes | 408 MB working set; window shown in 11.6 s cold |
| Gateway `/api` round trip | 2.6 ms median, 4.1 ms p90 (30 requests) |
| Gateway → Cookbook `/api` | 5.3 ms median |
| Ollama, 96 tokens | 1.8 s warm (~60–64 tokens/s); 10.2 s cold (8.4 s model load) |
| Installer | 117 MB setup, 106.5 MB portable |
| Free RAM with stack + app + model running | 360 MB |

## Target estimates

Estimates from typical Tauri and Rust server sizes, to be replaced by measurements at each stage.

| | Today | After Stage C | After Stage A |
|---|---|---|---|
| RAM excluding Ollama | ~4.1 GB | ~3.9 GB | ~0.3–0.5 GB |
| Installer | 117 MB | ~10–30 MB plus the existing services setup | ~50–90 MB with a Node agent helper; ~15–30 MB once ported |
| App start | 11.6 s plus Docker | ~1–3 s, Docker still required | ~1–3 s, no Docker |
| Request overhead | 2.6–5.3 ms | unchanged | under 1 ms |
| Model answer | 1.8 s warm | unchanged | unchanged |

## Goals

- One Windows installer that runs Nexus without Docker for everyday use.
- About 3.5 GB less RAM in normal use on the reference laptop.
- App start under 3 s to a usable window.
- The same features and user-visible behavior as RC3, checked against recordings of RC3.

## Non-goals

- Rewriting the React frontend. Tauri displays it as-is.
- Making model output faster. Ollama does that work.
- Moving user and chat data off MongoDB Atlas (decided: keep Atlas for now).
- Changing attendance rules, models, or limits.
- Laya, Needle, Azure, hosted tester access: all stay paused.

## Anti-goals (a failure even if it runs)

- Any change in attendance safety: generated code must still run only inside the sandbox, at most
  two proposals per edit, pinned `qwen2.5-coder:3b`, no paid fallback, trusted verification before
  promotion, and an unchanged saved state on rejection.
- A renderer that gains more than the nine bridge actions RC3 exposes.
- Lost or rewritten user data in Atlas.
- A release with no way back to RC3.

## Constraints

- Windows x64 first; WebView2 is present on Windows 10/11.
- Data stays in the existing Atlas cluster with its current collections and document shapes.
- Firebase sign-in stays; ID tokens are checked against Google's public signing keys (there is
  no official Firebase Admin SDK for Rust).
- Ollama stays a separate install on `127.0.0.1:11434`.
- Only synthetic records in tests and proofs.
- The RC3 branch, the original checkout, and the uncommitted router-shadow files are not touched.

## Approaches considered

| Approach | Trade-off | Decision |
|---|---|---|
| A. Tauri window + one in-process Rust backend, no Docker for normal use | Only option that meets every goal; most work | **Chosen** |
| B. Port each service to Rust, keep Docker | Smaller containers, but Docker's ~3.4 GB and the separate setup remain | Rejected |
| C. Replace Electron with Tauri only | Fast, smaller installer, but the backend memory cost stays | **Chosen as A's first stage** |

The owner chose A, built as C first.

## Architecture at the end of Stage A

```
Nexus.exe (Tauri)
 ├─ WebView2  → React frontend, unchanged, talks to 127.0.0.1:<port>
 ├─ Rust core (one process)
 │   ├─ commands: the nine RC3 bridge actions
 │   ├─ HTTP server (axum) on loopback: /auth /chat /cookbook /agent
 │   ├─ in-memory sessions, rate limits, conversation memory   (replaces Redis)
 │   ├─ embedded vector store                                  (replaces ChromaDB)
 │   └─ Atlas client (mongodb crate)
 ├─ agent helper: bundled Node sidecar, removed when the agent is ported
 └─ Docker: started only to verify an attendance build
Ollama (separate install)

Key server (hosted by the owner, invited testers only)
 ├─ checks Google sign-in and the invite list, applies per-friend limits
 ├─ holds Atlas credentials and paid API keys
 └─ forwards Atlas and paid-model requests
```

An invited friend's app talks to Atlas and paid models only through the key server. A user with
their own keys talks to them directly. Both use the same HTTP API inside the Rust core.

The HTTP paths, request bodies, response bodies, status codes, and cookies stay identical, so the
frontend does not change. Sessions and rate limits held in memory reset when the app restarts,
which suits a single-user desktop app; a signed-in user signs in again after a restart, as with a
Redis restart today.

## Stages

Each stage ships on its own, keeps the previous build as the way back, and is checked against
recorded RC3 behavior before it replaces anything.

0. **Record RC3.** Record each service's HTTP behavior and the desktop proof with synthetic data:
   requests, responses, status codes, cookies, and effects on Atlas (using a separate test
   database in the same cluster). This recording is the definition of "same behavior".
1. **Stage C: Tauri shell.** Replace Electron. The nine bridge actions become Rust commands with
   the same names and results. Docker control, browser sign-in, and the attendance verifier move
   to Rust. Rerun the 29-step desktop proof and all 12 verifier checks.
2. **Gateway into the core.** The Rust core serves the gateway routes and forwards to the existing
   containers. Redis stays for now (see Builder decisions).
3. **Auth, then chat.** Port each service into the core, replay its recording, then stop its
   container.
4. **Cookbook.** Start with the scoring pilot (`hwfit.fit.analyze_model`), then the HTTP layer
   and downloads. Replay its recording.
5. **Agent service.** Bundle it as a Node sidecar first so Docker can go away. ChromaDB moves to
   the embedded store, with a one-time re-index of each user's documents. Port agent features to
   Rust where libraries allow; keep the sidecar for the rest.
6. **Key server.** A small Rust service the owner hosts: Google sign-in check, invite list,
   per-friend usage limits, and forwarding of Atlas and paid-model requests. The desktop app
   chooses per user between the key server (invited) and the user's own keys. No key or Atlas
   credential appears in the installer, the app's files, or its network traffic to the friend's
   machine.
7. **Single installer.** Remove the Docker requirement from normal use. Docker is checked only when
   the user verifies an attendance build. Before the archive branch is used as the only web copy,
   the web build is confirmed to still build from it.

## Owner decisions

- **Data:** keep MongoDB Atlas for now.
- **Who gets the installer:** the owner and invited friends, for testing. No secret ships inside
  the installer.
  - **Invited friends** sign in with Google. The app sends their Atlas and paid-model requests to
    a small key server the owner hosts. The server holds the Atlas credentials and paid API keys,
    checks the invite list, and applies a per-friend usage limit. The owner can remove a friend at
    any time. Keys never reach a friend's machine, and friends never connect to Atlas directly.
  - **Everyone else** enters their own keys on first run, stored in Windows Credential Manager.
  - **Local Ollama features** need no keys and work for everyone.
  - The key server is a deliberate, scoped exception to the pause on hosted access. It serves only
    invited testers. Azure stays paused.
- **Web version:** retired. Before any code is removed, the RC3 web and Docker deployment is kept
  as a separate archive branch and tag (`archive/web-rc3`, at `4e9dfd3`). Later stages delete the
  Node and Python code they replace.

## Builder decisions (proposed, owner may override)

- **Replay bar.** During replay, Ollama and paid providers are replaced by a local stub that
  returns recorded answers, so model text is identical. Session IDs, job IDs, timestamps and JWT
  expiry are masked; status codes, headers, cookie attributes, JSON shape and Atlas effects must
  match exactly.
- **Shared state during the move.** Redis stays until the last service that writes to it is
  ported. Stage 2 forwards requests only; sessions move into the core with auth (Stage 3), and
  rate limits and conversation memory move with the agent (Stage 5). Docker therefore stays until
  Stage 5.
- **Vector data.** Chroma is exported one last time while Docker still runs: stored documents,
  their embeddings, and which embedder made them. The embedded store imports them as-is, with no
  re-embedding, so search results stay the same. The embedder choice (Mistral first, then Ollama
  `nomic-embed-text`) stays as in RC3.
- **Cookbook on native Windows.** The native build reads the real hardware, including the AMD
  Radeon 780M that Docker could not see. Its replay uses pinned synthetic hardware profiles, not
  the live probe. Downloaded models and the registry are copied once from the Docker volumes.
  vLLM and SGLang are Linux-only, so they are hidden on Windows, following the code's existing
  rule of hiding backends a machine cannot serve.

## Verification at every stage

- Recorded RC3 behavior replays at 100% for each ported part, under the replay bar above.
- The 29-step desktop proof and 12 attendance verifier checks pass after Stage C and after each
  later stage.
- RAM, start time, and request latency are remeasured with the same method as the baseline, and
  the estimate table is replaced with measured numbers.

## Left to the builder

- Choice of embedded vector store crate, provided it supports the current search behavior.
- Choice of in-memory cache structure for sessions and rate limits.
- Choice of JWT/JWKS crate for Firebase token checks.
- Internal module layout of the Rust core.
- Installer tooling within Tauri's supported bundlers.

## Open items

- Which agent features have no Rust library (LangChain chains, PDF/PPT generation, Bedrock).
  Resolved during Stage 5 research; those stay in the sidecar.
- Whether the attendance runner image is bundled or built on first verify.
- Where the key server is hosted (a free tier is preferred), and the per-friend usage limit.
