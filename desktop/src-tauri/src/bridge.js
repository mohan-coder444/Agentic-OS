// window.nexus for the Tauri shell.
//
// Tauri injects its init scripts, and this one, into every frame on Windows.
// Only the top-level app document builds the bridge. It claims the
// document's one secret before any page script or frame exists, keeps it in
// this closure and sends it with every call; the native side refuses any
// call without it. A frame, a popup or a later page script cannot read it.
//
// Each action is one fixed command; the attendance save/edit actions pass
// their single argument through as the command's `request`.
(() => {
  "use strict";
  const APP_DOCUMENT = "http://localhost:4321/";
  if (window.top !== window || window.location.href !== APP_DOCUMENT) return;
  const internals = window.__TAURI_INTERNALS__;
  if (!internals || typeof internals.invoke !== "function") return;
  const invoke = internals.invoke;

  const ACTIONS = {
    status: "nexus_status",
    startServices: "nexus_start_services",
    stopServices: "nexus_stop_services",
    pickProjectFolder: "nexus_pick_project_folder",
    signIn: "nexus_sign_in",
    cancelSignIn: "nexus_sign_in_cancel",
    attendanceOpen: "nexus_attendance_open",
    attendanceSave: "nexus_attendance_save",
    attendanceEdit: "nexus_attendance_edit",
  };
  const WITH_REQUEST = new Set(["attendanceSave", "attendanceEdit"]);

  const lease = invoke("nexus_claim", {}).then(
    (secret) => (typeof secret === "string" ? secret : null),
    () => null
  );

  async function call(command, request) {
    const secret = await lease;
    if (secret === null) throw new Error("The desktop bridge is not available in this window.");
    const payload = { lease: secret };
    if (request !== undefined) payload.request = request;
    return invoke(command, payload);
  }

  const nexus = {};
  for (const [name, command] of Object.entries(ACTIONS)) {
    nexus[name] = WITH_REQUEST.has(name)
      ? (request) => call(command, request)
      : () => call(command);
  }
  Object.defineProperty(window, "nexus", {
    value: Object.freeze(nexus),
    enumerable: true,
    configurable: false,
    writable: false,
  });
})();
