// Pure helpers for the synthetic workspace preview: which port to bind,
// which inherited provider keys to clear, and which keys from the agent's
// ignored .env may be loaded. Kept side-effect free so they can be tested
// without starting the preview.

export const DEFAULT_PREVIEW_PORT = 5174;

// Opt-out for callers that must be able to prove no egress: with this set
// to "1" (or "true"), workspace-preview.mjs loads no hosted keys from the
// agent .env and the scrubbed child inherits none either. Normal previews
// do not set it and keep their usual menu keys.
export const PREVIEW_NO_HOSTED_KEYS_ENV = "NEXUS_PREVIEW_NO_HOSTED_KEYS";

export function hostedKeysDisabled(env = process.env) {
  const value = String(env?.[PREVIEW_NO_HOSTED_KEYS_ENV] ?? "").trim().toLowerCase();
  return value === "1" || value === "true";
}

// Every provider key a spawned preview child must never inherit. The
// preview scrubs most of these itself; listing them here lets a parent
// process (the website smoke) blank them before spawn as defense in depth.
export const HOSTED_KEY_ENV_VARS = Object.freeze([
  "GEMINI_API_KEY",
  "GOOGLE_API_KEY",
  "MISTRAL_API_KEY",
  "NEXUS_MISTRAL_CHAT_KEY",
  "OPENROUTER_API_KEY",
  "NEXUS_OPENROUTER_CHAT_KEY",
  "GROQ_API_KEY",
  "ANTHROPIC_API_KEY",
  "OPENAI_API_KEY",
  "OPENCODE_ZEN_API_KEY",
  "TAVILY_API_KEY",
  "AWS_ACCESS_KEY_ID",
  "AWS_SECRET_ACCESS_KEY",
  "AWS_SESSION_TOKEN",
  "AWS_BEARER_TOKEN_BEDROCK",
]);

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
