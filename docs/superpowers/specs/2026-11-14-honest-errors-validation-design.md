# Honest errors and route input validation — design

Sub-project 2 of the Nexus AI hardening work. Sub-project 1 (access control and
private data) is merged to `main` at `9695bd2`.

## 1. Goal

When no model can answer, the user sees a real error, not an answer that only
looks real. Every Node route rejects malformed input with a 400 before it
touches a database or a model provider. This closes finding S6 and removes the
stub replies the paper criticises in its degradation section.

Success means:

- No code path returns an echoed or fixed stub text as `aiResponse` with HTTP 200.
- A failed turn saves no assistant message, adds nothing to model memory, and
  saves no build session.
- Every route in the chat, agent and auth services validates its input; bad
  input gets a 400 with one consistent JSON shape.
- Unit tests and a live check script prove both, and the paper can mark S6
  verified.

## 2. Findings this design answers

Fake answers:

- `agents/chat.agent.js:22,27` — Groq failure or empty reply returns
  `[chat] Echo: <prompt>` with HTTP 200.
- `chat/controllers/chatController.js:76-81` — a direct
  `POST /chat/conversations/:id/messages` saves `Echo: … (wire LangChain here)`
  as an assistant message. The frontend never calls this; a signed-in browser can.
- Agents that return failure text as a normal answer: coding (`:31` stub for
  non-code intents, `:330` "All providers unavailable"), ppt (`:60` stub,
  `:70` raw JSON when storage fails), pdf (`:55` silently drops the PDF),
  pdf-rag (`:17,26,29`), image (`:42`), image-analyzer (`:10,12,15,32,35`),
  local (`:88`), search (`:61,66` — the second echoes the prompt plus raw context).
- `controllers/agentController.js:77-89` saves whatever `aiResponse` holds as an
  assistant message and writes it to Redis memory, so failure text becomes the
  next turn's model context.
- `controllers/agentController.js:93` sends `err.message` to the browser on a 500.
- The frontend hides empty answers: `Chat.jsx:264` shows "No response",
  `BuildView.jsx:238` shows "Try being more specific…", and `Chat.jsx:279-290`
  renders a failed request as an assistant bubble.

Missing validation (S6):

- No Node service uses a validation library; all accept JSON bodies up to 50 MB.
- `runAgent` checks only that `prompt` exists; a non-string `agent` crashes into a 500.
- A malformed conversation or build id reaches Mongoose and returns a 500.
- `/agent/vector/search` accepts any `k` and has no error handling (a store
  failure is an unhandled 500).
- **Path traversal, confirmed by reading the code:**
  `agents/image-analyzer.agent.js:11` builds `path.join(uploadDir, fileName)`
  from the request body with no check, then reads the file and sends it
  base64-encoded to Mistral. A `fileName` of `../../…` reads any file the agent
  process can open. Not yet reproduced live; the plan's first test proves it.

Evidence from the code graph (codebase-memory, project `nexus-ai`):
`chatAgent` is called only by `graph.invoke` and, through it, `runAgent`; every
agent is reached through `graph.invoke`. One `catch` in the controller
therefore covers every agent path, including the search→chat chain.

## 3. Error contract

### 3.1 AgentError

New file `backend/services/agent/utils/agentError.js` exports
`class AgentError extends Error { constructor(code, message) }`. An agent either
returns real content or throws an `AgentError`. Agents no longer return failure
text.

| Code | HTTP | `retryable` | When |
|---|---|---|---|
| `NOT_AUTHENTICATED` | 401 | false | no valid authentication; sign in again |
| `NOT_FOUND` | 404 | false | conversation or build does not exist for this user |
| `SERVICE_UNAVAILABLE` | 503 | true | session store unavailable before the request reaches the agent |
| `MODEL_UNAVAILABLE` | 503 | true | every provider failed, was rate-limited, or returned an empty reply |
| `LOCAL_MODEL_NOT_RUNNING` | 503 | false | the local agent cannot get a reply; the message keeps the "open Cookbook, download a model, press Run" instructions |
| `FILE_NOT_FOUND` | 404 | false | the uploaded file is gone from disk; the message asks the user to upload it again |
| `VECTOR_UNAVAILABLE` | 503 | true | the vector store or embedding provider fails on `/vector/search` or `/vector/ingest` |
| `INVALID_INPUT` | 400 | false | validation failed (Section 4) |
| `PAYLOAD_TOO_LARGE` | 413 | false | body or upload over the limit (Section 4.4) |
| `FORBIDDEN` | 403 | false | a browser posts directly to the agent-only chat route (3.4) |
| `RATE_LIMITED` | 429 | true | existing limiter; body keeps `resetIn`, `agent`, `limit` and gains `code` and `retryable` |
| `INTERNAL` | 500 | false | anything unexpected; logged on the server, generic message to the client |

