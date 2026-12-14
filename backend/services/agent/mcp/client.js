// A minimal MCP client for the Streamable HTTP transport.
//
// It speaks the current revision (2026-07-28: stateless, every request
// carries `_meta` and mirrored headers) and falls back to the earlier
// session-based revisions (initialize handshake, Mcp-Session-Id) when the
// server does not answer the modern probe with a modern error. That fallback
// follows "Streamable HTTP: Backward Compatibility" in the specification.
//
// Everything a server returns is untrusted. Bodies are size-capped, redirects
// are refused, each request has a deadline, and only the fields this client
// needs are read. Nothing here retries a request.

export const MODERN_VERSION = "2026-07-28";
export const LEGACY_VERSION = "2025-11-25";
const LEGACY_ACCEPTED = new Set([LEGACY_VERSION, "2025-06-18", "2025-03-26"]);
const MODERN_ERROR_CODES = new Set([-32022, -32020, -32021]);

export const MAX_RESPONSE_BYTES = 1024 * 1024;
const MAX_TOOL_PAGES = 10;
const CLIENT_INFO = { name: "nexus-ai", version: "1.0.0" };

export class McpError extends Error {
  // kind: timeout | unreachable | redirect | unauthorized | forbidden |
  //       too_large | malformed | protocol | rpc | unsupported
  constructor(kind, message, extra = {}) {
    super(message);
    this.kind = kind;
    Object.assign(this, extra);
  }
}

const HEADER_SAFE = /^[\x20-\x7E]*$/;
const SENTINEL = /^=\?base64\?.*\?=$/;

// Header value encoding from "Value Encoding" in the transport spec.
export function encodeHeaderValue(value) {
  const s = String(value);
  if (!HEADER_SAFE.test(s) || s !== s.trim() || SENTINEL.test(s)) {
    return `=?base64?${Buffer.from(s, "utf8").toString("base64")}?=`;
  }
  return s;
}

function shortText(value, max = 300) {
  return String(value ?? "").replace(/[\x00-\x1F\x7F]+/g, " ").slice(0, max);
}

async function readBounded(response, limit) {
  if (!response.body) return "";
  const reader = response.body.getReader();
  const chunks = [];
  let size = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      size += value.byteLength;
      if (size > limit) throw new McpError("too_large", "The MCP server sent more data than Nexus accepts.");
      chunks.push(value);
    }
  } finally {
    reader.cancel().catch(() => {});
  }
  return Buffer.concat(chunks.map((c) => Buffer.from(c))).toString("utf8");
}

// Reads an SSE response until the JSON-RPC response with `id` arrives, then
// closes the stream. Notifications before it are ignored.
async function readSse(response, id, limit) {
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let buffer = "";
  let size = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (value) {
        size += value.byteLength;
        if (size > limit) throw new McpError("too_large", "The MCP server sent more data than Nexus accepts.");
        buffer += decoder.decode(value, { stream: true });
      }
      buffer = buffer.replace(/\r\n/g, "\n");
      let cut;
      while ((cut = buffer.indexOf("\n\n")) !== -1) {
        const block = buffer.slice(0, cut);
        buffer = buffer.slice(cut + 2);
        const data = block
          .split("\n")
          .filter((line) => line.startsWith("data:"))
          .map((line) => line.slice(5).replace(/^ /, ""))
          .join("\n");
        if (!data) continue;
        let msg;
        try {
          msg = JSON.parse(data);
        } catch {
          throw new McpError("malformed", "The MCP server sent an event that is not JSON.");
        }
        if (isRpcResponse(msg, id)) return msg;
      }
      if (done) break;
    }
  } finally {
    reader.cancel().catch(() => {});
  }
  throw new McpError("malformed", "The MCP server closed the stream without answering.");
}

function isRpcResponse(msg, id) {
  return msg && typeof msg === "object" && msg.jsonrpc === "2.0" && msg.id === id
    && (("result" in msg && msg.result && typeof msg.result === "object") || ("error" in msg && msg.error && typeof msg.error === "object"));
}

