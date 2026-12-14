// MCP Hub behaviour against a real local MCP server (mcp/example-server.js).
//
// Run: node --test mcp/*.test.mjs

import { test, before, after, beforeEach } from "node:test";
import assert from "node:assert/strict";
import express from "express";
import { startExampleServer } from "./example-server.js";
import { createMcpRouter, MAX_RESULT_CHARS } from "./router.js";
import { parseRegistry } from "./registry.js";
import { errorHandler } from "../../../shared/http/errorHandler.mjs";

const TOKEN = "fixture-token-4f2a9c";
let mcp;
let legacy;
let hub;
let env;

function registry(extra = []) {
  return JSON.stringify([
    {
      id: "example",
      label: "Example tools",
      url: mcp.url,
      tokenEnv: "NEXUS_MCP_EXAMPLE_TOKEN",
      allowedTools: ["echo", "word_count", "add_note", "lookup"],
      timeoutMs: 1000,
    },
    {
      id: "legacy",
      label: "Legacy tools",
      url: legacy.url,
      tokenEnv: "NEXUS_MCP_LEGACY_TOKEN",
      allowedTools: ["echo"],
      timeoutMs: 1000,
    },
    ...extra,
  ]);
}

async function startHub(hubEnv) {
  const app = express();
  app.use(express.json());
  app.use("/mcp", createMcpRouter({ env: hubEnv }));
  app.use(errorHandler);
  return new Promise((resolve) => {
    const server = app.listen(0, "127.0.0.1", () => {
      resolve({ base: `http://127.0.0.1:${server.address().port}/mcp`, close: () => new Promise((d) => server.close(d)) });
    });
  });
}

async function api(path, { user = "alice", method = "GET", body } = {}) {
  const headers = { "Content-Type": "application/json" };
  if (user) headers["x-user-id"] = user;
  const r = await fetch(`${hub.base}${path}`, { method, headers, body: body ? JSON.stringify(body) : undefined });
  const text = await r.text();
  return { status: r.status, body: text ? JSON.parse(text) : null, text };
}

async function connect(user = "alice", id = "example") {
  return api(`/servers/${id}/connect`, { user, method: "POST" });
}

async function reviewAndCall(tool, args, { user = "alice", id = "example" } = {}) {
  const review = await api(`/servers/${id}/review`, { user, method: "POST", body: { tool, arguments: args } });
  assert.equal(review.status, 200, review.text);
  return api(`/servers/${id}/call`, {
    user,
    method: "POST",
    body: { tool, arguments: args, reviewId: review.body.reviewId, confirm: true },
  });
}

before(async () => {
  mcp = await startExampleServer({ token: TOKEN, era: "modern" });
  legacy = await startExampleServer({ token: "legacy-token-77", era: "legacy" });
  env = {
    NEXUS_MCP_EXAMPLE_TOKEN: TOKEN,
    NEXUS_MCP_LEGACY_TOKEN: "legacy-token-77",
  };
  env.NEXUS_MCP_SERVERS = registry();
  hub = await startHub(env);
});

after(async () => {
  await hub.close();
  await mcp.close();
  await legacy.close();
});

beforeEach(() => {
  mcp.setFaults({});
  env.LOCAL_ONLY_MODE = "";
  env.NEXUS_MCP_SERVERS = registry();
  env.NEXUS_MCP_EXAMPLE_TOKEN = TOKEN;
});

test("requests without a gateway identity are refused", async () => {
  const r = await api("/servers", { user: null });
  assert.equal(r.status, 401);
  assert.equal(r.body.code, "NOT_AUTHENTICATED");
});

test("lists operator servers without URLs paths, tokens or env names", async () => {
  const r = await api("/servers");
  assert.equal(r.status, 200);
  assert.deepEqual(r.body.servers.map((s) => s.id), ["example", "legacy"]);
  assert.equal(r.body.servers[0].connected, false);
  assert.ok(!r.text.includes(TOKEN));
  assert.ok(!r.text.includes("NEXUS_MCP_EXAMPLE_TOKEN"));
});

test("connect discovers the modern server and lists only allowed tools across pages", async () => {
  const r = await connect();
  assert.equal(r.status, 200, r.text);
  assert.equal(r.body.protocol, "modern");
  assert.deepEqual(r.body.tools.map((t) => t.name).sort(), ["add_note", "echo", "lookup", "word_count"]);
  assert.equal(r.body.hiddenTools, 1, "delete_everything is hidden");
  assert.ok(!r.text.includes("delete_everything"));
  const discover = mcp.state.requests.find((q) => q.headers["mcp-method"] === "server/discover");
  assert.equal(discover.headers["mcp-protocol-version"], "2026-07-28");
  assert.equal(discover.headers.authorization, `Bearer ${TOKEN}`);
});

