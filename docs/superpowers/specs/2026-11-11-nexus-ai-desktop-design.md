# Nexus AI Desktop — Design Specification

**Date:** 2026-11-11
**Status:** Approved design, pending implementation plan
**Scope:** Package the existing Nexus AI web application as a Windows desktop application using Electron, backed by the existing local Docker stack.

---

## 1. Goal and non-goals

### 1.1 Goal

Ship a Windows desktop application, `Nexus AI`, that:

- Opens the existing Nexus AI interface in a native window.
- Runs against the existing local Docker stack (gateway on `http://localhost:8005`).
- Detects whether the stack is running and can start it from a user-chosen project folder.
- Signs in with Google through the existing Firebase popup flow.
- Installs as a standard Windows application (Start-menu entry, desktop shortcut, uninstaller) and also as a portable executable.

### 1.2 Non-goals

This specification deliberately excludes:

- Bundling the Docker stack, Node, Python, Redis, ChromaDB, or Ollama into the installer. The installer ships the **UI only**; the backend remains a local Docker deployment the user already has.
- Replacing the web deployment. The Vercel-hosted frontend and the Cloudflare Tunnel path remain fully supported and unchanged.
- macOS and Linux packaging. The GPU passthrough, host Ollama, and Cookbook paths are verified on Windows only.
- Any new product capability. This is a delivery wrapper, not a feature change.
- Auto-update, code signing, crash reporting, or telemetry.

### 1.3 Relationship to the paper

The paper's contributions are unaffected: architecture, agent routing, provider degradation, the hardware-aware fit model, the content-free ledger, and the security analysis are all unchanged. Two documentation updates follow from this work:

- One sentence in the implementation-status section recording the desktop packaging.
- One repository-map update on the deck's implementation slide (slide 18).

---

## 2. The constraint that determines the architecture

### 2.1 The cookie problem

The session cookie is issued by the auth service on `http://localhost:8005` with these attributes (from `backend/services/auth/config/cookies.js`):

```js
{
  httpOnly: true,
  secure: false,
  sameSite: "lax",
  path: "/",
}
```

`SameSite=lax` cookies are withheld from cross-site subresource requests. "Site" is scheme plus registrable domain — **ports do not affect it**. Therefore:

| UI origin | Request to `localhost:8005` | Same-site? | Cookie sent? |
|---|---|---|---|
| `http://localhost:5173` (browser) | yes | yes | yes |
| `http://localhost:4321` (Electron, local server) | yes | yes | yes |
| `file:///...` (Electron, file load) | no | no | **no** |
| `app://bundle/...` (custom protocol) | no | no | **no** |

Loading the UI from `file://` or from a custom protocol such as `app://` would make every API call cross-site, silently dropping the session cookie. The app would appear to sign in and then immediately revert to the login screen.

**Decision.** The Electron main process serves the built frontend over `http://localhost:4321` using a local HTTP server. This preserves the same-site relationship with the gateway exactly as the browser build has today.

### 2.2 The CORS consequence

Serving the UI from `localhost:4321` makes it a different **origin** than `localhost:5173`, so CORS applies. The gateway allowlist must include the desktop origin.

**Decision.** Add `http://localhost:4321` to `FRONTEND_URLS` in the root `.env` and to the compose default:

```
FRONTEND_URLS=${FRONTEND_URLS:-http://localhost:5173,http://localhost:4321}
```

The gateway's existing `credentials: true` handling already echoes a single explicit origin, which is what a credentialed request requires.

### 2.3 The popup consequence

Firebase's Google sign-in uses `signInWithPopup`, which opens a popup and relies on `window.opener` remaining usable. A document served with `Cross-Origin-Opener-Policy: same-origin` severs that relationship and breaks the popup.

**Decision.** The local static server sets `Cross-Origin-Opener-Policy: same-origin-allow-popups` on the document, matching what `vite.config.js` already does in development and what `frontend/vercel.json` already does in production.

---

## 3. Architecture

