// The agent's hardened path to the Cookbook, exercised against a real local
// HTTPS listener.
//
// The certificate comes from the desktop crate's own `ensure_material` through
// the `cookbook_tls_material` example, so the trust material under test is the
// material the app ships, not a test-only copy. `NODE_EXTRA_CA_CERTS` is read
// when Node starts, so each case runs in a child process with its own
// environment; the child is the only place a Cookbook call happens.
//
// The example must be built first, and a missing build fails this file with the
// command to run: these cases must never pass by being skipped.

import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { lookup } from "node:dns/promises";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import https from "node:https";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";
import { cookbookFetch, cookbookServiceUrl } from "./cookbookClient.js";

const client = new URL("./cookbookClient.js", import.meta.url).href;
const targetDir = process.env.CARGO_TARGET_DIR || "C:\\nexus-target\\stage3";
const example = path.join(targetDir, "debug", "examples", "cookbook_tls_material.exe");

if (!existsSync(example)) {
  throw new Error(
    `cookbook_tls_material is not built: ${example} does not exist.\n` +
      "Build it first (same Cargo environment as the crate):\n" +
      "  cargo build --locked --example cookbook_tls_material\n" +
      `with CARGO_TARGET_DIR=${targetDir}`
  );
}

// ── Throwaway trust material ───────────────────────────────────────────────

/** Runs the example into a fresh temp folder and returns cert.pem/key.pem. */
function material(tag) {
  const dir = mkdtempSync(path.join(tmpdir(), `nexus-cookbook-client-${tag}-`));
  const built = spawnSync(example, [dir], { encoding: "utf8" });
  assert.equal(built.status, 0, `cookbook_tls_material failed: ${built.stderr}`);
  assert.equal(built.stdout, "", "the example prints nothing");
  const certPath = path.join(dir, "cert.pem");
  const keyPath = path.join(dir, "key.pem");
  assert.ok(existsSync(certPath) && existsSync(keyPath), "the example writes cert.pem and key.pem");
  return {
    dir,
    certPath,
    cert: readFileSync(certPath),
    key: readFileSync(keyPath),
    remove() {
      rmSync(dir, { recursive: true, force: true });
    },
  };
}

/**
 * A local HTTPS server with the given material on a loopback address, IPv4 by
 * default. The one case that dials the name `localhost` binds whatever that
 * name resolves to first here and asks for the name in its URL, without
 * depending on Node's family auto-selection.
 */
async function serve(material, handler, { host = "127.0.0.1", name = host } = {}) {
  const requests = [];
  const server = https.createServer({ cert: material.cert, key: material.key }, (req, res) => {
    requests.push({ method: req.method, url: req.url, headers: req.headers });
    handler(req, res);
  });
  server.listen(0, host);
  await new Promise((resolve, reject) => {
    server.once("listening", resolve);
    server.once("error", reject);
  });
  const port = server.address().port;
  return {
    port,
    requests,
    url: `https://${name}:${port}`,
    async close() {
      await new Promise((resolve) => server.close(resolve));
    },
  };
}

// ── The child that actually calls the Cookbook ─────────────────────────────

/**
 * Runs `cookbookFetch("/serve/active")` in a fresh Node process, with
 * `NODE_EXTRA_CA_CERTS` set only when `extraCa` is given.
 */
