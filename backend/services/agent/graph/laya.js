import { record } from "../config/ledger.js";

// Client for the local Laya classifier (tools/laya/serve.py). Only the prompt
// is sent; the ledger stores only timing, outcome and the validated label.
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

const LOCAL_HOSTS = new Set(["localhost", "[::1]", "host.docker.internal"]);

// True only for loopback hosts or Docker's host alias. Used when
// LOCAL_ONLY_MODE forbids sending prompts off the machine.
export function isLocalLayaUrl(url) {
  const u = parseUrl(url);
  if (!u) return false;
  const host = u.hostname.toLowerCase();
  if (LOCAL_HOSTS.has(host)) return true;
  return /^127\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.test(host) && host.split(".").every((p) => Number(p) <= 255);
}

// The ledger gets the label only after it is validated, so model output
// never reaches logs unchecked.
function finish(start, result) {
  const elapsedMs = Date.now() - start;
  const model = result.route ? `${MODEL}:${result.route}` : MODEL;
  record({ agent: "router", provider: "laya", model, latencyMs: elapsedMs, ok: result.ok, error: result.reason });
  const { route, ...rest } = result;
  return result.ok ? { ...result, elapsedMs } : { ...rest, elapsedMs };
}

function cancel(res) {
  res.body?.cancel().catch(() => {});
}

// Reads at most `limit` bytes; returns null and cancels the stream past it.
async function readCapped(res, limit) {
  const declared = Number(res.headers.get("content-length"));
  if (Number.isFinite(declared) && declared > limit) {
    cancel(res);
    return null;
  }
  if (!res.body) return "";
  const reader = res.body.getReader();
  const chunks = [];
  let size = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    size += value.byteLength;
    if (size > limit) {
      reader.cancel().catch(() => {});
      return null;
    }
    chunks.push(value);
  }
  return Buffer.concat(chunks).toString("utf8");
}

export async function classifyWithLaya(prompt, { url, timeoutMs = LAYA_TIMEOUT_MS, minConfidence = LAYA_MIN_CONFIDENCE, localOnly = false } = {}) {
  const start = Date.now();
  if (!url) return { ok: false, reason: "unset", elapsedMs: 0 };
  const target = parseUrl(url);
  if (!target) return { ok: false, reason: "invalid_config", elapsedMs: 0 };
  if (localOnly && !isLocalLayaUrl(url)) return { ok: false, reason: "remote_blocked", elapsedMs: 0 };
  if (typeof prompt !== "string" || !prompt.trim()) return { ok: false, reason: "empty", elapsedMs: 0 };
  if (Buffer.byteLength(prompt, "utf8") > LAYA_MAX_PROMPT_BYTES) return { ok: false, reason: "oversized", elapsedMs: 0 };

  let text;
  try {
    const res = await fetch(target, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ prompt }),
      redirect: "error",
      signal: AbortSignal.timeout(timeoutMs),
    });
    if (!res.ok) {
      cancel(res);
      return finish(start, { ok: false, reason: res.status === 503 || res.status === 429 ? "busy" : "unavailable" });
    }
    text = await readCapped(res, MAX_RESPONSE_BYTES);
  } catch (e) {
    const timedOut = e?.name === "TimeoutError" || e?.name === "AbortError";
    return finish(start, { ok: false, reason: timedOut ? "timeout" : "unavailable" });
  }
  if (text === null) return finish(start, { ok: false, reason: "invalid" });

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
  if (confidence < minConfidence) return finish(start, { ok: false, reason: "low_confidence", route });
  return finish(start, { ok: true, route, confidence });
}
