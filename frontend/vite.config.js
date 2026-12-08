import { fileURLToPath } from "node:url";
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

const here = fileURLToPath(new URL(".", import.meta.url));

export default defineConfig(({ mode }) => ({
  plugins: [react()],
  build: mode === "desktop" ? {
    rollupOptions: {
      // Two entries. `index.html` is the app. `desktop-sign-in.html` is the
      // page the desktop app opens in the real browser, because Google
      // refuses its account chooser inside Electron's embedded user agent.
      // It ships in the same dist/ directory and is served only by the
      // desktop static server, with a one-time handoff capability.
      input: {
        main: `${here}index.html`,
        "desktop-sign-in": `${here}desktop-sign-in.html`,
      },
    },
  } : undefined,
  server: {
    port: 5173,
    strictPort: true, // fail loudly instead of silently drifting to 5174 when 5173 is busy
    headers: {
      "Cross-Origin-Opener-Policy": "same-origin-allow-popups",
    },
  },
}));
