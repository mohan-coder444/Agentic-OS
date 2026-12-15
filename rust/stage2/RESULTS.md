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
behavior: every case except the hardware-bound 103 matched byte-for-byte.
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
  `19 secrets checked, 0 matches in 298 files`.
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
