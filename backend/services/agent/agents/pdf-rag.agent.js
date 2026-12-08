import { getGroq } from "../config/llm.js";
import { track } from "../config/ledger.js";
import { similaritySearch } from "../vector/vectorStore.js";
import { AgentError } from "../utils/agentError.js";

// PDF RAG agent — answers from uploaded PDF chunks stored in the Vector DB
export const pdfRagAgent = async (state) => {
  const prompt = state.prompt || "";
  const fileName = state.fileName || "";
  let context = "";
  try {
    context = await similaritySearch(prompt, 4, state.userId);
  } catch (e) {
    console.warn("pdf-rag vector search failed:", e.message);
  }
  try {
    const groq = getGroq();
    if (!groq) throw new AgentError("MODEL_UNAVAILABLE", "The document model is not configured on this server.");
    const res = await track("pdf-rag", "groq", "openai/gpt-oss-20b", () => groq.chat.completions.create({
      model: "openai/gpt-oss-20b",
      messages: [
        { role: "system", content: `You answer questions using ONLY the PDF context below. If the answer is not in the context, say so. Context:\n${context}` },
        { role: "user", content: fileName ? `[PDF: ${fileName}] ${prompt}` : prompt },
      ],
      max_tokens: 700,
    }));
    const content = res.choices[0]?.message?.content;
    if (!content) throw new AgentError("MODEL_UNAVAILABLE", "The document model returned an empty answer.");
    return { aiResponse: content };
  } catch (e) {
    if (e instanceof AgentError) throw e;
    console.warn("pdf-rag groq failed:", e.message);
    throw new AgentError("MODEL_UNAVAILABLE", "The document model is unavailable right now.");
  }
};
