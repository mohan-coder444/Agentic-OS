# Task 5 fix round 2

## Diagnosis and changes

- The previous default-parallel run timed out seven child processes that each started the full agent service; the serial full suite passed 104/104. This points to startup contention from repeatedly importing the heavy service, not a bind logic failure.
- Extracted host parsing and listener setup into `backend/services/agent/config/host-listen.js`. `index.js` uses the production helper and retains the real service startup smoke test.
- Moved host parsing, dual-bind, duplicate, no-LAN, malformed-host, and partial-bind checks to the lightweight `fixtures/listen-agent.fixture.js`, which calls the same production binding helper. The full agent is now spawned only once.
- Child environments use a small OS-variable allowlist, explicitly set empty `HOST` for the real smoke test, and ignore child output instead of capturing stderr. No default test concurrency change.

## Verification

- RED: focused test failed as expected because the new production helper did not yet exist (`ERR_MODULE_NOT_FOUND`).
- First GREEN attempt: focused tests passed; full run discovered the fixture under `test/` as a test and reported 104 pass, 1 fail. Moved the fixture outside the Node test-discovery directory.
- `node --test index.test.mjs`: 8 passed, 0 failed (about 3.1s).
- `npm test --prefix backend/services/agent`: 104 passed, 0 failed, 0 skipped (about 5.0s), default concurrency.
- `git diff --check`: clean; only existing LF-to-CRLF normalization warnings.
- No compose, live service, external dependency, Docker, or Rust build actions. C: had about 14.4 GiB free after verification.

## Remaining concerns

- The real-agent smoke test has a bounded 45s connect timeout because prior load pushed startup beyond 10s; the lightweight bind tests use bounded 5s/10s process-exit timeouts.
