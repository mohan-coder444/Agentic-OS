import { record } from "../config/ledger.js";
import { randomUUID } from "node:crypto";

// Test seam: lets unit tests replace the embedder without external providers.
// Never set in production code.
let testBackend = null;
export function __setVectorBackendForTest(backend) {
  testBackend = backend;
}

// Embedding providers, in order. The active provider is picked ONCE per
// process (sticky) so a restart never mixes vector spaces inside one
// collection — mixed dimensions silently corrupt retrieval.
//   1. Mistral API (existing data is Mistral-dimensioned)
//   2. Local Ollama (nomic-embed-text, free, GPU/CPU local)
// There is deliberately NO hash-based fallback: fake vectors make retrieval
// garbage while looking healthy. No provider => loud error, not fake data.

let activeEmbedder = null; // 'mistral' | 'ollama'

function ollamaBase() {
  const raw = process.env.OLLAMA_EMBED_URL || process.env.LOCAL_LLM_URL || "http://host.docker.internal:11434/v1";
  return raw.replace(/\/v1\/?$/, "");
}

async function mistralEmbed(texts) {
  const apiKey = process.env.MISTRAL_API_KEY;
  if (!apiKey) throw new Error("MISTRAL_API_KEY not set");
  const start = Date.now();
  const res = await fetch("https://api.mistral.ai/v1/embeddings", {
    method: "POST",
    headers: { "Content-Type": "application/json", Authorization: `Bearer ${apiKey}` },
    body: JSON.stringify({ model: "mistral-embed", input: texts }),
  });
  const data = await res.json();
  if (!data.data) throw new Error(`Mistral embed failed: ${JSON.stringify(data).slice(0, 300)}`);
  record({
    agent: "vector", provider: "mistral", model: "mistral-embed",
    inputTokens: data.usage?.prompt_tokens ?? 0, outputTokens: 0, latencyMs: Date.now() - start, ok: true,
  });
  return data.data.map((d) => d.embedding);
}

async function ollamaEmbed(texts) {
  const model = process.env.OLLAMA_EMBED_MODEL || "nomic-embed-text";
  const start = Date.now();
  const res = await fetch(`${ollamaBase()}/api/embed`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ model, input: texts }),
  });
  if (!res.ok) throw new Error(`Ollama embed HTTP ${res.status}: ${(await res.text()).slice(0, 200)}`);
  const data = await res.json();
  if (!data.embeddings) throw new Error(`Ollama embed failed: ${JSON.stringify(data).slice(0, 300)}`);
  record({
    agent: "vector", provider: "ollama-local", model,
    inputTokens: data.prompt_eval_count ?? 0, outputTokens: 0, latencyMs: Date.now() - start, ok: true,
  });
  return data.embeddings;
}

async function embed(texts) {
  const order = activeEmbedder
    ? [activeEmbedder]
    : ["mistral", "ollama"];
  const errors = [];
  for (const name of order) {
    try {
      const vecs = name === "mistral" ? await mistralEmbed(texts) : await ollamaEmbed(texts);
      if (!activeEmbedder) {
        activeEmbedder = name;
        console.log(`[vector] embedder pinned: ${name}`);
      }
      return vecs;
    } catch (e) {
      errors.push(`${name}: ${e.message}`);
    }
  }
  throw new Error(
    `No embedding provider available (${errors.join(" | ")}). ` +
    `Set MISTRAL_API_KEY or run Ollama with '${process.env.OLLAMA_EMBED_MODEL || "nomic-embed-text"}' pulled. ` +
    `Refusing hash fallback — fake vectors corrupt retrieval silently.`
  );
}

function vectorServiceUrl() {
  return (process.env.VECTOR_SERVICE_URL || "http://127.0.0.1:8007").replace(/\/+$/, "");
}

async function vectorRequest(path, options = {}) {
  const response = await fetch(`${vectorServiceUrl()}${path}`, {
    ...options,
    // Following a redirect would resend the service key and the user's text.
    redirect: "error",
    headers: {
      "Content-Type": "application/json",
      "x-nexus-service-key": process.env.NEXUS_SERVICE_KEY || "",
      ...options.headers,
    },
  });
  let data;
  try {
    data = await response.json();
  } catch {
    data = {};
  }
  if (!response.ok) {
    const code = typeof data.code === "string" ? data.code : `HTTP_${response.status}`;
    const message = code === "VECTOR_UNAVAILABLE"
      ? "Vector store unavailable"
      : `Vector service request failed (${code})`;
    throw new Error(`${message} (${code})`);
  }
  return data;
}

export async function addDocuments(newDocs, userId) {
  if (!userId) throw new Error("addDocuments needs the owner's userId");
  const ids = newDocs.map(() => randomUUID());
  const docs = newDocs.map((d) => d.content || d.pageContent);
  const embeddings = await (testBackend?.embed || embed)(docs);
  // The owner is written LAST, so client-supplied metadata can never set it.
  const metadatas = newDocs.map((d) => ({ source: "ingest", ...(d.metadata || {}), userId: String(userId) }));
  const records = docs.map((document, index) => ({
    id: ids[index],
    document,
    metadata: metadatas[index],
    embedding: embeddings[index],
  }));
  await vectorRequest("/vectors/cortex_docs/add", {
    method: "POST",
    body: JSON.stringify({ records }),
  });
  console.log(`[vector] core added ${newDocs.length} docs`);
}

export async function similaritySearch(query, k = 3, userId) {
  if (!userId) {
    console.warn("[vector] search without a userId — returning nothing");
    return "";
  }
  const [embedding] = await (testBackend?.embed || embed)([query]);
  const results = await vectorRequest("/vectors/cortex_docs/query", {
    method: "POST",
    body: JSON.stringify({ embedding, userId: String(userId), k }),
  });
  const docs = Array.isArray(results.documents) ? results.documents : [];
  return docs.length > 0 ? docs.join("\n---\n") : "";
}

export async function listDocs(userId) {
  if (!userId) return { count: 0 };
  try {
    const result = await vectorRequest(
      `/vectors/cortex_docs/count?userId=${encodeURIComponent(String(userId))}`
    );
    return { count: result.count };
  } catch (e) {
    console.warn("[vector] listDocs unavailable:", e.message);
    return { count: 0, error: e.message };
  }
}