// One POST to the MCP endpoint. Returns { status, headers, message } where
// message is the parsed JSON-RPC response (or error body), or null for 202.
export async function post(server, token, body, headers = {}, { timeoutMs, limit = MAX_RESPONSE_BYTES, fetchImpl = fetch } = {}) {
  const signal = AbortSignal.timeout(timeoutMs ?? server.timeoutMs);
  const requestHeaders = {
    "Content-Type": "application/json",
    Accept: "application/json, text/event-stream",
    ...headers,
  };
  if (token) requestHeaders.Authorization = `Bearer ${token}`;

  let response;
  try {
    response = await fetchImpl(server.url, {
      method: "POST",
      headers: requestHeaders,
      body: JSON.stringify(body),
      redirect: "manual",
      signal,
    });
  } catch (e) {
    if (signal.aborted) throw new McpError("timeout", "The MCP server did not answer in time.");
    throw new McpError("unreachable", "Nexus could not reach the MCP server.");
  }

  try {
    if (response.status >= 300 && response.status < 400) {
      throw new McpError("redirect", "The MCP server tried to redirect Nexus. Redirects are not followed.");
    }
    if (response.status === 401) throw new McpError("unauthorized", "The MCP server refused Nexus's credentials.");
    if (response.status === 403) throw new McpError("forbidden", "The MCP server refused this request.");
    if (response.status === 202) {
      await readBounded(response, 4096).catch(() => {});
      return { status: 202, headers: response.headers, message: null };
    }

    const type = (response.headers.get("content-type") || "").toLowerCase();
    if (body.id !== undefined && response.ok && type.startsWith("text/event-stream")) {
      const message = await readSse(response, body.id, limit);
      return { status: response.status, headers: response.headers, message };
    }

    const text = await readBounded(response, limit);
    let message = null;
    if (text) {
      try {
        message = JSON.parse(text);
      } catch {
        if (response.ok) throw new McpError("malformed", "The MCP server sent a response that is not JSON.");
      }
    }
    if (response.ok && body.id !== undefined && !isRpcResponse(message, body.id)) {
      throw new McpError("malformed", "The MCP server sent a response that is not a JSON-RPC answer to this request.");
    }
    return { status: response.status, headers: response.headers, message };
  } catch (e) {
    if (e instanceof McpError) throw e;
    if (signal.aborted) throw new McpError("timeout", "The MCP server did not answer in time.");
    throw new McpError("malformed", "The MCP server sent a response Nexus could not read.");
  }
}

function modernMeta() {
  return {
    "io.modelcontextprotocol/protocolVersion": MODERN_VERSION,
    "io.modelcontextprotocol/clientInfo": CLIENT_INFO,
    "io.modelcontextprotocol/clientCapabilities": {},
  };
}

function rpcErrorOf(message) {
  const err = message?.error;
  if (!err || typeof err !== "object") return null;
  return { code: Number.isInteger(err.code) ? err.code : 0, message: shortText(err.message) };
}

// A connection to one server for one user. Holds the negotiated era and, for
// legacy servers, the session id.
export class McpConnection {
  constructor(server, { token = "", fetchImpl = fetch } = {}) {
    this.server = server;
    this.token = token;
    this.fetchImpl = fetchImpl;
    this.era = null;
    this.protocolVersion = null;
    this.sessionId = null;
    this.serverInfo = null;
    // The raw discovery or initialize result, kept so the caller can check
    // everything the server said about itself before showing any of it.
    this.discovery = null;
    this.nextId = 1;
  }

  id() {
    return this.nextId++;
  }

  opts() {
    return { fetchImpl: this.fetchImpl };
  }

  async connect() {
    const id = this.id();
    const body = { jsonrpc: "2.0", id, method: "server/discover", params: { _meta: modernMeta() } };
    const res = await post(this.server, this.token, body, {
      "MCP-Protocol-Version": MODERN_VERSION,
      "Mcp-Method": "server/discover",
    }, this.opts());

    if (res.status >= 200 && res.status < 300 && res.message?.result) {
      const result = res.message.result;
      const versions = Array.isArray(result.supportedVersions) ? result.supportedVersions : [];
      if (versions.length && !versions.includes(MODERN_VERSION)) {
        return this.connectLegacy();
      }
      this.era = "modern";
      this.protocolVersion = MODERN_VERSION;
      this.discovery = result;
      this.serverInfo = pickServerInfo(result._meta?.["io.modelcontextprotocol/serverInfo"]);
      return this;
    }

    const err = rpcErrorOf(res.message);
    if (err && err.code === -32022) {
      const supported = Array.isArray(res.message.error.data?.supported) ? res.message.error.data.supported : [];
      if (supported.some((v) => LEGACY_ACCEPTED.has(v))) return this.connectLegacy();
      throw new McpError("unsupported", "The MCP server does not support a protocol version Nexus speaks.");
    }
    if (err && MODERN_ERROR_CODES.has(err.code)) {
      throw new McpError("protocol", `The MCP server rejected discovery: ${err.message}`);
    }
    if (res.status >= 400 && res.status < 500) return this.connectLegacy();
    throw new McpError("protocol", `The MCP server answered discovery with HTTP ${res.status}.`);
  }