```
┌─ Nexus AI (Electron) ─────────────────────────────────────────┐
│                                                              │
│  Main process (Node, full OS access)                          │
│    ├─ StaticServer        http://localhost:4321                │
│    │    serves frontend/dist                                 │
│    │    headers: COOP same-origin-allow-popups, CSP          │
│    ├─ HealthProbe          GET http://localhost:8005/api      │
│    ├─ DockerController     docker compose up -d / down / ps   │
│    ├─ SettingsStore        <userData>/settings.json           │
│    ├─ PopupHandler         window.open → child BrowserWindow  │
│    └─ DownloadHandler      will-download → save dialog        │
│                                                              │
│  Preload (contextBridge, minimal surface)                     │
│    nexus.status()  nexus.startServices()  nexus.stopServices() │
│    nexus.pickProjectFolder()                                   │
│                                                              │
│  Renderer (sandboxed, contextIsolation, no nodeIntegration)   │
│    React app → axios → http://localhost:8005                  │
└──────────────────────────────────────────────────────────────┘
```

### 3.1 Package layout

A new `desktop/` package at the repository root, separate from `frontend/`, so the Vercel web build is untouched and the Electron toolchain never enters the web bundle.

```
desktop/
  package.json          electron, electron-builder, scripts
  main.js               app lifecycle, static server, health, docker
  preload.js            contextBridge surface
  static-server.js      serves frontend/dist with required headers
  health.js             gateway reachability probe
  docker.js             compose control
  settings.js           persisted settings
  build.js              frontend build → icon → electron-builder
  electron-builder.yml  appId, product name, win targets
  icons/icon.png        512×512 rasterised brand mark
```

### 3.2 The frontend changes

Two small additions to `frontend/`, both optional at runtime so the web build is unaffected:

| File | Purpose |
|---|---|
| `frontend/.env.desktop` | `VITE_SERVER_URL=http://localhost:8005` for the desktop build only |
| `frontend/src/ui/desktopBridge.js` | Returns the `window.nexus` bridge when present, otherwise a null-object no-op |
| `frontend/src/components/ServicesGate.jsx` | Full-window state shown when the gateway is unreachable |

`ServicesGate` is rendered by `App.jsx` **before** the login screen, so a stopped stack produces an actionable message instead of a confusing "Not authenticated" failure.

### 3.3 Security posture

The renderer runs with `contextIsolation: true`, `nodeIntegration: false`, and `sandbox: true`. The preload exposes only the four functions listed above. The renderer never receives filesystem or shell access. The static server binds to `127.0.0.1` only, so the UI is not reachable from the network.

The preload surface is deliberately narrow and each function maps to one user-visible action.

---

## 4. Component behaviour

### 4.1 Static server

- Serves `frontend/dist` and is reached as `http://localhost:4321`.
- **Binds both loopback addresses.** Two listeners are opened on the same handler: `127.0.0.1` and `::1`. Chromium may prefer either address when resolving `localhost`, and a single listener would fail on the other. Binding only loopback keeps the UI off the network.
- SPA fallback: unknown paths resolve to `index.html`, so client-side routing works.
- Response headers on the document:
  - `Cross-Origin-Opener-Policy: same-origin-allow-popups` (Firebase popup)
  - `X-Content-Type-Options: nosniff`
- Serves `favicon.svg`, fonts, and hashed assets with long-lived cache headers; `index.html` is never cached.

**The UI origin must be the literal hostname `localhost`, not `127.0.0.1`.** The cookie is host-only for `localhost`, and same-site comparison uses the registrable domain of both URLs: `127.0.0.1` and `localhost` are different sites. A UI served from `http://127.0.0.1:4321` would make every API call cross-site and drop the cookie. The window therefore loads `http://localhost:4321` exactly, and the Chromium request's `Origin` header is likewise `http://localhost:4321`, which is the string the gateway allowlist must contain.

**No Content-Security-Policy is set in this version.** A CSP on the served document would also apply to the `srcdoc` preview iframes, which run generated inline scripts; and the document itself contains an inline theme-boot script. Since the app is loopback-only, the renderer is sandboxed, and `nodeIntegration` is off, the protections that matter are already in place. Adding a CSP requires either a nonce injected into `index.html` at serve time or relaxing `script-src`, which is tracked as future work rather than shipped here.

### 4.2 Health probe

- `GET http://localhost:8005/api` with a 3-second timeout.
- Success is HTTP 200 with `{"msg":"gateway"}`.
- Result is cached for 5 seconds to avoid probing on every renderer navigation.

