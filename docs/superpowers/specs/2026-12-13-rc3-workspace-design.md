# Nexus RC3 workspace upgrades

Base: `4e9dfd3`, separate `feature/rc3-workspace-upgrades` branch, 2026-12-13.

## Outcome

Make local Auto useful, bring third-party instructions and MCP tools into the workspace, and let a signed-in user return to an app, change it and keep their records. Preserve RC3's Google session, old web builds and independently verified desktop attendance flow. Use synthetic test data and local inference. No paid fallback for the new workflow, publishing or changes to the Rust parity baseline.

## Approaches

The owner chose an isolated RC3 feature branch over modifying the live pre-RC3 checkout or delaying features until after Rust. RC3 includes the attendance verification pattern, but the existing verifier deliberately accepts only reviewed attendance sources. Keep its allowlist, two-proposal cap and checks intact.

For new projects use a constrained data-app generator, rather than unrestricted npm installs and host execution. It gives browser and desktop users a real form, record list, filtering, persistent API and portable Node source. It cannot express arbitrary frameworks or arbitrary server programs. Standalone site generation remains available. Prefer per-user, explicitly selected skill instructions and operator-configured MCP servers to importing executable packages or accepting arbitrary server commands from the browser.

## Interfaces and behavior

1. **Auto.** Run a pinned, offline Laya model once per Python process. Use the earlier six-label question and typed-decisions checkpoint (67/80 in existing held-out report). Configure a local endpoint in development; opt in on other installations. Only Auto consults it; explicit selections win. Busy, invalid, low-confidence, oversized or timed-out decisions take the existing fallback, respecting local-only restrictions. Capture latency, label and fallback reason without the prompt. Surface the decision source. Keep routing separate from verification.
2. **Skills.** Add a searchable Skills library with built-in examples, local `SKILL.md` file import, frontmatter/body preview, explicit save, enable/disable and removal. Persist per account. Select instructions visibly for Chat and Build. Pass bounded text as context separate from the user request; scripts, permissions and linked files are never installed or executed. Unsupported companion files are identified as such. Switching accounts clears active context.
3. **MCP.** Provide a hub of operator-configured Streamable HTTP MCP endpoints with server-side credentials, per-server tool allowlists, per-user connection controls, discovery, argument review and explicit invocation. Supply a working offline example for development. Show bounded tool results and errors, and allow deliberate attachment as context to Chat or Build. No ambient tool calls, arbitrary URLs, shell commands or silent retries of tool writes. Respect local-only mode. Authenticate each service request through the gateway.
4. **Build → Data app.** Keep Website and desktop Attendance. Generate a validated data-app definition with a pinned local Ollama coding model; support text, numeric and choice fields. Deterministically produce multiple inspectable, downloadable files including browser UI and runnable Node API. Run the trusted runtime against owner/project-scoped records via Nexus. Isolate preview scripts from the parent origin and secrets. A preview must actually exercise the API. Check schema, rendered files, backend operations and browser behavior independently of the model. Show check names and failures. No untrusted script execution in services.
5. **Second change.** Start from the saved definition and revision. Additive changes preserve field identifiers, choices and existing data. Block incompatible changes, stale saves and failed or incomplete checks. Keep the previous verified version runnable on failure. Show revision history, permit reopening and bounded retry, and keep user-visible records separate from synthetic verification records. A model cannot declare success.

## Implementation decisions after review

- Use `laya-typed-decisions` revision `4d97aac55f30519d9a992818523e81cd33eedc94`, weights SHA-256 `4fa56de72383a9d3efa9cfa78955733c81b9fc8067a587ca4beb82c78107a24e`. Accept a configured local model directory. The reference loader and six-choice question are in `D:/AisOS-projects/temp-ais/laya-experiment/{predict.py,routing-config.json}`; bring the needed configuration into this branch, not the weights.
- Both browser and desktop use the same Data app UI. Nexus runs a fixed record service and fixed preview code parameterized only by the validated definition. Downloaded standalone API runs separately on loopback. Never execute generated source inside Nexus. Desktop Attendance stays independent.
- Preserve existing field IDs and types. Allow label edits, new optional fields and added choices. Reject hiding/removing fields, dropping choices or introducing required constraints. Records keep their original keys.
- Operators supply endpoints and credentials by server environment at startup; users choose from that list and review each invocation. No admin UI required.

## Proof

Run service tests and frontend production build. Confirm automatic routing via a local model and offline fallback; test malformed skill inputs, credential isolation, MCP discovery, approval, errors and account boundaries. Exercise a tracker through create, save, reopen, filter change and restart; verify prior records and rejection of a stale/invalid edit. Check a second user cannot read the first user's data. Report fixture tests separately from live local inference, and explain any unverified environment-dependent steps. Run the branch on separate development ports.

Builder chooses component layout matching existing Nexus primitives, endpoint names, storage implementation, package versions, time and size bounds, and local port numbers. Precise framework support outside this first data-app family is deferred.
