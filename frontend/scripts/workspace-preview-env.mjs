// Pure helpers for the synthetic workspace preview: which port to bind,
// which inherited provider keys to clear, and which keys from the agent's
// ignored .env may be loaded. Kept side-effect free so they can be tested
// without starting the preview.

export const DEFAULT_PREVIEW_PORT = 5174;

export function previewPort(env = process.env) {
  const port = Number(env.PREVIEW_PORT);
  return Number.isInteger(port) && port >= 1 && port <= 65535 ? port : DEFAULT_PREVIEW_PORT;
}

// Storage is one-process-per-directory, so simultaneous previews on
// different ports must not share a data directory. The default port keeps
// the original directory name; any other port gets a `-<port>` suffix.
export function previewDataDirName(port) {
  return port === DEFAULT_PREVIEW_PORT ? "workspace-preview-data" : `workspace-preview-data-${port}`;
}

const SENSITIVE_ENV = /^(AWS_|GROQ_|GEMINI_|MISTRAL_|TAVILY_|OPENROUTER_|OPENCODE_ZEN_|REDIS_URL|NEXUS_MCP_|JWT_SECRET)/;

// Clears inherited provider keys before any are loaded from the agent .env.
// The dedicated chat keys (NEXUS_OPENROUTER_CHAT_KEY and
// NEXUS_MISTRAL_CHAT_KEY) do not match the OPENROUTER_ / MISTRAL_ prefixes,
// so they are cleared explicitly: only values loaded from the file may
// survive. PREVIEW_PORT is deliberately not sensitive.
export function scrubPreviewEnv(env = process.env) {
  delete env.NEXUS_OPENROUTER_CHAT_KEY;
  delete env.NEXUS_MISTRAL_CHAT_KEY;
  for (const key of Object.keys(env)) {
    if (SENSITIVE_ENV.test(key)) delete env[key];
  }
  return env;
}

// Loads only the menu/chat keys from the parsed agent .env. Mistral is
// passed as the chat-only menu key so its older, broader uses stay off.
// OpenRouter loads only NEXUS_OPENROUTER_CHAT_KEY (the free models and
// Decider routing); the legacy OPENROUTER_API_KEY, which paid DeepSeek in
// Build's fallback chain uses, is never loaded into the preview.
export function applyPreviewModelKeys(parsed, env = process.env) {
  if (parsed.GEMINI_API_KEY?.trim()) env.GEMINI_API_KEY = parsed.GEMINI_API_KEY.trim();
  if (parsed.MISTRAL_API_KEY?.trim()) env.NEXUS_MISTRAL_CHAT_KEY = parsed.MISTRAL_API_KEY.trim();
  if (parsed.NEXUS_OPENROUTER_CHAT_KEY?.trim()) env.NEXUS_OPENROUTER_CHAT_KEY = parsed.NEXUS_OPENROUTER_CHAT_KEY.trim();
  return env;
}
