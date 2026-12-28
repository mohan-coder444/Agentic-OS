# Stage 7 design: Nexus AI for one Windows user

2026-12-28 · Approved by the owner for local implementation · `rust/stage-7-installer` from `aa3bcda`

## Outcome

The owner runs `Nexus-AI-Setup.exe`, opens **Nexus AI Desktop** from Start or a desktop shortcut, and clicks **Start services**. Nexus reuses the saved project folder, sign-in state and local data. On a new PC the owner supplies a private configuration folder once. The installer contains the Tauri app, its Rust services, the web interface and the Node agent. Everyday use requires neither a source checkout nor a separate Node or Docker installation.

Stage 6 is paused at `8aa4ae0` on its own branch. The owner chose to finish personal installation first. The integration branch differs from Stage 5 at `88a25e7` only in documentation and project instructions. This build excludes the key server, invitations and new credential flows. It stays private. A future build for friends must pass Stage 6 separately.

Keep Atlas, Firebase sign-in, local Ollama, the current bridge permissions and attendance rules. An installer cannot provide access to the owner's accounts by itself. Do not distribute credentials, change schemas, move the project folder, install models, auto-start services on Windows login, remove Electron, or change the web archive.

## Approaches

The approved migration design leaves the supported Tauri bundler to the builder.

| Approach | Trade-off |
|---|---|
| **Tauri NSIS for the current user** (chosen) | Produces one `.exe`, supports shortcuts and uninstall, and can preserve the exact sidecar layout. Requires explicit safeguards for process handling, upgrades and data paths. |
| Tauri WiX MSI | Useful for managed deployments. Adds MSI component and upgrade work, and the requested deliverable is a setup executable. |
| Portable folder | Useful for testing the payload. Leaves shortcut creation, upgrades and removal to the owner. |

The owner approved this approach and delegated the implementation plan review.

## Starting the installed app

Keep the current start screen and explicit button. Use plain instructions such as:

> Choose the folder with your Nexus AI configuration, then start services.
>
> **Start services** · **Retry** · **Choose project folder**

Show the selected path, a useful missing-file or port message and a way to retry. No new bridge action. Scope changed copy to Tauri where the older Electron flow still needs Docker.

Stage 5 removed the containers from normal operation, but `desktop/src-tauri/src/services.rs:1560-1577` still runs `docker compose rm` before the agent can start. Stop invokes Compose too. `desktop/src-tauri/src/window.rs:505-513,642-676` also wires Docker into port checks. A clean PC would fail before the packaged agent runs.

- In the desktop path, remove Compose from startup, status, port checks, Stop, folder changes and exit. Do not probe Docker, start or retire old containers, take over a busy port or fall back to legacy forwarding. Use the native listeners and retry safely when a port becomes free. Keep the standalone replay tools usable.
- Retain the service key, folder generation checks, single concurrent Start, Cookbook marker and TLS checks, local session store, coordinated gateway and core publication, and the sidecar's cancellation and Windows Job Object handling. Stop cancels pending starts and stops the owned agent. As in Stage 5, in-process listeners live until exit. Exit must release the app's ports and child.
- On the desktop, only a live agent launched for the current selection may satisfy readiness or receive gateway traffic on 8003. A healthy response alone cannot establish ownership. `desktop/src-tauri/src/gateway/mod.rs:225-257` currently omits the agent from the ownership check. Refuse forwarding when absent, starting, superseded, stopped, exited or conflicted. Identify the conflicting port without terminating the other program.
- Check the other direction too. The agent sends keyed requests to chat (8002), Cookbook (8004) and vectors (8007). Bind the mandatory listeners before enabling the agent. Allow each destination only while the core owns it for this selection. Withdraw access before releasing a listener or changing folders, including for work in flight. Block redirects of keyed requests. When Cookbook cannot bind 8004 or 8006, disable its client and show the existing warning; sign-in and ordinary chat must still work (`docs/superpowers/plans/2026-12-19-stage-4-cookbook.md:35`). Never send a key to a fallback address. Re-enable only after confirmed ownership.
- Docker remains a prerequisite **only for verifying an attendance build**. Reuse the owner's existing `nexus-attendance-runner:desktop-v1` image and sandbox. On a new PC, document separate preparation from the trusted `desktop/attendance-runner` sources. Setup ships no runner image and never installs Docker or pulls images. A missing prerequisite blocks verification and preserves the last accepted project. Keep `qwen2.5-coder:3b`, two proposals at most, no paid fallback and trusted verification before promotion. Ollama stays external for local models.
- Resolve Docker only when the verifier runs. Reuse the Docker Desktop locations in `desktop/src-tauri/src/services.rs:429-478` when Explorer omits the user PATH. Use the same resolved executable for `run` and the verifier's bounded cleanup of its own container. Require the local image (`--pull=never`); preserve all sandbox restrictions and shared checks. Test absent Docker, a missing image, and a known installation outside PATH with substitutes.

