---
title: "Nexus AI: A Microservice-Based Multi-Agent Platform with Hardware-Aware Local Inference and Cross-Provider Orchestration"
author: "Ganjarapalli Balaji, Medisetti Mohith Sai, K Mohan Satya Sai Kumar, Yadla Pradeep, Sri Ram Ganesh"
roll: "99230040929"
programme: "B.Tech CSE (AI & ML), Section S11"
institution: "Kalasalingam Academy of Research and Education"
guide: "[Faculty Guide Name]"
version: "1.1"
date: "2026-10-31"
status: "Draft — implementation report"
tags:
  - multi-agent
  - rag
  - microservices
  - local-inference
  - llm-orchestration
  - research-paper
---

# Nexus AI: A Microservice-Based Multi-Agent Platform with Hardware-Aware Local Inference and Cross-Provider Orchestration

**Ganjarapalli Balaji, Medisetti Mohith Sai, K Mohan Satya Sai Kumar, Yadla Pradeep, Sri Ram Ganesh** | Department of Computer Science and Engineering | Kalasalingam Academy of Research and Education | Corresponding author: 99230040929@klu.ac.in
Project guide: [Faculty Guide Name] · Institution: Kalasalingam Academy of Research and Education
Repository: `mohan-coder444/Agentic-OS` · Working title: Nexus AI / agentOS

---

## Abstract

Large language model applications are typically built as a single service calling a single provider. This works for chat, but fails for four practical requirements: **task specialisation**, **cost control**, **graceful degradation when a provider fails**, and **execution on consumer hardware**. Nexus AI is a multi-agent platform built as five independently deployable services behind a single API gateway. A classifier routes each request to one of ten specialised agents (chat, search, coding, document generation, presentation generation, image generation, image analysis, retrieval-augmented question answering, and local inference). A six-provider fallback chain (AWS Bedrock, OpenCode Zen, OpenRouter, Mistral, Groq, local Ollama) absorbs provider failure without user-visible errors. A hardware-aware model recommender profiles the host GPU and ranks candidate models by quantisation-aware VRAM fit, enabling fully local execution on a 6 GB laptop GPU. A per-request token ledger records input, output, cached-input, latency and error counts per agent, provider and model without storing prompt content. A planned extension, specified here with acceptance criteria but not yet integrated, replaces the generative router with a non-autoregressive System-1 decision model (Laya) and the free-text tool path with a grammar-constrained on-device caller (Needle 3), removing one paid call per request and the largest class of output-parsing failures.

This document serves two purposes: it is a **complete technical description and feature plan** for the platform, and it is written in a **research-paper structure** so that the system description, methodology, evaluation protocol, and limitations can be submitted directly as the project report. All quantitative results are marked as *to be measured*; no performance figure in this document is claimed as measured until the evaluation harness in Section 10 has been run.

**Keywords:** multi-agent systems, LLM orchestration, retrieval-augmented generation, model quantisation, hardware-aware inference, microservices, graceful degradation, System-1 routing, grammar-constrained decoding

---

## 1. Introduction

### 1.1 Problem

A single-provider LLM application has four structural weaknesses.

1. **Routing is implicit.** The same model is asked to write code, summarise a PDF, and answer a factual question. Quality on any one task is bounded by the compromise.
2. **Cost is unbounded.** Per-token billing means an unattended or malicious client can generate arbitrary spend. There is no per-user, per-task accounting.
3. **Failure is total.** When a provider rate-limits or runs out of credit, the application stops. Users see a raw error, not a degraded service.
4. **Cloud dependency.** Most tooling assumes a large datacentre GPU. A student or small team with a 6 GB laptop GPU cannot participate.

### 1.2 Contributions

Nexus AI addresses these with five implemented contributions:

1. **Service-per-capability architecture.** Gateway, Auth, Chat, Agent and Cookbook are separate services, each independently buildable and deployable, sharing only a session contract (JWT) and a message bus (HTTP).
2. **LLM-based intent routing with keyword fallback.** A classification call selects the agent; a deterministic keyword layer covers provider failure.
3. **Six-provider degradation chain.** A single request attempts providers in quality order and returns the first usable result, with per-provider client caching.
4. **Hardware-aware quantisation recommendation.** A fit engine profiles GPU/CPU/RAM and ranks models by parameter count, quantisation format, KV-cache overhead and a 15% VRAM safety margin.
5. **Content-free usage accounting.** A ledger records token counts, latency and errors per agent/provider/model, never prompt text, enabling cost analysis without a privacy liability.

### 1.3 Scope and Non-Goals

**In scope:** web application, five backend services, ten agents, local model management, RAG over uploaded documents, authentication, deployment documentation.

**Out of scope (current version):** fine-tuning, multi-tenant billing, native mobile clients, distributed tracing, horizontal scaling, true graph-based orchestration (see Section 9.4).

**Planned, not implemented:** two edge-model integrations — Laya for non-autoregressive routing and Needle 3 for tool calling, extraction and local embeddings. Both are specified in Section 6 and labelled as planned everywhere they appear.

---

## 2. Related Work

