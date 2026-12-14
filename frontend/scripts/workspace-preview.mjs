// Development only. No production secrets, Google login, MongoDB or shared Redis.
import { createServer } from "vite";
import { randomBytes } from "node:crypto";
import { fileURLToPath } from "node:url";
import { startExampleServer } from "../../backend/services/agent/mcp/example-server.js";

const root = fileURLToPath(new URL("../", import.meta.url));
const host = "127.0.0.1";
const port = 5174;
const origin = `http://${host}:${port}`;
for (const key of Object.keys(process.env)) {
  if (/^(AWS_|GROQ_|MISTRAL_|TAVILY_|OPENROUTER_|OPENCODE_ZEN_|REDIS_URL|NEXUS_MCP_|JWT_SECRET)/.test(key)) delete process.env[key];
}
const token = randomBytes(32).toString("hex");
const example = await startExampleServer({ token });
Object.assign(process.env, {
  NEXUS_DATA_DIR: fileURLToPath(new URL("../../.superpowers/sdd/workspace-preview-data/", import.meta.url)),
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
