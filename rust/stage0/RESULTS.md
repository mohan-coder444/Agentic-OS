# Stage 0: RC3 recording results

Recorded with rust-anything 5.3.0 into `rust/app-cases/` (HTTP mode, port 18005, gateway behind an in-process proxy started by `start-rc3.mjs`).

## Cases

98 cases in `rust/app-cases/http/`, each with `.toml`, `.body` and `.effects`.

- 97 come from `rust/stage0/inputs.jsonl`. All 97 names are recorded, and none were dropped.
- 1 extra, `example-001-get-api`, which the recorder took from the `curl http://localhost:8005/api` line in `DEPLOY.md`. It is a real documented request (same as `001-gateway-api`), so it is kept.

## Record attempts

The recording was made by an earlier run that lost its network connection afterwards. How many record attempts it took is unknown. The saved config dates from 19:04 and a 98/98 replay report from 19:12. That recording was verified and kept. No re-record was done.

## Replays

| Run | Result | Time |
| --- | --- | ---: |
| Earlier run's replay (context only) | 98/98 | not measured |
| Replay A | 85/98 | 557 s |
| Replay B | 98/98 | 209 s |
| Replay C | 98/98 | 192 s |

Replay A: the replay summary reported no response mismatch; the 13 failures (087 to 106, consecutive) were all `db dump failed: exit code 1`. In those cases `dump-test-db.mjs` could not reach Atlas, so the DB state was not compared. The run was nearly three times slower than B and C, which fits a temporary network problem between this machine and Atlas. Right after it, five standalone dumps succeeded in 1.6 to 1.9 s each. B and C, run back to back with no changes, both passed 98/98. The dump script fails loudly instead of printing an empty dump, so a network blip shows up as a failure, never as a false pass.

## Normalizers

- `timestamps`: Mongo `createdAt`/`updatedAt` in responses and the `Expires=` date in logout cookies.
- `uuids`: built-in safety net. No recorded case currently depends on it.
- `objectid=[0-9a-f]{24}`: Mongo ObjectIds that are new on every run (conversations, builds).
- `upload=\d{13}-`: `POST /agent/upload` stores the file as `${Date.now()}-<name>` and returns that as `fileName`.
- `ram="available_ram_gb":\s*[0-9.]+`: live free RAM reported by cookbook `/system` and `/models`.

Created ids reused by later requests (`conv_id`, `build_id`) are flow bindings (`$flow_binding` in bodies, `{{conv_id}}` in paths). They are not wildcards.

The DB dump does its own normalization: ObjectIds become `id1, id2, …`, dates become `<date>`, and coding-agent artifact ids become `<artifact-id>`.

## Noisy cases (wildcards)

Every `[..]` traces to a known volatile value, found while researching the routes:

- Response headers that change per run: `Date`, and `ETag`, which Express computes as a weak hash of the body, so it changes whenever the body has an id or timestamp.
- Cookbook `/system` and `/models` report live hardware (`services/cookbook/hwfit/hardware.py`). `available_ram_gb` changes between runs, and GPU and RAM differ per machine. The value is cached for 24 h inside one process, so it is stable within a run but not across runs.
- `POST /agent/upload` stores the file as `${Date.now()}-<originalname>` (`config/multer.js:15`) and returns that as `fileName`.

The wildcards per case:

- **`etag` header, 72 cases** (every Express JSON response): weak ETag hashed from the body, which changes when ids or dates change. Cookbook responses (uvicorn) send no ETag.
- **`createdAt`/`updatedAt`, body**: 035, 036, 037 (conversations), 052, 053, 054 (builds).
- **`Expires=Thu, 01 Jan 1970 [..] GMT`, `set-cookie`**: 019, 021 (logout clears the cookie). The fixed epoch time `00:00:00` is matched by the timestamp normalizer. It is harmless.
- **`fileName` upload prefix, body**: 080.
- **`available_ram_gb`, body**: 102, 103.

`GET /agent/ledger` (071) is recorded on a fresh agent process, before any LLM call. It is deterministic and needs no mask.

## Outbound and secrets

