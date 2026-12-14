import { getGroq as defaultGetGroq } from "../config/llm.js";
import { track } from "../config/ledger.js";
import { classifyWithLaya, LAYA_MIN_CONFIDENCE } from "./laya.js";
import { isLocalOnly, localInference } from "../agents/workspace.js";

const EXPLICIT = ["chat", "search", "coding", "pdf", "ppt", "image", "image_gen", "pdf-rag", "image-analyzer", "local"];
const CLASSIFIED = ["chat", "search", "coding", "pdf", "ppt", "image", "image_gen"];

function keywordRoute(prompt) {
  const lower = prompt.toLowerCase();
  if (lower.includes("search") || lower.includes("amazon") || lower.includes("trending") || lower.includes("news")) return "search";
  if (lower.includes("code") || lower.includes("generate") && (lower.includes("component") || lower.includes("website") || lower.includes("function"))) return "coding";
  if (lower.includes("pdf")) return "pdf";
  if (lower.includes("ppt") || lower.includes("powerpoint") || lower.includes("presentation")) return "ppt";
  if (lower.includes("image") || lower.includes("picture") || lower.includes("photo")) return "image";
  return "chat";
}

function minConfidence(env) {
  const raw = String(env.NEXUS_LAYA_MIN_CONFIDENCE ?? "").trim();
  const n = Number(raw);
  return raw !== "" && Number.isFinite(n) && n >= 0 && n <= 1 ? n : LAYA_MIN_CONFIDENCE;
}

// decideRoute(state) -> { route, routing: { source, reason?, elapsedMs } }.
// Order: explicit pick, local Laya (Auto only, when configured), Groq (unless
// LOCAL_ONLY_MODE), keywords. `reason` is the first fallback cause.
export async function decideRoute(state, deps = {}) {
  const env = deps.env || process.env;
  const getGroq = deps.getGroq || defaultGetGroq;
  const classify = deps.classify || classifyWithLaya;
  const start = Date.now();
  const done = (route, source, reason) => ({
    route,
    routing: { source, ...(reason ? { reason } : {}), elapsedMs: Date.now() - start },
  });

  if (state.agent && state.agent !== "auto" && EXPLICIT.includes(state.agent)) {
    return done(state.agent === "image_gen" ? "image" : state.agent, "explicit");
  }
  const prompt = state.prompt || "";
  let reason;

  // Routing sees the prompt only, so selected context cannot change it.
  const localOnly = localInference({}, env);
  if (env.NEXUS_LAYA_URL) {
    const laya = await classify(prompt, { url: env.NEXUS_LAYA_URL, minConfidence: minConfidence(env), localOnly: isLocalOnly(env) });
    if (laya.ok) return done(laya.route, "laya");
    reason = laya.reason;
  }

  if (localOnly) return done(keywordRoute(prompt), "keyword", reason || "local_only");

  try {
    const groq = getGroq();
    if (!groq) {
      reason ||= "groq_unavailable";
    } else {
      const res = await track("router", "groq", "openai/gpt-oss-20b", () => groq.chat.completions.create({
        model: "openai/gpt-oss-20b",
        messages: [
          {
            role: "system",
            content: `Classify the user prompt into one of: chat, search, coding, pdf, ppt, image. Reply with ONLY one word. Examples: "hello"->chat, "search Amazon trending"->search, "generate code for calculator"->coding, "make PDF on AI"->pdf, "create PPT"->ppt, "generate image of dog"->image.`,
          },
          { role: "user", content: prompt },
        ],
        temperature: 0,
        max_tokens: 10,
      }));
      const choice = res.choices[0]?.message?.content?.trim().toLowerCase();
      if (CLASSIFIED.includes(choice)) return done(choice === "image_gen" ? "image" : choice, "groq", reason);
      reason ||= "groq_invalid";
    }
  } catch (e) {
    console.warn("router groq failed, fallback:", e.message);
    reason ||= "groq_failed";
  }
  return done(keywordRoute(prompt), "keyword", reason);
}

// Router agent - if frontend selected a specific agent, use it; else classify.
export const routerAgent = async (state, deps) => (await decideRoute(state, deps)).route;
