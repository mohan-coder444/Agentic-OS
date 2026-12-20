import { createServer } from "node:http";
import { createHash } from "node:crypto";
import { isMainScript } from "../stage3/is-main.mjs";

// The models a fresh stub reports, in the order Ollama listed them during the
// recordings. Each stub instance owns its list: `/api/delete` removes from it,
// and a run that deletes a model never leaks that deletion into the next run.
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

function baseName(name) {
  return name.split(":")[0];
}

// A request may name a model by its full tag or by a short base name (RC3's
// stop/start send the path name verbatim, Rust sends the resolved tag). The
// stub keeps one canonical tag for loaded state and deletion: the exact tag
// when live, a short name only when it names exactly one tag, else the name
// as given (an unknown model still loads/unloads under its own key, as
// Ollama would try to load it).
function canonicalName(models, requested) {
  if (models.includes(requested)) return requested;
  const matches = models.filter((name) => baseName(name) === requested);
  return matches.length === 1 ? matches[0] : requested;
}

// Ollama's `DELETE /api/delete` accepts a tag; a short base name is accepted
// only when it names exactly one live tag, the same rule Cookbook resolves
// with.
function deleteTarget(models, requested) {
  const target = canonicalName(models, requested);
  return models.includes(target) ? target : null;
}

// `keep_alive: 0` unloads; any other explicit keep_alive loads. A generate
// without keep_alive leaves the loaded set alone, so a plain prompt never
// changes `/api/ps` (no recorded case does).
function loadedAfter(loaded, model, keepAlive) {
  if (keepAlive === 0 || keepAlive === "0") return loaded.filter((name) => name !== model);
  if (keepAlive === undefined || keepAlive === null || keepAlive === "") return loaded;
  return loaded.includes(model) ? loaded : [...loaded, model];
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

async function handle(req, res, state) {
  const path = new URL(req.url, "http://stub").pathname;

  if (req.method === "GET" && path === "/api/tags") {
    return send(res, 200, { models: state.models.map((name) => ({ name })) });
  }
  if (req.method === "POST" && path === "/v1/chat/completions") {
    const body = await readJson(req);
    return send(res, 200, {
      id: "chatcmpl-stub",
      object: "chat.completion",
      created: 0,
      model: body.model ?? state.models[0],
      choices: [
        { index: 0, message: { role: "assistant", content: answerFor(body.messages) }, finish_reason: "stop" },
      ],
      usage: { prompt_tokens: 0, completion_tokens: 0, total_tokens: 0 },
    });
  }
  if (req.method === "POST" && path === "/api/generate") {
    const body = await readJson(req);
    const requested = body.model ?? state.models[0];
    // RC3's stop/start send no prompt (only model and keep_alive); a missing
    // prompt answers from the empty prompt instead of hashing `undefined`.
    const prompt = body.prompt ?? "";
    // Loaded state is keyed by the canonical tag, so a short-name load and a
    // full-tag unload (or the reverse) act on the same model.
    state.loaded = loadedAfter(state.loaded, canonicalName(state.models, requested), body.keep_alive);
    return send(res, 200, { model: requested, response: answerFor(prompt), done: true });
  }
  if (req.method === "GET" && path === "/api/ps") {
    return send(res, 200, {
      models: state.loaded.map((name) => ({
        model: name,
        size_vram: 0,
        size: 0,
        context_length: 0,
        expires_at: "",
      })),
    });
  }
  if (req.method === "DELETE" && path === "/api/delete") {
    const body = await readJson(req);
    const target = deleteTarget(state.models, String(body.model ?? ""));
    if (!target) return send(res, 404, { error: "model not found" });
    state.models = state.models.filter((name) => name !== target);
    state.loaded = state.loaded.filter((name) => name !== target);
    return send(res, 200, {});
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
  // Per-instance mutable state: a delete or load in one run never changes the
  // next run's starting point.
  const state = { models: [...MODELS], loaded: [] };
  const server = createServer((req, res) => {
    log.push({ method: req.method, path: new URL(req.url, "http://stub").pathname });
    handle(req, res, state).catch((err) => {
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

if (isMainScript(import.meta.url)) {
  const flag = process.argv.indexOf("--port");
  const port = flag === -1 ? 18434 : Number(process.argv[flag + 1]);
  const stub = await createModelStub({ port });
  console.log(`model stub listening on ${stub.url}`);
}
