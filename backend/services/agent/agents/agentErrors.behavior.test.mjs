import { test } from "node:test";
import assert from "node:assert/strict";

// With no provider keys every model-backed agent must throw a typed error
// rather than return a stub. Keys are cleared before the agents are loaded;
// the clients are created lazily from process.env.
delete process.env.GROQ_API_KEY;
delete process.env.MISTRAL_API_KEY;

const { chatAgent } = await import("./chat.agent.js");
const { pdfRagAgent } = await import("./pdf-rag.agent.js");
const { pdfAgent } = await import("./pdf.agent.js");
const { imageAnalyzerAgent } = await import("./image-analyzer.agent.js");

async function expectAgentError(fn, code, status) {
  await assert.rejects(fn, (err) => {
    assert.equal(err.name, "AgentError");
    assert.equal(err.code, code);
    assert.equal(err.status, status);
    return true;
  });
}

test("chat without a model throws MODEL_UNAVAILABLE", () =>
  expectAgentError(() => chatAgent({ prompt: "hi", history: [] }), "MODEL_UNAVAILABLE", 503));

test("pdf-rag without a model throws MODEL_UNAVAILABLE", () =>
  expectAgentError(() => pdfRagAgent({ prompt: "hi" }), "MODEL_UNAVAILABLE", 503));

test("pdf without a model throws MODEL_UNAVAILABLE", () =>
  expectAgentError(() => pdfAgent({ prompt: "hi" }), "MODEL_UNAVAILABLE", 503));

test("image-analyzer refuses a path outside the upload folder", () =>
  expectAgentError(() => imageAnalyzerAgent({ prompt: "x", fileName: "../../../package.json" }), "INVALID_INPUT", 400));

test("image-analyzer reports a missing upload as FILE_NOT_FOUND", () =>
  expectAgentError(() => imageAnalyzerAgent({ prompt: "x", fileName: "does-not-exist.png" }), "FILE_NOT_FOUND", 404));

test("image-analyzer without a file name throws INVALID_INPUT", () =>
  expectAgentError(() => imageAnalyzerAgent({ prompt: "x" }), "INVALID_INPUT", 400));
