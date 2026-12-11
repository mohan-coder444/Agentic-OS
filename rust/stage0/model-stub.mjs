import { createServer } from "node:http";
import { createHash } from "node:crypto";
import { pathToFileURL } from "node:url";

const MODELS = ["qwen2.5-coder:3b", "nomic-embed-text:latest"];
const EMBEDDING_SIZE = 768;

function sha256(text) {
  return createHash("sha256").update(text).digest();
}

function answerFor(value) {
  return "stub:" + sha256(JSON.stringify(value)).toString("hex").slice(0, 12);
}

function embeddingFor(input) {
  const bytes = sha256(String(input));
  return Array.from({ length: EMBEDDING_SIZE }, (_, i) => (bytes[i % bytes.length] / 255) * 2 - 1);
}

async function readJson(req) {
  const chunks = [];
  for await (const chunk of req) chunks.push(chunk);
  const text = Buffer.concat(chunks).toString("utf8");
  return text ? JSON.parse(text) : {};
}

function send(res, status, body) {
  const payload = JSON.stringify(body);
  res.writeHead(status, { "content-type": "application/json", "content-length": Buffer.byteLength(payload) });
  res.end(payload);
}

async function handle(req, res) {
  const path = new URL(req.url, "http://stub").pathname;

  if (req.method === "GET" && path === "/api/tags") {
    return send(res, 200, { models: MODELS.map((name) => ({ name })) });
  }
  if (req.method === "POST" && path === "/v1/chat/completions") {
    const body = await readJson(req);
    return send(res, 200, {
      id: "chatcmpl-stub",
      object: "chat.completion",
      created: 0,
      model: body.model ?? MODELS[0],
      choices: [
        { index: 0, message: { role: "assistant", content: answerFor(body.messages) }, finish_reason: "stop" },
      ],
      usage: { prompt_tokens: 0, completion_tokens: 0, total_tokens: 0 },
    });
  }
  if (req.method === "POST" && path === "/api/generate") {
    const body = await readJson(req);
    return send(res, 200, { model: body.model ?? MODELS[0], response: answerFor(body.prompt), done: true });
  }
  if (req.method === "POST" && path === "/api/embed") {
    const body = await readJson(req);
    const inputs = Array.isArray(body.input) ? body.input : [body.input];
    return send(res, 200, { model: body.model ?? MODELS[1], embeddings: inputs.map(embeddingFor) });
  }
  send(res, 404, { error: "not found" });
}

export async function createModelStub({ port }) {
  const log = [];
  const server = createServer((req, res) => {
    log.push({ method: req.method, path: new URL(req.url, "http://stub").pathname });
    handle(req, res).catch((err) => {
      if (!res.headersSent) send(res, 500, { error: String(err.message ?? err) });
      else res.end();
    });
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(port, "0.0.0.0", resolve);
  });
  return {
    url: `http://127.0.0.1:${server.address().port}`,
    requests: () => log.map((entry) => ({ ...entry })),
    close: () =>
      new Promise((resolve, reject) => {
        server.close((err) => (err ? reject(err) : resolve()));
        server.closeAllConnections();
      }),
  };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const flag = process.argv.indexOf("--port");
  const port = flag === -1 ? 18434 : Number(process.argv[flag + 1]);
  const stub = await createModelStub({ port });
  console.log(`model stub listening on ${stub.url}`);
}
