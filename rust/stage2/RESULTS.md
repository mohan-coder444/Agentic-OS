# Stage 2 (Task 3): standalone Rust gateway and RC3 replay

The Rust gateway module now ships as the standalone `nexus-gateway` binary
(`desktop/src-tauri/src/bin/nexus-gateway.rs`), started for replays by
`rust/stage2/start-rust-gateway.mjs` against the same `nexus-record` stack
the Stage 0 recording used, minus the Node gateway container. RC3's 98
recorded cases in `rust/app-cases/` were replayed first through the
original Node gateway with the new service key, then twice through the
Rust gateway.

## Case 103 ruling

`103-cookbook-models` is hardware-bound (owner ruling, 2026-12-15): the
cookbook ranks models by the Docker VM's free RAM at request time
(`hwfit/hardware.py` MemAvailable -> `fit.py` `available_ram`), so its
top-5 model list differs from recording time while the ranking code and
catalog are unchanged. Acceptance: the other 97 cases must match exactly,
and 103 may differ only inside `models`. The recorded outcome for 103 in
each run below is a body difference inside the model list (its system
object and the model objects' key sets unchanged), verified by
`rust/stage2/check-case-103.mjs` against the replay `--json` output:
`103: shape ok`. The tool's `--json` failures carry no status/body fields,
so the checker takes the actual body from the body problem's diff detail
and requires no non-body problem fields (status/headers matched). The
checker also requires a complete run (`total` 98, `passed`/`total`
numbers, `failures.length === total - passed`) with 103 as the only
failure — or a clean 98/98 — and compares top-level, `system` and
per-model key sets recursively against the recording. Rechecked against
the saved reports from these runs: the two final runs still print
`103: shape ok`; the pre-fix attempt-1 report is now rejected (103 not
the only failure), as it should be.

## Replays

| Run | Result | Time |
| --- | --- | ---: |
| Original (Node gateway, keyed services) | 97/98, only 103 model-list | 223.7 s |
| Rust gateway, attempt 1 (before charset fix) | 74/98 | 430 s |
| Rust gateway, attempt 2 (final binary) | 97/98, only 103 model-list | 263.6 s |
| Rust gateway, attempt 3 (final binary) | 97/98, only 103 model-list | 299.3 s |

Each replay was followed by `node rust/stage0/reset-test-db.mjs`.

The original-gateway result confirms the service key changes no RC3
behavior: every case except the hardware-bound 103 matched under the replay
comparison (recorded `[..]` wildcards stand in for volatile values; for
example every gateway response's ETag).
Attempts 2 and 3 through the Rust gateway are identical in outcome: all
97 non-103 cases match exactly, twice.

## Mismatch found and fixed

Attempt 1 failed all 24 cookbook cases (100-124 except signed-out 101) on
one header: recorded `content-type: application/json; charset=utf-8`,
Rust gateway passed the upstream `application/json` through unchanged.

Cause: express-http-proxy copies upstream headers through Express 5's
`res.set()`, which expands Content-Type via `mime.contentType()` and
appends `; charset=utf-8` to textual types carrying no charset. The
Node services already send a charset; the cookbook (Starlette) sends
bare `application/json`.

Fix: `express_content_type()` in `desktop/src-tauri/src/gateway/proxy.rs`
applies the same expansion when copying upstream response headers
(`text/*`, `application/json`, `application/javascript`,
`application/manifest+json` gain the charset; a type already carrying
one, or a binary/unknown type, passes unchanged). Regression test:
`upstream_bare_content_type_gets_express_charset` in
`desktop/src-tauri/tests/gateway.rs` (bare JSON, bare text, existing
latin1 charset). Attempts 2 and 3 above ran the rebuilt binary and pass.

## Also in this change

- `rust/stage0/prebuild.mjs`: builds with `--profile legacy-gateway` so
  the Node gateway image is prebuilt (Step 0 of the task).
- `desktop/src-tauri/Cargo.toml`: `[[bin]] name = "nexus-gateway"`.
- `rust/stage2/start-rust-gateway.mjs`: record stack without the Node
  gateway, direct per-service readiness on 18101-18104, the Rust gateway
  on 18006, fixed sessions, the 18005 byte proxy, model stub on 18434.
- `rust/stage2/check-case-103.mjs`: shape checker for the ruling above.

## Secrets and leftovers

- Secret scan (`node rust/stage0/secret-scan.mjs`, existing `KEY` pattern
  already covering `NEXUS_SERVICE_KEY`, so no scan change was needed):
  `19 secrets checked, 0 matches in 298 files`. The scan covers the recorded
  fixtures under `rust/app-cases` only, not the whole repository.
- Leftovers after the final reset: no `nexus-record` containers, no
  `nexus-gateway` process, ports 18005/18006 free, and the real
  `1cortexai` stack untouched (7 containers).

## Checks

- `cargo test --locked` — pass; `cargo fmt --check` — pass;
  `cargo clippy --locked --all-targets -- -D warnings` — pass;
  `node --test "rust/stage0/*.test.mjs"` — 31 pass, 0 fail.

Note: the first release build in this worktree needed `frontend/dist`
(build.rs release guard); it was produced with
`node desktop/build-tauri.mjs --frontend-only` using the test root's
dependencies. `frontend/dist` and `node_modules` are gitignored; nothing
from that build is committed.

# Stage 2 (Task 5): proof and measurements through the in-app gateway

Date: 2026-12-16. Build: release exe from `645fa1f` (Tasks 1-4), 18,986,496
bytes. Test scripts: `dc5f6f3` (proof), `774ef88` (measurement).

## Switching the real stack

The owner's first "Start services" used the original checkout as the project
folder. That folder has the old Compose file: it recreates the Node gateway
and publishes no host ports for the four services, so the app reported
"The auth service is not running." (auth answered 200 inside Docker, and the
Windows probe on 127.0.0.1:8001 was refused). Nothing was lost: the original
`.env` hash, all volumes and all seven containers were intact. This was an
instruction error, not an app fault, but it shows the folder must hold the
Stage 2 Compose file.

Recovery used `D:\AisOS-projects\Nexus-Stage2-Runtime`: the Stage 2
`docker-compose.yml` copied byte-for-byte, an override that names the project
`1cortexai`, pins five locally built images `nexus-stage2-local-*:645fa1f`
(layers identical to the replay images) and mounts the original Firebase key
read-only, plus symbolic links to the original `.env` files. Docker's dry run
showed `rm -sf gateway` removing only the old gateway and `up -d` recreating
only auth, chat, agent and cookbook; redis and chromadb config hashes matched
the running containers. The owner then chose that folder and clicked Start
services.

Verified afterwards (controller, not the implementer):

- six `1cortexai` containers, no gateway container; redis (`04d0a9fb3a0e`) and
  chromadb (`b2e3776f1e4b`) unchanged; agent, auth, chat and cookbook
  recreated on the Stage 2 images;
- 8001-8004 published on `127.0.0.1` only; `GET /api` returns 200 on each;
- unkeyed `GET` on `/auth/me` (8001), `/conversations` (8002),
  `/agent/health` (8003) and `/hardware` (8004) returns 403;
- port 8005 held by `nexus-ai-desktop` on `127.0.0.1` and `::1`;
- original root `.env` hash prefix `94D8456D257DA576` unchanged throughout;
  no `.env.tmp*` file left in the project folder.

Not confirmed: whether Google sign-in worked after the switch (the owner has
not reported it).

## Desktop proof: 29 PASS / 0 FAIL / 0 BLOCKED

`NEXUS_TAURI_EXE=<release exe> NEXUS_TEST_ROOT=<original checkout>
NEXUS_PROJECT_FOLDER=<Nexus-Stage2-Runtime> node
frontend/scripts/verify-desktop-attendance.mjs`, first attempt, warm
`qwen2.5-coder:3b`. Step names and order are identical to the Stage 1 proof
(`rust/stage1/desktop-proof.json`); the 12 shared checks passed. The rejected
Present edit left the published snapshot byte-identical (244 bytes). The proof
now seeds each disposable profile's `settings.json` with the project folder
and requires the four services plus a free port 8005 before launch; the app's
own gateway answers `/auth/me` before sign-in. The real profile
(`%APPDATA%\nexus-ai-desktop`) was not changed by the run.

Leftovers: about 22 proof profile folders from 2026-12-16 and roughly 200
older ones remain in `%TEMP%` (`nexus-attendance-*`); not removed without
permission.

## Measurements (Tauri, in-app gateway, six containers)

`pwsh rust/stage0/measure.ps1 -Phase running -Shell Tauri -App <exe> -Gateway
http://127.0.0.1:8005 -ExpectedContainers 6 -ProjectFolder <runtime folder>`.
Fresh temporary profile per launch, 12 s settle, 30 requests on one
keep-alive connection after one warm-up. The gateway is timed after the
memory readings, and only after the listener on 8005 is shown to belong to the
launched process.

| | Stage 2 run 1 | Stage 2 run 2 | Stage 1 Tauri (run 1 / 2) |
|---|---|---|---|
| App RAM, working-set sum (MB) | 413.1 | 411.7 | 420.1 / 416.6 |
| App processes | 7 | 7 | 7 / 7 |
| Time to window (s) | 1.90 | 0.60 | 1.63 / 0.55 |
| Gateway median / p90 (ms) | 0.2 / 0.3 | 0.2 / 0.2 | 1.8 / 3.3, 1.5 / 2.4 |
| Containers (MB) | 266.5 | 268.1 | 308.3 / 309.4 |
| Docker running / vmmemWSL (MB) | 1453.0 / 1224.4 | 1446.9 / 1220.6 | 1592.0 / 1162.8, 1510.0 / 1075.3 |
| Free RAM all running (MB) | 2161 | 2245 | 2848 / 3010 |
| Containers running | 6 | 6 | 7 |

What this shows:

- Container memory fell about 41 MB (309 to 267 MB) because the Node gateway
  container is gone. This is the one change Stage 2 should cause, and it
  appears.
- The app's working set did not grow although it now contains the gateway
  (about 412 MB against 418 MB). It is not a saving; the difference is within
  the Stage 1 run-to-run spread.
- Gateway `/api` median fell from about 1.6 ms to 0.2 ms. These are different
  requests than a chat call; it is a small-request figure only.
- Free RAM and the WSL VM reading are not better than Stage 1 (free RAM 2.2 GB
  against 2.8-3.0 GB; vmmemWSL 1.22 GB against 1.08-1.16 GB). The VM figure
  drifts with uptime (about 30 h now, against about 5 h then), the model and
  other Windows tenants. These readings do not support a claim of lower
  total RAM, and no such claim is made. Docker and the model remain the bulk
  of the footprint, as Stage 1 said; Stages 4-5 address them.
- Run 1 was the first launch since the previous day (89,508 s since the last
  measured launch, `coldStart: true`), which explains 1.90 s against 0.60 s.
  Run 2 followed 36 s later.
- Profiles are not matched with Electron; compare only with Stage 1's Tauri
  readings, which used the same method.

Disclosure: the first measurement attempt (against the script as it was)
aborted before launching anything, because it probed port 8005 before the app
existed. The script was changed and reviewed (two review rounds; the first
found that a port check failed open and that the script did not confirm the
responder was the app it launched). Both fixes are in `774ef88`.

## Review notes

Task 4 needed one fix round (the `.env` temporary copy was not removed when
the write failed; fixed with three smaller items). The proof change (`dc5f6f3`)
was approved with four Minor items not fixed: the settings seed runs outside
the main `try`, only 127.0.0.1 is probed for 8005, the 30 s poll can overshoot
by one 3 s attempt, and the test doubles for `fetch` are thin.

## Whole-branch review and the final build

An independent review of the whole branch (`24c2a88..443c74d`) found no
Critical issue and four Important ones, each confirmed against the code:

1. the `.env` key writer would have replaced a symbolic link with a regular
   copy (the Stage 2 runtime folder links its `.env` files to the originals;
   the key was already present, so nothing was written);
2. choosing a different project folder left the previous folder's gateway
   secrets active until Start services or a restart;
3. the Rust gateway added a 300 s wait limit for upstream headers that RC3
   never had, which could race the agent's own 300 s local-model limit;
4. Stop services failed with a Compose error when the service key was not yet
   in `.env`.

All four were fixed in `ca0c8f1` and re-reviewed with no remaining findings:
the writer follows the link to the real file; a new folder reloads the
gateway, or clears it when that folder cannot load; the limit is removed; and
Stop passes a placeholder key to the Compose child process only when the
folder has none (Compose gives the process environment priority over `.env`,
and `stop` never recreates containers, so the placeholder cannot reach a
container). `cargo test --locked`: 223 passed, 1 ignored (the real-Docker
verifier); `cargo fmt --check` and `cargo clippy -D warnings` clean.

The proof and the measurements above were taken on the `645fa1f` build.
Because the fixes touch the gateway, folder handling and Stop, both were
repeated on the `ca0c8f1` build (18,981,888 bytes):

- Desktop proof: 29 PASS / 0 FAIL / 0 BLOCKED, step names and order identical
  to the Stage 1 proof, same warm model.
- One measurement: app working set 409.3 MB (7 processes), time to window
  1.09 s (1,844 s after the previous launch, so `coldStart` reads true),
  gateway median 0.2 ms / p90 0.3 ms, containers 277.8 MB (six), free RAM
  2,235 MB. The Docker VM reading rose to 1,363 MB (earlier 1,221-1,224 MB),
  the machine having run longer and the model being resident; the container
  figure rose by about 10 MB over the earlier readings. This is within the
  drift seen between any two readings, and the claim stays as written above:
  fewer containers and a smaller container total than Stage 1, with no claim
  about total RAM.

Findings noted but not fixed (Minor): an `OPTIONS` request that is not a real
preflight also gets a bare 204; `FRONTEND_URLS` from the environment files is
not read (the Rust gateway allows only `localhost:5173` and `localhost:4321`;
the owner's root `.env` lists a third origin, which only matters for a
deployed web frontend, now archived); health probes go to the services
directly, not through the gateway; the JWT and Redis protocol code is
hand-written rather than using the `jsonwebtoken` and `redis` crates named in
the plan; the case-103 checker compares nested arrays only up to the shorter
length; the cookbook key test is a script, not a pytest test; the Tauri smoke
now reports the two live-session steps as skipped.

## Still open

- Local integration into `rust/migration-design`.
- Owner confirmation that Google sign-in works on the Stage 2 folder.
- A stopped container from an unrelated project (`nexusocismoke…-gateway-1`)
  exists; it was left alone.