## Configuration and data

The installer never reads or writes the owner's configuration. The app reuses `%APPDATA%\nexus-ai-desktop\settings.json` and the current folder picker. Preserve the canonical project path: Cookbook selects its data by a hash of that path (`desktop/src-tauri/src/core/cookbook/paths.rs:267-279`). No Compose file or repository metadata is required.

| External path relative to the chosen folder | Purpose |
|---|---|
| `.env` | Local service key and existing root options. Keep an existing key unchanged. Retain Stage 5 key generation on explicit Start for a valid configuration missing the key. |
| `backend/gateway/.env` | JWT signing secret. |
| `backend/services/auth/.env` | Atlas connection and Firebase project ID. Existing fallback to `project_id` in adjacent `serviceAccountKey.json` stays external. |
| `backend/services/agent/.env` | Agent settings and provider credentials. |
| `backend/services/cookbook/.env` | Optional Cookbook settings. |

Validate the selected configuration before creating a missing service key. An unrelated folder gets a useful error and no `.env` write. Errors name missing settings without disclosing values. Keep a short setup guide with names and synthetic examples only.

Preserve settings, attendance and the WebView2 profile, plus `%LOCALAPPDATA%\Nexus AI\{Sessions,Vectors,Cookbook,Agent}`. Do not import or re-embed data. Never put user files, logs, temporary uploads or credentials under the install directory. Existing external sign-in sessions remain subject to normal expiry.

## Building and installing

1. Use the repository's two-page desktop build and release guard (`desktop/build-tauri.mjs`, `desktop/src-tauri/build.rs`). Allow only the public Firebase web configuration needed for browser sign-in. Isolate build inputs and reject unapproved environment files or injected client settings. Keep private keys, tokens, Atlas credentials, service accounts, test data and `.env` files out of every artifact and log.
2. Stage from a fresh output with `rust/stage5/build-sidecar.mjs`. Verify the pinned Node 22.24.0 Windows x64 archive and include the runtime license. Preserve the production agent, shared code, dependencies and license notices. Keep `sidecar\node\node.exe` and `sidecar\agent\index.js` beside the desktop executable. No global Node lookup or development override in the installed app. Check nested paths, hidden files, native modules and links before bundling. Exclude npm tooling and unrelated files. Record resolved dependencies and a sorted file/hash inventory.
3. Pin the compatible Tauri v2 CLI and installer inputs. Use a packaging-only configuration and the existing app icon. Bundle only the main desktop binary and reviewed resources. Exclude `nexus-core`, importers, replay tools, source maps and unrelated build artifacts. Compare the generated installer instructions and extracted payload to the inventory. Verify the final installed hashes. Fail publication on drift or secret matches.
4. Target Windows x64, current user. Keep the running app's existing identity and data locations. Use distinct installer registration and shortcut names (**Nexus AI Desktop**) to coexist with RC3. Reserve a fixed program directory such as `%LOCALAPPDATA%\Programs\Nexus AI Desktop`. Refuse path overrides into data or a foreign installation. Preserve the other app's shortcuts. Disable launch at the end of Setup. Never force-close an app by image name.
5. Use the installed WebView2 runtime when present. Include the small Microsoft bootstrapper for missing WebView2 and explain that it needs internet in that case. Check native runtime dependencies on the final files and use a static CRT where necessary. No new signing certificate, external publishing or updater in this private build. An unsigned installer can trigger Windows reputation warnings.

Keep the handoff's shared `C:\nexus-target\stage3`, two build jobs, debug and incremental settings and 8 GiB minimum free on C:. Use an explicit `x86_64-pc-windows-msvc` target for isolated release output. Reject builds or staging paths that would overwrite the Stage 5 executable or sidecar. Retain the old release outside mutable output before any operation that could replace it; accessing the live copy requires owner approval. Keep the Stage 7 artifact and checksums in a dedicated output folder outside Git.

## Upgrade, removal and recovery

