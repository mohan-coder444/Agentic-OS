import express from "express";
import { runAgent, listAgents } from "../controllers/agentController.js";
import { addDocuments, similaritySearch, listDocs } from "../vector/vectorStore.js";
import { CODING_MODELS } from "../config/models.js";
import { availableHostedModels, findHostedModel } from "../config/hosted.js";
import { summary as ledgerSummary } from "../config/ledger.js";
import { extractPdfText, extractPptxText } from "../utils/extractText.js";
import upload from "../config/multer.js";
import path from "path";
import { uploadDir } from "../config/multer.js";
import { validate } from "../../../shared/http/validate.mjs";
import { fail } from "../../../shared/http/errors.mjs";
import { generateBodySchema, runBodySchema, vectorIngestSchema, vectorSearchSchema } from "../schemas.js";
import { generateProject } from "../generation.js";
import { checkAgentLimit } from "../config/agentLimits.js";
import mcp, { requireUser } from "../mcp/router.js";
import projects from "../projects/router.js";

// Identity comes only from the gateway, which verifies the session and sets
// x-user-id (spec §3). This service is reachable only on the Docker network.
async function getUser(req) {
  const userId = req.headers["x-user-id"];
  return userId ? { userId: String(userId) } : null;
}

const router = express.Router();

router.get("/api", (req, res) => res.json({ message: "Hello from Agent" }));
router.get("/agents", listAgents);
// Exposes the curated model list for the frontend build-view dropdown,
// plus live Cookbook-served local models as `local:<name>` entries.
// The gateway requires a signed-in session for this route; the frontend is
// always signed in when it fetches this, and caches the result on mount.
router.get("/models", async (req, res) => {
  // Gemini and Mistral appear only when their key is set on the server.
  const keyed = new Set(availableHostedModels().map((model) => model.id));
  const models = CODING_MODELS.filter((model) => !findHostedModel(model.id) || keyed.has(model.id));
  const cookbook = (process.env.COOKBOOK_SERVICE_URL || "http://cookbook:8004").replace(/\/$/, "");
  try {
    const r = await fetch(`${cookbook}/serve/models`, { signal: AbortSignal.timeout(8000) });
    const data = await r.json();
    for (const m of data.models || []) {
      if (!m.name) continue;
      models.push({
        id: `local:${m.name}`,
        label: `Local: ${m.name}`,
        provider: "local",
        modelId: `local:${m.name}`,
        description: m.repo_id ? `${m.repo_id} — on your GPU, free.` : "On your GPU, free.",
        tier: "local",
      });
    }
  } catch (e) {
    console.warn("[agent] cookbook serve list unavailable:", e.message);
  }
  res.json({ models, chatModels: availableHostedModels() });
});
// Chat's menu needs only the keyed hosted models, without the Cookbook lookup.
router.get("/models/chat", (req, res) => res.json({ chatModels: availableHostedModels() }));
router.post("/run", validate({ body: runBodySchema }), runAgent);
router.use("/mcp", mcp);
router.use("/projects", projects);
// Same identity rule as the MCP and project routers: present, non-blank, at most 200 characters.
router.post("/generate-project", requireUser, validate({ body: generateBodySchema }), async (req, res) => {
  const user = { userId: req.headers["x-user-id"] };
  const controller = new AbortController();
  res.once("close", () => controller.abort());
  try {
    await checkAgentLimit("coding", user.userId);
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(120_000)]);
    res.json(await generateProject(req.valid.body, { signal }));
  } catch (error) {
    if (controller.signal.aborted) return;
    if (error.code === "RATE_LIMITED") return res.status(429).json({ message: error.message });
    if (error.status === 422) return res.status(422).json({ message: "Two local proposals failed validation. Refine the request or edit the fields manually." });
    res.status(503).json({ message: "Local generation unavailable. Check Ollama and qwen2.5-coder:3b, or edit the fields manually." });
  }
});

// Token ledger — per-request LLM usage totals. No prompts or contents,
// only counts and timings. Session-gated like /models; same sensitivity class.
router.get("/ledger", (req, res) => res.json(ledgerSummary()));