test("falls back to the initialize handshake for a legacy server", async () => {
  const r = await connect("alice", "legacy");
  assert.equal(r.status, 200, r.text);
  assert.equal(r.body.protocol, "legacy");
  assert.deepEqual(r.body.tools.map((t) => t.name), ["echo"]);
  const call = await reviewAndCall("echo", { text: "old era" }, { id: "legacy" });
  assert.equal(call.status, 200, call.text);
  assert.equal(call.body.text, "old era");
  const d = await api("/servers/legacy/disconnect", { method: "POST" });
  assert.equal(d.status, 200);
  assert.ok(legacy.state.requests.some((q) => q.method === "DELETE"), "session is terminated");
});

test("approved call runs once and returns a bounded, untrusted result", async () => {
  await connect();
  const before = mcp.state.calls.length;
  const r = await reviewAndCall("echo", { text: "hello hub" });
  assert.equal(r.status, 200, r.text);
  assert.equal(r.body.text, "hello hub");
  assert.equal(r.body.untrusted, true);
  assert.equal(r.body.isError, false);
  assert.equal(mcp.state.calls.length, before + 1);
  const sent = mcp.state.requests.at(-1).headers;
  assert.equal(sent["mcp-method"], "tools/call");
  assert.equal(sent["mcp-name"], "echo");
});

test("x-mcp-header parameters are mirrored into Mcp-Param headers", async () => {
  await connect();
  const r = await reviewAndCall("lookup", { region: "eu", key: "k1" });
  assert.equal(r.status, 200, r.text);
  assert.equal(r.body.text, "k1 in eu: ok");
  assert.equal(mcp.state.requests.at(-1).headers["mcp-param-region"], "eu");
});

test("a call needs a review; approvals are single use and bound to the arguments", async () => {
  await connect();
  const before = mcp.state.calls.length;

  const noReview = await api("/servers/example/call", {
    method: "POST",
    body: { tool: "echo", arguments: { text: "x" }, reviewId: "00000000-0000-4000-8000-000000000000", confirm: true },
  });
  assert.equal(noReview.status, 403);

  const review = await api("/servers/example/review", { method: "POST", body: { tool: "add_note", arguments: { title: "a" } } });
  assert.equal(review.status, 200);
  const unconfirmed = await api("/servers/example/call", {
    method: "POST",
    body: { tool: "add_note", arguments: { title: "a" }, reviewId: review.body.reviewId },
  });
  assert.equal(unconfirmed.status, 400, "confirm: true is required");

  const swapped = await api("/servers/example/call", {
    method: "POST",
    body: { tool: "add_note", arguments: { title: "something else" }, reviewId: review.body.reviewId, confirm: true },
  });
  assert.equal(swapped.status, 403, "arguments changed after review");

  const reused = await api("/servers/example/call", {
    method: "POST",
    body: { tool: "add_note", arguments: { title: "a" }, reviewId: review.body.reviewId, confirm: true },
  });
  assert.equal(reused.status, 403, "the approval was spent by the refused attempt");
  assert.equal(mcp.state.calls.length, before, "no tool ran");
});

test("review validates arguments against the tool schema", async () => {
  await connect();
  const missing = await api("/servers/example/review", { method: "POST", body: { tool: "echo", arguments: {} } });
  assert.equal(missing.status, 400);
  assert.equal(missing.body.code, "INVALID_INPUT");
  assert.equal(missing.body.issues[0].path, "text");
  const extra = await api("/servers/example/review", { method: "POST", body: { tool: "echo", arguments: { text: "a", cmd: "rm" } } });
  assert.equal(extra.status, 400);
  const enumBad = await api("/servers/example/review", { method: "POST", body: { tool: "lookup", arguments: { region: "mars", key: "k" } } });
  assert.equal(enumBad.status, 400);
});

test("tools outside the allowlist and unknown servers are refused", async () => {
  await connect();
  const denied = await api("/servers/example/review", { method: "POST", body: { tool: "delete_everything", arguments: {} } });
  assert.equal(denied.status, 403);
  const unknown = await api("/servers/nowhere/connect", { method: "POST" });
  assert.equal(unknown.status, 404);
  const badId = await api("/servers/..%2Fetc/connect", { method: "POST" });
  assert.equal(badId.status, 400);
});

test("connections are per user and disconnect removes access", async () => {
  await connect("alice");
  const bob = await api("/servers/example/review", { user: "bob", method: "POST", body: { tool: "echo", arguments: { text: "x" } } });
  assert.equal(bob.status, 403, "bob has not connected");
  const bobList = await api("/servers", { user: "bob" });
  assert.equal(bobList.body.servers[0].connected, false);

  const review = await api("/servers/example/review", { method: "POST", body: { tool: "echo", arguments: { text: "x" } } });
  const stolen = await api("/servers/example/call", {
    user: "bob",
    method: "POST",
    body: { tool: "echo", arguments: { text: "x" }, reviewId: review.body.reviewId, confirm: true },
  });
  assert.equal(stolen.status, 403, "bob cannot use alice's approval");

  const d = await api("/servers/example/disconnect", { method: "POST" });
  assert.equal(d.body.connected, false);
  const after = await api("/servers/example/review", { method: "POST", body: { tool: "echo", arguments: { text: "x" } } });
  assert.equal(after.status, 403);
});

