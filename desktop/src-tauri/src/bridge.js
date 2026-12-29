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

  // Link guard, for the app document and the previews in it. Alt+click and
  // "Save link as" download a link from inside this webview, with the session
  // cookie, and any other localhost port receives it. So a link that leaves the
  // app is opened in a new window (the shell hands that to the system browser)
  // and gets no context menu. The host in the link proves nothing, because an
  // https address can redirect to localhost.
  const APP_ORIGIN = new URL(APP_DOCUMENT).origin;
  const XLINK = "http://www.w3.org/1999/xlink";
  const linkOut = (event) => {
    for (const node of event.composedPath()) {
      if (node.localName !== "a" && node.localName !== "area") continue;
      const href = node.getAttribute("href") ?? node.getAttributeNS(XLINK, "href");
      if (href === null) continue;
      try {
        const url = new URL(href, node.baseURI);
        const web = url.protocol === "http:" || url.protocol === "https:";
        return web && url.origin !== APP_ORIGIN ? url.href : null;
      } catch {
        return null;
      }
    }
    return null;
  };
  const guardClick = (event) => {
    if (event.button > 1) return;
    // A preview cannot open windows, so its plain clicks are left alone. Every
    // Alt+click in it is cancelled: a submit button downloads too.
    if (window.top !== window) {
      if (event.altKey) event.preventDefault();
      return;
    }
    const url = linkOut(event);
    if (url === null) return;
    event.preventDefault();
    window.open(url, "_blank", "noopener,noreferrer");
  };
  // A preview can hide where a link goes, so it gets no context menu at all.
  const guardMenu = (event) => {
    if (window.top !== window || linkOut(event) !== null) event.preventDefault();
  };
  // Registered at document creation, in the capture phase, so no page script
  // runs before it. Adding a listener twice does nothing.
  const arm = () => {
    window.addEventListener("click", guardClick, true);
    window.addEventListener("auxclick", guardClick, true);
    window.addEventListener("contextmenu", guardMenu, true);
  };
  arm();
  // In a preview, a page that rewrites itself erases every listener.
  if (window.top !== window) {
    for (const name of ["open", "write", "writeln"]) {
      const native = Document.prototype[name];
      Document.prototype[name] = function (...args) {
        const result = native.apply(this, args);
        arm();
        return result;
      };
    }
  }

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
