# Stage 7: Windows installer for the owner

Status: complete locally on 2026-12-29, as a build for the owner's personal use. **The release gate is not passed.** No setup, uninstaller or installed app has been run on any machine.

Final code revision: `c36ef09afe1e5237c843929cc0ec439872b543ab` on `rust/stage-7-installer`, from `rust/migration-design` at `aa3bcda`. Design: [Stage 7 design](../../docs/superpowers/specs/2026-12-28-stage-7-installer-design.md). Plan: [Stage 7 plan](../../docs/superpowers/plans/2026-12-28-stage-7-installer.md).

## What changed

- One NSIS setup installs the app, its Rust services, the web interface, Node 22.24.0 and the agent, for the current Windows user.
- The desktop app no longer calls Docker Compose. It looks for Docker only when it verifies an attendance build.
- Start checks the chosen project folder before it writes a service key.
- Keyed requests between the app and the agent go only to listeners the app owns.
- Setup updates and repairs as one recoverable unit. It removes only files on its own list, does not close running programs and does not offer to delete data.
- The signed-out screen has a **Stop agent** button, shows the Cookbook warning and scrolls at 960x640.
- `nodemon` moved to the agent's development dependencies, so it is not packaged.
- New: [setup guide](SETUP.md) and [clean-machine kit](testkit/CHECKLIST.md).

The installer behaviour above comes from source review, static tests and archive inspection. It has not been observed on an installed system.

## Gates passed at `c36ef09`

| Check | Result |
|---|---|
| `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings` | Clean |
| `cargo test --locked` | 893 passed, 0 failed, 3 ignored, 3 excluded by the isolation wrapper, 32 groups |
| Frontend `test:gate` | 20/20 |
| Agent `node --test` | 109/109 |
| `rust/stage5` and `rust/stage7` test files | Exit 0 |
| Pattern scan of the diff from `aa3bcda` | 60 paths, 12 hits, all made-up test or guide text |

The 3 ignored tests need live Google access, this PC's GPU tools or the local attendance runner image. The wrapper excludes 2 tests that use port 27017 and 1 that binds port 4321.

The signed-out screen was rendered offline in Chrome 159 at `a96324f`: 14/14 layouts in dark and light, keyboard 4/4. This was not WebView2 and not the installed app.

Each implementation task had an independent review.

## Packages

All are unsigned, x64, built with Node 22.24.0 and Tauri CLI 2.11.4. They are in `C:\nexus-target\stage7-out`, outside Git. The setup file in each folder is `Nexus-AI-Setup.exe`.

| Folder | Version | Bytes | SHA-256 | Payload files / bytes |
|---|---|---|---|---|
| `personal-c36ef09-a1004d80` | 1.0.1 | 53658456 | `4176ba1721666ad018dedba96259148ac9d8bbeaccad674ca7fb730ea9e3452a` | 17973 / 302491540 |
| `current-c36ef09-4d509946` (synthetic) | 1.0.1 | 53657539 | `96c99450c6c649882d4e5f305079bd24b6264a2e648cd81709aef5a400c25f52` | 17973 / 302491540 |
| `earlier-c36ef09-2b0ad461` (synthetic) | 1.0.0 | 53657731 | `c06b4b2485286bcecede182652eece9dc4cf159cbe4b46a465e4f03246848a59` | 17974 / 302491633 |

**Never run `C:\nexus-target\stage7-out\local-test-1.0.1\Nexus-AI-Setup.exe`.** It is an early build from `722b2a2`, made before the installer's safeguards, with the same file name and install folder as the real setup. It can close a running Nexus AI, including the Stage 5 app, and with `/S` it does so without asking. Its uninstaller has a box that deletes `%APPDATA%\com.nexusai.desktop` and `%LOCALAPPDATA%\com.nexusai.desktop`, which holds the web profile Stage 5 uses.

Use only the three folders in the table, or their copies in the kits below. `current-3776279-139b80ca` is superseded. Deleting or renaming any of these folders needs the owner's approval.