test("unauthenticated upstream: wrong or missing credential is refused without leaking it", async () => {
  env.NEXUS_MCP_EXAMPLE_TOKEN = "wrong-token-123";
  const wrong = await connect();
  assert.equal(wrong.status, 502);
  assert.equal(wrong.body.mcpError, "unauthorized");
  assert.ok(!wrong.text.includes("wrong-token-123"));

  delete env.NEXUS_MCP_EXAMPLE_TOKEN;
  const missing = await connect();
  assert.equal(missing.status, 503);
  assert.match(missing.body.message, /credential is not configured/);
});

test("timeouts are reported, and a timed-out call is not retried", async () => {
  await connect();
  const review = await api("/servers/example/review", { method: "POST", body: { tool: "add_note", arguments: { title: "slow" } } });
  mcp.setFaults({ delayMs: 1500 });
  const before = mcp.state.requests.length;
  const r = await api("/servers/example/call", {
    method: "POST",
    body: { tool: "add_note", arguments: { title: "slow" }, reviewId: review.body.reviewId, confirm: true },
  });
  assert.equal(r.status, 504);
  assert.equal(r.body.retryable, false);
  assert.match(r.body.message, /may still have run/);
  assert.equal(mcp.state.requests.length, before + 1, "exactly one POST");
});

test("malformed, mismatched and oversized responses are rejected", async () => {
  await connect();
  for (const faults of [{ malformed: true }, { wrongId: true }, { huge: 2 * 1024 * 1024 }]) {
    mcp.setFaults(faults);
    const r = await reviewAndCall("echo", { text: "x" });
    assert.equal(r.status, 502, JSON.stringify(faults));
    assert.ok(["malformed", "too_large"].includes(r.body.mcpError));
  }
});

test("large results are truncated and tool errors are surfaced as data", async () => {
  await connect();
  mcp.setFaults({ huge: MAX_RESULT_CHARS + 500 });
  const big = await reviewAndCall("echo", { text: "x" });
  assert.equal(big.status, 200);
  assert.equal(big.body.truncated, true);
  assert.equal(big.body.text.length, MAX_RESULT_CHARS);

  mcp.setFaults({ toolErrorText: `upstream failed using ${TOKEN}` });
  const failed = await reviewAndCall("echo", { text: "x" });
  assert.equal(failed.status, 200);
  assert.equal(failed.body.isError, true);
  assert.ok(!failed.text.includes(TOKEN), "credential is redacted from tool output");
});

test("SSE responses are read up to the final answer", async () => {
  await connect();
  mcp.setFaults({ sse: true });
  const r = await reviewAndCall("word_count", { text: "one two three" });
  assert.equal(r.status, 200, r.text);
  assert.equal(r.body.text, "3 words");
});

test("redirects are not followed", async () => {
  mcp.setFaults({ redirect: true });
  const r = await connect();
  assert.equal(r.status, 502);
  assert.equal(r.body.mcpError, "redirect");
});

test("local-only mode refuses MCP use", async () => {
  await connect();
  env.LOCAL_ONLY_MODE = "true";
  const c = await connect();
  assert.equal(c.status, 403);
  const rv = await api("/servers/example/review", { method: "POST", body: { tool: "echo", arguments: { text: "x" } } });
  assert.equal(rv.status, 403);
  const list = await api("/servers");
  assert.equal(list.body.localOnly, true);
});

test("registry rejects arbitrary endpoints and unsafe credential references", () => {
  const { servers, errors } = parseRegistry(JSON.stringify([
    { id: "plain", url: "http://example.com/mcp", allowedTools: ["a"] },
    { id: "creds", url: "https://u:p@example.com/mcp", allowedTools: ["a"] },
    { id: "secret", url: "https://example.com/mcp", tokenEnv: "JWT_SECRET", allowedTools: ["a"] },
    { id: "noallow", url: "https://example.com/mcp", allowedTools: [] },
    { id: "cmd", command: "bash", allowedTools: ["a"] },
    { id: "ok", url: "https://example.com/mcp", tokenEnv: "NEXUS_MCP_OK_TOKEN", allowedTools: ["a"] },
    { id: "loop", url: "http://127.0.0.1:9/mcp", allowedTools: ["a"] },
  ]));
  assert.deepEqual(servers.map((s) => s.id), ["ok", "loop"]);
  assert.equal(errors.length, 5);
  assert.deepEqual(parseRegistry("not json").servers, []);
});
