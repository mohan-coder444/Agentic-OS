import { app, BrowserWindow, dialog, ipcMain, shell } from "electron";
import { existsSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { createStaticServer } from "./static-server.js";
import { getStatus, resetHealthCache } from "./health.js";
import { startServices, stopServices } from "./docker.js";
import { getSettings, setProjectFolder } from "./settings.js";
import { resolveWindowOpen, isAllowedNavigation, preloadForKind, holdsBridge } from "./windowPolicy.js";
import { createBrowserSignIn, isSignInSender, openSignInBrowser } from "./browser-sign-in.js";

const here = fileURLToPath(new URL(".", import.meta.url));
const PORT = 4321;
const APP_URL = `http://localhost:${PORT}`;

// The origin of the app itself, as the browser sees it. Comparisons are made
// against whole origins rather than by string prefix: "http://localhost:4321"
// is a prefix of "http://localhost:4321.evil.example", and an origin that
// merely looks like ours must not be handed the preload bridge.
const APP_ORIGIN = new URL(APP_URL).origin;

// The preload that carries the bridge into the renderer.
const PRELOAD_PATH = resolve(here, "preload.cjs");

// In development the frontend build sits next to the desktop package. In a
// packaged app it is copied into the resources directory by electron-builder's
// extraResources rule, so the two paths differ.
const DIST_DIR = app.isPackaged
  ? join(process.resourcesPath, "dist")
  : resolve(here, "..", "frontend", "dist");

let server = null;
let mainWindow = null;
let signIn = null;

// The renderer document that owns the bridge. The sign-in IPC is accepted
// only from this exact top-level document, not from a child window and not
// from a page that merely runs on the same origin.
const APP_DOCUMENT = `${APP_ORIGIN}/`;

// IPC handlers are registered before the window opens so the renderer's first
// status call always finds a handler.
ipcMain.handle("nexus:status", async () => {
  const settings = await getSettings();
  const health = await getStatus();
  return { ...health, projectFolder: settings.projectFolder };
});

ipcMain.handle("nexus:start-services", async () => {
  const settings = await getSettings();
  // The Docker module owns the "no project folder" check: it is the one that
  // knows whether the folder is merely unset or has since vanished.
  const result = await startServices(settings.projectFolder);
  // The cached probe is stale the moment the stack starts: the gateway is
  // coming up, and the gate polls health while waiting for it. Clearing the
  // cache makes the next status call ask the gateway rather than repeat the
  // answer from before the stack was started.
  if (result.ok) resetHealthCache();
  return result;
});

ipcMain.handle("nexus:stop-services", async () => {
  const settings = await getSettings();
  const result = await stopServices(settings.projectFolder);
  // The gateway is going down, so the cached answer is stale too.
  if (result.ok) resetHealthCache();
  return result;
});

ipcMain.handle("nexus:pick-project-folder", async () => {
  const result = await dialog.showOpenDialog(mainWindow, {
    title: "Select the Nexus AI project folder",
    properties: ["openDirectory"],
    message: "Choose the folder that contains docker-compose.yml",
  });
  if (result.canceled || !result.filePaths[0]) {
    return { ok: false, code: "cancelled", message: "No folder was selected." };
  }
  const folder = result.filePaths[0];
  await setProjectFolder(folder);
  return {
    ok: true,
    code: "project-folder-selected",
    message: "Project folder selected.",
    projectFolder: folder,
  };
});

// Browser sign-in.
//
// Google refuses its account chooser inside Electron's embedded user agent
// ("This browser or app may not be secure"), so the desktop app opens the
// sign-in page in the user's real Chrome instead. The page posts the Firebase
// ID token back to this process over the loopback listener; the renderer then
// exchanges it at the existing /auth/google endpoint, so the session cookie
// is still issued by the gateway and never handled here.
//
// The token reaches only the one IPC call that started the attempt. There is
// no lookup, broadcast, disk write, or replay queue.
ipcMain.handle("nexus:sign-in", (event) => {
  const owner = mainWindow?.webContents;
  const isOwnerActive = () => isSignInSender(event, owner, APP_DOCUMENT);
  if (!signIn || !isOwnerActive()) {
    return { ok: false, code: "unavailable" };
  }
  return signIn.start(owner, isOwnerActive);
});

ipcMain.handle("nexus:sign-in-cancel", (event) => {
  if (!signIn || !mainWindow || !isSignInSender(event, mainWindow.webContents, APP_DOCUMENT)) {
    return { ok: false, code: "unavailable" };
  }
  return { ok: signIn.cancel(mainWindow.webContents) };
});

// The navigation guard, applied to a window that holds the preload bridge.
//
// A window that holds the bridge must not navigate to a foreign origin: the
// bridge stays attached to the window and would otherwise be handed to
// whatever page the window loaded.
function guardNavigation(webContents) {
  webContents.on("will-navigate", (event, url) => {
    if (!isAllowedNavigation(url, { appOrigin: APP_ORIGIN })) event.preventDefault();
  });
}

async function createWindow() {
  mainWindow = new BrowserWindow({
    width: 1440,
    height: 900,
    minWidth: 960,
    minHeight: 640,
    backgroundColor: "#0A0B0D",
    show: false,
    webPreferences: {
      preload: PRELOAD_PATH,
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
    },
  });

  mainWindow.once("ready-to-show", () => mainWindow.show());

  // A reload or a navigation replaces the document that started the sign-in.
  // The pending attempt belonged to the old document, so it is cancelled
  // rather than allowed to resolve into a page that no longer exists.
  const signInOwner = mainWindow.webContents;
  signInOwner.on("did-start-navigation", (event, url, isInPlace, isMainFrame) => {
    if (isMainFrame && signIn) signIn.cancel(signInOwner);
  });
  signInOwner.on("render-process-gone", () => signIn?.cancel(signInOwner));

  mainWindow.on("closed", () => {
    if (signIn) signIn.cancel(signInOwner);
    mainWindow = null;
  });

  // The window-open decision is made by the shared policy.
  //
  // The Google sign-in popup is a real child window. It must keep its
  // relationship with the opener — Firebase reads the credential back from
  // window.opener — so the window is ALLOWED to be created rather than
  // denied, and the static server's COOP header keeps that relationship
  // alive across the origin change.
  //
  // Returning `{ action: "deny" }` makes `window.open()` return null, which
  // Firebase treats as a blocked popup (`auth/popup-blocked`) and which also
  // severs `window.opener` — so the sign-in flow fails outright.
  mainWindow.webContents.setWindowOpenHandler(({ url }) => {
    const decision = resolveWindowOpen(url, { appOrigin: APP_ORIGIN });

    if (decision.kind === "app" || decision.kind === "third-party") {
      // A third-party page gets NO preload: it must never reach the bridge.
      // A window of the app itself keeps it, because it is our own UI.
      return {
        action: "allow",
        overrideBrowserWindowOptions: {
          width: 520,
          height: 640,
          parent: mainWindow,
          modal: false,
          show: true,
          webPreferences: {
            preload: preloadForKind(decision.kind, PRELOAD_PATH),
            contextIsolation: true,
            nodeIntegration: false,
            sandbox: true,
          },
        },
      };
    }

    // Everything else opens in the system browser — but only an http(s) URL,
    // so a file: or custom-scheme URL can never be launched by the OS.
    if (decision.launchExternally) {
      shell.openExternal(url).catch(() => {});
    }
    return { action: "deny" };
  });

  // Every child window the app opens gets the same navigation guard. A child
  // has its own webContents, so the main window's guard never fires for it —
  // and a child that holds the bridge could otherwise navigate to a foreign
  // origin and hand the bridge over with it.
  //
  // Only a window that holds the bridge is guarded. The third-party auth
  // popup holds none, and it must stay free to navigate: the Google sign-in
  // flow moves between firebaseapp.com and accounts.google.com.
  mainWindow.webContents.on("did-create-window", (childWindow, details) => {
    if (holdsBridge(details)) guardNavigation(childWindow.webContents);
  });

  guardNavigation(mainWindow.webContents);

  // The Build view and PDF agent download via blob: URLs. Electron's own save
  // dialog is used, pre-filled with the filename the renderer suggested.
  //
  // The download must NOT be prevented here: preventing it cancels the item
  // outright and the file is never written. The dialog's options are set
  // instead, and Electron shows the dialog once the target path is needed.
  attachDownloadHandler(mainWindow.webContents.session);

  try {
    await mainWindow.loadURL(APP_URL);
  } catch (error) {
    // A failed page load is a user-facing problem, not a reason to take the
    // main process down with an unhandled rejection.
    dialog.showErrorBox(
      "Nexus AI",
      `Could not load the interface from ${APP_URL}.\n\n${error.message}`
    );
    app.quit();
  }
}

// The download handler lives on the session, which outlives any one window,
// so it is attached once rather than once per window.
let downloadHandlerAttached = false;

function attachDownloadHandler(session) {
  if (downloadHandlerAttached) return;
  downloadHandlerAttached = true;
  session.on("will-download", (event, item) => {
    // Electron's own native save dialog is used, pre-filled with the
    // filename the renderer suggested.
    //
    // The download must NOT be prevented here. Preventing it cancels the item
    // outright — Electron removes it — so a save path set afterwards has no
    // effect and the file is never written. Setting the dialog's options
    // instead leaves the download alive and lets Electron show the dialog.
    item.setSaveDialogOptions({
      title: "Save file",
      defaultPath: join(app.getPath("downloads"), item.getFilename()),
    });
  });
}

app
  .whenReady()
  .then(async () => {
    if (!existsSync(DIST_DIR)) {
      dialog.showErrorBox(
        "Nexus AI",
        `The frontend build was not found at:\n${DIST_DIR}\n\nRun "npm run build" in the frontend folder first.`
      );
      app.quit();
      return;
    }

    // The settings store keeps its file in Electron's userData directory
    // when it runs inside the app; from plain Node it falls back to a
    // temporary path.
    process.env.NEXUS_USER_DATA = app.getPath("userData");

    signIn = createBrowserSignIn({
      port: PORT,
      openBrowser: (url, isCurrent) =>
        openSignInBrowser(url, {
          port: PORT,
          isCurrent,
          openDefault: (target) => shell.openExternal(target),
        }),
    });

    server = createStaticServer({
      rootDir: DIST_DIR,
      port: PORT,
      completeSignIn: (payload) => signIn.complete(payload),
    });
    try {
      await server.ready();
    } catch (error) {
      // The static server names the address it could not bind, so the two
      // faults — the port is taken, or the IPv6 address is unavailable — are
      // told apart here.
      const cause =
        error.code === "EADDRINUSE"
          ? `Another program is already using port ${PORT}.`
          : "The local interface server could not start.";
      dialog.showErrorBox("Nexus AI", `${cause}\n\n${error.message}`);
      app.quit();
      return;
    }

    await createWindow();

    app.on("activate", () => {
      if (BrowserWindow.getAllWindows().length === 0) {
        // Not awaited: `createWindow` reports its own failures, and an
        // unhandled rejection here would kill the main process.
        createWindow().catch((error) => {
          dialog.showErrorBox("Nexus AI", `Could not open the Nexus AI window.\n\n${error.message}`);
        });
      }
    });
  })
  .catch((error) => {
    // Nothing may escape this chain as an unhandled rejection: the default
    // handler for one terminates the main process.
    dialog.showErrorBox("Nexus AI", `Nexus AI failed to start.\n\n${error.message}`);
    app.quit();
  });

app.on("window-all-closed", () => {
  if (process.platform !== "darwin") app.quit();
});

app.on("before-quit", async () => {
  if (server) await server.close();
});