| Area | Representative work | How Nexus AI differs |
|---|---|---|
| Multi-agent orchestration | LangGraph, AutoGen, CrewAI | Those assume in-process graph execution. Nexus AI uses network boundaries between agents and a gateway, at the cost of true graph state (Section 9.4). |
| Local inference | llama.cpp, Ollama, LM Studio | Those expose a model server. Nexus AI adds hardware profiling, fit ranking and one-click registration of downloaded weights into the chat path. |
| Model selection | Hugging Face Hub filters | Hub filters by size. The fit engine models KV-cache overhead and quantisation trade-offs against the actual device. |
| RAG platforms | LlamaIndex, Chroma, Pinecone | Used as components here, not replaced. The contribution is the ingestion path from uploaded PDF to agent context. |
| Cost observability | LangSmith, Helicone | Those are proxy or trace services. Nexus AI meters inside the request path and stores no content. |
| System-1 decision models | Laya, Jev | Neither is used in the current build. Nexus AI's contribution is the placement of such a model as a confidence-gated front end to a generative router, with escalation on low confidence (Section 6.2). |
| Tiny on-device models | Needle 3, Whistle | The current build does not use them. Nexus AI integrates a grammar-constrained tool caller and a sub-30 MB embedder behind flags so the same request path degrades from cloud generation to local tool use without an architectural change (Section 6.3). |

---

## 3. System Architecture

### 3.1 Topology

```mermaid
graph TB
    UI["React + Vite Frontend<br/>Firebase Google login"] --> GW["API Gateway :8000<br/>CORS allowlist, proxy"]

    GW --> AUTH["Auth :8001<br/>Firebase verify, JWT session"]
    GW --> CHAT["Chat :8002<br/>conversations, builds"]
    GW --> AGENT["Agent :8003<br/>router + 10 agents"]
    GW --> CB["Cookbook :8004<br/>GPU fit + model downloads"]

    AUTH --> MONGO[("MongoDB Atlas")]
    AUTH --> REDIS[("Redis 7")]
    CHAT --> MONGO
    CHAT --> REDIS
    AGENT --> REDIS
    AGENT --> CHROMA[("ChromaDB :8100")]
    AGENT --> PROV["Providers<br/>Bedrock · Zen · OpenRouter<br/>Mistral · Groq · Ollama"]
    CB --> HF["Hugging Face Hub"]
    CB --> OLLAMA["Host Ollama :11434"]
```

### 3.2 Service Responsibilities

| Service | Port | Responsibility | Key files |
|---|---|---|---|
| Gateway | 8000 | Single entry point, CORS allowlist, path-prefix proxying, `expect` header normalisation | `gateway/index.js` |
| Auth | 8001 | Firebase ID-token verification, user upsert, JWT session cookie, logout | `services/auth/` |
| Chat | 8002 | Conversations, messages, build sessions (saved generated sites) | `services/chat/` |
| Agent | 8003 | Intent routing, ten agents, provider chain, RAG, uploads, ledger | `services/agent/` |
| Cookbook | 8004 | Hardware profiling, model fit ranking, HF download jobs, Ollama registration | `services/cookbook/` |

### 3.3 Request Lifecycle

1. Browser calls the gateway with `withCredentials`, carrying the `sessionId` cookie.
2. Gateway applies the CORS allowlist and proxies `/agent/*` to the agent service.
3. Agent verifies the session, applies the per-user, per-agent rate limit, appends the user message to chat history, and retrieves the last 20 turns.
4. Router selects an agent. The agent assembles its prompt, calls a provider through the ledger wrapper, and returns `{ aiResponse, artifacts, modelUsed }`.
5. The agent persists the assistant message and, for coding requests without a conversation, saves a build session.
6. The ledger records token counts and latency for that call.

### 3.4 Data Model

| Store | Collection/Domain | Shape |
|---|---|---|
| MongoDB | `users` | `firebaseUID` (unique), `email`, `name`, `avatar` |
| MongoDB | `conversations` | `userId`, `title`, timestamps |
| MongoDB | `messages` | `conversationId`, `role`, `content`, `artifacts[]` |
| MongoDB | `buildsessions` | `userId`, `title`, `prompt`, `modelUsed`, `files[]` |
| Redis | `conversation:<id>` | Last 20 turns, 24 h TTL |
| Redis | `ratelimit:<agent>:<user>` | 60 s sliding counters |
| ChromaDB | `cortex_docs` | Chunk text, embeddings, source metadata |

---

## 4. Agent Layer

### 4.1 Agent Inventory

| Agent | Function | Provider path | Output |
|---|---|---|---|
| Chat | General conversation with 20-turn history | Groq | Text |
| Search | Web retrieval then summarise | Tavily / DuckDuckGo, then chat | Text |
| Coding | Full single-page site generation with design constraints | Bedrock → Zen → OpenRouter → Mistral → Groq → local | `index.html`, `style.css`, `script.js` |
| PDF | Document generation | LLM then S3 | Download URL |
| PPT | Deck generation | LLM then `pptxgenjs` | `.pptx` |
| Image | Image generation | Provider API then S3 | Image URL |
| Image analyzer | Vision description | Mistral vision | Text |
| PDF-RAG | Answer grounded in ingested chunks | Chroma retrieval then chat | Text with sources |
| Local | Inference on a Cookbook-registered model | Host Ollama | Text |
| Router | Classifies prompt into the above | Groq, keyword fallback | Route label |

### 4.2 Routing

The router makes one classification call with `temperature: 0` and a 10-token cap. On failure or an unrecognised label it falls back to keyword matching. When the frontend explicitly selects an agent, classification is skipped entirely — a deliberate cost optimisation, since a user-pinned agent needs no inference to determine. A non-generative alternative that removes the paid call entirely, with a calibrated confidence gate and a defined escalation path, is specified in Section 6.2.

