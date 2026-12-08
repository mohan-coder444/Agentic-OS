const { contextBridge, ipcRenderer } = require("electron");

// Exactly six functions cross the bridge. The renderer gets no filesystem,
// shell, or Node access — each function maps to one user-visible action.
contextBridge.exposeInMainWorld("nexus", {
  status: () => ipcRenderer.invoke("nexus:status"),
  startServices: () => ipcRenderer.invoke("nexus:start-services"),
  stopServices: () => ipcRenderer.invoke("nexus:stop-services"),
  pickProjectFolder: () => ipcRenderer.invoke("nexus:pick-project-folder"),
  // Browser sign-in: opens the real Chrome (Google rejects Electron's
  // embedded user agent) and resolves with the Firebase ID token for the
  // renderer to exchange at /auth/google. cancelSignIn resolves the pending
  // call immediately when the user backs out.
  signIn: () => ipcRenderer.invoke("nexus:sign-in"),
  cancelSignIn: () => ipcRenderer.invoke("nexus:sign-in-cancel"),
});
