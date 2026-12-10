const { contextBridge, ipcRenderer } = require("electron");

// Exactly nine functions cross the bridge. The renderer gets no filesystem,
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
  // Attendance: the main process resolves the signed-in owner, saves the
  // snapshot, and runs the verified build itself. The renderer supplies only
  // an existing snapshot id plus one record or one brief.
  attendanceOpen: () => ipcRenderer.invoke("nexus:attendance-open"),
  attendanceSave: (request) => ipcRenderer.invoke("nexus:attendance-save", request),
  attendanceEdit: (request) => ipcRenderer.invoke("nexus:attendance-edit", request),
});
