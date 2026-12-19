# Stage 4 design: Cookbook in the Windows app

Date: 2026-12-19 · Base: `rust/migration-design` at `a139b4d` · Branch: `rust/stage-4-cookbook`

Parent: `docs/superpowers/specs/2026-12-11-rust-migration-design.md`, Stage 4 and
“Cookbook on native Windows”. Acceptance: `docs/superpowers/plans/2026-12-11-rust-migration-roadmap.md`, row 4.

## Outcome

Nexus should recommend models for the computer running Ollama, preserve existing model
selections and let the owner download, configure and run models after the Python service
stops. The owner approved doing scoring and reads first, then downloads and Ollama
writes, and delegated the import choice. The decisions below are my calls unless attributed.

Keep the existing React screens, gateway paths and agent behavior. The final everyday
stack has three containers: agent, Redis and ChromaDB. Keep the Stage 3 desktop, Python
service, images, volumes and configuration available for rollback. Measure the result;
one fewer container alone says little about total RAM.

No changes to Atlas collections, sessions, vector storage, paid providers, the key server,
the archived web build or attendance policy. No Python runtime in the shipped app, new
inference engine, automatic model replacement, background re-download or disk cleanup.

## Approaches and trade-offs

Use an isolated Rust Cookbook until both halves pass. Splitting live reads and writes
between Rust and Python would give two processes different views of progress, files
and registration. Switching everything at once would make a ranking difference hard to
separate from hardware detection or download behavior. Keep one live owner throughout.

| One-time import | Effect |
| --- | --- |
| **State + verified Qwen (selected)** | About 409 MiB plus metadata. One usable local download, both registrations retained. Arcee stays in the old volume and in Ollama. |
| State only | Smallest copy. Neither model has local weights for a fresh registration. |
| Full copy | Preserves both local downloads but duplicates several GiB. D: has about 3.9 GiB free; C: has about 10.3 GiB, with 8 GiB reserved for builds. |

This narrows the parent design's full import for this machine. A later explicit import
can copy Arcee from the preserved volume after independent verification and a space check.
The native app must run after migration with no access to either old volume.

## One-time import and user-visible state

