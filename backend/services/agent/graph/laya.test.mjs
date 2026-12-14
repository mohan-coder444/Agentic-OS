import { test, after } from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import { classifyWithLaya, LAYA_ROUTES, LAYA_TIMEOUT_MS, LAYA_MAX_PROMPT_BYTES } from "./laya.js";
import { summary } from "../config/ledger.js";

const servers = [];
after(() => Promise.all(servers.map((s) => new Promise((r) => { s.closeAllConnections?.(); s.close(r); }))));

async function serve(handler) {
  const server = http.createServer(handler);
  servers.push(server);
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  return `http://127.0.0.1:${server.address().port}/classify`;
}

function json(status, body) {
  return (req, res) => {
    let raw = "";
    req.on("data", (c) => { raw += c; });
    req.on("end", () => {
      res.writeHead(status, { "Content-Type": "application/json" });
      res.end(typeof body === "function" ? JSON.stringify(body(JSON.parse(raw || "{}"))) : JSON.stringify(body));
    });
  };
}

test("uses the agreed limits and six labels", () => {
  assert.equal(LAYA_TIMEOUT_MS, 1500);
  assert.equal(LAYA_MAX_PROMPT_BYTES, 4096);
  assert.deepEqual([...LAYA_ROUTES], ["chat", "search", "coding", "pdf", "ppt", "image"]);
});

for (const route of ["chat", "search", "coding", "pdf", "ppt", "image"]) {
  test(`accepts a confident ${route} decision`, async () => {
    const url = await serve(json(200, { route, confidence: 0.6 }));
    const r = await classifyWithLaya("hello", { url });
    assert.equal(r.ok, true);
    assert.equal(r.route, route);
    assert.equal(r.confidence, 0.6);
    assert.equal(typeof r.elapsedMs, "number");
  });
}

test("sends only the prompt as JSON to the configured POST URL", async () => {
  let seen;
  const url = await serve((req, res) => {
    let raw = "";
    req.on("data", (c) => { raw += c; });
    req.on("end", () => {
      seen = { method: req.method, path: req.url, type: req.headers["content-type"], body: JSON.parse(raw) };
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ route: "chat", confidence: 0.9 }));
    });
  });
  await classifyWithLaya("explain recursion", { url });
  assert.equal(seen.method, "POST");
  assert.equal(seen.path, "/classify");
  assert.match(seen.type, /application\/json/);
  assert.deepEqual(seen.body, { prompt: "explain recursion" });
});

test("missing config is not attempted", async () => {
  const r = await classifyWithLaya("hello", { url: "" });
  assert.deepEqual({ ok: r.ok, reason: r.reason }, { ok: false, reason: "unset" });
});

test("malformed config is rejected without a request", async () => {
  for (const url of ["not a url", "ftp://127.0.0.1/classify", "file:///etc/passwd"]) {
    const r = await classifyWithLaya("hello", { url });
    assert.equal(r.reason, "invalid_config", url);
  }
});

test("times out at the deadline", async () => {
  const url = await serve((_req, res) => { setTimeout(() => { res.writeHead(200); res.end("{}"); }, 1000); });
  const start = Date.now();
  const r = await classifyWithLaya("hello", { url, timeoutMs: 100 });
  assert.equal(r.reason, "timeout");
  assert.ok(Date.now() - start < 800, "deadline was not enforced");
});

test("low confidence takes the fallback", async () => {
  const url = await serve(json(200, { route: "coding", confidence: 0.01 }));
  const r = await classifyWithLaya("hello", { url });
  assert.equal(r.ok, false);
  assert.equal(r.reason, "low_confidence");
  assert.equal(r.route, undefined);
});

test("minimum confidence is configurable", async () => {
  const url = await serve(json(200, { route: "coding", confidence: 0.4 }));
  assert.equal((await classifyWithLaya("x", { url, minConfidence: 0.5 })).reason, "low_confidence");
  assert.equal((await classifyWithLaya("x", { url, minConfidence: 0.3 })).route, "coding");
});

test("invalid route or confidence is rejected", async () => {
  const bodies = [
    { route: "image_gen", confidence: 0.9 },
    { route: "local", confidence: 0.9 },
    { route: "CHAT", confidence: 0.9 },
    { route: "chat" },
    { route: "chat", confidence: "0.9" },
    { route: "chat", confidence: 1.5 },
    { route: "chat", confidence: -0.1 },
    [],
    "chat",
  ];
  for (const body of bodies) {
    const url = await serve(json(200, body));
    const r = await classifyWithLaya("hello", { url });
    assert.equal(r.reason, "invalid", JSON.stringify(body));
  }
  const url = await serve((_req, res) => { res.writeHead(200, { "Content-Type": "application/json" }); res.end("{nope"); });
  assert.equal((await classifyWithLaya("hello", { url })).reason, "invalid");
});

test("busy server takes the fallback", async () => {
  const url = await serve(json(503, { error: "busy" }));
  assert.equal((await classifyWithLaya("hello", { url })).reason, "busy");
});

test("other HTTP errors and refused connections are unavailable", async () => {
  const url = await serve(json(500, {}));
  assert.equal((await classifyWithLaya("hello", { url })).reason, "unavailable");
  const closed = await serve(json(200, {}));
  const s = servers.pop();
  await new Promise((r) => s.close(r));
  assert.equal((await classifyWithLaya("hello", { url: closed })).reason, "unavailable");
});

test("oversized and empty prompts are not sent", async () => {
  let calls = 0;
  const url = await serve((req, res) => { calls += 1; json(200, { route: "chat", confidence: 1 })(req, res); });
  assert.equal((await classifyWithLaya("é".repeat(2049), { url })).reason, "oversized");
  assert.equal((await classifyWithLaya("   ", { url })).reason, "empty");
  assert.equal((await classifyWithLaya("a".repeat(4096), { url })).ok, true);
  assert.equal(calls, 1);
});

test("records latency in the ledger without the prompt", async () => {
  const url = await serve(json(200, { route: "pdf", confidence: 0.7 }));
  await classifyWithLaya("secret-prompt-text", { url });
  const bad = await serve(json(503, {}));
  await classifyWithLaya("secret-prompt-text", { url: bad });
  const s = summary();
  const row = s.totals.find((t) => t.agent === "router" && t.provider === "laya");
  assert.ok(row && row.calls >= 2 && row.errCount >= 1);
  assert.ok(!JSON.stringify(s).includes("secret-prompt-text"));
  assert.ok(s.recent.some((e) => e.provider === "laya" && e.ok === false && e.error === "busy"));
});
