// Token ledger — per-request usage accounting for every LLM call.
// In-memory ring buffer (last 500) + running totals per agent/provider/model.
// No PII: prompts and contents are NEVER stored, only counts and timings.
// Cached-input tokens are tracked separately: they cost ~10x less and the
// whole Phase-1 thesis depends on proving the split.

const MAX_ENTRIES = 500;
const entries = [];
// key: `${agent}|${provider}|${model}` -> { calls, inTok, outTok, cachedTok, errCount, msTotal }
const totals = new Map();

function num(v) {
  const n = Number(v);
  return Number.isFinite(n) && n >= 0 ? Math.floor(n) : 0;
}

// Best-effort usage extraction across SDK shapes:
// - OpenAI/Groq/Ollama/Mistral: res.usage { prompt_tokens, completion_tokens, prompt_tokens_details?.cached_tokens }
// - LangChain: res.response_metadata.tokenUsage ({promptTokens,completionTokens} or {input_tokens,output_tokens})
//              or res.usage_metadata {input_tokens, output_tokens, total_tokens}
// - Anthropic direct: {input_tokens, output_tokens}
export function extractUsage(res) {
  if (!res || typeof res !== "object") return null;
  const cands = [
    res.usage,
    res.response_metadata?.tokenUsage,
    res.usage_metadata,
    res.response_metadata,
  ];
  for (const u of cands) {
    if (!u || typeof u !== "object") continue;
    const input = u.prompt_tokens ?? u.promptTokens ?? u.input_tokens ?? u.inputTokens;
    const output = u.completion_tokens ?? u.completionTokens ?? u.output_tokens ?? u.outputTokens;
    if (input != null || output != null) {
      const cached = u.prompt_tokens_details?.cached_tokens ?? u.cached_tokens ?? 0;
      return { in: num(input), out: num(output), cached: num(cached) };
    }
  }
  return null;
}

export function record({ agent = "unknown", provider = "unknown", model = "", inputTokens = 0, outputTokens = 0, cachedTokens = 0, latencyMs = 0, ok = true, error = "" }) {
  const entry = {
    ts: Date.now(),
    agent, provider, model,
    inTok: num(inputTokens), outTok: num(outputTokens), cachedTok: num(cachedTokens),
    ms: num(latencyMs), ok: !!ok,
    ...(ok ? {} : { error: String(error || "").slice(0, 200) }),
  };
  entries.push(entry);
  if (entries.length > MAX_ENTRIES) entries.splice(0, entries.length - MAX_ENTRIES);
  const key = `${agent}|${provider}|${model}`;
  let t = totals.get(key);
  if (!t) {
    t = { agent, provider, model, calls: 0, inTok: 0, outTok: 0, cachedTok: 0, errCount: 0, msTotal: 0 };
    totals.set(key, t);
  }
  t.calls += 1;
  t.inTok += entry.inTok;
  t.outTok += entry.outTok;
  t.cachedTok += entry.cachedTok;
  t.msTotal += entry.ms;
  if (!entry.ok) t.errCount += 1;
  return entry;
}

// Wrap an LLM call: times it, extracts usage, records success/failure.
// Usage: const res = await track("coding", "groq", "openai/gpt-oss-20b", () => groq.chat.completions.create({...}));
export async function track(agent, provider, model, fn) {
  const start = Date.now();
  try {
    const res = await fn();
    const u = extractUsage(res) || { in: 0, out: 0, cached: 0 };
    record({ agent, provider, model, inputTokens: u.in, outputTokens: u.out, cachedTokens: u.cached, latencyMs: Date.now() - start, ok: true });
    return res;
  } catch (e) {
    record({ agent, provider, model, latencyMs: Date.now() - start, ok: false, error: e?.message });
    throw e;
  }
}

export function summary() {
  const rows = [...totals.values()].map((t) => ({
    ...t,
    avgMs: t.calls ? Math.round(t.msTotal / t.calls) : 0,
  }));
  rows.sort((a, b) => (b.inTok + b.outTok) - (a.inTok + a.outTok));
  const grand = rows.reduce(
    (g, r) => ({ calls: g.calls + r.calls, inTok: g.inTok + r.inTok, outTok: g.outTok + r.outTok, cachedTok: g.cachedTok + r.cachedTok, errCount: g.errCount + r.errCount }),
    { calls: 0, inTok: 0, outTok: 0, cachedTok: 0, errCount: 0 }
  );
  return { totals: rows, grand, recent: entries.slice(-20).reverse(), capacity: MAX_ENTRIES };
}