- Secret scan (`rust/stage0/secret-scan.mjs`): 18 secret values read at run time from the test-root `.env` files and `serviceAccountKey.json` (full Mongo URIs and their credential parts, JWT/Redis secrets, non-empty keys) were searched literally in all 298 files under `rust/app-cases/`. Result: 0 matches. The script prints only counts and matching file names, never values.
- Model replies: the only recorded model reply is `078-agent-run-local`, `"aiResponse":"stub:5227eb224c98"`, which has the stub's format. `092` returns the app's own "local model did not return a usable build" error, also against the stub.
- URLs: the only URL in any recorded file is `http://localhost:4321` (CORS origin in 004). No file mentions pollinations, duckduckgo, tavily, groq.com, openrouter.ai, amazonaws, anthropic.com or openai.com. `/agent/models` (073) lists provider model ids from static config, with no URLs.
- The stub keeps its request log in memory only, and `start-rc3.mjs` does not print it, so the log itself was not inspected. The record override points every model URL at the stub (`host.docker.internal:18434`), and the inputs avoid the image/search agents and their keyword triggers (see EXCLUDED.md).
- The stub binds 0.0.0.0 during recording (LAN-reachable); a loopback bind is a candidate for Stage 1 if containers can still reach it.

## Environment-bound parts

- The session cookies in the recording are HS256 tokens signed with the test root's `JWT_SECRET`. Rotating `JWT_SECRET` requires a re-record.
- Cases 102 and 103 pin this laptop's hardware (`cpu_name`, `total_ram_gb`, the fit list). They replay only on this laptop. A failure there on another machine is environmental, not a gateway difference.
- ObjectId-shaped values and timestamps are normalized everywhere, so a pass does not prove id handling. Stage 1 must test id handling separately.
- `composeEnv` in `record-env.mjs` pins `FRONTEND_URLS=http://localhost:5173,http://localhost:4321` and `CROSS_SITE_COOKIES=false` (the base compose defaults), so a caller's shell cannot change CORS (004) or cookie attributes (019, 021).

## Replay

1. Start Docker Desktop.
2. Set `NEXUS_TEST_ROOT` to the test root: the checkout whose `.env` files, `serviceAccountKey.json` and auth-service `node_modules` the scripts read. Default: `D:/MY PROJECTS/CLG projects/Multi Agentic platform/1.cortexAI`.
3. Check that `<NEXUS_TEST_ROOT>/backend/services/auth/serviceAccountKey.json` exists and is a file.
4. `node rust/stage0/prebuild.mjs` to build the `nexus-record-*` images.
5. `$env:RUST_ANYTHING_COMMAND_TIMEOUT = "300"`
6. From the repo root: `rust-anything app replay .` (the repo argument defaults to `.`, and the recording is read from `<repo>/rust/app-cases/`).
7. `node rust/stage0/reset-test-db.mjs` afterwards, to remove the stack and its volumes.
8. After any re-record, `node rust/stage0/secret-scan.mjs` (expect 0 matches).

The unit tests, `node --test "rust/stage0/*.test.mjs"`, also need `NEXUS_TEST_ROOT`: `jsonwebtoken` and `mongoose` are resolved from there when this checkout has no auth-service `node_modules`.

## Excluded routes

See `rust/stage0/EXCLUDED.md`.

## Timings

- Replay of 98 cases: 192 to 209 s normally, 557 s during the Atlas slowdown.
- `dump-test-db.mjs` standalone: 1.6 to 1.9 s.
- `reset-test-db.mjs` with the stack up (compose down -v plus dropping 4 collections): 14.7 s.

## Windows notes

- Rust Anything stops the server with `taskkill /T /F`, so `start-rc3.mjs` holds port 18005 as an in-process TCP proxy that dies at once. The containers stay up until the next `reset-test-db.mjs`. After any record or replay, run `node rust/stage0/reset-test-db.mjs` to remove the stack and its volumes.
- Set `RUST_ANYTHING_COMMAND_TIMEOUT=300` in the shell. The default is too short for compose up and down.
- Preflight: `<NEXUS_TEST_ROOT>/backend/services/auth/serviceAccountKey.json` must exist as a file. Otherwise Docker creates a directory at the bind-mount path.
- Build the `nexus-record-*` images before recording (`node rust/stage0/prebuild.mjs`). A cold build inside the 180 s ready window times out.
- `rust/app-cases/replay-report.md` is rewritten by every replay and is gitignored (`rust/app-cases/.gitignore`).
- `core.autocrlf=true` here, so `rust/app-cases/.gitattributes` marks every file `-text` to keep the recorded bytes unchanged on checkout.

74 of the 98 cases contain at least one wildcard: 72 with an ETag (7 of them, 035–037, 052–054 and 080, also have body wildcards, and 019 and 021 also have the cookie date), plus 102 and 103 (cookbook, RAM only).
