import { decideRoute } from "./router.js";
import { chatAgent } from "../agents/chat.agent.js";
import { searchAgent } from "../agents/search.agent.js";
import { codingAgent } from "../agents/coding.agent.js";
import { pdfAgent } from "../agents/pdf.agent.js";
import { pptAgent } from "../agents/ppt.agent.js";
import { imageAgent } from "../agents/image.agent.js";
import { pdfRagAgent } from "../agents/pdf-rag.agent.js";
import { imageAnalyzerAgent } from "../agents/image-analyzer.agent.js";
import { localAgent } from "../agents/local.agent.js";
import { isLocalOnly, localInference } from "../agents/workspace.js";
import { AgentError } from "../utils/agentError.js";

// Simple graph without LangGraph dependency (stub)
// When you install @langchain/langgraph, replace this with StateGraph workflow
const agents = {
  chat: chatAgent,
  search: searchAgent,
  coding: codingAgent,
  pdf: pdfAgent,
  ppt: pptAgent,
  image_gen: imageAgent,
  image: imageAgent,
  "pdf-rag": pdfRagAgent,
  "image-analyzer": imageAnalyzerAgent,
  local: localAgent,
};

export function createGraph(deps) {
  return {
    // invoke(state) -> {aiResponse, route, routing:{source, reason?, elapsedMs}}
    async invoke(state) {
      const { route, routing } = await deps.decide(state);
      const env = deps.env || process.env;
      const local = ["chat", "local", "coding"].includes(route) || !deps.agents[route] && route !== "search";
      // LOCAL_ONLY_MODE is a hard boundary; local preference only stops Auto.
      const blocked = isLocalOnly(env) || localInference({}, env) && routing.source !== "explicit";
      if (blocked && !local) {
        throw new AgentError("FORBIDDEN", "This agent needs external services. Choose Chat, Local or Coding for local inference.");
      }
      // A deliberate PDF, slide or image pick can't use selected skills or tool
      // results, so say so instead of quietly dropping them. Uploads and Auto proceed without them.
      const typed = ["pdf", "ppt", "image", "image_gen"].includes(route) && routing.source === "explicit";
      if (typed && state.workspaceContext) {
        throw new AgentError("INVALID_INPUT", "PDF, slide and image agents can't use selected skills or a tool result. Clear them, or choose Chat, Local or Coding.");
      }
      // Selected text stays with local inference; network agents get the request only.
      const { workspaceContext, ...external } = state;
      // Search special: search -> chat -> END
      if (route === "search") {
        const searchRes = await deps.searchAgent(external);
        const chatRes = await deps.chatAgent({ prompt: searchRes.aiResponse, workspaceContext });
        return { aiResponse: chatRes.aiResponse, route: "search->chat", routing };
      }
      const agent = deps.agents[route] || deps.chatAgent;
      const result = await agent(local ? state : external);
      return { ...result, route, routing };
    },
  };
}

export const graph = createGraph({ decide: (state) => decideRoute(state), agents, chatAgent, searchAgent });

// For future LangGraph version, export workflow for inspection
export const workflow = null;