On December 19, the Qwen file under `/app/data/downloads` had the advertised length
(428,730,208 bytes) but only 337,022,976 allocated bytes, a hole starting at byte
15,466,496 and a SHA-256 different from the publisher's. Its registry digest matched
that sparse copy. The separate cache file in `1cortexai_cookbook_models` under
`/root/.cache/huggingface/hub/blobs/ce/ceb66461488e24efd61e2e7975aa71743457ac6a7b27a100694cbf90550dbe1f`
matched [Qwen's published file](https://huggingface.co/Qwen/Qwen2.5-0.5B-Instruct-GGUF/blob/main/qwen2.5-0.5b-instruct-q4_0.gguf):
SHA-256 `7671c0c304e6ce5a7fc577bcb12aba01e2c155cc2efd29b2213c95b18edaf6ed`.
Use that verified cache file. The Ollama layer matches its own manifest; this does
not establish that inference quality is correct. Leave it alone.

1. During the controlled transition, verify the selected project, pinned image and
   existing volume identities with `docker inspect`. Refuse active jobs, asked of the
   running Python service through its own `/downloads`. Stop Python, then read the named
   files with `docker cp` from the stopped container: no network, no new container, and
   nothing written to a volume. Never create a missing source, execute imported content,
   follow links or copy environment files.
2. Stage on the destination filesystem under `%LOCALAPPDATA%\Nexus AI\Cookbook\<project-id>`,
   scoped to the Windows user and canonical selected runtime folder. Derive a stable
   opaque ID from that folder; moving the source checkout alone must not change it.
   Preserve machine-wide model visibility across signed-in Nexus users of that profile.
   Check peak space before and during copying. Keep 8 GiB free on C:; if unsafe, stop
   and restore Stage 3. Never spill onto D: or silently downgrade to a partial import.
3. Validate `serve_registry.json`, `active_model.json` and `download_jobs.json` from
   `1cortexai_cookbook_data`. Import known fields, options, job IDs, status and timestamps.
   Preserve at most 50 historical rows, sanitize messages and stale Linux paths, and
   mark abandoned nonterminal jobs interrupted. Keep registration metadata distinct
   from the verified Windows file digest. Never use an imported digest as a deletion path.
4. Stream only the pinned cache blob into the managed download for
   `Qwen/Qwen2.5-0.5B-Instruct-GGUF/qwen2.5-0.5b-instruct-q4_0.gguf`. Verify the length and
   full digest again at destination. Publish the staged directory with a versioned import
   manifest atomically. An identical completed import is a no-op even if a user has since
   changed or removed a model. Refuse conflicting destinations or damaged state. A crash
   leaves the old source intact; validate a pending stage before resuming. No merge over
   a live native store. A fresh installation with no legacy runtime starts empty.

**What the owner sees:** Scan's Downloaded badge and storage totals come from complete
managed files (`/cached`). Downloads shows history (`/downloads`), including Arcee if
present, with a clear “No local copy” indication for completed downloads missing locally.
Keep their history separate from storage usage. Disable file-based Run for such rows.
Running lists registrations from Ollama plus registry metadata (`/serve/models`);
`/serve/running` identifies which are loaded. Both registrations should remain selectable
in Chat and Builds. An offline Ollama must not erase registry or active selection.

## First half: scoring, Windows detection and reads

- Start with pure `hwfit.fit.analyze_model` and helpers in `models.py` and `fit.py`.
  Record deterministic Python inputs and outputs before porting. Use the project's
  Rust Anything comparison workflow for this pilot, with any Python bridge confined
  to development. The checked Rust functions must be the functions the app calls.
  Preserve the catalog at `hwfit/data/hf_models.json` in the build and carry
  `THIRD_PARTY_NOTICES.md` with the port. No catalog network refresh.
- Compare every catalog entry under fixed CPU-only, integrated AMD, discrete GPU and
  multi-GPU profiles. Add low-memory, exact threshold, MoE, prequantized, long-context
  and tie examples. Require the same fields, rounded values, fit labels and order.
  Match `rank_models` filters and stable descending sort before slicing. Exercise
  `gpu_count=0`, invalid input, context clamping, search, quantization and fit-only.
  Stop on unexplained differences before wiring routes.
- Production reads Windows RAM, available RAM, CPU and adapters on demand off the UI
  thread. Bound the probe to 10 seconds, coalesce concurrent requests, cache successful
  snapshots for 24 hours and let Rescan (`fresh=1`) bypass the cache. Keep the Radeon
  780M visible. Count only independently usable GPU memory; never add shared system
  RAM twice or infer acceleration from an adapter name. Fall back to CPU scoring with
  a GPU diagnostic when capabilities are uncertain. Return a structured scan error if
  basic memory detection fails. No startup dependency on Ollama, probing or Atlas.
- Build the read paths against temporary state first. Implement the explicit routes
  in `backend/services/cookbook/app.py` under the existing `/cookbook` gateway prefix:
  health, system, models, cached files, job status/history, registered and loaded models,
  active selection, options schema, configuration and command previews. Freeze state
  during read tests; history repair occurs during import/startup. Preserve status, JSON,
  validation details (including 422), defaults and the recorded unknown-route behavior.
  Keep command strings inert. Hide vLLM, SGLang and their port/preview controls in the
  Windows UI while preserving the HTTP schema and previews for cases 116, 119 and 120.
  Show Ollama for a legacy preview selection; save a change only on explicit confirmation.

## Second half: downloads, registrations and writes

- Retain start, poll, cancel, history and delete; serve, configure, select, load,
  unload and remove. Preserve `cookbook-dl-` and `cookbook-run-` job shapes and
  progress fields. Admit at most two active downloads atomically; the third returns
  429. Serialize conflicting operations per repository/model. Return 409 on deletion
  while a worker owns files. Hold the slot through auto-registration and cancellation
  until the worker exits. Final states are `done`, `error` and `cancelled`. Persist
  transitions atomically, recover interruptions, and never leave a job polling forever.
- List files from Hugging Face, match RC3 includes against paths and basenames, pin the
  resolved revision and stream with bounded buffers. Use four ranges for supported files
  at or above 32 MiB and a single stream otherwise. Validate range responses, lengths
  and revision continuity. Retry transient failures at most four attempts with bounded
  connect and idle deadlines. Persist verified segment boundaries separately. Never infer
  completion from preallocated length. Restart safely if validators change or a range
  is ignored. Keep partials outside `/cached`; publish only after full coverage and
  checksum verification where provided. Reserve space across workers including Ollama
  staging; reject or pause safely before consuming the build reserve.
- Treat repo IDs, job IDs, remote names, registry data and redirects as untrusted.
  Reject traversal, device names, drive or alternate-stream paths, case collisions,
  ambiguous mappings, junctions and symlinks. Keep all writes and deletes inside
  validated app-owned directories, including during path replacement. Use HTTPS and
  approved download hosts only; strip authorization on cross-origin redirects.
  A request token overrides the selected Cookbook configuration's `HF_TOKEN`.
  Keep secrets, signed URLs and raw upstream errors out of jobs, logs and responses;
  expose only the existing token-configured boolean.
- Talk to local Ollama on loopback port 11434, never a client-supplied destination.
  Preserve naming and options, choose the requested file or largest completed GGUF,
  hash it, check for its blob, stream missing bytes with POST and wait for successful
  creation before publishing the registration. Preserve configuration on re-registration.
  Auto-register completed GGUF downloads. Offline or failed registration leaves a
  usable completed download with a retry note. Keep explicit Run failures visible.
  Start and stop preserve registration; active selection and per-model configuration
  survive restarts. Serialize metadata changes and reconcile uncertain writes with
  Ollama before retry. Never silently replace an unrelated model on a name collision.
- **Deletion safety:** RC3's Downloads confirmation mentions only local files, yet
  `app.py:481–533` also removes Ollama models. In Windows, deleting a download clears
  only its managed files and history. Removing a registration is a separate explicit
  Running action, using the Ollama API only. Confirm the exact target, refuse ambiguous
  tags and retain state on failure. Never unlink host blobs/manifests or touch Docker
  volumes or a shared Hugging Face cache. Preserve response keys and report actual
  removals. Test both actions on disposable data. This intentional change protects
  models shared with other clients.

## Model identity and replacement

These are my decisions after the builder check:

- Preserve RC3 short names when only one tag exists for a base name, including
  `qwen2.5-coder:3b` in case 113. When several tags exist, show each full name,
  including `:latest`. Use the same mapping for loaded status, UI keys, configuration,
  active selection and agent `local:` choices. Resolve an explicit tag exactly.
  Resolve short names only against a unique live match. Refuse ambiguous requests
  with 409 and require a fresh selection; never silently choose the first tag.
  If no live match exists, keep RC3 defaults and saved configuration readable.
- Persist the full resolved identity for new selections and options. Associate old
  short keys only with a unique match. Recheck the target before a mutation; reject
  missing or changed targets. Confirm removals using the exact full tag. The agent
  must use the resolved full tag for inference and option lookup, retaining the
  requested public ID in responses. Preserve the attendance model literally.
  Cover single non-default, multiple tags, ambiguous legacy keys, offline lists,
  tag changes between selection and removal, and the existing model picker replay.
- **Run never grants overwrite permission.** Reuse an existing managed registration
  only with positive evidence of the same source weights and options. On a collision
  or uncertain identity, auto-registration leaves a completed download with a note.
  Explicit Run creates a separate `cb-` name with a stable short digest suffix,
  staying within 60 characters. Refuse a conflicting suffixed name. Keep the original
  model, options and active selection. This applies to the verified Qwen file. No
  import triggers Run. Verify both registrations and unchanged selection with stubs.

## Ownership, transition and rollback

Extend `desktop/src-tauri/src/core/lifecycle.rs`, `services.rs` and `gateway/` to own
8004 on IPv4 and IPv6 loopback like 8001/8002. Only `GET /api` is public directly.
Require the configured service key before reading any other body. Preserve gateway
session checks and header replacement. Gate forwarding on current listener ownership,
including folder changes, retirement and shutdown. A health response alone never
authorizes forwarding. Block unknown port holders, invalidate stale grants and cancel
old-generation workers before switching stores. Keep bounded shutdown and background
bind retries. Redact Compose diagnostics before surfacing them.

The gateway's ownership check cannot protect the agent's direct calls. My choice
is a second, read-only TLS listener in the same process on loopback 8006 (18106
for isolated replay). The agent uses `https://host.docker.internal:8006` only for
`/serve/models`, `/serve/active` and `/serve/{name}/config`, sharing the Cookbook
handlers and service-key check. Keep HTTP 8004 for the gateway and existing probes.
Bind both before declaring readiness; fail closed on a conflict. Use a per-runtime
certificate for `host.docker.internal`, provision its public trust material through
the controlled Compose setup and restrict the private key to the Windows profile.
Verify the server identity before sending the service key, refuse redirects and
never fall back to plaintext in Stage 4. Pin changes require a coordinated agent
restart. Use separate throwaway trust material for replay. Test another listener
taking over after close, wrong certificate, folder switch, restart and missing pin:
no key reaches the substitute. Prove Docker connectivity without broadening the
bind address before touching the live runtime. Stage 3 rollback restores its old
agent image and container-network route. Stage 5 can remove this extra listener.

The default Compose project
runs agent, Redis and ChromaDB. Keep Python in a rollback profile compatible with
`legacy-gateway` and its dependencies. Retain a separate Stage 3 rollback configuration
with the agent targeting `cookbook:8004` and chat on the host.

After isolated verification and owner authorization, preserve the Stage 3 executable
and checksum, runtime Compose pair, image IDs, configuration links and volume identities.
Keep existing `*.stage2` backups. Dry-run the change. Drain jobs, stop Python, import,
then switch the agent and start the desktop. Require correct listener ownership, agent
access, model lists, active selection and a successful restart before acceptance.
On failure close Stage 4, stop its workers, restore the Stage 3 Compose pair and agent,
start the pinned Python service on its original volumes, then open Stage 3 and check
selection and chat. No volume deletion or automatic reverse sync. Later native downloads
and settings stay on Windows during rollback; both versions see changes made to Ollama.

## Evidence required to finish

1. Pin a synthetic CPU profile for cases 102/103: the CPU name and 16 cores from
   case 102, 7.4 GiB total, **6.2 GiB available**, no GPU, `cpu_x86`. The original
   free-RAM value was masked. On December 19 I tried all 75 tenths from 0 to 7.4
   against the unchanged 911-entry catalog and Python `rank_models` with case 103's
   `gpu_count=0` transformation and limit 5. Only 6.2 reproduced the full serialized
   body with that wildcard filled; two repeat comparisons matched. This is a test
   input inferred from the recording. Verify it independently before comparing Rust.
   Never inject answers or carry forward the shape-only exception for case 103.
2. Run the standalone core on isolated ports including 18104; point the replay agent
   at its read-only TLS endpoint on 18106. Use stub Ollama on 18434, a local Hugging Face fixture, empty
   temporary state, isolated Docker resources and `nexus_rust_record` only. No host
   model writes, real credentials in fixtures, paid calls or production data changes.
   Require all 25 Cookbook cases (100–124), all 98 originals and all 25 Stage 3 extras
   twice without skips. Keep original recordings and normalizers unchanged.
3. Add synthetic success and failure tests beyond the recordings: interrupted and
   sparse imports, repeat import, low disk, concurrent download/cancel/delete, resume,
   bad ranges, redirect credentials, path containment, offline registration, option
   persistence, tag ambiguity, agent access, occupied ports and rollback. Verify
   signed-out 401 and unkeyed 403. Review fixes independently before advancing.
4. Adapt `frontend/scripts/tauri-proof-gateway.mjs` and tests: only agent is external
   among the four HTTP services before launch. Verify proxied Cookbook after launch.
   Run formatting, lint, Rust and frontend suites, release build, desktop smoke,
   29 attendance steps and 12 verifier checks. Synthetic records, pinned
   `qwen2.5-coder:3b`, at most two proposals, no paid fallback, trusted verification
   before promotion and byte-identical rejection. Record first failures and reruns.
   Track the outstanding reload denial and attendance output-drain risk separately.
5. Check real Windows hardware against OS readings, the imported digest and cache
   count, both Ollama registrations and agent selection. Exercise destructive actions
   only on disposable fixtures. Verify rollback and return to three containers.
   Record comparable app/container memory, Docker and WSL readings, launch time,
   gateway latency and scan timing in results and the vault baseline. Keep decisions,
   limitations and proof summaries in the repository and project notes.

Builder discretion: module boundaries, probe implementation, temporary fixture layout
and internal synchronization primitives. Keep build outputs on C: with two Cargo jobs,
incremental disabled and dev/test debug info off. Check free space and absence of a
local default target before and after builds. Preserve the Stage 3 release separately
before any output could overwrite it. No merge, push or cleanup implied.