### 4.3 Docker controller

- Runs `docker compose up -d` with `cwd` set to the configured project folder.
- Captures stdout and stderr; on non-zero exit, both are surfaced to the gate.
- `docker compose ps` reports per-container status for the gate's detail view.
- Distinguishes three failure modes with distinct messages:
  1. `docker` binary not found → "Docker Desktop is not installed."
  2. Daemon unreachable → "Docker Desktop is not running."
  3. Compose failure → the captured stderr.

### 4.4 Settings store

Persisted as JSON in Electron's `userData` directory:

```json
{ "projectFolder": "D:\\path\\to\\1.cortexAI" }
```

Written only on explicit user action (folder selection), never silently.

### 4.5 Popup handler

`window.open` from the renderer is intercepted. The child window is created with `nodeIntegration: false`, `contextIsolation: true`, and `sandbox: true`, sized 520×640, and parented to the main window so it stays modal in feel. External links that are not the auth flow open in the system browser instead.

### 4.6 Download handler

The Build view and PDF agent download through `blob:` URLs. `will-download` is intercepted so the native save dialog appears and the suggested filename is preserved.

---

## 5. Data flow

1. App launches → static server binds `127.0.0.1:4321` → window loads `http://localhost:4321`.
2. `App.jsx` mounts and asks `desktopBridge.status()`.
3. The bridge calls the health probe.
4. **Gateway reachable** → normal flow: session cookie check → login screen or workspace.
5. **Gateway unreachable** → `ServicesGate` renders with the current status.
6. The user clicks **Start services**:
   - If no project folder is configured, a folder picker opens first.
   - `docker compose up -d` runs in that folder.
   - The gate polls health every 2 seconds, up to 90 seconds.
   - On success the renderer reloads into the login screen.
   - On failure the gate shows the captured stderr and a **Retry** button.
7. Google sign-in opens the popup as a child window; on success the gateway sets the `sessionId` cookie for host `localhost`, path `/`. Because the UI origin is `http://localhost:4321` and the API origin is `http://localhost:8005`, the request is same-site and the cookie is sent on subsequent API calls.

---

## 6. Error handling

| Condition | User-visible behaviour |
|---|---|
| Gateway unreachable at launch | `ServicesGate` with status, **Start services**, and **Retry** |
| Docker binary missing | Gate message: Docker Desktop is not installed |
| Docker daemon stopped | Gate message: Docker Desktop is not running |
| `docker compose up` fails | Gate shows captured stderr verbatim, plus **Retry** |
| Compose succeeds but gateway still unhealthy after 90 s | Gate reports the timeout and shows the last probe error |
| Project folder not set | Folder picker opens before any compose command runs |
| Popup blocked or closed | Existing toast path: "Login failed — check the popup blocker" |
| Renderer crash | Electron's default behaviour; the main process keeps the stack running |
| Static server port 4321 already in use | Startup error dialog naming the port, rather than a silent failure |

### 6.1 Firebase popup failure modes

The popup flow has three distinguishable failure modes, and only the first two can be detected programmatically:

| Mode | Detection | Response |
|---|---|---|
| Popup blocked by the OS or an extension | `window.open` returns `null` inside the renderer | Existing toast: "Login failed — check the popup blocker" |
| Popup opens but the OAuth round-trip fails (wrong account, cancelled consent) | Firebase throws `auth/popup-closed-by-user` or `auth/cancelled-popup-request` | Existing catch branch: log a warning and return quietly, so the user can retry |
| Popup opens, OAuth succeeds, but the result never reaches the opener (severed `window.opener`) | No error is raised; the flow simply hangs | Detected by a 30-second timeout in the sign-in handler, which then surfaces "Login timed out — the sign-in window may have been closed" |

The third mode is the one the COOP header prevents. The timeout exists so that a future regression fails loudly instead of appearing as a silent hang.

---

## 7. Packaging

`electron-builder` with these targets:

| Target | Output | Purpose |
|---|---|---|
| `nsis` | `Nexus AI Setup 1.0.0.exe` | Installed application with Start-menu entry, desktop shortcut, and uninstaller |
| `portable` | `Nexus AI 1.0.0.exe` | Single-file execution without installation |

Configuration: `appId` `com.nexusai.desktop`, `productName` `Nexus AI`, `directories.output` `desktop/release`.

