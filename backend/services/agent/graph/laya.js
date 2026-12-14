import { record } from "../config/ledger.js";

// Client for the local Laya classifier (tools/laya/serve.py). Only the prompt
// is sent; nothing about the request is stored besides timing and outcome.
export const LAYA_ROUTES = Object.freeze(["chat", "search", "coding", "pdf", "ppt", "image"]);
export const LAYA_TIMEOUT_MS = 1500;
export const LAYA_MAX_PROMPT_BYTES = 4096;
// Held-out typed-decisions report: confidence >= 0.05 kept 74/80 prompts, 63 correct.
export const LAYA_MIN_CONFIDENCE = 0.05;
const MAX_RESPONSE_BYTES = 4096;
const MODEL = "laya-typed-decisions";

function parseUrl(url) {
  try {
    const u = new URL(url);
    return u.protocol === "http:" || u.protocol === "https:" ? u : null;
  } catch {
    return null;
  }
}

function finish(start, result) {
  const elapsedMs = Date.now() - start;
  record({ agent: "router", provider: "laya", model: MODEL, latencyMs: elapsedMs, ok: result.ok, error: result.reason });
  return { ...result, elapsedMs };
}

export async function classifyWithLaya(prompt, { url, timeoutMs = LAYA_TIMEOUT_MS, minConfidence = LAYA_MIN_CONFIDENCE } = {}) {
  const start = Date.now();
  if (!url) return { ok: false, reason: "unset", elapsedMs: 0 };
  const target = parseUrl(url);
  if (!target) return { ok: false, reason: "invalid_config", elapsedMs: 0 };
  if (typeof prompt !== "string" || !prompt.trim()) return { ok: false, reason: "empty", elapsedMs: 0 };
  if (Buffer.byteLength(prompt, "utf8") > LAYA_MAX_PROMPT_BYTES) return { ok: false, reason: "oversized", elapsedMs: 0 };

  let res;
  let text;
  try {
    res = await fetch(target, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ prompt }),
      redirect: "error",
      signal: AbortSignal.timeout(timeoutMs),
    });
    if (res.status === 503 || res.status === 429) return finish(start, { ok: false, reason: "busy" });
    if (!res.ok) return finish(start, { ok: false, reason: "unavailable" });
    text = await res.text();
  } catch (e) {
    const timedOut = e?.name === "TimeoutError" || e?.name === "AbortError";
    return finish(start, { ok: false, reason: timedOut ? "timeout" : "unavailable" });
  }
  if (Buffer.byteLength(text, "utf8") > MAX_RESPONSE_BYTES) return finish(start, { ok: false, reason: "invalid" });

  let body;
  try {
    body = JSON.parse(text);
  } catch {
    return finish(start, { ok: false, reason: "invalid" });
  }
  const route = body?.route;
  const confidence = body?.confidence;
  if (!body || typeof body !== "object" || Array.isArray(body) || !LAYA_ROUTES.includes(route)
      || typeof confidence !== "number" || !Number.isFinite(confidence) || confidence < 0 || confidence > 1) {
    return finish(start, { ok: false, reason: "invalid" });
  }
  if (confidence < minConfidence) return finish(start, { ok: false, reason: "low_confidence" });
  return finish(start, { ok: true, route, confidence });
}
