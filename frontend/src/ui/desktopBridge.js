// The desktop app exposes window.nexus through its preload script. In a
// browser build there is no bridge, and every consumer treats null as
// "this is the web app" — the desktop-only screens then never render.
export const desktopBridge =
  typeof window !== "undefined" && window.nexus ? window.nexus : null;

export function isDesktop() {
  return desktopBridge !== null;
}