  async connectLegacy() {
    const id = this.id();
    const res = await post(this.server, this.token, {
      jsonrpc: "2.0",
      id,
      method: "initialize",
      params: { protocolVersion: LEGACY_VERSION, capabilities: {}, clientInfo: CLIENT_INFO },
    }, {}, this.opts());
    const err = rpcErrorOf(res.message);
    if (err || !res.message?.result) {
      throw new McpError("protocol", err ? `The MCP server refused to initialize: ${err.message}` : `The MCP server answered initialize with HTTP ${res.status}.`);
    }
    const version = res.message.result.protocolVersion;
    if (!LEGACY_ACCEPTED.has(version)) {
      throw new McpError("unsupported", "The MCP server does not support a protocol version Nexus speaks.");
    }
    const sid = res.headers.get("mcp-session-id");
    if (sid !== null && !/^[\x21-\x7E]{1,256}$/.test(sid)) {
      throw new McpError("malformed", "The MCP server sent an invalid session id.");
    }
    this.era = "legacy";
    this.protocolVersion = version;
    this.sessionId = sid;
    this.discovery = res.message.result;
    this.serverInfo = pickServerInfo(res.message.result.serverInfo);

    const note = await post(this.server, this.token, { jsonrpc: "2.0", method: "notifications/initialized" },
      this.legacyHeaders(), this.opts());
    if (note.status >= 400) throw new McpError("protocol", `The MCP server refused the initialized notification (HTTP ${note.status}).`);
    return this;
  }

  legacyHeaders() {
    const h = { "MCP-Protocol-Version": this.protocolVersion };
    if (this.sessionId) h["Mcp-Session-Id"] = this.sessionId;
    return h;
  }

  async request(method, params = {}, extraHeaders = {}) {
    if (!this.era) throw new McpError("protocol", "Not connected.");
    const id = this.id();
    let body;
    let headers;
    if (this.era === "modern") {
      body = { jsonrpc: "2.0", id, method, params: { ...params, _meta: modernMeta() } };
      headers = { "MCP-Protocol-Version": MODERN_VERSION, "Mcp-Method": method, ...extraHeaders };
    } else {
      body = { jsonrpc: "2.0", id, method, params };
      headers = this.legacyHeaders();
    }
    const res = await post(this.server, this.token, body, headers, this.opts());
    if (this.era === "legacy" && res.status === 404 && this.sessionId) {
      // The session ended on the server. Forget it; the caller decides whether
      // to reconnect. A tool call is never re-sent from here.
      this.era = null;
      this.sessionId = null;
      throw new McpError("protocol", "The MCP server ended the session. Reconnect to continue.");
    }
    const err = rpcErrorOf(res.message);
    if (err) throw new McpError("rpc", err.message || "The MCP server returned an error.", { rpcCode: err.code });
    if (!res.message?.result) throw new McpError("protocol", `The MCP server answered with HTTP ${res.status}.`);
    const result = res.message.result;
    if (result.resultType !== undefined && result.resultType !== "complete") {
      throw new McpError("unsupported", "The MCP server asked for interactive input, which Nexus does not support.");
    }
    return result;
  }

  async listTools() {
    const tools = [];
    let cursor;
    for (let page = 0; page < MAX_TOOL_PAGES; page++) {
      const result = await this.request("tools/list", cursor ? { cursor } : {});
      if (!Array.isArray(result.tools)) throw new McpError("malformed", "The MCP server sent a tool list without tools.");
      tools.push(...result.tools);
      cursor = typeof result.nextCursor === "string" && result.nextCursor ? result.nextCursor : undefined;
      if (!cursor) break;
    }
    return tools;
  }

  async callTool(tool, args) {
    const headers = {};
    if (this.era === "modern") {
      headers["Mcp-Name"] = encodeHeaderValue(tool.name);
      for (const [path, name] of tool.headerParams || []) {
        let value = args;
        for (const key of path) value = value?.[key];
        if (value === undefined || value === null) continue;
        headers[`Mcp-Param-${name}`] = encodeHeaderValue(value);
      }
    }
    return this.request("tools/call", { name: tool.name, arguments: args }, headers);
  }

  async close() {
    if (this.era === "legacy" && this.sessionId) {
      const signal = AbortSignal.timeout(Math.min(this.server.timeoutMs, 3000));
      const headers = { "Mcp-Session-Id": this.sessionId, "MCP-Protocol-Version": this.protocolVersion };
      if (this.token) headers.Authorization = `Bearer ${this.token}`;
      await this.fetchImpl(this.server.url, { method: "DELETE", headers, redirect: "manual", signal })
        .then((r) => r.body?.cancel?.())
        .catch(() => {});
    }
    this.era = null;
    this.sessionId = null;
  }
}

function pickServerInfo(info) {
  if (!info || typeof info !== "object") return null;
  return { name: shortText(info.name, 80), version: shortText(info.version, 40) };
}