function callInChild({ url, timeoutMs = 3000, extraCa, key = "test-service-key" }) {
  const script = `
    const { cookbookFetch } = await import(${JSON.stringify(client)});
    try {
      const response = await cookbookFetch("/serve/active", { timeoutMs: ${timeoutMs} });
      console.log(JSON.stringify({
        ok: true,
        status: response.status,
        redirected: response.redirected,
        body: await response.text(),
      }));
    } catch (error) {
      console.log(JSON.stringify({
        ok: false,
        name: error.name,
        message: String(error.message ?? ""),
        cause: String(error.cause?.code ?? error.cause?.message ?? ""),
      }));
    }
  `;
  const env = { ...process.env, COOKBOOK_SERVICE_URL: url, NEXUS_SERVICE_KEY: key };
  delete env.NODE_EXTRA_CA_CERTS;
  if (extraCa) env.NODE_EXTRA_CA_CERTS = extraCa;
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, ["--input-type=module", "-e", script], {
      env,
      stdio: ["ignore", "pipe", "pipe"],
    });
    let stdout = "";
    let stderr = "";
    child.stdout.setEncoding("utf8").on("data", (chunk) => (stdout += chunk));
    child.stderr.setEncoding("utf8").on("data", (chunk) => (stderr += chunk));
    child.once("error", reject);
    child.once("exit", (code) => {
      const line = stdout.trim().split("\n").filter(Boolean).at(-1);
      if (!line) {
        reject(new Error(`the child printed nothing (exit ${code}): ${stderr}`));
        return;
      }
      resolve(JSON.parse(line));
    });
  });
}

/** Waits long enough for a request that must never come to have arrived. */
async function settle() {
  await new Promise((resolve) => setTimeout(resolve, 300));
}

// ── Cases ──────────────────────────────────────────────────────────────────

test("sends_key_and_uses_error_redirect", async (t) => {
  const trusted = material("trusted");
  t.after(() => trusted.remove());
  // The one case that dials the name `localhost`.
  const { address } = await lookup("localhost");
  assert.ok(["127.0.0.1", "::1"].includes(address), `localhost is not loopback: ${address}`);
  const server = await serve(
    trusted,
    (req, res) => {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ name: "qwen2.5-coder:3b" }));
    },
    { host: address, name: "localhost" }
  );
  t.after(() => server.close());

  const result = await callInChild({
    url: server.url,
    extraCa: trusted.certPath,
    key: "service-key-abc",
  });
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.equal(result.status, 200);
  assert.equal(result.redirected, false);
  assert.deepEqual(JSON.parse(result.body), { name: "qwen2.5-coder:3b" });

  assert.equal(server.requests.length, 1);
  const [request] = server.requests;
  assert.equal(request.method, "GET");
  assert.equal(request.url, "/serve/active");
  assert.equal(request.headers["x-nexus-service-key"], "service-key-abc");
});

test("a_redirect_response_is_an_error_and_key_is_not_resent", async (t) => {
  const trusted = material("redirect-target");
  t.after(() => trusted.remove());
  const target = await serve(trusted, (req, res) => {
    res.writeHead(200, { "content-type": "application/json" });
    res.end("{}");
  });
  t.after(() => target.close());
  const redirector = await serve(trusted, (req, res) => {
    res.writeHead(302, { location: `${target.url}/serve/active` });
    res.end();
  });
  t.after(() => redirector.close());

  // Both hosts share the trusted certificate, so only the redirect policy can
  // stop the second request.
  const result = await callInChild({
    url: redirector.url,
    extraCa: trusted.certPath,
  });
  await settle();
  assert.equal(result.ok, false, JSON.stringify(result));
  assert.equal(result.name, "TypeError");
  assert.equal(redirector.requests.length, 1);
  assert.equal(target.requests.length, 0, "the service key must not be resent to the Location");
});

test("untrusted_certificate_fails_closed", async (t) => {
  const trusted = material("untrusted-trusted");
  t.after(() => trusted.remove());
  const stranger = material("untrusted-stranger");
  t.after(() => stranger.remove());
  const server = await serve(stranger, (req, res) => {
    res.writeHead(200, { "content-type": "application/json" });
    res.end('{"name":"stranger"}');
  });
  t.after(() => server.close());

  const result = await callInChild({
    url: server.url,
    extraCa: trusted.certPath,
  });
  await settle();
  assert.equal(result.ok, false, JSON.stringify(result));
  assert.equal(server.requests.length, 0, "no request may reach an untrusted listener");
});

test("timeout_is_enforced", async (t) => {
  const trusted = material("timeout");
  t.after(() => trusted.remove());
  const server = await serve(trusted, () => {
    // Accept the request and never answer it.
  });
  t.after(() => server.close());

  const started = Date.now();
  const result = await callInChild({
    url: server.url,
    extraCa: trusted.certPath,
    timeoutMs: 250,
  });
  assert.equal(result.ok, false, JSON.stringify(result));
  assert.equal(result.name, "TimeoutError");
  assert.ok(Date.now() - started < 5000, "the timeout is the configured one");
});

