// The operator's list of MCP servers, read from NEXUS_MCP_SERVERS.
//
// Nothing here comes from a browser. A user can only pick a server by id from
// this list, so the endpoints, credentials and allowed tools are whatever the
// operator configured on the server side.
//
// NEXUS_MCP_SERVERS is a JSON array:
//
//   [{ "id": "example", "label": "Example tools",
//      "url": "http://127.0.0.1:8765/mcp",
//      "tokenEnv": "NEXUS_MCP_EXAMPLE_TOKEN",
//      "allowedTools": ["echo", "word_count", "add_note"],
//      "timeoutMs": 15000 }]
//
// `tokenEnv` names another environment variable that holds the bearer token,
// so the token itself never sits in the registry JSON. Only names starting
// with NEXUS_MCP_ are accepted: a registry entry cannot point at JWT_SECRET or
// a provider key and send it to a third party.

const ID_RE = /^[a-z0-9][a-z0-9-]{0,39}$/;
const TOOL_RE = /^[A-Za-z0-9_.\-/]{1,128}$/;
const TOKEN_ENV_RE = /^NEXUS_MCP_[A-Z0-9_]{1,64}$/;
const LOOPBACK = new Set(["127.0.0.1", "localhost", "[::1]", "::1"]);

export const DEFAULT_TIMEOUT_MS = 15000;
const MIN_TIMEOUT_MS = 200;
const MAX_TIMEOUT_MS = 60000;
const MAX_SERVERS = 20;
const MAX_ALLOWED_TOOLS = 100;

function checkUrl(raw) {
  let url;
  try {
    url = new URL(raw);
  } catch {
    return { error: "url is not a valid URL" };
  }
  if (url.username || url.password) return { error: "url must not contain credentials" };
  if (url.search || url.hash) return { error: "url must not contain a query or fragment" };
  if (url.protocol === "https:") return { url, transport: "https" };
  if (url.protocol === "http:" && LOOPBACK.has(url.hostname)) return { url, transport: "loopback" };
  return { error: "url must be https, or http on a loopback address" };
}

// Returns { servers, errors }. Invalid entries are dropped, never half-used.
export function parseRegistry(text) {
  const servers = [];
  const errors = [];
  if (!text || !String(text).trim()) return { servers, errors };

  let list;
  try {
    list = JSON.parse(text);
  } catch {
    return { servers, errors: ["NEXUS_MCP_SERVERS is not valid JSON"] };
  }
  if (!Array.isArray(list)) return { servers, errors: ["NEXUS_MCP_SERVERS must be a JSON array"] };

  const seen = new Set();
  for (const [i, entry] of list.slice(0, MAX_SERVERS).entries()) {
    const where = `NEXUS_MCP_SERVERS[${i}]`;
    if (!entry || typeof entry !== "object") {
      errors.push(`${where} is not an object`);
      continue;
    }
    const { id, label, url, tokenEnv, allowedTools, timeoutMs } = entry;
    if (typeof id !== "string" || !ID_RE.test(id)) {
      errors.push(`${where}.id must be lowercase letters, digits and dashes`);
      continue;
    }
    if (seen.has(id)) {
      errors.push(`${where}.id "${id}" is duplicated`);
      continue;
    }
    const checked = checkUrl(url);
    if (checked.error) {
      errors.push(`${where}.${checked.error}`);
      continue;
    }
    if (tokenEnv !== undefined && (typeof tokenEnv !== "string" || !TOKEN_ENV_RE.test(tokenEnv))) {
      errors.push(`${where}.tokenEnv must name a variable starting with NEXUS_MCP_`);
      continue;
    }
    if (!Array.isArray(allowedTools) || !allowedTools.length || allowedTools.length > MAX_ALLOWED_TOOLS
      || !allowedTools.every((t) => typeof t === "string" && TOOL_RE.test(t))) {
      errors.push(`${where}.allowedTools must list at least one tool name`);
      continue;
    }
    let timeout = DEFAULT_TIMEOUT_MS;
    if (timeoutMs !== undefined) {
      if (!Number.isInteger(timeoutMs) || timeoutMs < MIN_TIMEOUT_MS || timeoutMs > MAX_TIMEOUT_MS) {
        errors.push(`${where}.timeoutMs must be an integer from ${MIN_TIMEOUT_MS} to ${MAX_TIMEOUT_MS}`);
        continue;
      }
      timeout = timeoutMs;
    }
    seen.add(id);
    servers.push(Object.freeze({
      id,
      label: typeof label === "string" && label.trim() ? label.trim().slice(0, 80) : id,
      url: checked.url.href,
      transport: checked.transport,
      tokenEnv: tokenEnv || null,
      allowedTools: Object.freeze([...new Set(allowedTools)]),
      timeoutMs: timeout,
    }));
  }
  return { servers, errors };
}

// Reads the registry from an env object. Parsing is cached per value so a
// test, or an operator restart, that changes the variable is picked up.
export function registryReader(env = process.env) {
  let lastText;
  let last = { servers: [], errors: [] };
  return () => {
    const text = env.NEXUS_MCP_SERVERS || "";
    if (text !== lastText) {
      lastText = text;
      last = parseRegistry(text);
      for (const e of last.errors) console.warn("[mcp] registry:", e);
    }
    return last;
  };
}

// The bearer token for a server, read at call time. Never logged or returned.
export function tokenFor(server, env = process.env) {
  if (!server.tokenEnv) return "";
  const value = env[server.tokenEnv];
  return typeof value === "string" ? value : "";
}
