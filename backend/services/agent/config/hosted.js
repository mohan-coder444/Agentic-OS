// Gemini, Mistral and OpenRouter's free models through their
// OpenAI-compatible chat endpoints.
//
// Keys come only from the server environment. A model is offered only when
// its provider key is set, and a failed call is reported as is: callers must
// not quietly switch to another provider the user did not pick.

import { track } from "./ledger.js";
import { AgentError } from "../utils/agentError.js";
import { readCapped } from "../utils/readCapped.js";

const PROVIDERS = Object.freeze({
  gemini: { url: "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions", key: ["GEMINI_API_KEY"], name: "Gemini" },
  // NEXUS_MISTRAL_CHAT_KEY enables only these menus; MISTRAL_API_KEY also turns on
  // the older PDF, slide, image and Build-fallback uses of Mistral.
  mistral: { url: "https://api.mistral.ai/v1/chat/completions", key: ["NEXUS_MISTRAL_CHAT_KEY", "MISTRAL_API_KEY"], name: "Mistral" },
  // Free models use only the chat-scoped key; the legacy OPENROUTER_API_KEY
  // (paid DeepSeek in Build) must not enable or pay for them.
  openrouter: { url: "https://openrouter.ai/api/v1/chat/completions", key: ["NEXUS_OPENROUTER_CHAT_KEY"], name: "OpenRouter" },
});

// `apiModel` is the provider's id, checked against each account's model list
// on 2026-12-14. Mistral Large 4 is left out: the account's list did not
// include it.
export const HOSTED_MODELS = Object.freeze([
  { id: "gemini-4-carbon", label: "Gemini 4 Carbon", provider: "gemini", apiModel: "gemini-4-carbon", tier: "premium", description: "Google's strongest reasoning model." },
  { id: "gemini-4-neon", label: "Gemini 4 Neon", provider: "gemini", apiModel: "gemini-4-neon", tier: "premium", description: "Frontier quality with faster answers." },
  { id: "gemini-4-hydrogen", label: "Gemini 4 Hydrogen", provider: "gemini", apiModel: "gemini-4-hydrogen", tier: "fast", description: "Fast and efficient for everyday work." },
  { id: "mistral-small-4", label: "Mistral Small 4", provider: "mistral", apiModel: "mistral-small-2603", tier: "budget", description: "Mistral's efficient instruct, reasoning and coding model." },
  { id: "muse-ember-free", label: "Muse Ember 1.1 (free)", provider: "openrouter", apiModel: "meta/muse-ember-1.1:free", tier: "free", description: "Meta's Muse Ember 1.1 on the free tier." },
  { id: "nemotron-ultra-free", label: "Nemotron 3 Ultra (free)", provider: "openrouter", apiModel: "nvidia/nemotron-3-ultra-550b-a55b:free", tier: "free", description: "NVIDIA Nemotron 3 Ultra on the free tier." },
  { id: "nemotron-super-vl-free", label: "Nemotron 3.5 Super VL (free)", provider: "openrouter", apiModel: "nvidia/nemotron-3.5-super-vl:free", tier: "free", description: "NVIDIA Nemotron 3.5 Super VL on the free tier." },
].map(Object.freeze));

const MAX_RESPONSE_BYTES = 2_000_000;

function keyFor(provider, env) {
  for (const name of PROVIDERS[provider].key) {
    const value = typeof env[name] === "string" ? env[name].trim() : "";
    if (value) return value;
  }
  return "";
}

/** The hosted models whose provider key is set, without any key material. */
export function availableHostedModels(env = process.env) {
  return HOSTED_MODELS.filter((model) => keyFor(model.provider, env))
    .map(({ id, label, provider, tier, description }) => ({ id, label, provider, tier, description, modelId: id }));
}

export function findHostedModel(id) {
  return HOSTED_MODELS.find((model) => model.id === id) || null;
}

/**
 * Sends one chat completion. Returns `{ content, model, finishReason }` or
 * throws an AgentError whose message never contains the key or the
 * provider's body.
 */
export async function hostedChat(id, messages, { temperature = 0.7, maxTokens = 2000, ledgerAgent = "chat", env = process.env, timeoutMs = 120_000, failOnLength = false } = {}) {
  const model = findHostedModel(id);
  if (!model) throw new AgentError("INVALID_INPUT", "That model is not available.");
  const provider = PROVIDERS[model.provider];
  const key = keyFor(model.provider, env);
  if (!key) throw new AgentError("MODEL_UNAVAILABLE", `${provider.name} is not configured on this server.`);
  const openRouterBuild = model.provider === "openrouter" && ledgerAgent === "coding";
  let data;
  try {
    data = await track(ledgerAgent, model.provider, model.apiModel, async () => {
      const signal = AbortSignal.timeout(timeoutMs);
      const res = await fetch(provider.url, {
        method: "POST",
        redirect: "error",
        signal,
        headers: { "Content-Type": "application/json", Authorization: `Bearer ${key}` },
        body: JSON.stringify({
          model: model.apiModel, messages, temperature, max_tokens: maxTokens,
          // Free endpoints only: cap this request at zero price either way.
          ...(model.provider === "openrouter" ? { provider: { max_price: { prompt: 0, completion: 0 } } } : {}),
          // Reasoning consumes the same output budget as the page. Muse requires it.
          ...(openRouterBuild ? { reasoning: model.id === "muse-ember-free" ? { effort: "minimal" } : { enabled: false } } : {}),
        }),
      });
      if (!res.ok) {
        res.body?.cancel().catch(() => {});
        throw Object.assign(new Error(`HTTP ${res.status}`), { status: res.status });
      }
      return JSON.parse(await readCapped(res, MAX_RESPONSE_BYTES, { signal }));
    });
  } catch (error) {
    console.warn(`[hosted] ${model.id} failed:`, String(error?.message || error).split(key).join("[redacted]").slice(0, 120));
    if (error?.status === 429) {
      throw new AgentError("MODEL_UNAVAILABLE", `${model.label} reached its ${provider.name} usage limit. Try again later or pick another model.`);
    }
    throw new AgentError("MODEL_UNAVAILABLE", `${model.label} is unavailable right now. Try again or pick another model.`);
  }
  const choice = data?.choices?.[0];
  // OpenRouter page builds already fail on truncation; `failOnLength` extends
  // the same surface to other callers (hosted website edits on any provider)
  // without changing Chat or page-generation behaviour.
  if ((openRouterBuild || failOnLength) && choice?.finish_reason === "length") {
    throw new AgentError("MODEL_UNAVAILABLE", failOnLength
      ? `${model.label} reached its output limit before finishing the edits. Try again or pick another model.`
      : `${model.label} reached its output limit before finishing the page. Try a smaller page or fewer sections.`);
  }
  const content = choice?.message?.content;
  if (typeof content !== "string" || !content.trim()) {
    throw new AgentError("MODEL_UNAVAILABLE", `${model.label} returned an empty answer.`);
  }
  return { content, model: model.id, finishReason: choice?.finish_reason ?? null };
}