### 4.3 Provider Degradation

The coding agent is the clearest example of the chain. Each provider is attempted in descending quality order; failure at any hop logs a warning and continues. Explicit model selection is attempted first and *also* falls through to the automatic chain, on the premise that a user who asked for a website wants a website more than they want a specific vendor.

```text
explicit model → Bedrock → OpenCode Zen → OpenRouter DeepSeek → Mistral → Groq → error
```

Client objects are cached per model ID so switching models does not rebuild SDK clients on every request.

### 4.4 Prompt Construction

The coding agent's system prompt is the main quality lever. It enforces: strict JSON file output (with a fenced-HTML override for smaller models that cannot reliably emit JSON), a named aesthetic direction, real copy rather than placeholder text, full page structure, Google Fonts pairing, a CSS custom-property palette, at least three motion behaviours, responsive behaviour to 375 px, and accessibility requirements including `prefers-reduced-motion`.

Attached documents are injected as a delimited reference block with an explicit instruction not to invent facts. This is a prompt-level mitigation for hallucination; it is not a security boundary (Section 8.4).

---

## 5. Hardware-Aware Local Inference

### 5.1 Motivation

The target device is a laptop with an RTX 4050 and 6 GB VRAM. Most models are unusable at full precision. The practical question is not "which model is best" but "which model fits, and at what quality cost".

### 5.2 Fit Engine

The recommender computes an estimate per candidate:

```text
params_billions × bits_per_weight / 8            → weight VRAM
context_len × layers × 2 × bytes_per_kv_element  → KV cache VRAM
(weights + kv) ≤ 0.85 × gpu_vram                 → fit decision
rank by quality_score / estimated_latency        → ordering
```

A 15% headroom margin absorbs driver overhead and fragmentation. Models are catalogued with parameter count, architecture, context length and available quantisation formats (GGUF, GPTQ, AWQ, EXL2).

### 5.3 Catalog and Profiles

`hwfit/data/hf_models.json` contains a static catalogue of over one hundred models. `hwfit/hardware.py` probes NVIDIA GPUs (via `nvidia-smi`) and falls back to CPU-only profiling, reporting GPU name, VRAM, core counts and available RAM. `hwfit/profiles.py` exposes named device profiles so a recommendation can be reproduced on a different machine.

### 5.4 Lifecycle

`detect hardware → rank models → download GGUF → register with Ollama → serve → select in chat`

Each stage is a separate endpoint, so the model manager is usable independently of the chat path. This lifecycle is the feature most directly aimed at the project's stated novelty: local-first execution with explicit hardware justification rather than a hardcoded default.

---

## 6. Planned Model Integrations: Laya and Needle 3

### 6.1 Motivation

Three limits remain in the current build, and all three come from using a general-purpose autoregressive model for work that does not require generation.

1. **Routing costs a generation call.** `router.js` spends one paid classification request per auto-routed prompt to emit a ten-token label, and that label carries no confidence.
2. **Tool selection is free text.** The coding agent recovers its files by slicing braces out of model output and calling `JSON.parse` at four sites. A malformed brace is an exception, not a recoverable state, and a hallucinated tool name is indistinguishable from a real one until execution fails.
3. **Embeddings require either a cloud key or a multi-gigabyte local runtime.** Mistral when online, `nomic-embed-text` through Ollama when local. Neither is available on an air-gapped 6 GB device without a separate stack.

Two 2026 Apache-2.0 open-weight models address exactly these gaps. Neither is implemented in the current build. This section is the integration specification, written so it can be executed as Phases 3 and 4 of Section 11 and measured under RQ1 and RQ5 of Section 10.

### 6.2 Laya: non-autoregressive System-1 routing

**What it is.** Laya (Convai Innovations) is a non-autoregressive decision model. A ModernBERT-large backbone (421M parameters, 512-token context) covers English; an mmBERT-base variant (322M, 1024 tokens, up to 8192 with `max_len=8192`) covers more than one hundred languages. It accepts a state and a set of typed questions and returns typed answers with calibrated probabilities in a single forward pass (vendor-measured 32.8 ms on a T4). It generates no text, so there is nothing to parse and nothing to hallucinate. Questions take one of three forms: `choice` over a closed label set, `score` for an ordinal scale, and `noul` for the probability of yes. Training uses RLCD, a reinforcement-learning objective over strictly proper scoring rules, so reporting an honest probability is the only way to maximise reward. A `Router` detects script in under 0.5 ms and dispatches to the appropriate checkpoint.

**Integration design.** A `route` step is inserted ahead of the existing LLM router:

```text
state  = last user turn plus a short attachment summary
questions = {
  agent:    choice over the ten agent labels,
  task:     two-option choice, "does this need a new artefact?",
  complex:  score [simple, moderate, multi-step]
}
if confidence >= TAU: dispatch directly
else: escalate to the existing LLM router
```

Laya runs either as a sidecar (`laya-serve` exposes a Jev-compatible `POST /v1/systemone`) or in-process via `pip install laya`. The agent service probes `LAYA_URL` at boot and falls back to the current classifier when the sidecar is absent, so the integration is additive rather than a migration.

**Why it is an upgrade.**