Every error body is `{ message, code, retryable }`, plus `issues` for
`INVALID_INPUT` and the existing fields for `RATE_LIMITED`. `INTERNAL` never
contains the original error text.

### 3.2 Controller

`runAgent` keeps its current order but changes its failure path:

1. Validate the body (Section 4). On failure, 400 and nothing is saved.
2. Unless `retry` is true, save the user message to the chat service and to
   Redis memory (unchanged behaviour).
3. Call `graph.invoke`.
4. On success: unchanged — save the build session (Build view), save the
   assistant message, add it to memory, return 200.
5. On an `AgentError`: return its status and body. Save no assistant message,
   add nothing to memory, save no build session.
6. On any other error: log it and return 500 `INTERNAL`.

`retry: true` means the user message is already stored, so step 2 is skipped.
The chat agent already avoids sending the prompt twice when the last history
entry equals it.

### 3.3 Per-agent changes

- chat: both echo lines and the empty-reply fallback throw `MODEL_UNAVAILABLE`.
- search: both fallbacks (`:61` empty reply, `:66` prompt plus context) throw
  `MODEL_UNAVAILABLE`.
- coding: the non-code-intent stub (`:31`), an empty explanation (`:28`) and
  "All providers unavailable" (`:330`) throw `MODEL_UNAVAILABLE`.
- ppt: the all-providers stub (`:60`) throws `MODEL_UNAVAILABLE`. When the
  outline was generated but the file could not be stored (`:70`), the reply
  stays 200 with the outline and a plain line: "No .pptx file was created:
  <reason>". The raw JSON dump goes.
- pdf: when the text was generated but the PDF could not be built or stored
  (`:55`), the reply stays 200 with the text and "No PDF file was created:
  <reason>". If the text generation itself fails, `MODEL_UNAVAILABLE`.
- pdf-rag: "No LLM available", an empty answer and a provider error throw
  `MODEL_UNAVAILABLE`.
- image: a generation failure (`:42`) throws `MODEL_UNAVAILABLE`.
- image-analyzer: a missing `fileName` is a 400 from validation (4.2); a file
  missing from disk throws `FILE_NOT_FOUND`; no model or an empty description
  throws `MODEL_UNAVAILABLE`. The resolved path must stay inside the upload
  folder, otherwise `INVALID_INPUT` (second layer behind the schema).
- local: any failure throws `LOCAL_MODEL_NOT_RUNNING`, keeping the cause in the
  message.
- router: its keyword fallback stays. Routing differently is not a fake answer.

### 3.4 The echo route

`POST /chat/conversations/:id/messages` without the `x-from-agent` header
returns 403 `FORBIDDEN` "Messages are sent through /agent/run". The stub-reply
code is deleted. The gateway strips `x-from-agent` from every browser request
(sub-project 1), so only the agent service can reach the write path. The
frontend only GETs this path.

### 3.5 Frontend

- New `frontend/src/agentError.js` exports `describeAgentError(err)` →
  `{ text, retryable, code, resetIn }`. It reads the new body, falls back to the
  HTTP status, and handles network errors with no response.
- Chat: a failed turn shows the user's message plus a distinct error item, never
  styled as an assistant message and never sent to any service. Retryable errors
  show a Retry button that resends the same prompt with `retry: true` and
  removes the error item. The "No response" fallback is removed.
- Build view: the same error panel replaces "Try being more specific…", and a
  PDF upload's `vectorError` (deferred from sub-project 1) is shown as a warning.

## 4. Input validation (S6)

### 4.1 Helper

New file `backend/shared/http/validate.js` exports
`validate({ body, params, query })`, an Express middleware. It calls each
schema's `safeParse` and never imports zod, so `backend/shared` gains no
dependency.

- Failure: 400 `{ message: "Invalid input", code: "INVALID_INPUT", retryable: false, issues: [{ path, message }] }`.
  Issues name the field; they never repeat the submitted value.
- Success: the parsed values go on `req.valid.body`, `req.valid.params`,
  `req.valid.query`; handlers read from there. (Express 5 makes `req.query`
  read-only.)
