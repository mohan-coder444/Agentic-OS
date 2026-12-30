# Stage 7: Windows installer for the owner

Status: installed on the owner's PC on 2026-12-30, where the owner's manual test worked. It is a build for personal use. **The release gate is not passed**, and Stage 5 remains the fallback.

Installed code: `fa9c0d9ab1a5ed831eb93d3c34a889ac339af028` on `rust/stage-7-installer`, from `rust/migration-design` at `aa3bcda`. Design: [Stage 7 design](../../docs/superpowers/specs/2026-12-28-stage-7-installer-design.md). Plan: [Stage 7 plan](../../docs/superpowers/plans/2026-12-28-stage-7-installer.md). The owner approved merging into `rust/migration-design` and pushing; both follow this record.

## What changed

- One NSIS setup installs the app, its Rust services, the web interface, Node 22.24.0 and the agent, for the current Windows user.
- The desktop app no longer calls Docker Compose. It looks for Docker only when it verifies an attendance build.
- Start checks the chosen project folder before it writes a service key.
- Keyed requests between the app and the agent go only to listeners the app owns.
- Setup updates and repairs as one recoverable unit. It removes only files on its own list, does not close running programs and does not offer to delete data.
- The signed-out screen has a **Stop agent** button, shows the Cookbook warning and scrolls at 960x640.
- `nodemon` moved to the agent's development dependencies, so it is not packaged.
- The app sends a content security policy, refuses popup windows, hands external links to the system browser and checks who holds port 8005 before it sends the session cookie. See [Security fixes](#security-fixes).
- New: [setup guide](SETUP.md) and [clean-machine kit](testkit/CHECKLIST.md).

Of the installer behaviour above, only a fresh silent install has been observed. Upgrade, repair, interrupted setup, refusals and uninstall rest on source review, static tests and archive inspection.

## Install on the owner's PC (2026-12-30)

The owner approved installing on this PC before the clean-machine check.

- Before the install, the Stage 5 program, its `sidecar` folder, three app data folders and six configuration files were copied to `%LOCALAPPDATA%\nexus-rollback-before-stage7`: 27,763 files, hash-verified with 0 mismatches. The copy holds secrets, so never commit or share it. Deleting it needs the owner's approval.
- Setup ran with `/S`, exited 0 and took 44 s.
- All 17,973 payload files matched, with no extra files. Registration, both shortcuts and the presence of the uninstaller matched. Setup left no temporary folders or transaction record.
- The app data folders matched their earlier snapshot right after Setup, before the first launch. The linked configuration files were not verified, so their contents were not compared.
- The first launch reported that port 8005 was in use. An old Docker test project held it. With the owner's approval, its 8 containers were stopped, not removed.
- After the Stage 5 app was closed and the installed app relaunched, the owner confirmed that the requested manual test worked: start services, sign in if asked, chat. The installed program was listening on 4321, 8001, 8002 and 8004 to 8007, and its installed Node sidecar was listening on 8003 on both loopback addresses.

The manual test does not show that a fresh Google sign-in happened, or that any particular service or exchange was tested on its own.

The **Nexus AI Desktop** shortcut opens the installed app, which is in `%LOCALAPPDATA%\Programs\Nexus AI Desktop`. An older taskbar pin can still start the Stage 5 app. [SETUP.md](SETUP.md) covers the project folder and first run.

## Gates

At `fa9c0d9`:

| Check | Result |
|---|---|
| `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings` | Clean |
| `cargo test --locked` | 896 passed, 0 failed, 3 ignored, 3 excluded by the isolation wrapper, 32 groups |
| Frontend `test:gate` | 20/20 |
| Frontend `test:links` | 7/7 in headless Chrome and in Edge |
| Personal package | Archive and checksum verification passed |

Pre-merge verification on 2026-12-30, for the same application code:

| Check | Result |
|---|---|
| `cargo test --locked`, run on docs commit `df3f88e` | 896 passed, 0 failed, 3 ignored, 3 filtered; fmt and clippy clean |
| Agent `node --test` | 109/109 |
| Frontend `test:gate` | 20/20 |
| Link guard in headless Chrome | 7/7 |
| `rust/stage5` and `rust/stage7` Node tests, with `smoke-tauri-agent.test.mjs` | Passed |
| Package reverification | 17,980 archive entries, three checksums and both manifests |

Historical results from `c36ef09`:

| Check | Result |
|---|---|
| Agent `node --test` | 109/109 |
| `rust/stage5` and `rust/stage7` test files | Exit 0 |
| Pattern scan of the diff from `aa3bcda` | 60 paths, 12 hits, all made-up test or guide text |

The 3 ignored tests need live Google access, this PC's GPU tools or the local attendance runner image. The wrapper excludes 2 tests that use port 27017 and 1 that binds port 4321.

The signed-out screen was rendered offline in Chrome 159 at `a96324f`: 14/14 layouts in dark and light, keyboard 4/4. This was not WebView2 and not the installed app.

Each implementation task had an independent review.

## Packages

All are unsigned, x64, built with Node 22.24.0 and Tauri CLI 2.11.4. They are in `C:\nexus-target\stage7-out`, outside Git. The setup file in each folder is `Nexus-AI-Setup.exe`. Deleting or renaming any of these folders needs the owner's approval.

The installed package:

| Folder | Version | Bytes | SHA-256 | Payload files / bytes |
|---|---|---|---|---|
| `personal-fa9c0d9-ec3009dd` | 1.0.1 | 53648941 | `7083344fcc7ec094b10358a74971c74490850f07530bf932c73d22b125d92307` | 17973 / 302499732 |

The personal build used only the six public `VITE_FIREBASE_*` fields, with the owner's approval.

Historical packages from `c36ef09`. **They lack the security fixes; do not install them.** The personal one has the same version number as the installed package, so tell them apart by folder or hash.

| Folder | Version | Bytes | SHA-256 | Payload files / bytes |
|---|---|---|---|---|
| `personal-c36ef09-a1004d80` | 1.0.1 | 53658456 | `4176ba1721666ad018dedba96259148ac9d8bbeaccad674ca7fb730ea9e3452a` | 17973 / 302491540 |
| `current-c36ef09-4d509946` (synthetic) | 1.0.1 | 53657539 | `96c99450c6c649882d4e5f305079bd24b6264a2e648cd81709aef5a400c25f52` | 17973 / 302491540 |
| `earlier-c36ef09-2b0ad461` (synthetic) | 1.0.0 | 53657731 | `c06b4b2485286bcecede182652eece9dc4cf159cbe4b46a465e4f03246848a59` | 17974 / 302491633 |

- Each passed an independent check of checksums, build record, every archive entry, both manifest copies and the upgrade marker.
- Their WebView2 bootstrapper has a valid Microsoft signature (SHA-256 `63e5bf691a7ef836950a28ab98dca63a0572bdadabe15a69588e61cf7f1812a1`).
- Secret scans of their outputs and build logs had no findings.
- A synthetic package cannot sign in.
- `current-3776279-139b80ca` is superseded.

The clean-machine kits also carry `c36ef09` packages and lack the fixes. No new kit has been built.

| Kit | Release package | Earlier package |
|---|---|---|
| `kit-c36ef09-b2465c44` | personal | synthetic |
| `kit-c36ef09-b7e84f27` | synthetic | synthetic |

An early `local-test-1.0.1` build from `722b2a2`, made before the installer's safeguards, was deleted on 2026-12-29 with the owner's approval. No other copy was found under `C:\nexus-target`. Never run a copy found elsewhere: it can close a running Nexus AI, and its uninstaller can delete app data.

## Archived web build

The tagged RC3 web source (`4e9dfd3`) installed from its lock and built with made-up settings on 2026-12-28. It was not run in a browser or deployed.

## Not run

The release gate needs these. Each needs its own owner approval.

| Item | Notes |
|---|---|
| Clean-machine check | Install, upgrade, repair, interrupted setup, uninstall, ports, 960x640. Needs a new kit and a disposable Windows VM or spare PC. Initial checks found no usable Sandbox or VM launcher on this PC. |
| Upgrade, repair, interrupted setup, uninstall | Not tried on any machine |
| Recording-database replay and `verify:access` | 98, 25, 10 and 22 requests |
| Authenticated chat and upload | On the installed files, with test sessions |
| Formal install smoke test and attendance steps | Smoke, 29 attendance steps, 12 shared checks |
| Measurements against the [baseline](../../docs/superpowers/specs/2026-12-11-rust-migration-baseline.md) | Installer size and one install time are recorded. Installed size, window time, agent readiness, RAM and latency are unmeasured. |
| Fresh Google sign-in with the personal build | Not confirmed |
| Security fixes in WebView2 | See below |
| Rollback exercise | |

The design keeps daily installation blocked until the clean-machine check passes. Run a kit on a disposable machine only, never on a PC that holds Nexus AI data.

## Known limits

What you would notice:

| Limit | Effect |
|---|---|
| Unsigned installer | Windows may show a SmartScreen warning. |
| Recovery checks that files exist, not their contents | A power cut near the file swap could leave short or empty files. Running the same setup again should replace program files. If `install-manifest.txt` is damaged or missing, Setup refuses (exit 3): move the install folder away and run it again. Neither case has been tried. |
| Any unlisted file in the install folder, including `desktop.ini` | Setup refuses to upgrade or repair (exit 3) and names the file. |
| User folder name over 34 characters | Setup refuses to install. |
| Old version folder cannot be removed after an update | The first run still exits 0. A later setup exits 4 and names the folder. |
| Silent uninstall | Returns its exit code only with `_?=<folder>`, which leaves `uninstall.exe` behind. |
| Cookbook fails after the start screen closes | No warning appears. |
| Signed-out screen at 960x640 | Page Down and the arrow keys scroll only after Tab focuses a control. |
| Signed-out screen, smaller UI issues | Toast motion ignores reduced motion. A warning can expire while focused. Focus is lost after Stop or Start. The warning covers part of the card at 1024x640. |
| 13 packaged npm packages ship no license file | Matters only if the app is distributed beyond the owner. |

What affects the next change:

- Stage 6 (key server) stays paused at `8aa4ae0`. Do not share this build with friends before it passes.
- `frontend/scripts/smoke-tauri.mjs` has not been run since its update. `testkit/check-install.ps1` recorded the state around this install; the kit's checklist has not been followed.
- The personal build accepts `KEY= # comment` as a value (`rust/stage7/build-installer.mjs:208-213`), and no test covers the `personal` wiring into publication.
- With two `NEXUS_SERVICE_KEY` lines in the project `.env`, Start checks the first and the loader uses the last (`desktop/src-tauri/src/services.rs:1037-1097`, `desktop/src-tauri/src/gateway/config.rs:147-171`). Keep one line.
- The public web configuration is also in the release exe and bundled setup under `C:\nexus-target\stage3\stage7` until another build replaces them, and in `kit-c36ef09-b2465c44\release`.
- `testkit/CHECKLIST.md` calls a repair the remedy for a short file. That does not cover a damaged `install-manifest.txt`. The checklist still matches the built kits.

## Security fixes

The owner approved fixes for two older gaps on 2026-12-29. Reviews of them found two more, the app's own popup windows and link downloads, which were fixed too. The installed build contains all of them.

**Content security policy on the app document** (`APP_CSP` in `desktop/src-tauri/src/server.rs`). The app's own server sends it; Tauri's CSP setting would not reach this page. On the app page and the frames in it, it blocks every plain `http:` and `ws:` request except the gateway (`http://localhost:8005`, connections only), Tauri's IPC and the app's own origin. That covers images, styles, frames, fetches, sockets, forms and redirects, in chat Markdown and in the HTML and artifact previews. `https:`, inline script and `eval` stay allowed. The policy does not govern downloads; the link guard below does.

What looks different: an image or other resource on a plain `http:` address no longer loads, and a preview can no longer call a local server such as `http://localhost:3000` or open an `http:` page inside its frame. A protocol-relative address in a preview (`//cdn.example/lib.js`) resolves to `http:`, so it is blocked too.

**No popup windows** (`desktop/src-tauri/src/window.rs`). The app used to open its own window for `*.firebaseapp.com`, `accounts.google.com` and its own address. That window shared the session cookie and had no policy and no navigation guard, so one click on a link in model output could send the cookie to another `localhost` port. Every new window is now refused. Web links, including those two hosts, open in the system browser; the app's own addresses do nothing. Desktop sign-in already runs in the system browser.

**Link guard** (`desktop/src-tauri/src/bridge.js`). Alt+click on a link downloaded it from inside the app, with the session cookie, to any `localhost` port, and an `https:` link could redirect there. "Save link as" was expected to do the same. In the app page, every click on a link that leaves the app (plain, Alt, Ctrl, Shift, middle or keyboard) now hands the address to the system browser once, and the webview requests nothing. Those links have no right-click menu, so no "Save link as" and no "Copy link". In the HTML and artifact previews every Alt+click is cancelled, links and form buttons alike, and there is no right-click menu at all. The guard is put back when a preview rewrites itself with `document.open` or `document.write`. App, `blob:` and `data:` links behave as before.

This guards against accidental or casual misuse. A page running its own script inside a preview may still find a way around it. The real fix is to stop authenticating the gateway with a cookie shared across `localhost` ports, which is not planned in this stage.

**Session cookie and port 8005** (`desktop/src-tauri/src/session.rs`). The cookie is sent only while the app's own gateway server is bound there, checked before connecting and again before sending.

The policy was also checked offline in headless Chrome, with the frontend built from synthetic configuration, a faked gateway and a second loopback listener:

| Run | Result |
|---|---|
| Hostile content, no policy | The second listener got the session cookie three times: a Markdown image, an `https:` image redirected to `http:`, and a form in the app document |
| Hostile content, with the policy | No plain `http:` or `ws:` request reached it. `https://localhost` subresource requests did, without the cookie |
| Ordinary chat, previews, code editor, Cookbook tab, sign-in screen | No policy violations |

`frontend/scripts/link-guard.test.mjs` (`npm run test:links`) runs the real `bridge.js` in headless Chrome and Edge against a second loopback listener. Without any guard, the cookie arrived from a link click and from a form button in a preview.

Not checked: none of these fixes has been checked in WebView2 or the installed app, against the real gateway or with real Google sign-in. The manual test of the installed app did not exercise them. Sign-in itself happens in the system browser on a separate page whose policy did not change.

Still open:

- `https:` addresses are open, so injected content can still send text it can see to a remote server in an image or request address.
- A top-level navigation to `https://localhost` would carry the cookie. Only the main window's navigation guard stops it, not the policy.
- A preview can put a second frame inside itself with scripts turned off. The guard cannot run there, and in headless Chrome an Alt+click on a link in that frame still sent the cookie.
- The link guard depends on WebView2 running the app's start-up script inside preview frames. That and the guard as a whole were not run in WebView2, and "Save link as" itself was not driven; the test checks that the menu is cancelled.
- Images that are not links keep their right-click menu. Whether "Save image as" sends the cookie was not checked.
- The refusal of popup windows is checked by a unit test of where each address goes, not in WebView2. The updated popup step in `frontend/scripts/smoke-tauri.mjs` has not been run.
