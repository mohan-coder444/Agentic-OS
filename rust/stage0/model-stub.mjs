import { createServer } from "node:http";
import { createHash } from "node:crypto";
import { isMainScript } from "../stage3/is-main.mjs";

// The models a fresh stub reports, in the order Ollama listed them during the
// recordings. Each stub instance owns its list: `/api/delete` removes from it,
// and a run that deletes a model never leaks that deletion into the next run.
const MODELS = ["qwen2.5-coder:3b", "nomic-embed-text:latest"];
const EMBEDDING_SIZE = 768;
export const EMBED_FAIL_MARKER = "stub-embed-fail";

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

// Wire digests use Ollama's `sha256:<hex>` form; the stub stores the blob
// under one `sha256-<hex>` key. Keep accepting the registrar's and bare forms.
function blobDigest(path) {
  const tail = path.slice("/api/blobs/".length);
  if (!tail || tail.includes("/")) return null;
  if (tail.startsWith("sha256:")) return `sha256-${tail.slice("sha256:".length)}`;
  return tail.startsWith("sha256-") ? tail : `sha256-${tail}`;
}

function parameterText(parameters) {
  const lines = Object.entries(parameters).flatMap(([key, value]) =>
    (Array.isArray(value) ? value : [value]).map((item) => `${key} ${JSON.stringify(item)}`),
  );
  return lines.length ? `${lines.join("\n")}\n` : "";
}

// A model created without a tag lands on `:latest`, like Ollama.
function fullTag(model) {
  return model.includes(":") ? model : `${model}:latest`;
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
    state.created.delete(target);
    return send(res, 200, {});
  }
  // Task 11 (registration): blob presence/upload, model creation, and the
  // modelfile lookup the registrar uses as adoption evidence. `HEAD` answers
  // 200 only for a blob this stub holds; `POST` stores the digest from the
  // path and drains the streamed bytes (200, the status the Rust client
  // accepts).
  if (path.startsWith("/api/blobs/") && (req.method === "HEAD" || req.method === "POST")) {
    const digest = blobDigest(path);
    if (!digest) return send(res, 404, { error: "blob not found" });
    if (req.method === "HEAD") {
      res.writeHead(state.blobs.has(digest) ? 200 : 404);
      return res.end();
    }
    for await (const _chunk of req) { /* drain the upload */ }
    state.blobs.add(digest);
    return send(res, 200, {});
  }
  if (req.method === "POST" && path === "/api/create") {
    const body = await readJson(req);
    const name = String(body.model ?? "");
    if (!name) return send(res, 400, { error: "model name required" });
    const tag = fullTag(name);
    const files = body.files ?? {};
    state.created.set(tag, { files, parameters: body.parameters ?? {} });
    if (!state.models.includes(tag)) state.models.push(tag);
    for (const digest of Object.values(files)) {
      if (typeof digest === "string") {
        state.blobs.add(blobDigest(`/api/blobs/${digest}`));
      }
    }
    // Ollama streams progress lines and ends on a `success` status; the Rust
    // client counts the create done only when it sees that line.
    res.writeHead(200, { "content-type": "application/json" });
    return res.end('{"status":"writing manifest"}\n{"status":"success"}\n');
  }
  if (req.method === "POST" && path === "/api/show") {
    const body = await readJson(req);
    const requested = String(body.model ?? "");
    const entry = state.created.get(canonicalName(state.models, requested))
      ?? state.created.get(fullTag(requested));
    if (!entry) return send(res, 404, { error: "model not found" });
    const first = Object.values(entry.files)[0] ?? "";
    const normalized = typeof first === "string" ? blobDigest(`/api/blobs/${first}`) : null;
    if (!normalized) return send(res, 404, { error: "model blob not found" });
    const hex = normalized.slice("sha256-".length);
    return send(res, 200, {
      modelfile: `# stub modelfile\nFROM /models/blobs/sha256-${hex}\n`,
      parameters: parameterText(entry.parameters),
    });
  }
  if (req.method === "POST" && path === "/api/embed") {
    const body = await readJson(req);
    const inputs = Array.isArray(body.input) ? body.input : [body.input];
    // Stage 5 recording: an input carrying this marker makes the embedder fail.
    // Ordinary inputs never contain it, so every earlier suite is unchanged.
    if (inputs.some((input) => String(input).includes(EMBED_FAIL_MARKER))) {
      return send(res, 500, { error: "stub embed failure" });
    }
    return send(res, 200, { model: body.model ?? MODELS[1], embeddings: inputs.map(embeddingFor) });
  }
  send(res, 404, { error: "not found" });
}

export async function createModelStub({ port }) {
  const log = [];
  // Per-instance mutable state: a delete or load in one run never changes the
  // next run's starting point.
  const state = { models: [...MODELS], loaded: [], blobs: new Set(), created: new Map() };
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
    // Models created through `/api/create`, for tests asserting the files map
    // and parameters the registrar sent.
    createdModels: () => [...state.created.entries()].map(([name, entry]) => ({
      name,
      files: { ...entry.files },
      parameters: { ...entry.parameters },
    })),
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
