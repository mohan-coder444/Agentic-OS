import { ollamaEndpoint, workspaceMessages } from "./agents/workspace.js";
import { track } from "./config/ledger.js";
import { compatibilityProblems, validateDefinition } from "./projects/definition.js";

const model = "qwen2.5-coder:3b";
const label = { type: "string", minLength: 1, maxLength: 80 };
const id = { type: "string", pattern: "^[a-z][a-z0-9]*(_[a-z0-9]+)*$", maxLength: 40 };
const format = {
  type: "object", additionalProperties: false, required: ["title", "fields"],
  properties: {
    title: label,
    fields: {
      type: "array", minItems: 1, maxItems: 12,
      items: {
        type: "object", additionalProperties: false, required: ["id", "label", "type"],
        properties: {
          id, label, type: { enum: ["text", "number", "choice"] },
          options: { type: "array", items: label, minItems: 1, maxItems: 16 },
        },
      },
    },
    filterField: id,
  },
};

// Ollama constrains decoding; only our own validator decides what can enter the editor.
export async function generateProject({ prompt, definition, workspaceContext }, {
  url = process.env.LOCAL_LLM_URL || "http://host.docker.internal:11434/v1",
  signal = AbortSignal.timeout(120_000),
} = {}) {
  const endpoint = ollamaEndpoint(url, "/api/chat");
  const messages = [
    { role: "system", content: `Return a complete JSON data app definition only. Use 1-12 fields with unique lower_snake_case ids (never "id"). Type text or number: omit options. Type choice: supply distinct options. Use filterField only for an existing field id. Preserve every previous id, type and choice when editing. No code.
Example: {"title":"Books","fields":[{"id":"book","label":"Book","type":"text"},{"id":"status","label":"Status","type":"choice","options":["New","Read"]}],"filterField":"status"}` },
    ...workspaceMessages(workspaceContext),
    { role: "user", content: JSON.stringify({ currentDefinition: definition, request: prompt }) },
  ];
  for (let attempt = 0; attempt < 2; attempt++) {
    const output = await track("data-app", "ollama-local", model, async () => {
      const response = await fetch(endpoint, {
        method: "POST", redirect: "error", signal,
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ model, messages, format, stream: false,
          options: { temperature: 0, num_predict: 1800, num_ctx: 8192 } }),
      });
      if (!response.ok) throw new Error("Ollama unavailable");
      const data = await response.json();
      return { content: data.message?.content, usage: {
        prompt_tokens: data.prompt_eval_count, completion_tokens: data.eval_count,
      } };
    });
    try {
      const candidate = validateDefinition(JSON.parse(output.content));
      if (!definition || compatibilityProblems(definition, candidate).length === 0) {
        return { definition: candidate, modelUsed: `local:${model}` };
      }
    } catch {
      // Don't echo untrusted model text into the next request, ledger or response.
    }
    messages.push({ role: "user", content: "Invalid proposal. Try again with unique field ids, options only for choice fields, and all previous fields and choices preserved. Omit filterField if unsure." });
  }
  throw Object.assign(new Error("No valid definition after two proposals."), { status: 422 });
}
