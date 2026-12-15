import { track } from "../config/ledger.js";
import { readCapped } from "../utils/readCapped.js";

// Client for OpenRouter's typed Decisions API (Perplexity decider). Only the
// prompt is sent as `state`; the ledger records only timing, outcome and
// the validated label via sanitized reason codes (see below).
export const DECIDER_URL = "https://openrouter.ai/api/alpha/decisions";
export const DECIDER_MODEL = "perplexity/pplx-decider-v1.3:free";
export const DECIDER_TIMEOUT_MS = 1500;
export const DECIDER_MIN_CONFIDENCE = 0.5;
export const DECIDER_MAX_RESPONSE_BYTES = 4096;
export const DECIDER_ROUTES = Object.freeze(["chat", "search", "coding", "pdf", "ppt", "image"]);

const CRITERIA = Object.freeze({
  chat: "General conversation, questions, explanations or advice that needs a direct chat answer.",
  search: "Requests needing current or external information, news, trends, prices or web search.",
  coding: "Requests to write, debug, explain or generate code, websites, apps or components.",
  pdf: "Requests to create, summarize or work with a PDF document.",
  ppt: "Requests to create or outline a presentation, slides or a PowerPoint deck.",
  image: "Requests to generate, create or edit an image, picture or photo.",
});

// `track` logs the thrown error's message, so every failure inside the
// tracked call is rethrown as an allowlisted reason code and nothing raw
// (provider body, key, prompt) can reach the ledger.
const REASONS = new Set(["timeout", "busy", "unavailable", "invalid", "oversized", "low_confidence"]);

function safeError(reason) {
  return new Error(REASONS.has(reason) ? reason : "unavailable");
}

function timedOut(error, signal) {
  return signal?.aborted || error?.name === "TimeoutError" || error?.name === "AbortError";
}

function validate(body) {
  if (!body || typeof body !== "object" || Array.isArray(body)) throw safeError("invalid");
  const answer = body.answers?.route;
  if (!answer || typeof answer !== "object" || Array.isArray(answer)) throw safeError("invalid");
  if (answer.type !== "choice") throw safeError("invalid");
  const choice = answer.choice;
  if (typeof choice !== "string" || !DECIDER_ROUTES.includes(choice)) throw safeError("invalid");
  const confidence = answer.confidence;
  if (typeof confidence !== "number" || !Number.isFinite(confidence) || confidence < 0 || confidence > 1) {
    throw safeError("invalid");
  }
  if (confidence < DECIDER_MIN_CONFIDENCE) throw safeError("low_confidence");
  return { route: choice, confidence };
}

function safeUsage(usage) {
  if (!usage || typeof usage !== "object" || Array.isArray(usage)) return undefined;
  const count = (value) => typeof value === "number" && Number.isFinite(value) && value >= 0 ? Math.floor(value) : 0;
  return {
    input_tokens: count(usage.input_tokens ?? usage.prompt_tokens),
    output_tokens: count(usage.output_tokens ?? usage.completion_tokens),
  };
}

export async function classifyWithDecider(prompt, { env = process.env, timeoutMs = DECIDER_TIMEOUT_MS, fetchImpl } = {}) {
  const start = Date.now();
  const apiKey = typeof env?.NEXUS_OPENROUTER_CHAT_KEY === "string" ? env.NEXUS_OPENROUTER_CHAT_KEY.trim() : "";
  if (!apiKey) return { ok: false, reason: "unset", elapsedMs: 0 };
  if (typeof prompt !== "string" || !prompt.trim()) return { ok: false, reason: "empty", elapsedMs: 0 };

  const doFetch = fetchImpl || globalThis.fetch;
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  let result;
  try {
    result = await track("router", "openrouter", DECIDER_MODEL, async () => {
      let res;
      try {
        res = await doFetch(DECIDER_URL, {
          method: "POST",
          headers: { "Content-Type": "application/json", Authorization: `Bearer ${apiKey}` },
          body: JSON.stringify({
            model: DECIDER_MODEL,
            state: prompt,
            questions: {
              route: {
                type: "choice",
                instructions: "Which Nexus agent should handle this request?",
                criteria: { ...CRITERIA },
              },
            },
          }),
          redirect: "error",
          signal: controller.signal,
        });
      } catch (e) {
        throw safeError(timedOut(e, controller.signal) ? "timeout" : "unavailable");
      }
      if (!res.ok) {
        res.body?.cancel().catch(() => {});
        throw safeError(res.status === 429 || res.status === 503 ? "busy" : "unavailable");
      }
      let text;
      try {
        text = await readCapped(res, DECIDER_MAX_RESPONSE_BYTES, { signal: controller.signal });
      } catch (e) {
        if (e?.message === "response too large") throw safeError("oversized");
        throw safeError(timedOut(e, controller.signal) ? "timeout" : "unavailable");
      }
      let body;
      try {
        body = JSON.parse(text);
      } catch {
        throw safeError("invalid");
      }
      // Usage rides along only so `track` can record token counts; the
      // public result below picks explicit fields and strips it.
      return { ...validate(body), usage: safeUsage(body.usage) };
    });
  } catch (e) {
    const reason = REASONS.has(e?.message) ? e.message : "unavailable";
    return { ok: false, reason, elapsedMs: Date.now() - start };
  } finally {
    clearTimeout(timer);
  }
  return { ok: true, route: result.route, confidence: result.confidence, elapsedMs: Date.now() - start };
}