- Each passed an independent check of checksums, build record, every archive entry, both manifest copies and the upgrade marker.
- The bundled WebView2 bootstrapper has a valid Microsoft signature (SHA-256 `63e5bf691a7ef836950a28ab98dca63a0572bdadabe15a69588e61cf7f1812a1`).
- Secret scans of the outputs and build logs had no findings.
- A synthetic package cannot sign in.
- The personal build used only the six public `VITE_FIREBASE_*` fields, with the owner's approval. Its sign-in has not been tried.

Clean-machine kits, each 16 files and checked against its own checksum list:

| Kit | Release package | Earlier package |
|---|---|---|
| `kit-c36ef09-b2465c44` | personal | synthetic |
| `kit-c36ef09-b7e84f27` | synthetic | synthetic |

The procedure is `CHECKLIST.md` inside each kit.

## Archived web build

The tagged RC3 web source (`4e9dfd3`) installed from its lock and built with made-up settings on 2026-12-28. It was not run in a browser or deployed.

## Not run

Each item needs its own owner approval.

| Item | Notes |
|---|---|
| Clean-machine check with a kit | Install, upgrade, repair, interrupted setup, uninstall, ports, 960x640. Needs a disposable Windows VM or spare PC. Initial checks found no usable Sandbox or VM launcher on this PC. |
| Recording-database replay and `verify:access` | 98, 25, 10 and 22 requests |
| Authenticated chat and upload | On the installed files, with test sessions |
| Install smoke test on this PC and attendance steps | Smoke, 29 attendance steps, 12 shared checks |
| Measurements against the [baseline](../../docs/superpowers/specs/2026-12-11-rust-migration-baseline.md) | Installer size is the only Stage 7 number. Installed size, window time, agent readiness, RAM and latency are unmeasured. |
| Sign-in with the personal build | |
| Rollback exercise, merge, push | |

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
- The updated `frontend/scripts/smoke-tauri.mjs` and `testkit/check-install.ps1` have never run end to end.
- The personal build accepts `KEY= # comment` as a value (`rust/stage7/build-installer.mjs:208-213`), and no test covers the `personal` wiring into publication.
- With two `NEXUS_SERVICE_KEY` lines in the project `.env`, Start checks the first and the loader uses the last (`desktop/src-tauri/src/services.rs:1037-1097`, `desktop/src-tauri/src/gateway/config.rs:147-171`). Keep one line.
- The public web configuration is also in the release exe and the 1.0.1 bundled setup under `C:\nexus-target\stage3\stage7`, until the next build, and in `kit-c36ef09-b2465c44\release`.
- `testkit/CHECKLIST.md` calls a repair the remedy for a short file. That does not cover a damaged `install-manifest.txt`. The checklist is unchanged so that it matches the built kits.

## Fixed after the final build (2026-12-29)

The owner approved fixes for two older gaps. Reviews of them found two more, the app's own popup windows and link downloads, fixed here too. **The setups and kits listed above were built at `c36ef09` and do not contain them.** A new build does.

**Content security policy on the app document** (`APP_CSP` in `desktop/src-tauri/src/server.rs`). The app's own server sends it; Tauri's CSP setting would not reach this page. On the app page and the frames in it, it blocks every plain `http:` and `ws:` request except the gateway (`http://localhost:8005`, connections only), Tauri's IPC and the app's own origin. That covers images, styles, frames, fetches, sockets, forms and redirects, in chat Markdown and in the HTML and artifact previews. `https:`, inline script and `eval` stay allowed. The policy does not govern downloads; the link guard below does.

What looks different: an image or other resource on a plain `http:` address no longer loads, and a preview can no longer call a local server such as `http://localhost:3000` or open an `http:` page inside its frame. A protocol-relative address in a preview (`//cdn.example/lib.js`) resolves to `http:`, so it is blocked too.

