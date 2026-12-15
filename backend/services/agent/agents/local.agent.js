// Local agent — runs prompts on a Cookbook-managed Ollama model (host GPU).
//
// Model resolution order:
//   1. state.model "local:<name>" (explicit pick from Build dropdown / Chat)
//   2. cookbook GET /serve/active (the "Use in Chat" button target)
//   3. LOCAL_LLM_MODEL env
//   4. first model in Ollama /api/tags
// Ordinary chat/generation speaks the Ollama OpenAI-compatible endpoint
// (/v1/chat/completions) with plain fetch — no extra deps. Website edits
// use localEditChat below, which speaks the native /api/chat endpoint
// instead (see there for why).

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

// Website edits (localEditChat) request an explicit native context: large
// enough for a typical saved page, respecting a larger Cookbook-configured
// context, capped at the installed coder model's maximum. The floor matters
// because the OpenAI-compatible endpoint ignores num_ctx and truncates the
// prompt to the server's small default context, silently losing the page.
export const EDIT_NUM_CTX_FLOOR = 16384;
export const EDIT_NUM_CTX_MAX = 32768;

function editNumCtx(options) {
  const configured = Number(options?.num_ctx);
  if (Number.isFinite(configured) && configured > EDIT_NUM_CTX_FLOOR) {
    return Math.min(Math.floor(configured), EDIT_NUM_CTX_MAX);
  }
  return EDIT_NUM_CTX_FLOOR;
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

async function localRequest(messages, { temperature = 0.7, maxTokens = 2000, model: explicit, ledgerAgent = "local", localOnly = false, native = false } = {}) {
  // Native edits always go through the allowlisted loopback endpoint gate,
  // whatever the caller passed as localOnly.
  const nativeRoot = OLLAMA_URL.replace(/\/v1$/, "");
  const endpoint = native
    ? ollamaEndpoint(`${nativeRoot}/`, "api/chat")
    : localOnly ? ollamaEndpoint(`${OLLAMA_URL}/`, "chat/completions") : `${OLLAMA_URL}/chat/completions`;
  const model = await resolveModel(explicit);
  if (!model) throw new Error("no local model available — Run one from the Cookbook tab first");
  if (localOnly && /(?:^|[:-])cloud$/i.test(model.trim())) throw new Error("Choose an installed offline model.");
  const options = await modelOptions(model.replace(/:latest$/, ""));
  const { track } = await import("../config/ledger.js");
  const data = await track(ledgerAgent, "ollama-local", model, async () => {
    const payload = native
      ? {
          model, messages, stream: false, truncate: false,
          options: { ...options, temperature, num_ctx: editNumCtx(options), num_predict: maxTokens },
        }
      : { model, messages, temperature, max_tokens: maxTokens, options: { ...options, temperature } };
    const res = await fetch(endpoint, {
      method: "POST",
      redirect: "error",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload),
      signal: AbortSignal.timeout(300000),
    });
    if (!res.ok) {
      if (native) {
        // Provider error bodies are untrusted text: never read them into an
        // error, a log line or the ledger. Status only. With truncate:false
        // a 400 means the prompt did not fit the context window.
        res.body?.cancel().catch(() => {});
        if (res.status === 400) {
          throw new AgentError("INVALID_INPUT", "The website is too large for the local model's context window, so the edit was not sent. Try a smaller change, drop attached reference material, or choose a local model with a larger context in Cookbook.");
        }
        throw Object.assign(new Error(`local LLM HTTP ${res.status}`), { status: res.status });
      }
      throw new Error(`local LLM HTTP ${res.status}: ${(await res.text()).slice(0, 200)}`);
    }
    const json = await res.json();
    if (!native) return json;
    // Translate the native reply inside the track callback, so ledger usage
    // extraction sees .usage.{prompt_tokens,completion_tokens} and callers
    // keep seeing the existing choices/finishReason shape.
    return {
      choices: [{
        message: { content: typeof json?.message?.content === "string" ? json.message.content : "" },
        finish_reason: json?.done_reason ?? null,
      }],
      usage: {
        prompt_tokens: json?.prompt_eval_count ?? 0,
        completion_tokens: json?.eval_count ?? 0,
      },
    };
  });
  const content = data.choices?.[0]?.message?.content;
  if (!content) throw new Error("local LLM returned empty content");
  // finishReason lets callers reject an answer cut off at the output limit
  // ("length") instead of treating a truncated reply as complete.
  return { content, model, finishReason: data.choices?.[0]?.finish_reason ?? null };
}

// Ordinary local chat and generation (OpenAI-compatible endpoint, unchanged).
export async function localChat(messages, options = {}) {
  return localRequest(messages, { ...options, native: false });
}

// Website edits only: native /api/chat with truncate:false and an explicit
// bounded num_ctx, always through the allowlisted local endpoint. An
// over-long prompt fails (400 -> safe INVALID_INPUT) instead of the server
// silently truncating the saved page to fit its default context.
export async function localEditChat(messages, options = {}) {
  return localRequest(messages, { ...options, localOnly: true, native: true });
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
