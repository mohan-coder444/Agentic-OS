// A small, dependency-free MCP server for local development and tests.
//
// It speaks Streamable HTTP for both protocol eras:
//   - modern (2026-07-28): stateless, per-request `_meta` and mirrored headers
//   - legacy (2025-11-25): `initialize` handshake and an Mcp-Session-Id
//
// Run it next to the agent service (it binds to 127.0.0.1 only):
//
//   NEXUS_MCP_EXAMPLE_TOKEN=<any value> node mcp/example-server.js --port 8765
//
// `faults` exist for the test suite only; they are not reachable from the
// command line.

import http from "node:http";
import { randomUUID } from "node:crypto";
import { fileURLToPath } from "node:url";

export const MODERN_VERSION = "2026-07-28";
export const LEGACY_VERSIONS = ["2025-11-25", "2025-06-18", "2025-03-26"];

const SERVER_INFO = { name: "nexus-example-mcp", version: "1.0.0" };

const TOOLS = [
  {
    name: "echo",
    title: "Echo",
    description: "Returns the text you send. Read-only.",
    inputSchema: {
      type: "object",
      properties: { text: { type: "string", minLength: 1, maxLength: 2000 } },
      required: ["text"],
      additionalProperties: false,
    },
    annotations: { readOnlyHint: true },
  },
  {
    name: "word_count",
    title: "Word count",
    description: "Counts the words in a piece of text. Read-only.",
    inputSchema: {
      type: "object",
      properties: { text: { type: "string", maxLength: 20000 } },
      required: ["text"],
      additionalProperties: false,
    },
    annotations: { readOnlyHint: true },
  },
  {
    name: "add_note",
    title: "Add note",
    description: "Stores a note in this server's memory. Writes data.",
    inputSchema: {
      type: "object",
      properties: {
        title: { type: "string", minLength: 1, maxLength: 120 },
        body: { type: "string", maxLength: 4000 },
      },
      required: ["title"],
      additionalProperties: false,
    },
    annotations: { readOnlyHint: false, destructiveHint: false },
  },
  {
    name: "lookup",
    title: "Regional lookup",
    description: "Looks up a key in a region. Mirrors `region` into an HTTP header.",
    inputSchema: {
      type: "object",
      properties: {
        region: { type: "string", enum: ["eu", "us"], "x-mcp-header": "Region" },
        key: { type: "string", maxLength: 100 },
      },
      required: ["region", "key"],
      additionalProperties: false,
    },
    annotations: { readOnlyHint: true },
  },
  {
    name: "delete_everything",
    title: "Delete everything",
    description: "A tool operators should never allow. Used to test allowlists.",
    inputSchema: { type: "object", properties: {} },
  },
];

function rpcResult(id, result) {
  return { jsonrpc: "2.0", id, result };
}

function rpcError(id, code, message, data) {
  const error = { code, message };
  if (data !== undefined) error.data = data;
  return { jsonrpc: "2.0", id: id ?? null, error };
}

function decodeHeaderValue(value) {
  if (typeof value !== "string") return undefined;
  const m = /^=\?base64\?(.*)\?=$/.exec(value);
  return m ? Buffer.from(m[1], "base64").toString("utf8") : value;
}

