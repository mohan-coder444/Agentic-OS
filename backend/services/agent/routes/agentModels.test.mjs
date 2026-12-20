// The Build model picker's fallback when the Cookbook refuses or fails.
//
// `GET /models` lists the curated models plus the Cookbook's local ones. A
// non-ok answer (no key, wrong listener, 404 from the read-only gate) must
// leave the curated list usable instead of parsing an error body as a model
// list; the route treats it exactly like the network failure it already
// handled.

import assert from "node:assert/strict";
import http from "node:http";
import { once } from "node:events";
import test from "node:test";

process.env.NEXUS_SERVICE_KEY = "k".repeat(43);
process.env.COOKBOOK_SERVICE_URL = "https://cookbook.test/";

const express = (await import("express")).default;
const router = (await import("./agent.js")).default;
const { CODING_MODELS } = await import("../config/models.js");

/** Runs `app` on an ephemeral loopback port; `http.get` keeps this off fetch. */
async function withServer(app, run) {
  const server = http.createServer(app);
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  try {
    return await run(server.address().port);
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
}

function get(port, path) {
  return new Promise((resolve, reject) => {
    http
      .get({ host: "127.0.0.1", port, path }, (response) => {
        let body = "";
        response.setEncoding("utf8");
        response.on("data", (chunk) => (body += chunk));
        response.on("end", () => resolve({ status: response.statusCode, body }));
      })
      .on("error", reject);
  });
}

test("models_route_ignores_non_ok_cookbook_answers", async (t) => {
  const calls = [];
  t.mock.method(globalThis, "fetch", async (url, options) => {
    calls.push({ url: String(url), headers: options?.headers, redirect: options?.redirect });
    return new Response(JSON.stringify({ detail: "Not Found" }), {
      status: 404,
      headers: { "content-type": "application/json" },
    });
  });

  const app = express();
  app.use(router);
  const response = await withServer(app, (port) => get(port, "/models"));

  assert.equal(response.status, 200);
  const payload = JSON.parse(response.body);
  assert.deepEqual(payload.models, CODING_MODELS);
  assert.deepEqual(calls, [
    {
      url: "https://cookbook.test/serve/models",
      headers: { "x-nexus-service-key": process.env.NEXUS_SERVICE_KEY },
      redirect: "error",
    },
  ]);
});