| Property | Current router | With Laya |
|---|---|---|
| Paid calls per route | 1 LLM generation | 0 |
| Latency | provider-dependent | ~33 ms on GPU, CPU fallback |
| Offline capability | none | full |
| Confidence signal | none | calibrated probability |
| Non-English input (Hinglish, Telugu) | keyword miss | script detection then routed checkpoint |
| Determinism | sampling-dependent | single forward pass |

**Documented limits and their consequences here.** The model card is unusually candid, and three limits change the design rather than merely qualify it.

- The base checkpoints are near chance on typed-decision zero-shot evaluation (0.362 against a 0.461 majority-class baseline). A ten-label routing task is simpler than those benchmarks, but the acceptance test must be a measured confusion matrix. Fine-tuning on the project's own route labels is the required fallback.
- `choice` accuracy collapses at high cardinality (77 labels scored 0.425) because options share a fixed token budget. Ten labels sit well inside the safe range; the agent list must not grow past roughly twenty without a hierarchical two-stage split.
- The `noul` primitive can follow its own `false:` / `true:` labels instead of the state (documented issue #156). The design therefore uses a two-option `choice` with neutral keys for the `task` question, and treats `complex` as advisory only.
- The checkpoint ships over-confident (mean ECE 0.466 before temperature fitting). One temperature refit per question type is required before `TAU` means anything, which is itself a small, reportable experiment.

**Acceptance criteria.** Route accuracy at least equal to the keyword baseline on 200 labelled prompts; p95 routing latency under 100 ms; zero provider calls for routing; escalation rate below 15% at the tuned `TAU`; no regression in end-task quality on the coding set.

### 6.3 Needle 3: on-device tool calling, extraction and embeddings

**What it is.** Needle 3 (Cactus Compute) is a 121M-parameter Laddered Simple Attention Network shipped as a single 8–29 MB `.cact` file at 2.125 bits per weight. A byte-level grammar compiled from the caller's schemas constrains decoding, so every response parses by construction. It performs three jobs on-device: tool calling (given declared functions it returns ordered calls with every argument filled, and an empty list when no tool applies), structured extraction (declare a shape, receive typed fields), and embedding through the same weights. Each turn returns one JSON object containing `function_calls`, `reasoning` and a calibrated `confidence`. Every depth from 2 to 20 layers is independently deployable, and LoRA fine-tuning followed by `needle build --layers N` produces a task-specific subnetwork that the vendor reports at 29M parameters. Engines ship per platform, including WebAssembly, a C API, and `--serve`.

**Integration design.** Three insertions, each behind an independent feature flag:

1. **Tool-call gate.** Declare the platform's tools (`search`, `ingest_document`, `generate_site`, `generate_deck`, `analyze_image`). Needle returns the call list; an empty list is an explicit refusal that routes to the chat agent instead of guessing. Tool selection becomes a typed contract rather than prose.
2. **Structured extraction.** Declare record schemas for invoices, resumes and forms, then decode extracted document text into typed fields. This replaces the brace-slicing `JSON.parse` path with grammar-constrained output, which is the single largest silent-failure class in the current agent service.
3. **Local embeddings.** `needle_embed` supplies an 8–29 MB embedder for the air-gapped profile. Because embedding spaces must never mix inside one collection, this requires a separate Chroma collection and a full re-index — the same constraint already enforced by pinning the embedding provider in Section 7.2.

**Why it is an upgrade.**

| Failure class today | Current mechanism | With Needle 3 |
|---|---|---|
| `JSON.parse` exception on model output | brace slicing, four sites | grammar-constrained decode |
| Hallucinated tool call | free-text intent | empty list means refuse |
| Confident wrong extraction | no confidence signal | calibrated confidence head |
| 2–8 GB local footprint for embeddings | Ollama plus a full embedder | 8–29 MB |
| No browser-local path | server round trip | same weights via WASM |

**Documented limits.** It is a tool-calling and extraction model, not a chat model, and must never become the generation path. Tool schemas share context with the system prompt, so descriptions must stay short and catalogue size is bounded by retrieval (the card advises keeping five or fewer tools in the per-turn prefix). Long documents must be chunked before extraction; there is no published validation beyond roughly one page. Domain accuracy comes from fine-tuning, not prompting.

**Acceptance criteria.** A 100% parse rate over 500 generated calls; at least 90% tool-selection accuracy on 100 labelled prompts; extraction field micro-F1 of at least 0.85 on 50 invoices; zero `JSON.parse` exceptions in a 500-request soak; refusal precision of at least 0.9 on 50 out-of-scope prompts.

### 6.4 Combined upgrade path

| Step | Change | Replaces | Primary metric |
|---|---|---|---|
| 1 | Laya route service with confidence gate | Groq classification call | cost per route, p95 latency |
| 2 | Escalation policy on `confidence < TAU` | implicit always-LLM routing | escalation rate, route accuracy |
| 3 | Needle tool-call gate | free-text tool intent | parse failure rate, refusal precision |
| 4 | Needle extraction schemas | brace-slicing `JSON.parse` | extraction micro-F1 |
| 5 | Needle embeddings for the offline profile | Mistral / nomic via Ollama | offline capability, index size |

Each step is revertible through its flag and measurable with the ledger that already exists, which means the upgrade path doubles as an ablation study: with the flag off the system is exactly the current build, and with it on the delta is attributable.

### 6.5 Validity note

Both models are recent, and every performance figure quoted in this section is vendor-reported in the respective model cards, not independently reproduced. Section 10 requires local measurement on the target device before any of these numbers appear in results. The architectural claims — non-autoregressive inference, grammar-constrained decoding, sub-30 MB weights — are inspectable properties of the released artefacts and can be verified directly without trusting a benchmark table.

## 7. Memory and Retrieval

### 7.1 Conversation Memory

Working memory is the last 20 turns of a conversation, stored in Redis with a 24-hour TTL and hydrated from MongoDB on cache miss. The cap is a deliberate context-window budget, not a storage limit.

### 7.2 Retrieval-Augmented Generation

Uploads follow this path:

1. Multer writes the file to a scratch directory with a 10 MB cap and a MIME allowlist (PDF, PPTX, images).
2. PDF text is extracted and chunked at approximately 1000 characters.
3. Chunks are embedded by Mistral (`mistral-embed`) or, if unavailable, local Ollama (`nomic-embed-text`).
4. Vectors are written to Chroma with source metadata.
5. At query time the top-k chunks are retrieved and injected into the agent prompt.

The embedding provider is pinned once per process. This is deliberate: mixing embedding spaces inside one collection silently corrupts retrieval while still returning plausible-looking results. The implementation therefore refuses a hash-based fallback and raises a loud error instead.

### 7.3 Known Limitation

The collection is currently **global**, not per-user (Section 8.3). This is the highest-priority correctness defect in the memory layer.

---

## 8. Security Model

### 8.1 Authentication

Google sign-in via Firebase returns an ID token. The auth service verifies it with the Firebase Admin SDK, upserts the user, and issues a seven-day JWT in an `httpOnly` cookie. Cookie attributes are centralised so that set and clear always match — the standard cause of "logout doesn't work" is a mismatched `sameSite` or `secure` flag between the two calls.

Two cookie modes are supported: `lax` for localhost development and `none; Secure` for a deployed cross-site frontend. The gateway's CORS handler echoes an explicit allowlist rather than a wildcard, because `credentials: true` forbids wildcards.

### 8.2 Authorisation

Every service resolves the caller from the JWT and scopes database queries by `userId`. Service-to-service calls carry `x-user-id` internally so the agent service can persist messages on the user's behalf.

### 8.3 Identified Weaknesses (Current Build)

These are documented rather than hidden, because the evaluation section treats remediation as part of the work.

| ID | Weakness | Consequence | Planned mitigation |
|---|---|---|---|
| S1 | `x-user-id` accepted from any caller | Full account impersonation | Strip on gateway ingress; inject only after session verification |
| S2 | All service ports published to host | Gateway auth and CORS bypassed | `expose` internally; bind Redis to loopback with a password |
| S3 | Cookbook has no authentication | Anonymous model download/delete, host disk exhaustion | Session gate, disk quota, read-only model mount |
| S4 | RAG collection is global | Cross-user document leakage | Per-user collection or metadata filter |
| S5 | JWT cannot be revoked before expiry | Stolen cookie valid for seven days | Session version or Redis denylist |
| S6 | No schema validation on inputs | Malformed payloads reach providers | Schema validation at every route |

### 8.4 Threat Model Notes

Uploaded documents are untrusted input. Their text is currently injected into the system prompt inside a delimiter block. This reduces accidental hallucination but does not prevent prompt injection: a crafted document can still attempt to override instructions. A production design requires the model to treat the reference block as data, with a post-generation check that output does not contain instruction-like artefacts.

---

## 9. Implementation Status

An honest split between what runs today and what is planned. This section exists because the most common failure mode in a project report is describing intended behaviour as implemented behaviour.

### 9.1 Working

- Google authentication end-to-end, including cross-site cookies on a deployed frontend
- Conversation CRUD, message persistence, 20-turn Redis memory, per-user rate limits
- Ten agents wired through the router, with explicit agent override from the UI
- Six-provider degradation chain for the coding agent
- PDF and PPTX text extraction; PDF chunking and ingestion into Chroma
- Hardware profiling and fit ranking with a 100+ model catalogue
- HF download jobs, Ollama registration, model serve/stop, GPU telemetry
- Token ledger with cached-token separation
- Docker Compose stack for seven containers; CI building five images

### 9.2 Partially Working

| Area | State |
|---|---|
| Search agent | Tavily when a key is present, DuckDuckGo scrape otherwise; no ranking or source-quality check |
| Image pipeline | Provider call and upload path exist; S3 silently mocks when keys are absent |
| Model switching | Bedrock and OpenRouter honoured; OpenCode Zen requires billing and currently falls through |
| Local agent | Functional, but only when a model has been registered through Cookbook |

### 9.3 Deliberate Stubs

- Chat falls back to echoing the prompt when Groq is unreachable.
- Chat's non-agent endpoint still creates an "Echo: ... (wire LangChain here)" assistant message.
- `/agents` returns a stale six-agent list and labels the router a keyword stub.

### 9.4 Architectural Debt

`graph.js` describes itself as a stub without a LangGraph dependency, and `workflow` is `null`. The system is currently a **dispatcher**, not a graph: there are no typed state transitions, no cycles, no critic node, and no checkpointing. Calling it LangGraph in documentation is inaccurate and should be corrected or resolved before submission. Resolving it is the single largest planned engineering change (Section 11, Phase 4).

---

## 10. Evaluation Plan

No numbers are reported here yet. This section defines what will be measured and how, so results can be dropped in without rewriting the paper.

### 10.1 Research Questions

- **RQ1** — Does agent routing improve task quality over a single general-purpose assistant?
- **RQ2** — Does the provider chain reduce user-visible failure rate under provider throttling?
- **RQ3** — How much quality is lost when moving from cloud to a 6 GB local model, and at what latency and cost?
- **RQ4** — Does hardware-aware ranking select a configuration that fits, and how often does a naive choice fail?
- **RQ5** — Can a non-generative System-1 router match LLM routing accuracy at lower cost and latency, and does a confidence gate make escalation safe?

### 10.2 Metrics

| Dimension | Metric | Instrument |
|---|---|---|
| Routing | Route accuracy on a labelled 200-prompt set | Offline harness |
| Routing cost | Provider calls per route; escalation rate; routing p95 | Laya confidence head, ledger |
| Tool use | Parse-failure rate; refusal precision; extraction micro-F1 | Needle 3 harness |
| Quality | Task pass rate (coding), rubric score 1–5 (documents) | Human or LLM judge |
| Reliability | Successful-response rate per provider outage scenario | Fault injection |
| Cost | Input, output and cached tokens per task; USD per task | Ledger |
| Latency | p50 / p95 time to first token and total | Ledger timestamps |
| Local fit | Predicted vs actual VRAM; OOM rate | `nvidia-smi` sampling |
| Retrieval | Recall@k, citation precision | Labelled document set |

### 10.3 Protocol

1. **Routing study.** 200 prompts across all ten agent categories, labelled by two annotators. Report confusion matrix and accuracy, with and without the LLM classifier (ablation isolates the keyword fallback).
2. **Provider ablation.** Disable each provider in turn and measure completion rate, latency and cost delta. This directly tests RQ2.
3. **Local vs cloud.** The same twenty coding prompts executed on Claude Sonnet 4, DeepSeek, Groq and a Qwen2.5-Coder 7B GGUF at Q4_K_M. Report quality, latency and cost per output.
4. **Fit validation.** For five models spanning 2–8 GB predicted requirement, measure actual peak VRAM and record whether the prediction crossed the 15% margin.
5. **RAG evaluation.** Twenty PDFs with hand-authored question/answer pairs; report Recall@3 and citation precision.
6. **Edge-router ablation (RQ5).** The same 200 routing prompts sent through three configurations: the LLM router alone, Laya alone, and Laya with a confidence gate at three values of `TAU`. Report accuracy, provider calls per route, p95 latency and escalation rate. The keyword baseline anchors the floor.

### 10.4 Results Tables (to be completed)

| Metric | Baseline (single provider) | Nexus AI | Delta |
|---|---|---|---|
| Route accuracy | — | — | — |
| Coding task pass rate | — | — | — |
| Success rate under provider failure | — | — | — |
| Median cost per task (USD) | — | — | — |
| p95 latency (s) | — | — | — |
| RAG Recall@3 | — | — | — |
| Local OOM rate | — | — | — |
| Route escalation rate (%) | — | — | — |
| Tool-call parse failure rate (%) | — | — | — |

### 10.5 Threats to Validity

LLM-judge scores are not independent of the model family under test; human spot-checks on a 20% sample are required. Cost figures depend on provider pricing at measurement time and should be timestamped. A single 6 GB device limits generalisation of the fit results; the profiles module exists to mitigate this, but cross-device validation is future work.

---

## 11. Feature Plan

Phases are ordered by risk reduction, not by demo appeal.

### Phase 0 — Freeze the Claim (1 week)

| Task | Acceptance |
|---|---|
| Commit the untracked Cookbook service | Clean working tree; CI green |
| Correct or remove "LangGraph" claims | README, package description and report agree with code |
| Add root `README.md` | New contributor runs the stack from one document |
| Fix CI env var (`VITE_API_URL` → `VITE_SERVER_URL`) | Deployed build resolves the gateway URL |
| Fix `S3_BUCKET` / `AWS_S3_BUCKET` drift | Real upload confirmed, no silent mock |

### Phase 1 — Security Baseline (2 weeks)

| Task | Acceptance |
|---|---|
| Gateway strips and injects `x-user-id` | Forged header rejected in integration test |
| Internal services unexposed; Redis password | Port scan from host shows only 8000 |
| Cookbook behind session auth; read-only model mount | Anonymous delete returns 401 |
| Per-user RAG namespacing | Cross-user retrieval returns zero results |
| Input schema validation on every route | Fuzz payloads return 400, not 500 |

### Phase 2 — Correctness and Observability (3 weeks)

| Task | Acceptance |
|---|---|
| Replace echo fallbacks with structured errors | Provider failure produces a typed error, not a fake success |
| Persist ledger to Redis or Postgres | Totals survive restart and are correct across replicas |
| Remove seed documents; add ingestion provenance | Empty collection boots empty |
| Pagination and 20-message cap on history endpoints | 500-message conversation renders without timeout |
| Health checks, graceful shutdown, pinned image tags | `docker compose up` reports healthy for all services |
| Structured JSON logging with request IDs | One request traceable across three services |

### Phase 3 — Agent Depth (4 weeks)

| Task | Acceptance |
|---|---|
| Search agent scoring and source deduplication | Top-5 sources cited; duplicates collapsed |
| PDF agent native generation (no HTML shim) | Output opens in Acrobat without repair |
| Vision agent grounded on uploaded images | Captions reference visible objects, not plausible guesses |
| Critic pass on coding output | Generated site validated for broken links and missing CSS selectors |
| Tool-use loop with step budget | Agent cannot exceed N tool calls per request |
| Needle 3 tool-call gate behind a flag | 100% parse rate over 500 calls; empty-list refusal on out-of-scope prompts |
| Needle 3 extraction schemas for invoices and resumes | Field micro-F1 ≥ 0.85 on 50 documents; zero `JSON.parse` exceptions |

### Phase 4 — Real Orchestration (4 weeks)

| Task | Acceptance |
|---|---|
| Typed state graph with explicit nodes and edges | Route decisions visible as a graph, not an `if` tree |
| Checkpoint and resume | Interrupted run resumes from last node |
| Deterministic replay by trace ID | Same input and seed reproduces the same plan |
| Per-node token accounting | Ledger attributes spend to a graph node |
| Laya route service behind a flag with confidence gate | Zero provider calls for routing; escalation below 15% at tuned `TAU` |
| Route accuracy versus keyword and LLM baselines | ≥ baseline on 200 labelled prompts; confusion matrix published |

### Phase 5 — Evaluation and Release (3 weeks)

| Task | Acceptance |
|---|---|
| Routing dataset and harness | RQ1 answered with a confusion matrix |
| Provider ablation suite | RQ2 answered with failure-rate table |
| Local vs cloud benchmark | RQ3 answered with quality/latency/cost table |
| Fit validation on five models | RQ4 answered with predicted-vs-actual table |
| Final report, deck and demo script | Reviewer can reproduce every claim |

### Differentiators to protect

1. Hardware-aware recommendation end-to-end: profile → rank → download → serve → measure.
2. Content-free cost accounting with cached-token separation.
3. Graceful degradation proven by ablation, not asserted.
4. Local-first design validated on consumer hardware rather than assumed.
5. Two-model edge stack — a 421M decision router and a sub-30 MB tool model — running on the same 6 GB device as the generation models.

---

## 12. Limitations

- **Orchestration is a dispatcher, not a graph.** No cycles, no critic node, no checkpointing.
- **Single-node deployment.** No horizontal scaling, no load balancing, no distributed tracing.
- **Global vector collection.** Retrieval is not user-isolated in the current build.
- **In-memory ledger and rate limits** are per-process and reset on restart.
- **Quality is prompt-driven, not evaluated.** The coding prompt encodes strong design opinions but has no automated regression suite.
- **Local model quality is untested at the time of writing.** The fit engine predicts memory, not output quality.
- **One device profile is validated.** Results may not transfer to other GPUs.
- **The two edge models are specified, not integrated.** Every Laya and Needle 3 figure in Section 6 is vendor-reported; none has been reproduced on the target device, and no route, tool-call or extraction metric exists for them yet.

---

## 13. Future Work

1. Replace the dispatcher with a checkpointed state graph and add an automated critic node.
2. Add a retrieval quality layer: hybrid BM25 plus vector search, cross-encoder reranking, and citation verification.
3. Evaluate on a public benchmark (HumanEval-style for coding, a document-generation rubric for decks) rather than self-authored prompts only.
4. Extend hardware profiling to AMD and Apple Silicon, with cross-device fit validation.
5. Introduce a billing service with per-user quotas, replacing in-memory limits.
6. Add a safety layer that screens both inputs and generated artefacts.
7. Benchmark Laya against the LLM router across three languages, including romanised Hindi and Telugu input where the keyword fallback currently fails outright.
8. Fine-tune Needle 3 on the project's own tool schemas, then measure accuracy per subnetwork depth from 2 to 20 layers to find the smallest deployment that passes the acceptance criteria.

---

## 14. Conclusion

Nexus AI demonstrates that a multi-agent platform is feasible on consumer hardware and at student scale, provided the design treats provider failure, cost and memory limits as first-class constraints rather than edge cases. The system runs: authentication, ten agents, six providers, local model lifecycle, document retrieval and usage accounting. Its weaknesses are specific and enumerable — a client-trusted identity header, exposed service ports, a global vector collection, and an orchestration layer that is described more ambitiously than it is built. Naming those weaknesses precisely, with a remediation plan and an evaluation protocol, is the difference between a prototype and a defensible project.

---

## References

1. Yao, S. et al. *ReAct: Synergizing Reasoning and Acting in Language Models.* ICLR 2023.
2. Wu, Q. et al. *AutoGen: Enabling Next-Gen LLM Applications via Multi-Agent Conversation.* 2023. arXiv:2308.08155.
3. Chase, H. *LangGraph: Stateful Multi-Actor Applications.* LangChain, 2024.
4. Lewis, P. et al. *Retrieval-Augmented Generation for Knowledge-Intensive NLP Tasks.* NeurIPS 2020.
5. Dettmers, T. et al. *The Case for 4-bit Precision: k-bit Inference Scaling Laws.* ICML 2023.
6. Frantar, E. et al. *GPTQ: Accurate Post-Training Quantization for Generative Pre-trained Transformers.* ICLR 2023.
7. Lin, J. et al. *AWQ: Activation-aware Weight Quantization for LLM Compression and Acceleration.* MLSys 2024.
8. Gerganov, G. *llama.cpp.* GitHub, 2023–2026.
9. Gao, L. et al. *Precise Zero-Shot Dense Retrieval without Relevance Labels.* 2022. arXiv:2212.10496.
10. Zheng, L. et al. *Judging LLM-as-a-Judge with MT-Bench and Chatbot Arena.* NeurIPS 2023.
11. OWASP Foundation. *OWASP Top 10:2021.*
12. NIST. *Artificial Intelligence Risk Management Framework (AI RMF 1.0).* 2023.
13. Convai Innovations. *Laya: A Multilingual, Non-Autoregressive System-1 Decision Model.* 2026. https://huggingface.co/convaiinnovations/laya
14. Cactus Compute. *Needle: Foundation Tool-Calling Model for Tiny Devices.* 2026. https://huggingface.co/Cactus-Compute/needle3

---

## Appendix A — Repository Layout

```text
1.cortexAI/
├── backend/
│   ├── gateway/                 # :8000 entry point, CORS, proxy
│   ├── services/
│   │   ├── auth/                # :8001 Firebase + JWT
│   │   ├── chat/                # :8002 conversations + builds
│   │   ├── agent/               # :8003 router + 10 agents + RAG
│   │   └── cookbook/            # :8004 FastAPI fit engine + model manager
│   └── shared/
│       ├── redis/               # ioredis + in-memory fallback
│       └── s3/                  # upload helper
├── frontend/                    # React 18 + Vite 5 + Tailwind 3 + Redux
├── .github/workflows/ci.yml     # build matrix for all services
├── docker-compose.yml           # redis, gateway, auth, chat, agent, chroma, cookbook
├── DEPLOY.md                    # Vercel + Cloudflare Tunnel, free tier
└── SETUP.md                     # local run instructions
```

## Appendix B — Agent and Provider Matrix

| Agent | Primary | Fallback | Output type |
|---|---|---|---|
| Chat | Groq `gpt-oss-20b` | — | Text |
| Search | Tavily | DuckDuckGo scrape | Text with sources |
| Coding | Bedrock Claude Sonnet 4 | Zen → OpenRouter → Mistral → Groq → local | HTML/CSS/JS files |
| PDF | LLM | — | Download URL |
| PPT | LLM | — | `.pptx` |
| Image | Provider API | — | Image URL |
| Image analyzer | Mistral vision | — | Text |
| PDF-RAG | Chroma + Chat | — | Grounded text |
| Local | Cookbook-registered Ollama model | First available model | Text |
| Router | Groq classifier | Keyword rules | Route label |

*Planned replacements: `Router` → Laya (421M decision model, zero generation calls); tool selection and document extraction → Needle 3 (grammar-constrained calling, calibrated confidence). See Section 6.*

## Appendix C — Configuration Surface

| Group | Variables |
|---|---|
| Session | `JWT_SECRET`, `REDIS_URL`, `CROSS_SITE_COOKIES`, `FRONTEND_URLS` |
| Providers | `AWS_BEARER_TOKEN_BEDROCK`, `BEDROCK_REGION`, `BEDROCK_MODEL_ID`, `OPENROUTER_API_KEY`, `OPENCODE_ZEN_API_KEY`, `MISTRAL_API_KEY`, `GROQ_API_KEY`, `TAVILY_API_KEY` |
| Local | `LOCAL_LLM_URL`, `LOCAL_LLM_MODEL`, `COOKBOOK_SERVICE_URL`, `OLLAMA_URL`, `OLLAMA_EMBED_MODEL` |
| Storage | `MONGO_URI`, `CHROMA_URL`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_REGION`, `AWS_S3_BUCKET` |
| Limits | `CODING_MAX_TOKENS`, `BEDROCK_MAX_TOKENS`, per-agent limits in `agentLimits.js` |
| Edge models (planned) | `LAYA_URL`, `LAYA_MODE`, `LAYA_CONFIDENCE_TAU`, `NEEDLE_MODEL`, `NEEDLE_LAYERS`, `NEEDLE_TOOL_GATE`, `NEEDLE_EXTRACT`, `NEEDLE_EMBED_URL` |

## Appendix D — API Surface

| Method | Path | Auth | Purpose |
|---|---|---|---|
| POST | `/auth/google` | Public | Exchange Firebase ID token for session |
| GET | `/auth/me` | Cookie | Current user |
| POST | `/auth/logout` | Cookie | Clear session |
| GET/POST/DELETE | `/chat/conversations` | Cookie | Conversation CRUD |
| GET/POST | `/chat/conversations/:id/messages` | Cookie | Message history |
| GET/POST/DELETE | `/chat/builds` | Cookie | Build session CRUD |
| POST | `/agent/run` | Cookie | Execute agent |
| POST | `/agent/upload` | Cookie | PDF/PPTX/image ingest |
| POST | `/agent/vector/ingest` | Cookie | Manual chunk ingest |
| POST | `/agent/vector/search` | Cookie | Similarity search |
| GET | `/agent/models` | Public | Available models |
| GET | `/agent/ledger` | Public | Token and latency totals |
| GET | `/cookbook/models` | Public | Catalogue with fit ranking |
| POST | `/cookbook/download` | Public | Start HF download job |
| POST | `/cookbook/serve` | Public | Register model with Ollama |
| DELETE | `/cookbook/serve/:name` | Public | Unregister model |

*Public endpoints under `/cookbook` are an identified defect; see Section 8.3, item S3.*

---

*Document version 1.1 · Generated 2026-10-31 · Section 6 added: Laya and Needle 3 integration plan. Update Section 10 tables once the evaluation harness is run.*
