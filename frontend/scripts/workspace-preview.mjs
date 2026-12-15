// Development only. No production secrets, Google login, MongoDB or shared Redis.
import { createServer } from "vite";
import { randomBytes } from "node:crypto";
import { fileURLToPath } from "node:url";
import { existsSync, readFileSync } from "node:fs";
import { parseEnv } from "node:util";
import { startExampleServer } from "../../backend/services/agent/mcp/example-server.js";
import { applyPreviewModelKeys, hostedKeysDisabled, previewDataDirName, previewPort, scrubPreviewEnv } from "./workspace-preview-env.mjs";

const root = fileURLToPath(new URL("../", import.meta.url));
const host = "127.0.0.1";
// Default 5174; PREVIEW_PORT lets a second preview run alongside the first.
const port = previewPort();
const origin = `http://${host}:${port}`;
scrubPreviewEnv();
// Only the Gemini, Mistral and dedicated OpenRouter chat keys come from the
// agent's ignored .env. Mistral is passed as the chat-only key, so Build's
// old fallback chain and the PDF, slide and image agents never see it and an
// explicit pick can't switch providers. OpenRouter loads only
// NEXUS_OPENROUTER_CHAT_KEY; the legacy paid key is never loaded (see
// workspace-preview-env.mjs). NEXUS_PREVIEW_NO_HOSTED_KEYS=1 skips the load
// entirely (the website smoke uses it, so its child can never reach a
// hosted provider or spend a key); normal previews are unchanged.
const agentEnv = fileURLToPath(new URL("../../backend/services/agent/.env", import.meta.url));
if (existsSync(agentEnv) && !hostedKeysDisabled()) {
  try {
    applyPreviewModelKeys(parseEnv(readFileSync(agentEnv, "utf8")));
  } catch (error) {
    console.warn("Hosted model keys not loaded:", error.code || error.name);
  }
}
const token = randomBytes(32).toString("hex");
const example = await startExampleServer({ token });
Object.assign(process.env, {
  // One process per data directory: a non-default port gets its own
  // suffixed directory so simultaneous previews never share storage.
  NEXUS_DATA_DIR: fileURLToPath(new URL(`../../.superpowers/sdd/${previewDataDirName(port)}/`, import.meta.url)),
  // Loopback only; a separate port lets the preview avoid a busy Ollama.
  LOCAL_LLM_URL: `http://127.0.0.1:${Number(process.env.PREVIEW_OLLAMA_PORT) || 11434}/v1`,
  LOCAL_LLM_MODEL: "qwen2.5-coder:3b",
  NEXUS_LAYA_URL: "http://127.0.0.1:8768/classify",
  NEXUS_PREFER_LOCAL: "true",
  LOCAL_ONLY_MODE: "false", // Reviewed MCP calls to the fixed loopback fixture only.
  NEXUS_MCP_EXAMPLE_TOKEN: token,
  NEXUS_MCP_SERVERS: JSON.stringify([{
    id: "example", label: "Local example", url: example.url,
    tokenEnv: "NEXUS_MCP_EXAMPLE_TOKEN", allowedTools: ["echo", "word_count"],
  }]),
});
const { previewGateway } = await import("../../backend/gateway/scripts/workspace-preview.mjs");
const api = await previewGateway();
const server = await createServer({
  root, envFile: false,
  define: {
    "import.meta.env.VITE_FIREBASE_API_KEY": JSON.stringify("preview-" + randomBytes(8).toString("hex")),
    "import.meta.env.VITE_SERVER_URL": JSON.stringify("/__rc3"),
  },
  server: { host, port, strictPort: true, cors: false, fs: { allow: [root] } },
  plugins: [{
    name: "synthetic-workspace",
    configureServer(vite) {
      vite.middlewares.use((req, res, next) => {
        if (req.headers.host !== `${host}:${port}` || (req.headers.origin && req.headers.origin !== origin)) {
          res.writeHead(403).end();
          return;
        }
        api(req, res, next);
      });
    },
  }],
});
await server.listen();
console.log(`Synthetic Nexus preview: ${origin}`);
