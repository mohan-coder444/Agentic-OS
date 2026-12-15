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
import { localInference, ollamaEndpoint, workspaceMessages } from "./workspace.js";

const OLLAMA_URL = (process.env.LOCAL_LLM_URL || "http://host.docker.internal:11434/v1").replace(/\/$/, "");
const COOKBOOK_URL = (process.env.COOKBOOK_SERVICE_URL || "http://cookbook:8004").replace(/\/$/, "");

// Per-model run-config options (the ticked flags in Cookbook → Configure).
// Cached 60s so every chat message doesn't re-fetch.
let _optCache = { at: 0, byModel: {} };
async function modelOptions(name) {
  const now = Date.now();
  if (now - _optCache.at > 60000) _optCache = { at: now, byModel: {} };
  if (!name || _optCache.byModel[name]) return _optCache.byModel[name] || {};
  try {
    const r = await fetch(`${COOKBOOK_URL}/serve/${encodeURIComponent(name)}/config`, { signal: AbortSignal.timeout(5000) });
    const cfg = await r.json();
    _optCache.byModel[name] = cfg.options || {};
  } catch {
    _optCache.byModel[name] = {};
  }
  return _optCache.byModel[name];
}

async function resolveModel(explicit) {
  if (explicit && explicit.startsWith("local:") && explicit.length > 6) {
    return explicit.slice(6);
  }
  try {
    const r = await fetch(`${COOKBOOK_URL}/serve/active`, { signal: AbortSignal.timeout(5000) });
    const data = await r.json();
    if (data?.name) return data.name;
  } catch {}
  if (process.env.LOCAL_LLM_MODEL) return process.env.LOCAL_LLM_MODEL;
  try {
    const r = await fetch(`${OLLAMA_URL.replace(/\/v1$/, "")}/api/tags`, { signal: AbortSignal.timeout(5000) });
    const data = await r.json();
    if (data?.models?.length) return data.models[0].model || data.models[0].name;
  } catch {}
  return null;
}

export async function localChat(messages, { temperature = 0.7, maxTokens = 2000, model: explicit, ledgerAgent = "local", localOnly = false } = {}) {
  const endpoint = localOnly ? ollamaEndpoint(`${OLLAMA_URL}/`, "chat/completions") : `${OLLAMA_URL}/chat/completions`;
  const model = await resolveModel(explicit);
  if (!model) throw new Error("no local model available — Run one from the Cookbook tab first");
  if (localOnly && /(?:^|[:-])cloud$/i.test(model.trim())) throw new Error("Choose an installed offline model.");
  const options = await modelOptions(model.replace(/:latest$/, ""));
  const { track } = await import("../config/ledger.js");
  const data = await track(ledgerAgent, "ollama-local", model, async () => {
    const res = await fetch(endpoint, {
      method: "POST",
      redirect: "error",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ model, messages, temperature, max_tokens: maxTokens, options: { ...options, temperature } }),
      signal: AbortSignal.timeout(300000),
    });
    if (!res.ok) throw new Error(`local LLM HTTP ${res.status}: ${(await res.text()).slice(0, 200)}`);
    return res.json();
  });
  const content = data.choices?.[0]?.message?.content;
  if (!content) throw new Error("local LLM returned empty content");
  // finishReason lets callers reject an answer cut off at the output limit
  // ("length") instead of treating a truncated reply as complete.
  return { content, model, finishReason: data.choices?.[0]?.finish_reason ?? null };
}

export async function resolveLocalModel(explicit) {
  return resolveModel(explicit);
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
      [{ role: "system", content: "You are Nexus AI, a helpful AI assistant running locally. Use conversation history to answer." },
        ...workspaceMessages(state.workspaceContext), ...messages],
      { model: state.model, localOnly: localInference(state) }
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
