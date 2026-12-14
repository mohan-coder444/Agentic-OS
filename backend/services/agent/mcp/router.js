// MCP Hub routes, mounted by the agent service at /mcp (browser: /agent/mcp).
//
//   GET  /servers                 operator-configured servers + this user's state
//   POST /servers/:id/connect     discover the server and its allowed tools
//   POST /servers/:id/disconnect  forget this user's connection
//   POST /servers/:id/review      validate arguments, issue a one-time approval
//   POST /servers/:id/call        run one approved call, return a bounded result
//
// Identity comes only from the gateway's x-user-id header. Connections and
// approvals are kept per user in memory, so one account never sees or uses
// another's. Every tool call needs its own approval for exactly the arguments
// that were reviewed, and nothing is retried. Tool output is untrusted data:
// it is cleaned, capped and labelled, never executed or followed.

import express from "express";
import { randomUUID } from "node:crypto";
import { z } from "zod";
import { validate } from "../../../shared/http/validate.mjs";
import { fail } from "../../../shared/http/errors.mjs";
import { registryReader, tokenFor } from "./registry.js";
import { McpConnection, McpError } from "./client.js";
import { cleanText, normalizeTool, validateArguments } from "./toolSchema.js";

export const MAX_RESULT_CHARS = 20000;
const REVIEW_TTL_MS = 5 * 60 * 1000;
const MAX_PENDING_REVIEWS = 20;

const serverParams = z.object({ id: z.string().regex(/^[a-z0-9][a-z0-9-]{0,39}$/) });
const toolName = z.string().min(1).max(128);
const argsSchema = z.record(z.string(), z.unknown()).optional();
const reviewBody = z.object({ tool: toolName, arguments: argsSchema });
const callBody = z.object({
  tool: toolName,
  arguments: argsSchema,
  reviewId: z.string().uuid(),
  confirm: z.literal(true),
});

// Key order must not change what was approved.
function stableJson(value) {
  if (Array.isArray(value)) return `[${value.map(stableJson).join(",")}]`;
  if (value && typeof value === "object") {
    return `{${Object.keys(value).sort().map((k) => `${JSON.stringify(k)}:${stableJson(value[k])}`).join(",")}}`;
  }
  return JSON.stringify(value);
}

function redact(text, token) {
  if (!token || token.length < 4) return text;
  return text.split(token).join("[redacted]");
}

// Turns a tools/call result into bounded plain text.
export function boundResult(result, token) {
  const parts = [];
  const blocks = Array.isArray(result?.content) ? result.content : [];
  for (const block of blocks.slice(0, 100)) {
    if (!block || typeof block !== "object") continue;
    if (block.type === "text") parts.push(cleanText(block.text, MAX_RESULT_CHARS + 1));
    else if (block.type === "resource" && typeof block.resource?.text === "string") {
      parts.push(cleanText(block.resource.text, MAX_RESULT_CHARS + 1));
    } else if (block.type === "resource_link") {
      parts.push(`[resource link: ${cleanText(block.name || block.uri || "", 200)}]`);
    } else if (typeof block.type === "string") {
      parts.push(`[${cleanText(block.type, 40)} content omitted]`);
    }
  }
  if (!parts.length && result?.structuredContent !== undefined) {
    try {
      parts.push(JSON.stringify(result.structuredContent, null, 2));
    } catch {
      parts.push("[structured content omitted]");
    }
  }
  let text = redact(parts.join("\n\n"), token);
  const truncated = text.length > MAX_RESULT_CHARS;
  if (truncated) text = text.slice(0, MAX_RESULT_CHARS);
  return { text, truncated, isError: result?.isError === true };
}

const KIND_STATUS = {
  timeout: 504,
  unreachable: 503,
  redirect: 502,
  unauthorized: 502,
  forbidden: 502,
  too_large: 502,
  malformed: 502,
  protocol: 502,
  rpc: 502,
  unsupported: 502,
};

