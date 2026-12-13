---
type: research
project: Nexus AI
created: 2026-12-10
status: reference
tool: Rust Anything 5.3.0
commit: 7ff6b2a
tags: [agentic-tools, nexus-ai, rust-migration]
---

# Rust migration analysis

What Rust Anything found when it scanned the codebase on December 10, 2026 (branch
`phase2/isolated-build` at `7ff6b2a`, same code as RC3). Part of [[Nexus Ai]]; used by
[[2026-12-11 - Rust Migration Design]].

## JavaScript and TypeScript (backend, desktop, frontend)

- 92 source files in 56 units.
- 43 marked **ready**, but 25 of those have no export that can be bridged to Rust as-is.
- 7 **caution**, 1 **blocked** (`frontend/scripts/`, dynamic code), 5 **keep** (React UI).

Its top picks were Docker control, shared HTTP helpers, and the desktop static server. A source
check found that most of those mostly start processes, make HTTP calls, or depend on framework
objects, so the ranking overstates how much moves across directly.

### Libraries and their Rust matches

| Fit | Libraries |
|---|---|
| Good | dotenv, axios, jsonwebtoken, cors, ioredis, sharp |
| Partial | express → axum, mongoose → mongodb, zod → serde + garde, multer, playwright |
| Unknown | Electron, Firebase, Firebase Admin, ChromaDB, AWS S3, LangChain, Groq, Mistral, pdf-lib, pdf-parse, pptxgenjs, jszip, cookie-parser, morgan, express-http-proxy, Redux |

Unknown means there is no direct Rust match: each one is a separate decision during the
migration.

## Python (Cookbook)

- 6 source files in 2 units.
- `hwfit/` (hardware fit scoring): **caution**. Risks: regex syntax, string offsets, dynamic
  typing, division and integer rules.
- `app.py` (FastAPI service): **blocked**. FastAPI has no Rust equivalent, so the HTTP layer is a
  hand rewrite checked against recorded requests.

## Recommended first port

`hwfit.fit.analyze_model` and its pure helpers, through PyO3. It takes model and hardware data
directly, with no network or disk access, so the port can be checked exactly against Python.

Checked before recommending it:
- The Cookbook ranking loaded the 911-model catalog and gave the same ordered results on repeated
  runs for four synthetic hardware profiles.
- Existing Node tests: 25 passed, 0 failed, 1 Docker test skipped.

## Raw reports

- `C:\Users\mohan\AppData\Local\Temp\opencode\nexus-rust-analysis\nexus-analysis.json`
- `C:\Users\mohan\AppData\Local\Temp\opencode\nexus-rust-analysis\cookbook-analysis.json`