// File upload (PDF/PPTX/image) — multer diskStorage to config/temp
router.post("/upload", upload.single("file"), async (req, res) => {
  const user = await getUser(req);
  if (!user) return fail(res, "NOT_AUTHENTICATED");
  if (!req.file) return fail(res, "INVALID_INPUT", "file required (PDF, PPTX, or image)",
    { issues: [{ path: "file", message: "A PDF, PPTX, or image is required" }] });
  const storedName = req.file.filename;
  const filePath = path.join(uploadDir, storedName);
  const mime = req.file.mimetype;

  // fileType categorizes the upload for downstream agents. `reference`
  // means "the coding agent should read the extracted text as context"
  // — used for PPTX and PDFs attached in the Build view.
  let fileType = "image";
  if (mime === "application/pdf") fileType = "pdf";
  else if (mime.includes("presentation") || mime === "application/vnd.ms-powerpoint") fileType = "pptx";

  let chunks = 0;
  let extractedText = "";
  let vectorError = "";

  // PDF: extract text, chunk (~1000 chars), store in Vector DB for RAG,
  // AND return the full text so the Build view can pass it as context.
  if (fileType === "pdf") {
    try {
      const text = await extractPdfText(filePath);
      extractedText = text;
      const docs = [];
      for (let i = 0; i < text.length; i += 1000) {
        const chunk = text.slice(i, i + 1000);
        if (chunk.trim()) docs.push({ content: chunk, metadata: { source: storedName } });
      }
      if (docs.length) {
        // Ingest failures are not extraction failures: the text is still usable
        // for this request, so report them separately instead of masking them.
        try {
          await addDocuments(docs, user.userId);
          chunks = docs.length;
        } catch (e) {
          console.warn("[vector] pdf ingest failed:", e.message);
          vectorError = e.message;
        }
      }
    } catch (e) {
      console.warn("pdf extract failed:", e.message);
    }
  }

  // PPTX: extract slide text so the coding agent can reference the deck's
  // content. Not stored in the vector DB — Build view uses it as inline
  // context, not for RAG search. Cap at 20k chars to protect LLM token budgets.
  if (fileType === "pptx") {
    try {
      const text = await extractPptxText(filePath);
      extractedText = text.slice(0, 20000);
    } catch (e) {
      console.warn("pptx extract failed:", e.message);
    }
  }

  res.json({
    fileName: storedName,
    originalName: req.file.originalname,
    fileType,
    chunks,
    // Only returned for pdf/pptx. Frontend passes this back on /agent/run so
    // the coding agent can include it verbatim in the prompt.
    ...(extractedText ? { extractedText } : {}),
    // Only when the vector write failed: the upload itself succeeded and the
    // text is usable now, but it is NOT in the user's searchable library.
    ...(vectorError
      ? { vectorError: `Text was extracted for this request but is NOT in your searchable library: ${vectorError}` }
      : {}),
  });
});

// Vector DB ingest — Hour 9+ RAG
router.post("/vector/ingest", validate({ body: vectorIngestSchema }), async (req, res) => {
  const user = await getUser(req);
  if (!user) return fail(res, "NOT_AUTHENTICATED");
  const { content, documents, metadata } = req.valid.body;
  const docs = documents || (content ? [{ content, metadata }] : []);
  try {
    await addDocuments(docs, user.userId);
  } catch (e) {
    // Fail loudly: no silent fallback stores. User needs a real embed path.
    return res.status(503).json({
      message: "Vector store unavailable",
      code: "VECTOR_UNAVAILABLE",
      retryable: true,
    });
  }
  const info = await listDocs(user.userId);
  res.json({ added: docs.length, total: info.count });
});

router.get("/vector/docs", async (req, res) => {
  const user = await getUser(req);
  if (!user) return fail(res, "NOT_AUTHENTICATED");
  res.json(await listDocs(user.userId));
});

router.post("/vector/search", validate({ body: vectorSearchSchema }), async (req, res) => {
  const user = await getUser(req);
  if (!user) return fail(res, "NOT_AUTHENTICATED");
  const { query, k } = req.valid.body;
  let results;
  try {
    results = await similaritySearch(query, k, user.userId);
  } catch (e) {
    console.warn("[vector] search failed:", e.message);
    return res.status(503).json({
      message: "Vector store unavailable",
      code: "VECTOR_UNAVAILABLE",
      retryable: true,
    });
  }
  res.json({ query, results });
});

export default router;