// `retryable` is false for every tool call failure: a call that timed out may
// still have run on the server, so Nexus never invites a blind repeat.
function mcpFailure(res, err, { token, call = false } = {}) {
  if (!(err instanceof McpError)) {
    console.error("[mcp] unexpected failure:", err?.message);
    return fail(res, "INTERNAL");
  }
  const status = KIND_STATUS[err.kind] || 502;
  const message = redact(cleanText(err.message, 400), token);
  return res.status(status).json({
    message: call && err.kind === "timeout"
      ? `${message} The tool may still have run; check before calling it again.`
      : message,
    code: "SERVICE_UNAVAILABLE",
    retryable: !call && (err.kind === "timeout" || err.kind === "unreachable"),
    mcpError: err.kind,
  });
}

function publicTool(t) {
  return {
    name: t.name,
    title: t.title,
    description: t.description,
    inputSchema: t.inputSchema,
    readOnlyHint: t.readOnlyHint,
  };
}

export function createMcpRouter({ env = process.env, fetchImpl = fetch, now = () => Date.now() } = {}) {
  const readRegistry = registryReader(env);
  // userId -> Map<serverId, { conn, tools: Map<name, tool>, hidden, missing, connectedAt }>
  const connections = new Map();
  // userId -> Map<reviewId, { serverId, tool, args, expires }>
  const reviews = new Map();

  const router = express.Router();

  router.use((req, res, next) => {
    const userId = req.headers["x-user-id"];
    if (!userId) return fail(res, "NOT_AUTHENTICATED");
    req.mcpUser = String(userId);
    return next();
  });

  const localOnly = () => String(env.LOCAL_ONLY_MODE || "").toLowerCase() === "true";

  function refuseLocalOnly(req, res, next) {
    if (localOnly()) {
      return fail(res, "FORBIDDEN", "MCP tools are turned off in local-only mode.");
    }
    return next();
  }

  function findServer(req, res) {
    const server = readRegistry().servers.find((s) => s.id === req.valid.params.id);
    if (!server) {
      fail(res, "NOT_FOUND", "That MCP server is not configured.");
      return null;
    }
    return server;
  }

  function userConnections(userId) {
    if (!connections.has(userId)) connections.set(userId, new Map());
    return connections.get(userId);
  }

  function userReviews(userId) {
    if (!reviews.has(userId)) reviews.set(userId, new Map());
    const map = reviews.get(userId);
    const t = now();
    for (const [id, r] of map) if (r.expires <= t) map.delete(id);
    return map;
  }

  function dropServerReviews(userId, serverId) {
    const map = reviews.get(userId);
    if (!map) return;
    for (const [id, r] of map) if (r.serverId === serverId) map.delete(id);
  }

  function connectedTool(req, res, server, name) {
    const entry = connections.get(req.mcpUser)?.get(server.id);
    if (!entry) {
      fail(res, "FORBIDDEN", "Connect to this MCP server first.");
      return null;
    }
    if (!server.allowedTools.includes(name)) {
      fail(res, "FORBIDDEN", "That tool is not allowed on this server.");
      return null;
    }
    const tool = entry.tools.get(name);
    if (!tool) {
      fail(res, "NOT_FOUND", "This server does not offer that tool.");
      return null;
    }
    return { entry, tool };
  }

  router.get("/servers", (req, res) => {
    const { servers, errors } = readRegistry();
    const mine = connections.get(req.mcpUser);
    res.json({
      localOnly: localOnly(),
      configErrors: errors.length,
      servers: servers.map((s) => {
        const entry = mine?.get(s.id);
        return {
          id: s.id,
          label: s.label,
          host: new URL(s.url).host,
          transport: s.transport,
          allowedTools: s.allowedTools,
          connected: !!entry,
          ...(entry
            ? {
                protocol: entry.conn.era,
                serverInfo: entry.conn.serverInfo,
                connectedAt: entry.connectedAt,
                tools: [...entry.tools.values()].map(publicTool),
                hiddenTools: entry.hidden,
                missingTools: entry.missing,
              }
            : {}),
        };
      }),
    });
  });

  router.post("/servers/:id/connect", refuseLocalOnly, validate({ params: serverParams }), async (req, res) => {
    const server = findServer(req, res);
    if (!server) return;
    const token = tokenFor(server, env);
    if (server.tokenEnv && !token) {
      return fail(res, "SERVICE_UNAVAILABLE", "This MCP server's credential is not configured on the server.");
    }
    const mine = userConnections(req.mcpUser);
    const previous = mine.get(server.id);
    if (previous) {
      mine.delete(server.id);
      dropServerReviews(req.mcpUser, server.id);
      await previous.conn.close();
    }

    const conn = new McpConnection(server, { token, fetchImpl });
    let listed;
    try {
      await conn.connect();
      listed = await conn.listTools();
    } catch (err) {
      await conn.close();
      return mcpFailure(res, err, { token });
    }

    const tools = new Map();
    let hidden = 0;
    for (const raw of listed) {
      const tool = normalizeTool(raw);
      if (!tool) {
        console.warn(`[mcp] ${server.id}: rejected an invalid tool definition`);
        continue;
      }
      if (server.allowedTools.includes(tool.name) && !tools.has(tool.name)) tools.set(tool.name, tool);
      else hidden += 1;
    }
    const missing = server.allowedTools.filter((name) => !tools.has(name));
    const entry = { conn, tools, hidden, missing, connectedAt: new Date(now()).toISOString() };
    mine.set(server.id, entry);
    res.json({
      id: server.id,
      connected: true,
      protocol: conn.era,
      serverInfo: conn.serverInfo,
      tools: [...tools.values()].map(publicTool),
      hiddenTools: hidden,
      missingTools: missing,
    });
  });

  router.post("/servers/:id/disconnect", validate({ params: serverParams }), async (req, res) => {
    const id = req.valid.params.id;
    const mine = connections.get(req.mcpUser);
    const entry = mine?.get(id);
    dropServerReviews(req.mcpUser, id);
    if (entry) {
      mine.delete(id);
      await entry.conn.close();
    }
    res.json({ id, connected: false });
  });

  router.post("/servers/:id/review", refuseLocalOnly, validate({ params: serverParams, body: reviewBody }), (req, res) => {
    const server = findServer(req, res);
    if (!server) return;
    const found = connectedTool(req, res, server, req.valid.body.tool);
    if (!found) return;
    const checked = validateArguments(found.tool, req.valid.body.arguments);
    if (!checked.ok) return fail(res, "INVALID_INPUT", "These arguments do not fit the tool.", { issues: checked.issues });

    const pending = userReviews(req.mcpUser);
    if (pending.size >= MAX_PENDING_REVIEWS) {
      const oldest = [...pending.entries()].sort((a, b) => a[1].expires - b[1].expires)[0];
      pending.delete(oldest[0]);
    }
    const reviewId = randomUUID();
    const expires = now() + REVIEW_TTL_MS;
    pending.set(reviewId, { serverId: server.id, tool: found.tool.name, args: stableJson(checked.args), expires });
    res.json({
      reviewId,
      server: server.id,
      tool: found.tool.name,
      arguments: checked.args,
      readOnlyHint: found.tool.readOnlyHint,
      expiresAt: new Date(expires).toISOString(),
    });
  });

  router.post("/servers/:id/call", refuseLocalOnly, validate({ params: serverParams, body: callBody }), async (req, res) => {
    const server = findServer(req, res);
    if (!server) return;
    const { tool: name, reviewId } = req.valid.body;
    const pending = userReviews(req.mcpUser);
    const review = pending.get(reviewId);
    // Single use: the approval is spent whatever happens next.
    pending.delete(reviewId);
    const args = req.valid.body.arguments ?? {};
    if (!review || review.serverId !== server.id || review.tool !== name || review.args !== stableJson(args)) {
      return fail(res, "FORBIDDEN", "This call was not approved as sent. Review the arguments again.");
    }
    const found = connectedTool(req, res, server, name);
    if (!found) return;
    const checked = validateArguments(found.tool, args);
    if (!checked.ok) return fail(res, "INVALID_INPUT", "These arguments do not fit the tool.", { issues: checked.issues });

    const token = tokenFor(server, env);
    const started = now();
    let result;
    try {
      result = await found.entry.conn.callTool(found.tool, checked.args);
    } catch (err) {
      if (err instanceof McpError && err.message.includes("ended the session")) {
        connections.get(req.mcpUser)?.delete(server.id);
      }
      return mcpFailure(res, err, { token, call: true });
    }
    const bounded = boundResult(result, token);
    res.json({
      server: server.id,
      tool: name,
      arguments: checked.args,
      elapsedMs: now() - started,
      untrusted: true,
      ...bounded,
    });
  });

  return router;
}

export default createMcpRouter();