Stock NSIS uses `%LOCALAPPDATA%\${PRODUCTNAME}` and can kill a running process by name. It also offers data deletion. Override those behaviors. Require the owner to close Nexus first; cancel safely in interactive and unattended modes before changing files. Distinguish an existing Stage 7 install by its registration and owned paths. Refuse unexpected directories, links, junctions, stale modules or unknown files that would be overwritten. Update the complete payload as a unit, with the previous working payload recoverable on failure. Repair must be repeatable. Remove only previously inventoried application files and matching shortcuts/registration. Never recursively remove a user-selected directory or offer to erase application data.

Stage 5 remains the fallback: exit Stage 7, confirm the old processes and ports are free, and use the preserved Stage 5 executable and matching sidecar with the same external folder. No reverse database migration or switch to ChromaDB. A real switch or rollback exercise requires separate approval.

## Acceptance

- Use synthetic fixtures and isolated profiles. Exercise Start, Stop, restart, conflict, cancelled startup, missing configuration, service-key preservation, folder change and agent exit. Run with no Node or Docker on PATH, and with a sentinel that would record any Docker invocation. Hold 8002, 8003, 8004 and 8007 independently with test listeners and repeat across a change in ownership. No foreign listener may receive credentials or user data. Confirm that a Cookbook conflict leaves sign-in and ordinary chat usable.
- Verify the shipped installer on a disposable clean Windows x64 machine without a checkout, developer tools, Node or Docker. Keep this check signed out. Use synthetic configuration, an unreachable loopback MongoDB address, no provider credentials and no access to owner systems. With WebView2 present, test offline: shortcuts, setup screen, Start, native listeners, agent health, expected database-unavailable behavior, Stop and exit. The core serves while the database is unavailable (`desktop/src-tauri/src/core/lifecycle.rs:956`). Test the missing-WebView2 path separately. Check spaces and Unicode, repair, upgrade from an earlier test package, a file removed between versions, running-app refusal, interruption, uninstall and reinstall. Compare seeded data before and after installer operations separately from normal app writes.
- Exercise authenticated chat and upload separately in the approved isolated proof environment with synthetic accounts, the existing disposable session harness (`frontend/scripts/test-session.mjs`), the recording database and provider substitutes. Verify the installed payload. Keep real credentials off the clean machine. Do not weaken Firebase verification or claim a new Google sign-in from a seeded session.
- Run full Rust and relevant Node suites, formatting, strict Clippy, release checks, secret scans and independent reviews. Replay all four suites twice at the final revision with zero skips (98, 25, 10 and 22 requests), and rerun access checks. Only the approved test root and `nexus_rust_record` may be used for replays; reset after every attempt. Record failures and reruns separately.
- Verify the installed desktop: smoke at least 55 passed, at most two skipped, zero failed; 29 attendance steps and 12 shared checks. Measure twice against the baseline: installer and installed size, cold and warm window time, agent readiness, RAM and latency. Separate window time (target under three seconds) from service readiness. Record the release hashes and evidence in `rust/stage7/RESULTS.md`, the vault and the migration baseline.
- Verify the preserved RC3 web build before relying solely on the archive. Keep the existing copies. No cleanup of old code, builds, containers or branches in this stage.

The host is Windows 11 Home Single Language. No usable Windows Sandbox or VM launcher was found in the initial checks. Prepare a self-contained test kit for an owner-approved disposable Windows VM or spare PC. Do not provision cloud resources or install a hypervisor. Local builds and extraction checks can proceed while a clean machine is unavailable. Keep release and daily installation blocked until the clean-machine check passes. Host installation, live access, Docker or Ollama use, test-database work, live cutover, rollback exercise, deletions beyond approved test outputs, merge and push require their respective owner permissions.

## Evidence and builder discretion

Use `AGENTS.md`, `rust/HANDOFF-STAGE5.md`, `rust/stage5/RESULTS.md` and `docs/superpowers/specs/2026-12-11-rust-migration-design.md` for standing decisions. The three read-only audits on 2026-12-28 informed this design. Tauri CLI 2.11.4 sources checked: [binary selection](https://github.com/tauri-apps/tauri/blob/tauri-cli-v2.11.4/crates/tauri-cli/src/interface/rust.rs#L952-L1036), [NSIS template](https://github.com/tauri-apps/tauri/blob/tauri-cli-v2.11.4/crates/tauri-bundler/src/bundle/windows/nsis/installer.nsi#L477-L520) and [process handling](https://github.com/tauri-apps/tauri/blob/tauri-cli-v2.11.4/crates/tauri-bundler/src/bundle/windows/nsis/utils.nsh#L21-L51).

The builder chooses the compatible pinned tools, resource mapping, tests, implementation of the name and path guards, and the smallest maintainable NSIS customization that passes these checks. Any change to credential handling, service scope, user-data ownership or the live installation comes back to the owner.