test("missing_extra_ca_fails_closed", async (t) => {
  const trusted = material("no-ca");
  t.after(() => trusted.remove());
  const server = await serve(trusted, (req, res) => {
    res.writeHead(200, { "content-type": "application/json" });
    res.end("{}");
  });
  t.after(() => server.close());

  const result = await callInChild({ url: server.url });
  await settle();
  assert.equal(result.ok, false, JSON.stringify(result));
  assert.equal(server.requests.length, 0, "an unverified listener never sees the service key");
});

// ── No implicit fallback: the URL comes only from the environment ──────────
//
// Stage 4 forbids falling back to plaintext (design §"never fall back to
// plaintext"): when COOKBOOK_SERVICE_URL is missing or blank the client must
// fail closed before any fetch, so no request — and no service key — can
// reach a default HTTP target nobody configured. An explicitly configured
// legacy HTTP URL (docker-compose.record.yml) still works. These cases mock
// the global fetch, so "no fetch happened" is observed directly.

const NOT_CONFIGURED = "COOKBOOK_SERVICE_URL is not configured";

/** Installs a recording fetch mock and restores fetch/env afterwards. */
function mockFetch(t) {
  const calls = [];
  const originalFetch = globalThis.fetch;
  const originalUrl = process.env.COOKBOOK_SERVICE_URL;
  const originalKey = process.env.NEXUS_SERVICE_KEY;
  globalThis.fetch = async (...args) => {
    calls.push(args);
    return { ok: true, status: 200 };
  };
  process.env.NEXUS_SERVICE_KEY = "test-service-key";
  t.after(() => {
    globalThis.fetch = originalFetch;
    if (originalUrl === undefined) delete process.env.COOKBOOK_SERVICE_URL;
    else process.env.COOKBOOK_SERVICE_URL = originalUrl;
    if (originalKey === undefined) delete process.env.NEXUS_SERVICE_KEY;
    else process.env.NEXUS_SERVICE_KEY = originalKey;
  });
  return calls;
}

test("missing_service_url_fails_closed_without_fetch", async (t) => {
  const calls = mockFetch(t);
  delete process.env.COOKBOOK_SERVICE_URL;

  assert.throws(() => cookbookServiceUrl(), { message: NOT_CONFIGURED });
  await assert.rejects(() => cookbookFetch("/serve/active", { timeoutMs: 1000 }), {
    message: NOT_CONFIGURED,
  });
  assert.equal(calls.length, 0, "nothing may be sent when the URL is not configured");
});

test("blank_service_url_fails_closed_without_fetch", async (t) => {
  const calls = mockFetch(t);

  for (const blank of ["", "   ", "\t\n"]) {
    process.env.COOKBOOK_SERVICE_URL = blank;
    assert.throws(() => cookbookServiceUrl(), { message: NOT_CONFIGURED });
    await assert.rejects(() => cookbookFetch("/serve/active", { timeoutMs: 1000 }), {
      message: NOT_CONFIGURED,
    });
  }
  assert.equal(calls.length, 0, "nothing may be sent when the URL is blank");
});

test("explicit_http_service_url_still_fetches", async (t) => {
  const calls = mockFetch(t);
  // The legacy record/rollback target, configured explicitly: trailing slash
  // is stripped and the request keeps its key header, timeout and
  // no-redirect policy exactly like the TLS path.
  process.env.COOKBOOK_SERVICE_URL = "http://cookbook:8004/";

  const response = await cookbookFetch("/serve/models", { timeoutMs: 1234 });
  assert.equal(response.status, 200);
  assert.equal(calls.length, 1);
  const [url, options] = calls[0];
  assert.equal(url, "http://cookbook:8004/serve/models");
  assert.equal(options.headers["x-nexus-service-key"], "test-service-key");
  assert.equal(options.redirect, "error");
  assert.ok(options.signal instanceof AbortSignal, "a timeout signal is passed");
});
