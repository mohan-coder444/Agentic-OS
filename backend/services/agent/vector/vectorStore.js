import { ChromaClient } from "chromadb";
import { record } from "../config/ledger.js";
import { randomUUID } from "node:crypto";

// Test seam: lets the unit tests replace the Chroma collection and the
// embedder without a network. Never set in production code.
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

let client = null;
let collection = null;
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

async function getCollection() {
  if (testBackend) return testBackend.collection;
  if (collection) return collection;
  // CHROMA_URL defaults to the compose service name. Native runs
  // (npm run dev) must set CHROMA_URL=http://localhost:8100.
  client = new ChromaClient({ path: process.env.CHROMA_URL || "http://chromadb:8000" });
  // Let connection errors throw: a missing Chroma must be visible,
  // not silently replaced by an in-memory store that loses everything.
  collection = await client.getOrCreateCollection({
    name: "cortex_docs",
    embeddingFunction: {
      generate: async (texts) => await embed(texts),
    },
  });
  return collection;
}

export async function addDocuments(newDocs, userId) {
  if (!userId) throw new Error("addDocuments needs the owner's userId");
  const col = await getCollection();
  const ids = newDocs.map(() => randomUUID());
  const docs = newDocs.map((d) => d.content || d.pageContent);
  const embeddings = await (testBackend?.embed || embed)(docs);
  // The owner is written LAST, so client-supplied metadata can never set it.
  const metadatas = newDocs.map((d) => ({ source: "ingest", ...(d.metadata || {}), userId: String(userId) }));
  await col.add({ ids, documents: docs, embeddings, metadatas });
  console.log(`[vector] Chroma added ${newDocs.length} docs`);
}

export async function similaritySearch(query, k = 3, userId) {
  if (!userId) {
    console.warn("[vector] search without a userId — returning nothing");
    return "";
  }
  const col = await getCollection();
  const results = await col.query({ queryTexts: [query], nResults: k, where: { userId: String(userId) } });
  const docs = results.documents?.[0] || [];
  return docs.length > 0 ? docs.join("\n---\n") : "";
}

export async function listDocs(userId) {
  if (!userId) return { count: 0 };
  try {
    const col = await getCollection();
    const result = await col.get({ where: { userId: String(userId) }, include: ["metadatas"] });
    return { count: result.ids.length };
  } catch (e) {
    console.warn("[vector] listDocs unavailable:", e.message);
    return { count: 0, error: e.message };
  }
}