**No popup windows** (`desktop/src-tauri/src/window.rs`). The app used to open its own window for `*.firebaseapp.com`, `accounts.google.com` and its own address. That window shared the session cookie and had no policy and no navigation guard, so one click on a link in model output could send the cookie to another `localhost` port. Every new window is now refused. Web links, including those two hosts, open in the system browser; the app's own addresses do nothing. Desktop sign-in already runs in the system browser.

**Link guard** (`desktop/src-tauri/src/bridge.js`). Alt+click on a link downloaded it from inside the app, with the session cookie, to any `localhost` port, and an `https:` link could redirect there. "Save link as" was expected to do the same. In the app page, every click on a link that leaves the app (plain, Alt, Ctrl, Shift, middle or keyboard) now hands the address to the system browser once, and the webview requests nothing. Those links have no right-click menu, so no "Save link as" and no "Copy link". In the HTML and artifact previews every Alt+click is cancelled, links and form buttons alike, and there is no right-click menu at all. The guard is put back when a preview rewrites itself with `document.open` or `document.write`. App, `blob:` and `data:` links behave as before.

This guards against accidental or casual misuse. A page running its own script inside a preview may still find a way around it. The real fix is to stop authenticating the gateway with a cookie shared across `localhost` ports, which is not planned in this stage.

**Session cookie and port 8005** (`desktop/src-tauri/src/session.rs`). The cookie is sent only while the app's own gateway server is bound there, checked before connecting and again before sending.

Checked at this change: `cargo fmt --check` and clippy `-D warnings` clean; `cargo test --locked` 896 passed, 0 failed, 3 ignored, 3 excluded by the wrapper, 32 groups; frontend `test:gate` 20/20.

The policy was also checked offline in headless Chrome, with the frontend built from synthetic configuration, a faked gateway and a second loopback listener:

| Run | Result |
|---|---|
| Hostile content, no policy | The second listener got the session cookie three times: a Markdown image, an `https:` image redirected to `http:`, and a form in the app document |
| Hostile content, with the policy | No plain `http:` or `ws:` request reached it. `https://localhost` subresource requests did, without the cookie |
| Ordinary chat, previews, code editor, Cookbook tab, sign-in screen | No policy violations |

`frontend/scripts/link-guard.test.mjs` (`npm run test:links`) runs the real `bridge.js` in headless Chrome and Edge against a second loopback listener. 7 tests pass in each. Without any guard, the cookie arrived from a link click and from a form button in a preview.

Not checked: nothing ran in WebView2 or the installed app, against the real gateway, or with real Google sign-in. Sign-in itself happens in the system browser on a separate page whose policy did not change.

Still open:

- `https:` addresses are open, so injected content can still send text it can see to a remote server in an image or request address.
- A top-level navigation to `https://localhost` would carry the cookie. Only the main window's navigation guard stops it, not the policy.
- A preview can put a second frame inside itself with scripts turned off. The guard cannot run there, and in headless Chrome an Alt+click on a link in that frame still sent the cookie.
- The link guard depends on WebView2 running the app's start-up script inside preview frames. That and the guard as a whole were not run in WebView2, and "Save link as" itself was not driven; the test checks that the menu is cancelled.
- Images that are not links keep their right-click menu. Whether "Save image as" sends the cookie was not checked.
- The refusal of popup windows is checked by a unit test of where each address goes, not in WebView2. The updated popup step in `frontend/scripts/smoke-tauri.mjs` has not been run.

## How to use it

The personal setup is `C:\nexus-target\stage7-out\personal-c36ef09-a1004d80\Nexus-AI-Setup.exe`. It installs for one user to `%LOCALAPPDATA%\Programs\Nexus AI Desktop`. [SETUP.md](SETUP.md) covers the project folder and first run.

**Installing it on the owner's PC has not been approved or tried.** The design keeps daily installation blocked until the clean-machine check passes. Run the kit on a disposable machine first, never on a PC that holds Nexus AI data.

Before any install on this PC, keep a copy of the Stage 5 program and its `sidecar` folder. Making that copy needs the owner's approval.
