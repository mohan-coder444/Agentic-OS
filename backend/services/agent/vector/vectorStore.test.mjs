import { test, beforeEach, afterEach } from "node:test";
import assert from "node:assert/strict";
import { createServer } from "node:http";
import { addDocuments, similaritySearch, listDocs, __setVectorBackendForTest } from "./vectorStore.js";

const SERVICE_KEY = "test-service-key";
let requests;
let server;
let previousUrl;
let previousKey;

beforeEach(async () => {
  requests = [];
  server = createServer(async (req, res) => {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const request = {
      method: req.method,
      url: req.url,
      headers: req.headers,
      body: Buffer.concat(chunks).toString("utf8"),
    };
    requests.push(request);

    if (req.url === "/vectors/cortex_docs/add") {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ added: JSON.parse(request.body).records.length }));
    } else if (req.url === "/vectors/cortex_docs/query") {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ documents: ["doc-a", "doc-b"] }));
    } else if (req.url?.startsWith("/vectors/cortex_docs/count?")) {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ count: 3 }));
    } else {
      res.writeHead(404);
      res.end();
    }
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  previousUrl = process.env.VECTOR_SERVICE_URL;
  previousKey = process.env.NEXUS_SERVICE_KEY;
  process.env.VECTOR_SERVICE_URL = `http://127.0.0.1:${server.address().port}`;
  process.env.NEXUS_SERVICE_KEY = SERVICE_KEY;
  __setVectorBackendForTest({
    embed: async (texts) => texts.map((text) => [text.length / 10, 0.2]),
  });
});

afterEach(async () => {
  __setVectorBackendForTest(null);
  if (previousUrl === undefined) delete process.env.VECTOR_SERVICE_URL;
  else process.env.VECTOR_SERVICE_URL = previousUrl;
  if (previousKey === undefined) delete process.env.NEXUS_SERVICE_KEY;
  else process.env.NEXUS_SERVICE_KEY = previousKey;
  await new Promise((resolve, reject) => server.close((error) => error ? reject(error) : resolve()));
});

test("ingest_sends_embeddings_and_owner_last", async () => {
  await addDocuments([
    { content: "hello", metadata: { userId: "attacker", source: "x.pdf", page: 2, indexed: true } },
  ], "owner-1");

  assert.equal(requests.length, 1);
  assert.equal(requests[0].method, "POST");
  assert.equal(requests[0].url, "/vectors/cortex_docs/add");
  assert.equal(requests[0].headers["x-nexus-service-key"], SERVICE_KEY);
  const { records } = JSON.parse(requests[0].body);
  assert.equal(records.length, 1);
  assert.match(records[0].id, /^[0-9a-f-]{36}$/);
  assert.equal(records[0].document, "hello");
  assert.deepEqual(records[0].embedding, [0.5, 0.2]);
  assert.deepEqual(records[0].metadata, {
    source: "x.pdf",
    page: 2,
    indexed: true,
    userId: "owner-1",
  });
});

test("search_joins_with_separator", async () => {
  assert.equal(await similaritySearch("question", 4, "owner-1"), "doc-a\n---\ndoc-b");
  assert.equal(requests[0].method, "POST");
  assert.equal(requests[0].url, "/vectors/cortex_docs/query");
  assert.deepEqual(JSON.parse(requests[0].body), {
    embedding: [0.8, 0.2],
    userId: "owner-1",
    k: 4,
  });
});

test("search_without_user_returns_empty_string", async () => {
  assert.equal(await similaritySearch("question", 3, undefined), "");
  assert.equal(requests.length, 0);
});

test("core_503_makes_add_throw", async () => {
  server.removeAllListeners("request");
  server.on("request", (_req, res) => {
    res.writeHead(503, { "content-type": "application/json" });
    res.end(JSON.stringify({ code: "VECTOR_UNAVAILABLE" }));
  });
  await assert.rejects(() => addDocuments([{ content: "hello" }], "owner-1"), /VECTOR_UNAVAILABLE/);
});

test("list_docs_unavailable_returns_count_0_with_error", async () => {
  server.removeAllListeners("request");
  server.on("request", (_req, res) => {
    res.writeHead(503, { "content-type": "application/json" });
    res.end(JSON.stringify({ code: "VECTOR_UNAVAILABLE" }));
  });
  assert.deepEqual(await listDocs("owner-1"), {
    count: 0,
    error: "Vector store unavailable (VECTOR_UNAVAILABLE)",
  });
});

test("service_key_header_sent", async () => {
  await listDocs("owner 1");
  assert.equal(requests[0].headers["x-nexus-service-key"], SERVICE_KEY);
  assert.equal(requests[0].url, "/vectors/cortex_docs/count?userId=owner%201");
});

test("vector_requests_refuse_redirects", async (t) => {
  // A listener that answers with a redirect must not get the service key and
  // the user's text resent to the Location it names.
  const redirected = [];
  const target = createServer((req, res) => {
    redirected.push(req.headers);
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify({ added: 1, documents: [], count: 0 }));
  });
  await new Promise((resolve) => target.listen(0, "127.0.0.1", resolve));
  let asked = 0;
  const redirector = createServer((req, res) => {
    asked += 1;
    req.resume();
    res.writeHead(307, { location: `http://127.0.0.1:${target.address().port}${req.url}` });
    res.end();
  });
  await new Promise((resolve) => redirector.listen(0, "127.0.0.1", resolve));
  t.after(async () => {
    await new Promise((resolve) => redirector.close(resolve));
    await new Promise((resolve) => target.close(resolve));
  });
  process.env.VECTOR_SERVICE_URL = `http://127.0.0.1:${redirector.address().port}`;

  await assert.rejects(() => addDocuments([{ content: "private text", metadata: {} }], "owner-1"));

  assert.equal(asked, 1);
  assert.equal(redirected.length, 0, "the redirect target must receive nothing");
});
