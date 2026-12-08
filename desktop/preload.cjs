const { contextBridge, ipcRenderer } = require("electron");

// Exactly four functions cross the bridge. The renderer gets no filesystem,
// shell, or Node access — each function maps to one user-visible action.
contextBridge.exposeInMainWorld("nexus", {
  status: () => ipcRenderer.invoke("nexus:status"),
  startServices: () => ipcRenderer.invoke("nexus:start-services"),
  stopServices: () => ipcRenderer.invoke("nexus:stop-services"),
  pickProjectFolder: () => ipcRenderer.invoke("nexus:pick-project-folder"),
});