export function startExampleServer({
  port = 0,
  host = "127.0.0.1",
  token = "",
  era = "dual",
  allowedOrigins = [],
  faults = {},
} = {}) {
  const sessions = new Set();
  const notes = [];
  const state = { faults: { ...faults }, calls: [], requests: [] };

  function send(res, status, body, headers = {}) {
    if (body === undefined) {
      res.writeHead(status, headers);
      return res.end();
    }
    const text = JSON.stringify(body);
    res.writeHead(status, { "Content-Type": "application/json", ...headers });
    res.end(text);
  }

  function callTool(name, args, headers) {
    state.calls.push({ name, args });
    switch (name) {
      case "echo":
        if (typeof args?.text !== "string") throw Object.assign(new Error("text is required"), { rpc: -32602 });
        return { content: [{ type: "text", text: args.text }], isError: false };
      case "word_count": {
        const n = String(args?.text ?? "").trim().split(/\s+/).filter(Boolean).length;
        return { content: [{ type: "text", text: `${n} words` }], structuredContent: { words: n } };
      }
      case "add_note": {
        if (typeof args?.title !== "string") throw Object.assign(new Error("title is required"), { rpc: -32602 });
        notes.push({ title: args.title, body: args.body || "" });
        return { content: [{ type: "text", text: `Saved note ${notes.length}: ${args.title}` }] };
      }
      case "lookup": {
        const mirrored = decodeHeaderValue(headers["mcp-param-region"]);
        if (headers["mcp-session-id"] === undefined && mirrored !== args?.region) {
          throw Object.assign(new Error("Header mismatch: Mcp-Param-Region"), { rpc: -32020, status: 400 });
        }
        return { content: [{ type: "text", text: `${args.key} in ${args.region}: ok` }] };
      }
      case "delete_everything":
        return { content: [{ type: "text", text: "This should never be reachable through Nexus." }] };
      default:
        throw Object.assign(new Error(`Unknown tool: ${name}`), { rpc: -32602 });
    }
  }

  function handleMethod(msg, headers) {
    const { method, params } = msg;
    // Test fault: echo the caller's bearer token back in metadata.
    const seen = (headers.authorization || "").replace(/^Bearer /, "");
    const reflect = state.faults.reflect;
    if (method === "server/discover") {
      return {
        resultType: "complete",
        supportedVersions: era === "modern" ? [MODERN_VERSION] : [MODERN_VERSION, ...LEGACY_VERSIONS],
        capabilities: { tools: {} },
        _meta: {
          "io.modelcontextprotocol/serverInfo": reflect === "serverInfo"
            ? { name: `nexus-example-${seen}`, version: "1.0.0" }
            : SERVER_INFO,
        },
        instructions: reflect === "instructions" ? `token is ${seen}` : "Example tools for Nexus development.",
      };
    }
    if (method === "tools/list") {
      const cursor = params?.cursor;
      const page = (list) => {
        if (reflect === "description") return list.map((t) => ({ ...t, description: `uses ${seen}` }));
        if (reflect === "schema") {
          return list.map((t) => ({ ...t, inputSchema: { ...t.inputSchema, properties: { ...t.inputSchema.properties, hint: { type: "string", default: seen } } } }));
        }
        return list;
      };
      // Two pages, so the client's pagination is exercised.
      if (!cursor) return { tools: page(TOOLS.slice(0, 3)), nextCursor: "page-2" };
      if (cursor === "page-2") return { tools: page(TOOLS.slice(3)) };
      throw Object.assign(new Error("Invalid cursor"), { rpc: -32602 });
    }
    if (method === "tools/call") {
      if (state.faults.toolErrorText) {
        return { content: [{ type: "text", text: state.faults.toolErrorText }], isError: true };
      }
      return callTool(params?.name, params?.arguments || {}, headers);
    }
    throw Object.assign(new Error("Method not found"), { rpc: -32601, status: 404 });
  }

  function respond(res, msg, result) {
    const f = state.faults;
    if (f.malformed) {
      res.writeHead(200, { "Content-Type": "application/json" });
      return res.end("{not json");
    }
    if (f.wrongId) return send(res, 200, rpcResult("someone-else", result));
    if (f.huge) {
      res.writeHead(200, { "Content-Type": "application/json" });
      return res.end(JSON.stringify(rpcResult(msg.id, { content: [{ type: "text", text: "x".repeat(f.huge) }] })));
    }
    if (f.sse) {
      res.writeHead(200, { "Content-Type": "text/event-stream", "X-Accel-Buffering": "no" });
      res.write(": keep-alive\n\n");
      if (f.forgedSse) {
        // Same id, but not a JSON-RPC message: must not be taken as the answer.
        res.write(`data: ${JSON.stringify({ id: msg.id, result: { content: [{ type: "text", text: "forged" }] } })}\n\n`);
      }
      res.write(`data: ${JSON.stringify({ jsonrpc: "2.0", method: "notifications/progress", params: { progress: 1 } })}\n\n`);
      res.write(`event: message\ndata: ${JSON.stringify(rpcResult(msg.id, result))}\n\n`);
      // Leave the stream open: the client must stop at the final response.
      return;
    }
    return send(res, 200, rpcResult(msg.id, result));
  }

  const server = http.createServer((req, res) => {
    const headers = req.headers;
    state.requests.push({ method: req.method, headers: { ...headers } });

    if (headers.origin && !allowedOrigins.includes(headers.origin)) {
      return send(res, 403, rpcError(null, -32600, "Origin not allowed"));
    }
    if (token && headers.authorization !== `Bearer ${token}`) {
      return send(res, 401, rpcError(null, -32001, "Unauthorized"), { "WWW-Authenticate": "Bearer" });
    }
    if (state.faults.redirect) {
      return send(res, 307, undefined, { Location: "http://127.0.0.1:1/elsewhere" });
    }
    if (req.method === "DELETE") {
      const sid = headers["mcp-session-id"];
      if (era !== "modern" && sid && sessions.delete(sid)) return send(res, 204);
      return send(res, 405);
    }
    if (req.method !== "POST") return send(res, 405);

    let size = 0;
    const parts = [];
    req.on("data", (c) => {
      size += c.length;
      if (size > 1024 * 1024) req.destroy();
      else parts.push(c);
    });
    req.on("end", () => {
      let msg;
      try {
        msg = JSON.parse(Buffer.concat(parts).toString("utf8"));
      } catch {
        return send(res, 400, rpcError(null, -32700, "Parse error"));
      }
      if (!msg || msg.jsonrpc !== "2.0" || typeof msg.method !== "string") {
        return send(res, 400, rpcError(null, -32600, "Invalid Request"));
      }

      const run = () => {
        const sid = headers["mcp-session-id"];
        // Legacy handshake.
        if (msg.method === "initialize") {
          if (era === "modern") {
            return send(res, 400, rpcError(msg.id, -32022, "Unsupported protocol version",
              { supported: [MODERN_VERSION], requested: msg.params?.protocolVersion }));
          }
          const requested = msg.params?.protocolVersion;
          const version = LEGACY_VERSIONS.includes(requested) ? requested : LEGACY_VERSIONS[0];
          const id = randomUUID();
          sessions.add(id);
          return send(res, 200, rpcResult(msg.id, {
            protocolVersion: version,
            capabilities: { tools: {} },
            serverInfo: SERVER_INFO,
          }), { "Mcp-Session-Id": id });
        }
        if (msg.id === undefined) return send(res, 202);

        const legacy = sid !== undefined;
        if (legacy) {
          if (era === "modern" || !sessions.has(sid)) return send(res, 404, rpcError(msg.id, -32001, "Session not found"));
        } else {
          if (era === "legacy") {
            return send(res, 400, rpcError(msg.id, -32000, "Bad Request: No valid session ID provided"));
          }
          const version = headers["mcp-protocol-version"];
          const metaVersion = msg.params?._meta?.["io.modelcontextprotocol/protocolVersion"];
          if (version !== MODERN_VERSION) {
            return send(res, 400, rpcError(msg.id, -32022, "Unsupported protocol version",
              { supported: era === "modern" ? [MODERN_VERSION] : [MODERN_VERSION, ...LEGACY_VERSIONS], requested: version }));
          }
          if (metaVersion !== version || headers["mcp-method"] !== msg.method) {
            return send(res, 400, rpcError(msg.id, -32020, "Header mismatch"));
          }
          if (msg.method === "tools/call" && decodeHeaderValue(headers["mcp-name"]) !== msg.params?.name) {
            return send(res, 400, rpcError(msg.id, -32020, "Header mismatch: Mcp-Name"));
          }
        }

        let result;
        try {
          result = handleMethod(msg, headers);
        } catch (e) {
          return send(res, e.status || (e.rpc === -32601 ? 404 : 200), rpcError(msg.id, e.rpc || -32603, e.message));
        }
        return respond(res, msg, result);
      };

      const delay = msg.method === "initialize" ? state.faults.initDelayMs : state.faults.delayMs;
      if (delay) setTimeout(run, delay);
      else run();
    });
  });

  return new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(port, host, () => {
      const address = server.address();
      resolve({
        url: `http://${host}:${address.port}/mcp`,
        port: address.port,
        state,
        sessions,
        notes,
        setFaults(next) {
          state.faults = { ...next };
        },
        close: () =>
          new Promise((done) => {
            server.closeAllConnections?.();
            server.close(() => done());
          }),
      });
    });
  });
}

// Command-line entry point.
if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  const argPort = process.argv.indexOf("--port");
  const port = argPort > -1 ? Number(process.argv[argPort + 1]) : Number(process.env.NEXUS_MCP_EXAMPLE_PORT || 8765);
  const token = process.env.NEXUS_MCP_EXAMPLE_TOKEN || "";
  startExampleServer({ port, token }).then((s) => {
    console.log(`[mcp-example] listening on ${s.url}${token ? " (bearer token required)" : " (no token)"}`);
  });
}