The build pipeline in `desktop/build.js` runs:

1. `npm run build --mode desktop` in `frontend/` (bakes `VITE_SERVER_URL=http://localhost:8005`).
2. Icon rasterisation: `frontend/public/favicon.svg` → `desktop/icons/icon.png` at 512×512 via `sharp`. If `sharp` fails to install or rasterise, the build continues with the default Electron icon and prints a warning.
3. `electron-builder` with both Windows targets.

`files` includes the built `frontend/dist` and the Electron main/preload sources.

---

## 8. Testing

### 8.1 Automated

The existing `frontend/scripts/smoke.mjs` harness is extended with an Electron mode that:

1. Launches the **source** app (`electron .`) via Playwright's `_electron` API.
2. Asserts the window loaded `http://localhost:4321` and the Nexus AI wordmark is present.
3. Asserts the document carries `Cross-Origin-Opener-Policy: same-origin-allow-popups`.
4. Asserts the renderer has no Node integration, by evaluating `typeof require` and `typeof process` inside the page and expecting both to be `undefined`.
5. With the gateway stopped, asserts `ServicesGate` is visible and shows the expected message.
6. With the gateway running, asserts the gate is absent and the login screen is visible.

The **packaged** artifacts are checked separately, because Playwright's `_electron` API drives an Electron application directory rather than an installed `.exe`:

- Both files exist under `desktop/release/` with non-zero size.
- The NSIS installer contains the expected `app.asar` payload.

### 8.2 Manual

- Google sign-in through the Electron popup cannot be automated without a real Google account and interactive window handling. It stays a **manual verification step** and is reported as such rather than claimed as verified.
- Launching the installed application on a clean Windows machine, with Docker Desktop running and the project folder configured, is verified manually and recorded in `SETUP.md`.

### 8.3 Definition of done

- `npm run build` in `frontend/` still passes with no change to the web bundle.
- `npm run build` with `--mode desktop` produces a bundle whose baked API URL is `http://localhost:8005`.
- Both Windows artifacts are produced, and the NSIS installer contains the expected payload.
- The Electron-mode smoke assertions pass.
- The manual sign-in check is performed and recorded.
- The web deployment is unaffected.

---

## 9. Risks and mitigations

| Risk | Mitigation |
|---|---|
| Firebase popup misbehaves in Electron | COOP header set on the served document. Fallback: switch `AuthScreen` to `signInWithRedirect` with a registered `nexusai://` protocol handler. More work, but a known-good path. |
| Chromium resolves `localhost` to the loopback address the server did not bind | Both `127.0.0.1` and `::1` are bound, so either resolution succeeds. |
| Port 4321 conflicts on the user's machine | Startup dialog names the port. Port is a single constant in `desktop/main.js` and is documented in SETUP.md. |
| `sharp` fails to install or build on this Windows machine | Icon generation falls back to the default Electron icon with a printed warning; the build does not fail. |
| `docker compose` in the user's folder fails on a stale image | The captured stderr is shown verbatim, including compose's own message. |
| Electron's own Chromium lags the browser used for QA | The app is a thin shell; the UI is the same code the browser build runs, already verified in both themes. |
| Unsigned installer triggers SmartScreen | Documented as expected for an unsigned internal build. No signing certificate is in scope. |
| A future CSP would break the `srcdoc` preview iframes | No CSP is set in this version, and the reason is recorded in §4.1 so the constraint is not lost. |

---

## 10. Documentation updates

- `SETUP.md` — a "Desktop application" section: prerequisites, build command, where the artifacts land, the project-folder requirement.
- `DEPLOY.md` — a note that the desktop app is local-only and does not change the tunnel or Vercel flow.
- `paper/paper.md` and `paper/paper.tex` — one sentence in the implementation-status section.
- `paper/Nexus_AI_Second_Review_v1.2.pptx` — repository map on slide 18 gains the `desktop/` package.

---

## 11. Open questions

None blocking. Two items are resolved during implementation and recorded here:

- **Icon source.** `frontend/public/favicon.svg` is the brand mark. If it rasterises poorly at 512×512, the Electron default is used instead.
- **App version.** `1.0.0` is assumed. It is set in one place in `desktop/package.json`.
