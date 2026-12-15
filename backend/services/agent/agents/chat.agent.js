import { getGroq } from "../config/llm.js";
import { track } from "../config/ledger.js";
import { AgentError } from "../utils/agentError.js";
import { localAgent } from "./local.agent.js";
import { localInference } from "./workspace.js";
import { findHostedModel, hostedChat } from "../config/hosted.js";

export const chatAgent = async (state) => {
  // Picking Chat explicitly asks for the hosted chat model; Local is its own agent.
  if (localInference(state, process.env, { hostedChoice: state.agent === "chat" })) {
    const model = state.model?.startsWith("local:") && state.model.length > 6 ? state.model : "local:qwen2.5-coder:3b";
    return localAgent({ ...state, model });
  }
  const prompt = state.prompt || "";
  const history = state.history || [];
  // Build messages with history (last 20) + current prompt
  const messages = history.map((m) => ({ role: m.role, content: m.content }));
  // Avoid duplicating prompt if already in history (we added user msg before invoke)
  if (!history.length || history[history.length - 1]?.content !== prompt) {
    messages.push({ role: "user", content: prompt });
  }
  if (state.model && findHostedModel(state.model)) {
    const { content, model } = await hostedChat(state.model, [
      { role: "system", content: "You are Nexus AI, a helpful AI assistant. Use conversation history to answer." },
      ...messages,
    ], { maxTokens: 2000, ledgerAgent: "chat" });
    return { aiResponse: content, modelUsed: model };
  }
  const groq = getGroq();
  if (!groq) {
    throw new AgentError("MODEL_UNAVAILABLE", "The chat model is not configured on this server.");
  }
  try {
    const res = await track("chat", "groq", "openai/gpt-oss-20b", () => groq.chat.completions.create({
      model: "openai/gpt-oss-20b",
      messages: [{ role: "system", content: "You are Nexus AI, a helpful AI assistant. Use conversation history to answer." }, ...messages],
      temperature: 0.7,
      max_tokens: 600,
    }));
    const content = res.choices[0]?.message?.content;
    if (!content) throw new AgentError("MODEL_UNAVAILABLE", "The chat model returned an empty answer.");
    return { aiResponse: content };
  } catch (e) {
    if (e instanceof AgentError) throw e;
    console.warn("chat groq failed:", e.message);
    throw new AgentError("MODEL_UNAVAILABLE", "The chat model is unavailable right now.");
  }
};
