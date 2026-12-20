// Local agent — runs prompts on a Cookbook-managed Ollama model (host GPU).
//
// Model resolution order:
//   1. state.model "local:<name>" (explicit pick from Build dropdown / Chat)
//   2. cookbook GET /serve/active (the "Use in Chat" button target)
//   3. LOCAL_LLM_MODEL env
//   4. first model in Ollama /api/tags
// Speaks the Ollama OpenAI-compatible endpoint (/v1/chat/completions)
// with plain fetch — no extra deps.

import { AgentError } from "../utils/agentError.js";
import { cookbookFetch } from "../utils/cookbookClient.js";

const OLLAMA_URL = (process.env.LOCAL_LLM_URL || "http://host.docker.internal:11434/v1").replace(/\/$/, "");
const OLLAMA_ORIGIN = OLLAMA_URL.replace(/\/v1$/, "");

// Per-model run-config options (the ticked flags in Cookbook → Configure).
// Cached 60s so every chat message doesn't re-fetch.
let _optCache = { at: 0, byModel: {} };
async function modelOptions(name) {
  const now = Date.now();
  if (now - _optCache.at > 60000) _optCache = { at: now, byModel: {} };
  if (!name || _optCache.byModel[name]) return _optCache.byModel[name] || {};
  try {
    const r = await cookbookFetch(`/serve/${encodeURIComponent(name)}/config`, { timeoutMs: 5000 });
    const cfg = await r.json();
    _optCache.byModel[name] = cfg.options || {};
  } catch {
    _optCache.byModel[name] = {};
  }
  return _optCache.byModel[name];
}

/// A name with a tag is a full identity and is used literally.
function isFullTag(name) {
  return typeof name === "string" && name.includes(":");
}

/// The live tags, read from the same Ollama origin inference uses. This is a
/// plain local call: no Cookbook service key, no redirects, five seconds.
async function liveTags() {
  const res = await fetch(`${OLLAMA_ORIGIN}/api/tags`, {
    signal: AbortSignal.timeout(5000),
    redirect: "error",
  });
  if (!res.ok) throw new Error(`Ollama model list HTTP ${res.status}`);
  const data = await res.json();
  return (Array.isArray(data?.models) ? data.models : [])
    .map((entry) => entry?.model || entry?.name)
    .filter((name) => typeof name === "string" && name.length > 0);
}

/// The full tag inference and the option lookup must use. An explicit tag is
/// literal (`:latest` included); an untagged public name needs exactly one live
/// tag with that base name. Missing or ambiguous fails here, before any model
/// call, so a short pick can never silently run a sibling tag.
async function resolveTarget(publicName) {
  if (isFullTag(publicName)) return publicName;
  const tags = await liveTags();
  const matches = tags.filter((tag) => tag.split(":")[0] === publicName);
  if (matches.length !== 1) {
    throw new Error(
      matches.length === 0
        ? `local model "${publicName}" is not listed by Ollama`
        : `local model "${publicName}" is ambiguous: ${matches.join(", ")}`
    );
  }
  return matches[0];
}

/// The public name Chat/Build should report, and the full tag to run. The
/// explicit pick, the Cookbook active selection, the environment default and
/// the first listed tag are all public names; each is resolved before use.
async function resolveModel(explicit) {
  let publicName = null;
  if (explicit && explicit.startsWith("local:") && explicit.length > 6) {
    publicName = explicit.slice(6);
  }
  if (!publicName) {
    try {
      const r = await cookbookFetch("/serve/active", { timeoutMs: 5000 });
      const data = await r.json();
      if (data?.name) publicName = data.name;
    } catch {}
  }
  if (!publicName && process.env.LOCAL_LLM_MODEL) publicName = process.env.LOCAL_LLM_MODEL;
  if (!publicName) publicName = (await liveTags())[0] || null;
  if (!publicName) return null;
  return { public: publicName, target: await resolveTarget(publicName) };
}

export async function localChat(messages, { temperature = 0.7, maxTokens = 2000, model: explicit, ledgerAgent = "local" } = {}) {
  const resolved = await resolveModel(explicit);
  if (!resolved) throw new Error("no local model available — Run one from the Cookbook tab first");
  const { public: publicName, target } = resolved;
  // Inference and the option lookup use the resolved full tag; the caller
  // still reports the public name the user picked.
  const options = await modelOptions(target);
  const { track } = await import("../config/ledger.js");
  const data = await track(ledgerAgent, "ollama-local", target, async () => {
    const res = await fetch(`${OLLAMA_URL}/chat/completions`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ model: target, messages, temperature, max_tokens: maxTokens, options: { ...options, temperature } }),
      signal: AbortSignal.timeout(300000),
    });
    if (!res.ok) throw new Error(`local LLM HTTP ${res.status}: ${(await res.text()).slice(0, 200)}`);
    return res.json();
  });
  const content = data.choices?.[0]?.message?.content;
  if (!content) throw new Error("local LLM returned empty content");
  return { content, model: publicName };
}

export async function resolveLocalModel(explicit) {
  const resolved = await resolveModel(explicit);
  return resolved?.public ?? null;
}

export const localAgent = async (state) => {
  const prompt = state.prompt || "";
  const history = state.history || [];
  const messages = history.map((m) => ({ role: m.role, content: m.content }));
  if (!history.length || history[history.length - 1]?.content !== prompt) {
    messages.push({ role: "user", content: prompt });
  }
  try {
    const { content, model } = await localChat(
      [{ role: "system", content: "You are Nexus AI, a helpful AI assistant running locally. Use conversation history to answer." }, ...messages],
      { model: state.model }
    );
    return { aiResponse: content, route: "local", modelUsed: `local:${model}` };
  } catch (e) {
    console.warn("[local] failed:", e.message?.slice(0, 200));
    const cause = e?.message ? ` (${e.message.slice(0, 120)})` : "";
    throw new AgentError(
      "LOCAL_MODEL_NOT_RUNNING",
      `The local model did not answer. Open the Cookbook tab, download a GGUF model and press Run.${cause}`
    );
  }
};