- Unknown keys are dropped (zod's default object behaviour), so a body carrying
  `userId` or `role` never reaches a handler.

### 4.2 Schemas

Each of chat, agent and auth gets `schemas.js` beside its routes, using
`zod@^4.6.7`.

| Route | Rules |
|---|---|
| `POST /agent/run` | `prompt`: string, 1–20,000 chars. `agent`: optional, case-insensitive, one of `auto chat local search coding pdf ppt image image_gen pdf-rag image-analyzer`. `model`: optional, ≤ 200 chars. `conversationId`: optional, 24 hex chars. `fileName`: optional, see below. `fileType`: optional, one of `pdf pptx ppt image reference`. `extractedText`: optional, ≤ 500,000 chars. `retry`: optional boolean. When `agent` is `image-analyzer`, `fileName` is required. |
| `POST /agent/vector/ingest` | `content`: ≤ 100,000 chars, or `documents`: 1–100 items of `{ content | pageContent, metadata }`; one of the two is required. `metadata`: ≤ 20 keys, values string, number or boolean. |
| `POST /agent/vector/search` | `query`: 1–2,000 chars. `k`: integer 1–20, default 3. A store failure returns 503 `VECTOR_UNAVAILABLE`. |
| `GET/DELETE /chat/...:id` | `id`: 24 hex chars, else 400 before any database call. |
| `POST /chat/conversations` | `title`: optional, ≤ 200 chars. |
| `POST /chat/conversations/:id/messages` | agent-only (3.4). `content`: 1–1,000,000 chars. `artifacts`: same limits as build files. `x-role` header: `user` or `assistant`. |
| `POST /chat/builds` | `prompt`: 1–20,000 chars. `files`: ≤ 50 items of `{ name ≤ 200, content ≤ 1,000,000 }`. `title`, `modelUsed`: optional, ≤ 200 chars. |
| `POST /auth/google` | `idToken`: string, 1–8,192 chars. |

**`fileName` rule:** 1–255 characters, no `/`, no `\`, no control characters,
and not `.` or `..`. Spaces and non-ASCII letters are allowed, because the Build
view sends the file's original name (`BuildView.jsx:191,200`) while Chat sends
the stored name (`Chat.jsx:260`). With no separators the name cannot leave the
upload folder; image-analyzer also checks the resolved path (3.3).

The `fileType` value `reference` is included because a PDF or PPTX attached in
the Build view is read as reference content. The upload route itself emits
`pdf`, `pptx` and `image` (`routes/agent.js:65-70`); the schema accepts the
spec's five values so a caller may name a document's role explicitly.

### 4.3 Body size

- `express.json` limit: 5 MB for chat and agent, 64 KB for auth (from 50 MB).
- `express.urlencoded` gets the same limits where it is registered.
- The body limit is the binding cap on a request's total size; the per-field
  limits in 4.2 bound individual fields only. A build that exceeds 5 MB in total
  is refused 413 even if every file is under 1,000,000 characters. Today's
  builds are 30–50 KB, and the agent's build save is already fire-and-forget,
  so an oversized build still returns its generated code to the user.
- The gateway proxy's own request-body limit is verified in the plan's first
  task (`express-http-proxy` applies a default limit when it parses bodies, and
  the gateway's `px` helper sets none). The live check asserts that an
  oversized body gets a JSON 413 through the gateway; if the proxy answers
  first, the plan aligns its `limit` and error shape with this table.

### 4.4 Error handler

New file `backend/shared/http/errorHandler.js` (no dependencies), registered
last in chat, agent and auth. All three run Express `^5.2.1`, which forwards
rejected async handlers to it.

| Problem | Response |
|---|---|
| Malformed JSON (`entity.parse.failed`) | 400 `INVALID_INPUT` |
| Body over the limit (`entity.too.large`) | 413 `PAYLOAD_TOO_LARGE` |
| Upload over 10 MB (multer `LIMIT_FILE_SIZE`) | 413 `PAYLOAD_TOO_LARGE` |
| Unsupported upload type (multer `fileFilter` rejection) | 400 `INVALID_INPUT` |
| `AgentError` thrown outside `runAgent` | its own status and body |
| Anything else | 500 `INTERNAL`, details logged on the server only |

### 4.5 Cookbook

FastAPI with pydantic already validates downloads and serving. Two handlers
still take any JSON object: `POST /serve/active` (`app.py:899`) and
`POST /serve/{name}/config` (`app.py:976`). Each gets its own pydantic model.
`{name}` and `{job_id}` get a pattern check wherever they reach the filesystem.
Cookbook keeps FastAPI's 422 for bad input, because the frontend already reads
`detail`.

### 4.6 Dependencies

- Add `zod@^4.6.7` to `backend/services/chat`, `agent` and `auth`.
- Remove the unused `jsonwebtoken` from chat and agent (unused since
  sub-project 1, Task 4). Auth keeps it.
- No frontend dependency changes.

## 5. Testing

Unit (`node --test`, no running services):

- `validate.js`: a valid request fills `req.valid`; an invalid one gets the exact
  400 shape; a small fake schema proves the helper needs no zod.
- Schemas: every body the frontend sends today passes (fixtures copied from
  `Chat.jsx`, `BuildView.jsx`, `App.jsx`, including a Build-view `fileName`
  with a space). Rejected: missing prompt, non-string or unknown `agent`,
  malformed id, `fileName` of `../x` or `a/b`, `k=1000`, oversized prompt,
  `image-analyzer` without `fileName`. Unknown keys are dropped.
- image-analyzer: written first as a failing test — a `fileName` that resolves
  outside the upload folder is refused and no file is read.
- Controller: a fake graph throws each code; status and body match the table;
  on every failure no assistant message, memory entry or build session is
  saved; `retry: true` skips saving the user message; `INTERNAL` hides the error
  text.
- Chat agent: Groq failing or returning empty content throws
  `MODEL_UNAVAILABLE` (through a test seam like the vector store's).
- Stub-reply scan: a test reads `backend/services/agent/agents/*.js` and fails
  if any `aiResponse` value contains `Echo`, `stub`, `All providers
  unavailable`, or a bracketed agent tag such as `[chat]`, `[search]`,
  `[pdf-rag]`, `[image-analyzer]`, `[local]`, `[coding]`, `[ppt]`.
- Chat service: posting a message without `x-from-agent` → 403; malformed JSON
  and an oversized body get JSON errors.
- Error handler: each row of 4.4.
- Frontend: `describeAgentError` for each code, a 429 with `resetIn`, and a
  network error.
- Cookbook: the existing test file gains 422 checks for the two new models.

Live (`npm run verify:input`, new script using `scripts/test-session.mjs`):

- Malformed JSON → 400 JSON; oversized body → 413 JSON (through the gateway).
- Bad id, `../` file name, non-string `agent`, `k=1000` → 400.
- Direct chat message post → 403.
- Forced model failure: `agent: "local"` with a model name that is not loaded →
  503 `LOCAL_MODEL_NOT_RUNNING`, and the conversation's message list is
  unchanged except for the user's message. The script first checks the model is
  really absent so a running local model cannot make it pass falsely.

Regression: `verify:access` 14/14, `smoke` 8/8, `smoke:electron` 14/14, all
unit suites.

## 6. Documentation

- Paper (`paper.tex`, `paper.md`): S6 → Verified remediated ("every route
  schema-checked; malformed input → 400 before any provider or database call").
  C5 → seven enumerated findings, all verified remediated. The degradation
  section keeps its critique of the first version's echo and adds that the stub
  replies are now removed and failures are typed. Abstract adds route-level
  input validation. The Limitations bullet stops listing S6 but keeps the
  content-trust point: uploaded-document trust is still a prompt-level
  mitigation (the paper's prompt-injection paragraph is unchanged and stays
  accurate). Recompile; 9–10 pages, 0 issues.
- Deck: every text node that calls S6 open or lists the chat echo fallback as a
  blocker is updated — at least slides 16, 25, 28, 32, 33, 35, 36 and 38; the
  plan finds the full set by scanning the slide XML. Rendered and checked for
  overflow.
- `SETUP.md`: a short section on the error body and codes.

## 7. Out of scope

- The rate limiter allowing a request when the limiter itself errors
  (`agentController.js:32`). Redis being down already blocks every request at
  the gateway; this branch only runs when limiter code breaks.
- Response-shape validation and generated API documentation.
- Reworking the Cookbook beyond 4.5.
- Treating uploaded document content as data by construction (prompt injection).
- The "graph is a dispatcher" documentation correction.

## 8. Verified in the plan's first task

1. The gateway proxy's effective body limit and its over-limit response (4.3).
2. The full set of `fileType` values the upload route emits (4.2).
3. Where the pdf agent generates its text and how that failure surfaces (3.3).
4. Which Cookbook `{name}`/`{job_id}` handlers reach the filesystem (4.5).

## 9. Changes from the design approved in chat

- The `fileName` rule allows spaces and non-ASCII letters (4.2). The earlier
  rule (letters, digits, `.` `_` `-`) would have rejected the Build view's
  real requests, which send the original file name.
- Dropped: renaming uploads to safe characters. With the relaxed rule it is not
  needed.
- The image-analyzer path traversal is confirmed from the code, not suspected
  (Section 2).
- The paper's Limitations bullet keeps the document-content-trust limitation;
  only S6 leaves it.
- `RATE_LIMITED` responses gain `code` and `retryable` so the frontend handles
  every error the same way.
