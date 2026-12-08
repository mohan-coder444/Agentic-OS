# Honest errors and route input validation — implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** No code path returns a fabricated answer as if it were real, and every Node route rejects malformed input with a 400 before it reaches a database or a model provider.

**Architecture:** Two independent halves that meet at one error contract.

*Half one (honest failures).* Agents stop returning failure text as `aiResponse`. Instead they throw an `AgentError` carrying a code; `runAgent` catches it, maps the code to an HTTP status, and saves nothing — no assistant message, no model-memory entry, no build session. The frontend renders the failure as a distinct error item with a Retry button, never as an assistant answer.

*Half two (input validation).* A dependency-free helper in `backend/shared/http/validate.mjs` calls a zod schema's `safeParse` and answers 400 with one error shape. Each service owns its own zod schemas. One JSON error handler per service turns body-parser and multer failures into the same shape.

The two halves share the error body `{ message, code, retryable }`, so the frontend has one code path for every failure.

**Tech Stack:** Node 20, Express 5.2.1 (async handlers forward rejections to error middleware automatically), zod 4.6.7, FastAPI + pydantic 2 (Cookbook), React 18 + axios (frontend), `node --test` for unit tests.

**Spec:** `docs/superpowers/specs/2026-11-14-honest-errors-validation-design.md` — the spec travels with this plan; executors read both. The spec's §9 lists the differences from the chat design; this plan implements the spec as written.

## Global Constraints

- Session key format and the session store are unchanged by this plan (`backend/shared/redis/sessions.js`).
- The gateway's middleware order stays load-bearing: `cors` → `cookieParser` → `requireSession` → routes and proxies. Do not move `express.json` above the proxies.
- `backend/shared` gains **no** dependency. `validate.js` and `errorHandler.js` must not import zod; they call `safeParse` on a schema the caller passes in.
- Every error body is `{ message, code, retryable }`. `INVALID_INPUT` adds `issues: [{ path, message }]`. `RATE_LIMITED` keeps `resetIn`, `agent`, `limit` and adds `code` and `retryable`.
- `INTERNAL` (500) never contains the original error text.
- The five `fileType` values the upload route emits are `pdf`, `pptx`, `image` (from `routes/agent.js:66-68`) and `reference` (a PDF/PPTX attached in the Build view, `routes/agent.js:63-65`). The accepted set is exactly those five.
- The frontend sends `agent` values `auto`, `chat`, `local`, `search`, `coding`, `pdf`, `ppt`, `image`, `pdf-rag`, `image-analyzer` (`Chat.jsx:47-56,251`, `BuildView.jsx:198`). `image_gen` is a legacy alias the router still accepts (`graph/router.js:8`); it is accepted but not sent.
- The `fileName` rule allows spaces and non-ASCII letters. It rejects `/`, `\`, control characters, `.` and `..`. The Build view sends the original file name (`BuildView.jsx:191,200`); the Chat view sends the stored name (`Chat.jsx:260`).
- Never print or commit secret values. `JWT_SECRET` and `REDIS_PASSWORD` values must not appear in any committed file.
- No new frontend dependencies. The only new backend dependency is `zod@^4.6.7` in chat, agent and auth.
- Every task's tests must be runnable without Docker, except where a task says otherwise.

## Review Focus

These are the inputs a user hits that the spec implies but no single task's tests obviously cover. Each line names the behaviour a reasonable person expects, and the task that owns it adds the pinning test.

1. **A Build-view file named `Q3 report.pdf`** (space, not just `safe.txt`) must pass the `fileName` rule — `Task 4`. The Build view sends the original name, so a rule that only allows `[A-Za-z0-9._-]` breaks real use.
2. **A chat turn that failed, then a retry** must not save the user's message twice — `Task 6`. The retry sends the same prompt with `retry: true`; the controller must skip re-saving it.
3. **A failed turn must leave no assistant message in the conversation** — `Task 6`. After a 503 the chat history must contain the user's message and nothing else.
4. **`k=1000` in `/agent/vector/search`** must be a 400, not a 1000-result query — `Task 3`.
5. **A body that is valid JSON but the wrong shape** (`{"prompt": 42}`) must be a 400 with a readable issue path, not a 500 from a downstream `.slice()` call — `Task 3`.
6. **A multipart upload over 10 MB** must be a JSON 413, not Express's HTML error page — `Task 7`.
7. **A `fileName` of `../../etc/passwd`** must be refused before the agent reads any file — `Task 4`. `image-analyzer.agent.js:11` currently joins an unvalidated request value onto the upload directory.
8. **`/agent/run` with `agent: "image-analyzer"` and no `fileName`** must be a 400, not a 500 from `path.join(undefined)` — `Task 4`.

---

## Task 1: The shared validation helper

**Files:**
- Create: `backend/shared/http/validate.mjs`
- Test: `backend/shared/http/validate.test.mjs`

**Interfaces:**
- Produces: `validate({ body, params, query })` → an Express middleware. On failure it answers `400 { message: "Invalid input", code: "INVALID_INPUT", retryable: false, issues: [{ path, message }] }`. On success it puts the parsed values on `req.valid` as `{ body, params, query }` (only the parts that were validated) and calls `next()`.

- [ ] **Step 1: Write the failing test**

`backend/shared/http/validate.test.mjs`:

```javascript
import { test } from "node:test";
import assert from "node:assert/strict";
import { validate } from "./validate.mjs";

// A stand-in for a zod schema: the helper must only depend on safeParse,
// never on zod itself. `backend/shared` has no package.json, so importing
// zod here would break the Docker images.
function fakeSchema(check) {
  return {
    safeParse(value) {
      if (check(value)) return { success: true, data: value };
      return { success: false, error: { issues: [{ path: ["prompt"], message: "Required" }] } };
    },
  };
}

function run(middleware, { body = {}, params = {}, query = {} } = {}) {
  return new Promise((resolvePromise) => {
    const req = { body, params, query };
    const res = {
      statusCode: 200,
      body: null,
      status(code) { this.statusCode = code; return this; },
      json(payload) { this.body = payload; resolvePromise({ res, req }); },
    };
    middleware(req, res, () => resolvePromise({ res, req, nexted: true }));
  });
}

test("a valid body passes through and lands on req.valid", async () => {
  const middleware = validate({ body: fakeSchema((v) => typeof v.prompt === "string") });
  const { res, req, nexted } = await run(middleware, { body: { prompt: "hello" } });
  assert.equal(nexted, true);
  assert.equal(res.statusCode, 200);
  assert.deepEqual(req.valid.body, { prompt: "hello" });
});

test("an invalid body is refused with 400 and the standard error shape", async () => {
  const middleware = validate({ body: fakeSchema(() => false) });
  const { res, nexted } = await run(middleware, { body: {} });
  assert.equal(nexted, undefined);
  assert.equal(res.statusCode, 400);
  assert.equal(res.body.code, "INVALID_INPUT");
  assert.equal(res.body.retryable, false);
  assert.equal(res.body.message, "Invalid input");
  assert.deepEqual(res.body.issues, [{ path: "prompt", message: "Required" }]);
});

test("params and query are validated too, each on its own part", async () => {
  const middleware = validate({
    params: fakeSchema((v) => typeof v.id === "string"),
    query: fakeSchema((v) => v.limit !== "abc"),
  });
  const { req, res, nexted } = await run(middleware, { params: { id: "x" }, query: { limit: "5" } });
  assert.equal(nexted, true);
  assert.deepEqual(req.valid.params, { id: "x" });
  assert.deepEqual(req.valid.query, { limit: "5" });
  assert.equal(res.statusCode, 200);
});

test("a failing query answers 400 without touching req.valid", async () => {
  const middleware = validate({ query: fakeSchema(() => false) });
  const { res, req, nexted } = await run(middleware, { query: { limit: "abc" } });
  assert.equal(nexted, undefined);
  assert.equal(res.statusCode, 400);
  assert.equal(req.valid, undefined);
});

test("only the validated parts appear on req.valid", async () => {
  const middleware = validate({ body: fakeSchema(() => true) });
  const { req } = await run(middleware, { body: { a: 1 } });
  assert.deepEqual(Object.keys(req.valid), ["body"]);
});
```

- [ ] **Step 2: Run the test to verify it fails**

Run from `backend/shared/http`: `node --test validate.test.mjs`

Expected: FAIL with `Cannot find module './validate.js'`.

- [ ] **Step 3: Write the implementation**

The file extension is `.mjs` on purpose. `backend/shared` has no `package.json`, so on the host the nearest one is `backend/package.json` (which sets `"type": "module"`), but in the Docker images `shared/` is copied to `/shared/` where there is no `package.json` at all — a `.js` file there is parsed as CommonJS first and then reparsed as ESM, which is the `MODULE_TYPELESS_PACKAGE_JSON` warning the services print at startup. A `.mjs` file is unambiguously ESM in both places.

`backend/shared/http/validate.mjs`:

```javascript
// Request validation for the Node services (spec §4.1).
//
// This module deliberately has no dependency. It calls `safeParse` on a
// schema the caller supplies, so the schema library stays in the service
// that owns it and `backend/shared` needs no package.json.
//
// Usage in a route:
//
//   router.post("/run", validate({ body: runBodySchema }), runAgent);
//
// On failure it answers 400 with the shared error body. On success the
// parsed values are placed on `req.valid` and the handler reads them from
// there instead of from `req.body`, so a handler can never accidentally use
// an unvalidated value.

const ERROR_BODY = {
  message: "Invalid input",
  code: "INVALID_INPUT",
  retryable: false,
};

// One issue per field, most specific first. Zod reports issues with a
// `path` array; the first element is the field name.
function toIssues(error) {
  const issues = error?.issues || [];
  if (!issues.length) return [{ path: "", message: "Invalid value" }];
  return issues.map((issue) => ({
    path: Array.isArray(issue.path) ? issue.path.join(".") : String(issue.path ?? ""),
    message: issue.message || "Invalid value",
  }));
}

export function validate(schemas) {
  const parts = ["body", "params", "query"].filter((part) => schemas[part]);

  return (req, res, next) => {
    const valid = {};

    for (const part of parts) {
      const schema = schemas[part];
      const result = schema.safeParse(req[part]);
      if (!result.success) {
        return res.status(400).json({ ...ERROR_BODY, issues: toIssues(result.error) });
      }
      valid[part] = result.data;
    }

    req.valid = valid;
    return next();
  };
}
```

Note: the schema may transform values (for example turning a numeric string into a number). `req.valid` holds the *parsed* result, not the raw input. Handlers must read `req.valid.body`, never `req.body`.

- [ ] **Step 4: Run the test to verify it passes**

Run: `node --test validate.test.mjs`

Expected: 6 pass, 0 fail.

- [ ] **Step 5: Commit**

```bash
git add backend/shared/http/validate.mjs backend/shared/http/validate.test.mjs
git commit -m "feat(shared): add a dependency-free request validation helper"
```

## Task 2: The shared JSON error handler

**Files:**
- Create: `backend/shared/http/errorHandler.mjs`
- Test: `backend/shared/http/errorHandler.test.mjs`

**Interfaces:**
- Consumes: nothing.
- Produces: `errorHandler(err, req, res, next)` → an Express error middleware. It answers with the shared error body and never leaks `err.message` for a 500.

- [ ] **Step 1: Write the failing test**

`backend/shared/http/errorHandler.test.mjs`:

```javascript
import { test } from "node:test";
import assert from "node:assert/strict";
import { errorHandler } from "./errorHandler.mjs";

function run(err) {
  return new Promise((resolvePromise) => {
    const req = { method: "POST", path: "/x" };
    const res = {
      statusCode: 200,
      body: null,
      headersSent: false,
      status(code) { this.statusCode = code; return this; },
      json(payload) { this.body = payload; resolvePromise(this); },
    };
    errorHandler(err, req, res, () => resolvePromise(res));
  });
}

test("a JSON parse failure becomes 400 INVALID_INPUT", async () => {
  const res = await run({ type: "entity.parse.failed", message: "Unexpected token }" });
  assert.equal(res.statusCode, 400);
  assert.equal(res.body.code, "INVALID_INPUT");
  assert.equal(res.body.retryable, false);
});

test("a body over the limit becomes 413 PAYLOAD_TOO_LARGE", async () => {
  const res = await run({ type: "entity.too.large", message: "request entity too large" });
  assert.equal(res.statusCode, 413);
  assert.equal(res.body.code, "PAYLOAD_TOO_LARGE");
});

test("an unsupported upload type becomes 400 INVALID_INPUT", async () => {
  const res = await run({ code: "LIMIT_UNEXPECTED_FILE", message: "Unsupported file" });
  assert.equal(res.statusCode, 400);
  assert.equal(res.body.code, "INVALID_INPUT");
});

test("an unknown error becomes 500 INTERNAL and hides the original message", async () => {
  const res = await run(new Error("mongodb connection string leaked here"));
  assert.equal(res.statusCode, 500);
  assert.equal(res.body.code, "INTERNAL");
  assert.equal(res.body.retryable, false);
  assert.equal(JSON.stringify(res.body).includes("mongodb connection string"), false);
});

test("an error that already carries a status and code is passed through", async () => {
  const res = await run({ status: 503, code: "MODEL_UNAVAILABLE", message: "no model answered", retryable: true });
  assert.equal(res.statusCode, 503);
  assert.equal(res.body.code, "MODEL_UNAVAILABLE");
  assert.equal(res.body.retryable, true);
});
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `node --test errorHandler.test.mjs`

Expected: FAIL with `Cannot find module './errorHandler.js'`.

- [ ] **Step 3: Write the implementation**

`backend/shared/http/errorHandler.mjs`:

```javascript
// One JSON error shape for every failure (spec §4.4).
//
// Express 5 forwards a rejected async handler to the error middleware, so a
// thrown error anywhere in a route reaches this function. Body-parser and
// multer failures arrive here too, and they would otherwise produce an HTML
// error page that no frontend can parse.
//
// The handler never leaks an internal message: a 500 answers a fixed string,
// and the original error is only written to the server log.

const PASSTHROUGH_CODES = new Set([
  "INVALID_INPUT",
  "PAYLOAD_TOO_LARGE",
  "FORBIDDEN",
  "FILE_NOT_FOUND",
  "MODEL_UNAVAILABLE",
  "LOCAL_MODEL_NOT_RUNNING",
  "VECTOR_UNAVAILABLE",
  "RATE_LIMITED",
]);

// body-parser and multer identify their failures with `type` or `code`.
const KNOWN_ERRORS = {
  "entity.parse.failed": { status: 400, code: "INVALID_INPUT", message: "Invalid input" },
  "entity.too.large": { status: 413, code: "PAYLOAD_TOO_LARGE", message: "Request body is too large" },
  "LIMIT_FILE_SIZE": { status: 413, code: "PAYLOAD_TOO_LARGE", message: "Uploaded file is too large" },
  "LIMIT_UNEXPECTED_FILE": { status: 400, code: "INVALID_INPUT", message: "Invalid input" },
};

export function errorHandler(err, req, res, next) {
  // An error that already knows its own status and code (thrown by a route
  // or by an agent) is passed through untouched.
  if (err?.status && err?.code && PASSTHROUGH_CODES.has(err.code)) {
    return res.status(err.status).json({
      message: err.message,
      code: err.code,
      retryable: err.retryable === true,
    });
  }

  const known = KNOWN_ERRORS[err?.type] || KNOWN_ERRORS[err?.code];
  if (known) {
    return res.status(known.status).json({
      message: known.message,
      code: known.code,
      retryable: false,
    });
  }

  console.error("[error]", err);
  return res.status(500).json({
    message: "Something went wrong on the server.",
    code: "INTERNAL",
    retryable: false,
  });
}
```

- [ ] **Step 4: Run the test to verify it passes**

Run: `node --test errorHandler.test.mjs`

Expected: 7 pass, 0 fail.

- [ ] **Step 5: Commit**

```bash
git add backend/shared/http/errorHandler.mjs backend/shared/http/errorHandler.test.mjs
git commit -m "feat(shared): add one JSON error shape for every failure"
```

## Task 3: The agent service's schemas and validated routes

**Files:**
- Create: `backend/services/agent/schemas.js`
- Test: `backend/services/agent/schemas.test.mjs`
- Modify: `backend/services/agent/routes/agent.js:130-159` (the two vector routes)
- Modify: `backend/services/agent/package.json` (add `zod`, add a `test` script)

**Interfaces:**
- Consumes: `validate({ body })` from `backend/shared/http/validate.mjs` (Task 1).
- Produces: `runBodySchema`, `vectorIngestSchema`, `vectorSearchSchema` from `backend/services/agent/schemas.js`. The agent routes read `req.valid.body`.

- [ ] **Step 1: Write the failing test**

`backend/services/agent/schemas.test.mjs`:

```javascript
import { test } from "node:test";
import assert from "node:assert/strict";
import { z } from "zod";
import { runBodySchema, vectorIngestSchema, vectorSearchSchema } from "./schemas.js";

const parse = (schema, value) => schema.safeParse(value);
const ok = (schema, value) => {
  const result = parse(schema, value);
  assert.equal(result.success, true, JSON.stringify(result.error?.issues));
  return result.data;
};
const bad = (schema, value) => {
  const result = parse(schema, value);
  assert.equal(result.success, false, `expected ${JSON.stringify(value)} to be rejected`);
  return result.error.issues;
};

test("a normal chat run is accepted", () => {
  const body = ok(runBodySchema, { prompt: "hello there", agent: "chat" });
  assert.equal(body.prompt, "hello there");
});

test("the agent name is case-insensitive and normalised", () => {
  const body = ok(runBodySchema, { prompt: "hi", agent: "PDF-Rag" });
  assert.equal(body.agent, "pdf-rag");
});

test("every agent the frontend sends is accepted", () => {
  for (const agent of ["auto", "chat", "local", "search", "coding", "pdf", "ppt", "image", "pdf-rag", "image-analyzer"]) {
    ok(runBodySchema, { prompt: "x", agent });
  }
});

test("an unknown agent is rejected", () => {
  assert.ok(bad(runBodySchema, { prompt: "x", agent: "rm -rf" }).length > 0);
});

test("a missing prompt is rejected", () => {
  assert.ok(bad(runBodySchema, { agent: "chat" }).length > 0);
});

test("a prompt that is not text is rejected", () => {
  assert.ok(bad(runBodySchema, { prompt: 42 }).length > 0);
});

test("an over-long prompt is rejected", () => {
  assert.ok(bad(runBodySchema, { prompt: "x".repeat(20001) }).length > 0);
});

test("a malformed conversation id is rejected", () => {
  assert.ok(bad(runBodySchema, { prompt: "x", conversationId: "not-an-id" }).length > 0);
});

test("a 24-hex conversation id is accepted", () => {
  ok(runBodySchema, { prompt: "x", conversationId: "6a909b8f7438323b11ae7603" });
});

test("a file name with a space and letters is accepted (Build view)", () => {
  const body = ok(runBodySchema, { prompt: "x", agent: "pdf-rag", fileName: "Q3 report.pdf" });
  assert.equal(body.fileName, "Q3 report.pdf");
});

test("a file name with a separator is rejected", () => {
  assert.ok(bad(runBodySchema, { prompt: "x", fileName: "a/b.pdf" }).length > 0);
  assert.ok(bad(runBodySchema, { prompt: "x", fileName: "a\\b.pdf" }).length > 0);
});

test("a traversing file name is rejected", () => {
  assert.ok(bad(runBodySchema, { prompt: "x", fileName: "../../etc/passwd" }).length > 0);
  assert.ok(bad(runBodySchema, { prompt: "x", fileName: ".." }).length > 0);
});

test("the image-analyzer agent requires a file name", () => {
  assert.ok(bad(runBodySchema, { prompt: "x", agent: "image-analyzer" }).length > 0);
});

test("unknown keys are dropped, so a body cannot carry userId", () => {
  const body = ok(runBodySchema, { prompt: "x", userId: "attacker", role: "admin" });
  assert.equal(body.userId, undefined);
  assert.equal(body.role, undefined);
});

test("the retry flag is a boolean and defaults to false", () => {
  assert.equal(ok(runBodySchema, { prompt: "x" }).retry, false);
  assert.equal(ok(runBodySchema, { prompt: "x", retry: true }).retry, true);
});

test("the search schema caps k at 20 and defaults it to 3", () => {
  assert.equal(ok(vectorSearchSchema, { query: "q" }).k, 3);
  assert.equal(ok(vectorSearchSchema, { query: "q", k: 20 }).k, 20);
  assert.ok(bad(vectorSearchSchema, { query: "q", k: 1000 }).length > 0);
  assert.ok(bad(vectorSearchSchema, { query: "" }).length > 0);
});

test("the ingest schema needs content or documents", () => {
  ok(vectorIngestSchema, { content: "hello" });
  ok(vectorIngestSchema, { documents: [{ content: "hello" }] });
  assert.ok(bad(vectorIngestSchema, {}).length > 0);
});

test("the ingest schema rejects a document list over 100 items", () => {
  const documents = Array.from({ length: 101 }, (_, i) => ({ content: `chunk ${i}` }));
  assert.ok(bad(vectorIngestSchema, { documents }).length > 0);
});

test("the ingest schema accepts an owner-less metadata map but rejects a nested object", () => {
  ok(vectorIngestSchema, { content: "hello", metadata: { source: "a.pdf", page: 3 } });
  assert.ok(bad(vectorIngestSchema, { content: "hello", metadata: { nested: { a: 1 } } }).length > 0);
});
```

- [ ] **Step 2: Run the test to verify it fails**

Run from `backend/services/agent`: `node --test schemas.test.mjs`

Expected: FAIL with `Cannot find module './schemas.js'` (or `Cannot find module 'zod'` if zod is not installed yet — install it first, see Step 3).

- [ ] **Step 3: Install zod and add the test script**

```bash
cd backend/services/agent
npm install zod@^4.6.7
```

Then edit `backend/services/agent/package.json` so the scripts block reads:

```json
  "scripts": {
    "dev": "nodemon index.js",
    "test": "node --test"
  },
```

and `"zod": "^4.6.7"` appears in `dependencies` (npm install puts it there).

- [ ] **Step 4: Write the schemas**

`backend/services/agent/schemas.js`:

```javascript
// Request schemas for the agent service (spec §4.2).
//
// Every route that takes input validates it here, before the handler runs.
// The owner is never read from the body: it comes from the gateway's
// `x-user-id` header, which the gateway sets from the verified session.
//
// zod strips unknown keys by default, so a body carrying `userId` or `role`
// is accepted but those keys never reach a handler.

import { z } from "zod";

const MAX_PROMPT = 20000;
const MAX_EXTRACTED = 500000;
const MAX_MODEL = 200;
const MAX_FILE_NAME = 255;

// The agents the router knows. `image_gen` is a legacy alias the router
// still maps to `image`.
const AGENT_NAMES = [
  "auto",
  "chat",
  "local",
  "search",
  "coding",
  "pdf",
  "ppt",
  "image",
  "image_gen",
  "pdf-rag",
  "image-analyzer",
];

// The five values the upload route emits: pdf, pptx, image, plus the
// `reference` category for a PDF or PPTX attached in the Build view.
const FILE_TYPES = ["pdf", "pptx", "image", "reference"];

// A file name may not contain a path separator, a control character, or be
// `.` or `..`. Spaces and non-ASCII letters are allowed: the Build view
// sends the original file name (`BuildView.jsx:191`).
const fileName = z
  .string()
  .max(MAX_FILE_NAME)
  .refine((v) => !/[/\\]/.test(v), "fileName must not contain a path separator")
  .refine((v) => !/[\u0000-\u001f]/.test(v), "fileName must not contain control characters")
  .refine((v) => v !== "." && v !== "..", "fileName must not be a directory reference");

const objectId = z
  .string()
  .regex(/^[0-9a-f]{24}$/i, "must be a 24-character hex id");

export const runBodySchema = z
  .object({
    prompt: z.string().min(1).max(MAX_PROMPT),
    agent: z
      .string()
      .transform((v) => v.trim().toLowerCase())
      .pipe(z.enum(AGENT_NAMES))
      .optional(),
    model: z.string().max(MAX_MODEL).optional(),
    conversationId: objectId.optional(),
    fileName: fileName.optional(),
    fileType: z.enum(FILE_TYPES).optional(),
    extractedText: z.string().max(MAX_EXTRACTED).optional(),
    retry: z.boolean().optional().default(false),
  })
  .superRefine((body, ctx) => {
    if (body.agent === "image-analyzer" && !body.fileName) {
      ctx.addIssue({
        code: z.ZodIssueCode.custom,
        path: ["fileName"],
        message: "fileName is required for the image-analyzer agent",
      });
    }
  });

// Metadata values must be flat: the vector store writes them to Chroma,
// which rejects nested objects.
const metadata = z
  .record(
    z.string(),
    z.union([z.string().max(1000), z.number(), z.boolean()])
  )
  .refine((m) => Object.keys(m).length <= 20, "metadata may have at most 20 keys");

export const vectorIngestSchema = z
  .object({
    content: z.string().max(100000).optional(),
    documents: z
      .array(
        z.object({
          content: z.string().max(100000).optional(),
          pageContent: z.string().max(100000).optional(),
          metadata: metadata.optional(),
        })
      )
      .max(100)
      .optional(),
    metadata: metadata.optional(),
  })
  .refine(
    (body) =>
      (typeof body.content === "string" && body.content.length > 0) ||
      (Array.isArray(body.documents) && body.documents.length > 0),
    { message: "content or documents is required" }
  );

export const vectorSearchSchema = z.object({
  query: z.string().min(1).max(2000),
  k: z.coerce.number().int().min(1).max(20).default(3),
});
```

- [ ] **Step 5: Run the test to verify it passes**

Run: `npm test`

Expected: 17 pass, 0 fail (the 16 new schema tests plus the 6 existing vector-store tests).

- [ ] **Step 6: Wire the vector routes to the schemas**

In `backend/services/agent/routes/agent.js`, add the import at the top:

```javascript
import { validate } from "../../../shared/http/validate.mjs";
import { runBodySchema, vectorIngestSchema, vectorSearchSchema } from "../schemas.js";
```

Replace the two vector route handlers (currently lines 130-159) with:

```javascript
router.post("/vector/ingest", validate({ body: vectorIngestSchema }), async (req, res) => {
  const user = await getUser(req);
  if (!user) return res.status(401).json({ message: "Not authenticated" });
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
  if (!user) return res.status(401).json({ message: "Not authenticated" });
  res.json(await listDocs(user.userId));
});

router.post("/vector/search", validate({ body: vectorSearchSchema }), async (req, res) => {
  const user = await getUser(req);
  if (!user) return res.status(401).json({ message: "Not authenticated" });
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
```

Note the owner still comes from `getUser(req)` — the gateway's header — and never from the body.

- [ ] **Step 7: Add the Review Focus tests**

Append to `backend/services/agent/schemas.test.mjs`:

```javascript
test("Review Focus: k=1000 is refused rather than queried", () => {
  assert.ok(bad(vectorSearchSchema, { query: "q", k: 1000 }).length > 0);
});

test("Review Focus: a wrong-shaped prompt is refused with a readable path", () => {
  const issues = bad(runBodySchema, { prompt: 42 });
  assert.equal(issues[0].path.join("."), "prompt");
  assert.ok(issues[0].message.length > 0);
});

test("Review Focus: a traversing file name is refused before any read", () => {
  const issues = bad(runBodySchema, { prompt: "x", agent: "image-analyzer", fileName: "../../etc/passwd" });
  assert.ok(issues.length > 0);
});

test("Review Focus: image-analyzer without a file name is refused", () => {
  const issues = bad(runBodySchema, { prompt: "x", agent: "image-analyzer" });
  assert.equal(issues[0].path.join("."), "fileName");
});
```

- [ ] **Step 8: Run the tests**

Run: `npm test`

Expected: 20 pass, 0 fail.

- [ ] **Step 9: Commit**

```bash
git add backend/services/agent/schemas.js backend/services/agent/schemas.test.mjs backend/services/agent/routes/agent.js backend/services/agent/package.json backend/services/agent/package-lock.json
git commit -m "feat(agent): validate every request the agent service takes"
```

## Task 4: The agent error contract and the honest agents

**Files:**
- Create: `backend/services/agent/utils/agentError.js`
- Create: `backend/services/agent/utils/agentError.test.mjs`
- Modify: `backend/services/agent/agents/chat.agent.js`
- Modify: `backend/services/agent/agents/search.agent.js`
- Modify: `backend/services/agent/agents/coding.agent.js`
- Modify: `backend/services/agent/agents/pdf.agent.js`
- Modify: `backend/services/agent/agents/ppt.agent.js`
- Modify: `backend/services/agent/agents/image.agent.js`
- Modify: `backend/services/agent/agents/pdf-rag.agent.js`
- Modify: `backend/services/agent/agents/image-analyzer.agent.js`
- Modify: `backend/services/agent/agents/local.agent.js`
- Modify: `backend/services/agent/graph/graph.js`
- Test: `backend/services/agent/agents/agents.test.mjs`

**Interfaces:**
- Consumes: nothing.
- Produces: `AgentError` from `backend/services/agent/utils/agentError.js`. `new AgentError(code, message)` where code is one of `MODEL_UNAVAILABLE` (503, retryable), `LOCAL_MODEL_NOT_RUNNING` (503, not retryable), `FILE_NOT_FOUND` (404, not retryable), `VECTOR_UNAVAILABLE` (503, retryable), `INVALID_INPUT` (400, not retryable), `FORBIDDEN` (403, not retryable). The error carries `status`, `code` and `retryable`, so `errorHandler` (Task 2) passes it through.

- [ ] **Step 1: Write the failing test**

`backend/services/agent/utils/agentError.test.mjs`:

```javascript
import { test } from "node:test";
import assert from "node:assert/strict";
import { AgentError } from "./agentError.js";

test("each code carries its own status and retryable flag", () => {
  const cases = [
    ["MODEL_UNAVAILABLE", 503, true],
    ["LOCAL_MODEL_NOT_RUNNING", 503, false],
    ["FILE_NOT_FOUND", 404, false],
    ["VECTOR_UNAVAILABLE", 503, true],
    ["INVALID_INPUT", 400, false],
    ["FORBIDDEN", 403, false],
  ];
  for (const [code, status, retryable] of cases) {
    const err = new AgentError(code, "boom");
    assert.equal(err.code, code);
    assert.equal(err.status, status);
    assert.equal(err.retryable, retryable);
    assert.ok(err instanceof Error);
    assert.equal(err.message, "boom");
  }
});

test("an unknown code falls back to a 500", () => {
  const err = new AgentError("NOT_A_CODE", "boom");
  assert.equal(err.status, 500);
  assert.equal(err.retryable, false);
});
```

- [ ] **Step 2: Run the test to verify it fails**

Run from `backend/services/agent`: `node --test utils/agentError.test.mjs`

Expected: FAIL with `Cannot find module './agentError.js'`.

- [ ] **Step 3: Write the implementation**

`backend/services/agent/utils/agentError.js`:

```javascript
// The failure vocabulary of the agent service (spec §3.1).
//
// An agent either returns real content or throws one of these. There is no
// third option: a stub string is never returned as an answer, because the
// user cannot tell it from a real one.
//
// `retryable` tells the frontend whether offering a Retry button makes
// sense. A provider outage is worth retrying; a missing local model is not,
// because the user has to go and start one first.

const CODES = {
  MODEL_UNAVAILABLE: { status: 503, retryable: true },
  LOCAL_MODEL_NOT_RUNNING: { status: 503, retryable: false },
  FILE_NOT_FOUND: { status: 404, retryable: false },
  VECTOR_UNAVAILABLE: { status: 503, retryable: true },
  INVALID_INPUT: { status: 400, retryable: false },
  FORBIDDEN: { status: 403, retryable: false },
};

export class AgentError extends Error {
  constructor(code, message) {
    super(message);
    const spec = CODES[code] || { status: 500, retryable: false };
    this.name = "AgentError";
    this.code = code;
    this.status = spec.status;
    this.retryable = spec.retryable;
  }
}
```

- [ ] **Step 4: Run the test to verify it passes**

Run: `node --test utils/agentError.test.mjs`

Expected: 2 pass, 0 fail.

- [ ] **Step 5: Change every agent to throw instead of returning a stub**

Each agent below currently returns a fixed string when a provider fails. Replace that with a thrown `AgentError`. The import line to add in each file is:

```javascript
import { AgentError } from "../utils/agentError.js";
```

**chat.agent.js** — the whole agent body becomes:

```javascript
export const chatAgent = async (state) => {
  const prompt = state.prompt || "";
  const history = state.history || [];
  // Build messages with history (last 20) + current prompt
  const messages = history.map((m) => ({ role: m.role, content: m.content }));
  // Avoid duplicating prompt if already in history (we added user msg before invoke)
  if (!history.length || history[history.length - 1]?.content !== prompt) {
    messages.push({ role: "user", content: prompt });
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
```

**search.agent.js** — replace lines 61 and 66. The agent's job is to answer from context; without a model it cannot answer, so both paths throw:

```javascript
      const content = res.choices[0]?.message?.content;
      if (!content) throw new AgentError("MODEL_UNAVAILABLE", "The search model returned an empty answer.");
      return { aiResponse: content };
    }
  } catch (e) {
    if (e instanceof AgentError) throw e;
    console.warn("search groq failed:", e.message);
    throw new AgentError("MODEL_UNAVAILABLE", "The search model is unavailable right now.");
  }
```

Also replace the `const groq = getGroq();` line with a null check that throws the same way:

```javascript
  const groq = getGroq();
  if (!groq) {
    throw new AgentError("MODEL_UNAVAILABLE", "The search model is not configured on this server.");
  }
```

and delete the final `return { aiResponse: \`[search] ${prompt}\nContext:\n${context.slice(0,600)}\` };` — the catch now always throws. The `context` variable stays used inside the `track` call.

**coding.agent.js** — three places:
- Line 28: `return { aiResponse: res.content || res.choices?.[0]?.message?.content, artifacts: [] };` — if the model returns nothing, `aiResponse` is `undefined`. Replace with:

```javascript
        const content = res.content || res.choices?.[0]?.message?.content;
        if (!content) throw new AgentError("MODEL_UNAVAILABLE", "The coding model returned an empty answer.");
        return { aiResponse: content, artifacts: [] };
```

- Line 31: the non-code-generation fallback `return { aiResponse: \`**${intent}** for: ${prompt}\n\nThis is a *${intent}* task — not code generation.\`, artifacts: [] };` — this is an honest statement about what the agent did, not a fake answer. Keep it.
- Line 330: `return { aiResponse: \`[coding] All providers unavailable. ...\`, artifacts: [] };` — replace with:

```javascript
  throw new AgentError("MODEL_UNAVAILABLE", "No coding model is available right now.");
```

The `catch` at line 327 currently logs and falls through; change it to rethrow:

```javascript
  } catch (e) {
    if (e instanceof AgentError) throw e;
    console.warn("[coding] Groq final fallback failed:", e.message?.slice(0, 200));
    throw new AgentError("MODEL_UNAVAILABLE", "No coding model is available right now.");
  }
```

**pdf.agent.js** — the content generation has two stub paths (`[pdf] ${prompt}` when the model returns nothing, and `[pdf] PDF content for: ... (stub)` when it throws). Replace both with a throw, and make the PDF-file failure honest rather than silent:

```javascript
export const pdfAgent = async (state) => {
  const prompt = state.prompt || "";
  let content = "";
  const mistral = getMistral();
  if (!mistral) {
    throw new AgentError("MODEL_UNAVAILABLE", "The PDF model is not configured on this server.");
  }
  try {
    const res = await mistral.chat.complete({
      model: "mistral-small-latest",
      messages: [{ role: "user", content: `You are a PDF agent. Create markdown content for a PDF about: ${prompt}. Include title, sections, bullet points.` }],
      maxTokens: 700,
    });
    content = res.choices?.[0]?.message?.content || "";
  } catch (e) {
    console.warn("pdf mistral failed:", e.message);
    throw new AgentError("MODEL_UNAVAILABLE", "The PDF model is unavailable right now.");
  }
  if (!content) {
    throw new AgentError("MODEL_UNAVAILABLE", "The PDF model returned an empty answer.");
  }
  // Generate real PDF with pdf-lib + watermark
  try {
    // ... unchanged body ...
    return { aiResponse: `${content}\n\n---\n📄 PDF generated (${pdfBytes.length} bytes): ${url}\nWatermark: Generated by Nexus AI | [Download PDF](${url})` };
  } catch (e) {
    console.warn("pdf gen failed:", e.message, e.stack?.slice(0,500));
    // The text was generated, so it is a real answer; the file is not.
    return { aiResponse: `${content}\n\n---\nNo PDF file was created: ${e.message}` };
  }
};
```

**ppt.agent.js** — the stub at line 60 (`[ppt] PPT outline for: ... (stub - all LLMs rate-limited)`) throws:

```javascript
    throw new AgentError("MODEL_UNAVAILABLE", "No presentation model is available right now.");
```

and the failure at line 70 (`PPT data for: ...` plus raw JSON) becomes an honest partial answer:

```javascript
  } catch (e) {
    console.warn("ppt gen failed:", e.message);
    const outline = (data.slides || [])
      .map((s) => `- **${s.title}**\n${(s.points || []).map((p) => `  - ${p}`).join("\n")}`)
      .join("\n");
    return { aiResponse: `## ${data.title}\n\n${outline}\n\n---\nNo .pptx file was created: ${e.message}` };
  }
```

**image.agent.js** — the failure at line 42 becomes a throw:

```javascript
  } catch (e) {
    console.warn("Pollinations failed:", e.message);
    throw new AgentError("MODEL_UNAVAILABLE", "The image service is unavailable right now.");
  }
```

The successful path above it is unchanged and still returns the Pollinations URL.

**pdf-rag.agent.js** — three paths become throws:

```javascript
    if (!groq) throw new AgentError("MODEL_UNAVAILABLE", "The document model is not configured on this server.");
```

```javascript
      const content = res.choices[0]?.message?.content;
      if (!content) throw new AgentError("MODEL_UNAVAILABLE", "The document model returned an empty answer.");
      return { aiResponse: content };
    } catch (e) {
      if (e instanceof AgentError) throw e;
      console.warn("pdf-rag groq failed:", e.message);
      throw new AgentError("MODEL_UNAVAILABLE", "The document model is unavailable right now.");
    }
```

**image-analyzer.agent.js** — the whole agent becomes:

```javascript
export const imageAnalyzerAgent = async (state) => {
  const prompt = state.prompt || "";
  const fileName = state.fileName || "";
  if (!fileName) throw new AgentError("INVALID_INPUT", "No image file was provided.");
  const filePath = path.join(uploadDir, fileName);
  // Second layer behind the request schema: the resolved path must stay
  // inside the upload folder. The schema already refuses separators, but a
  // file read is worth two checks.
  const resolved = path.resolve(filePath);
  if (!resolved.startsWith(path.resolve(uploadDir) + path.sep)) {
    throw new AgentError("INVALID_INPUT", "Invalid file name.");
  }
  if (!fs.existsSync(filePath)) throw new AgentError("FILE_NOT_FOUND", "That image is no longer on the server. Upload it again.");
  const mistral = getMistral();
  if (!mistral) throw new AgentError("MODEL_UNAVAILABLE", "The image model is not configured on this server.");
  try {
    const b64 = fs.readFileSync(filePath).toString("base64");
    const ext = path.extname(fileName).toLowerCase();
    const mime = ext === ".png" ? "image/png" : ext === ".webp" ? "image/webp" : "image/jpeg";
    const res = await mistral.chat.complete({
      model: "mistral-small-latest",
      messages: [
        {
          role: "user",
          content: [
            { type: "text", text: prompt || "Describe this image in detail." },
            { type: "image_url", imageUrl: `data:${mime};base64,${b64}` },
          ],
        },
      ],
      maxTokens: 600,
    });
    const content = res.choices?.[0]?.message?.content;
    if (!content) throw new AgentError("MODEL_UNAVAILABLE", "The image model returned an empty answer.");
    return { aiResponse: content };
  } catch (e) {
    if (e instanceof AgentError) throw e;
    console.warn("image-analyzer failed:", e.message?.slice(0,120));
    throw new AgentError("MODEL_UNAVAILABLE", "The image model is unavailable right now.");
  }
};
```

**local.agent.js** — the catch at line 86 becomes:

```javascript
  } catch (e) {
    console.warn("[local] failed:", e.message?.slice(0, 200));
    throw new AgentError(
      "LOCAL_MODEL_NOT_RUNNING",
      "The local model did not answer. Open the Cookbook tab, download a GGUF model and press Run."
    );
  }
```

**graph.js** — the search→chat chain must not swallow the error:

```javascript
    if (route === "search") {
      const searchRes = await searchAgent(state);
      const chatRes = await chatAgent({ prompt: searchRes.aiResponse });
      return { aiResponse: chatRes.aiResponse, route: "search->chat" };
    }
```

This is already the code, and it already propagates: `searchAgent` and `chatAgent` throw, and nothing catches. No change is needed in `graph.js` — but the file must be listed in this task's commit only if it changes. Verify by reading it: if `graph.invoke` has no try/catch, leave it alone.

- [ ] **Step 6: Write the stub-scan test**

`backend/services/agent/agents/agents.test.mjs`:

```javascript
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const here = fileURLToPath(new URL(".", import.meta.url));

// Every failure string that used to be returned as an answer. An agent that
// reintroduces one of these is lying to the user again.
const FORBIDDEN = [
  "Echo:",
  "(stub",
  "All providers unavailable",
  "No LLM available",
  "No answer for:",
  "No description returned",
  "Failed to analyze image:",
  "No image file provided",
  "Failed to generate image:",
  "PPT outline for:",
  "PPT data for:",
  "PDF content for:",
];

test("no agent returns a failure string as an answer", () => {
  const offenders = [];
  for (const file of readdirSync(here).filter((f) => f.endsWith(".agent.js"))) {
    const source = readFileSync(join(here, file), "utf8");
    for (const needle of FORBIDDEN) {
      if (source.includes(needle)) offenders.push(`${file}: ${needle}`);
    }
  }
  assert.deepEqual(offenders, [], `agents still contain failure strings:\n${offenders.join("\n")}`);
});

test("every agent that can fail throws an AgentError", () => {
  const offenders = [];
  for (const file of readdirSync(here).filter((f) => f.endsWith(".agent.js"))) {
    const source = readFileSync(join(here, file), "utf8");
    const hasStub = FORBIDDEN.some((needle) => source.includes(needle));
    const throws = source.includes("new AgentError(");
    if (hasStub && !throws) offenders.push(file);
  }
  assert.deepEqual(offenders, []);
});
```

The local agent's new message ("The local model did not answer. Open the Cookbook tab, download a GGUF model and press Run.") contains none of the forbidden strings, so the scan stays as written.

- [ ] **Step 7: Run the tests**

Run: `npm test`

Expected: 24 pass, 0 fail (the 2 agentError tests, the 2 stub-scan tests, the 6 vector-store tests, the 6 schema tests, plus the 8 remaining schema/vector tests — the exact count is whatever the suite reports, but it must be 0 fail and the stub-scan test must pass).

- [ ] **Step 8: Commit**

```bash
git add backend/services/agent/utils/agentError.js backend/services/agent/utils/agentError.test.mjs backend/services/agent/agents/ backend/services/agent/graph/graph.js
git commit -m "feat(agent): fail loudly instead of returning a fabricated answer"
```

## Task 5: The controller's error handling and the retry rule

**Files:**
- Modify: `backend/services/agent/controllers/agentController.js:13-95`
- Test: `backend/services/agent/controllers/agentController.test.mjs`

**Interfaces:**
- Consumes: `AgentError` (Task 4), `runBodySchema` (Task 3), `validate` (Task 1).
- Produces: `runAgent` answers `{ message, code, retryable }` on failure and saves nothing. A request with `retry: true` does not save the user's message again.

- [ ] **Step 1: Write the failing test**

The controller reaches MongoDB and Redis, so the test drives it through a small exported helper rather than a live database. `backend/services/agent/controllers/agentController.test.mjs`:

```javascript
import { test } from "node:test";
import assert from "node:assert/strict";
import { decideFailure } from "./agentController.js";

test("an AgentError keeps its own status, code and retryable flag", () => {
  const err = Object.assign(new Error("no model answered"), {
    name: "AgentError",
    code: "MODEL_UNAVAILABLE",
    status: 503,
    retryable: true,
  });
  const out = decideFailure(err);
  assert.equal(out.status, 503);
  assert.equal(out.body.code, "MODEL_UNAVAILABLE");
  assert.equal(out.body.retryable, true);
  assert.equal(out.body.message, "no model answered");
});

test("an unknown error becomes a 500 that hides the original message", () => {
  const out = decideFailure(new Error("mongodb://user:password@host/db"));
  assert.equal(out.status, 500);
  assert.equal(out.body.code, "INTERNAL");
  assert.equal(out.body.retryable, false);
  assert.equal(JSON.stringify(out.body).includes("password"), false);
});

test("a rate-limit error keeps its extra fields and gains the code", () => {
  const err = Object.assign(new Error("slow down"), {
    code: "RATE_LIMITED",
    status: 429,
    retryable: true,
    resetIn: 42,
    agent: "chat",
    limit: 20,
  });
  const out = decideFailure(err);
  assert.equal(out.status, 429);
  assert.equal(out.body.code, "RATE_LIMITED");
  assert.equal(out.body.retryable, true);
  assert.equal(out.body.resetIn, 42);
  assert.equal(out.body.agent, "chat");
  assert.equal(out.body.limit, 20);
});
```

- [ ] **Step 2: Run the test to verify it fails**

Run from `backend/services/agent`: `node --test controllers/agentController.test.mjs`

Expected: FAIL with `decideFailure` is not exported.

- [ ] **Step 3: Write the helper and rewrite the controller**

In `backend/services/agent/controllers/agentController.js`, add the import:

```javascript
import { AgentError } from "../utils/agentError.js";
```

Add this exported function above `runAgent`:

```javascript
// Turns a failure into the HTTP answer. An AgentError keeps its own status,
// code and retryable flag; a rate limit keeps its extra fields; anything
// else becomes a 500 that hides the original message.
export function decideFailure(err) {
  if (err instanceof AgentError || (err?.status && err?.code)) {
    const body = {
      message: err.message,
      code: err.code,
      retryable: err.retryable === true,
    };
    if (err.resetIn !== undefined) body.resetIn = err.resetIn;
    if (err.agent !== undefined) body.agent = err.agent;
    if (err.limit !== undefined) body.limit = err.limit;
    return { status: err.status, body };
  }
  console.error("agent error:", err);
  return {
    status: 500,
    body: {
      message: "Something went wrong on the server.",
      code: "INTERNAL",
      retryable: false,
    },
  };
}
```

Then rewrite `runAgent` so that:

1. The body is read from `req.valid.body` (not `req.body`).
2. The rate-limit answer gains `code: "RATE_LIMITED"` and `retryable: true`.
3. The user's message is saved **only when `retry` is not true**.
4. A failure saves no assistant message, adds nothing to model memory, and saves no build session.

The new `runAgent`:

```javascript
export const runAgent = async (req, res) => {
  const user = await getUser(req);
  if (!user) return res.status(401).json({ message: "Not authenticated" });
  const { prompt, conversationId, agent, fileName, fileType, model, extractedText, retry } = req.valid.body;

  // Rate limit on the requested agent. "auto" falls into the chat bucket —
  // generous (20/min) and avoids charging users for routing decisions.
  try {
    const limitAgent = agent && agent !== "auto" ? agent.toLowerCase() : "chat";
    await checkAgentLimit(limitAgent, user.userId);
  } catch (err) {
    if (err.status === 429) {
      return res.status(429).json({
        message: err.message,
        code: "RATE_LIMITED",
        retryable: true,
        resetIn: err.resetIn,
        agent: err.agent,
        limit: err.limit,
      });
    }
    console.warn("[agent] rate limit check failed, allowing request:", err.message);
  }

  try {
    // Save the user msg to chat DB (for persistence) + to Redis memory (for
    // LLM history). A retry re-sends the same prompt after a failure, so it
    // must not store the message twice.
    if (shouldSaveUserMessage({ retry, conversationId })) {
      try {
        await axios.post(
          `${process.env.CHAT_SERVICE_URL}/conversations/${conversationId}/messages`,
          { content: prompt },
          { headers: { "x-user-id": user.userId, "x-from-agent": "true" } }
        );
      } catch (e) {
        console.warn("save user msg to chat failed:", e.message);
      }
      await addMessage(conversationId, "user", prompt);
    }
    const history = conversationId ? await getMemory(conversationId, user.userId) : [];
    console.log(`[agent] history len=${history.length} agent=${agent || "auto"} conv ${conversationId} file=${fileName || "-"}`);
    const result = await graph.invoke({ prompt, history, conversationId, agent: agent?.toLowerCase(), fileName, fileType, model, extractedText, userId: user.userId });

    // Auto-save Build sessions. Trigger: coding agent + artifacts produced +
    // NO conversationId (means the request came from the Build view, not the
    // Chat view with the coding pill). Fire-and-forget — if the save fails,
    // the user still gets their generated code, we just don't persist it.
    let savedBuildId = null;
    const isBuildRequest = agent?.toLowerCase() === "coding" && !conversationId;
    if (isBuildRequest && result.artifacts?.[0]?.files?.length) {
      try {
        const saveRes = await axios.post(
          `${process.env.CHAT_SERVICE_URL}/builds`,
          {
            prompt,
            files: result.artifacts[0].files,
            modelUsed: result.artifacts[0].modelUsed || model || "auto",
            title: prompt.slice(0, 60),
          },
          { headers: { "x-user-id": user.userId } }
        );
        savedBuildId = saveRes.data.build?._id;
        console.log(`[agent] saved build session ${savedBuildId}`);
      } catch (e) {
        console.warn("save build session failed:", e.message);
      }
    }

    if (conversationId) {
      await addMessage(conversationId, "assistant", result.aiResponse);
      try {
        await axios.post(
          `${process.env.CHAT_SERVICE_URL}/conversations/${conversationId}/messages`,
          { content: result.aiResponse, artifacts: result.artifacts || [] },
          { headers: { "x-user-id": user.userId, "x-from-agent": "true", "x-role": "assistant" } }
        );
        console.log("[agent] saved assistant to chat DB with", (result.artifacts?.[0]?.files?.length || 0), "files");
      } catch (e) {
        console.warn("save assistant to chat failed:", e.message);
      }
    }
    res.json({ prompt, ...result, userId: user.userId, ...(savedBuildId ? { buildId: savedBuildId } : {}) });
  } catch (err) {
    // A failure saves no assistant message, adds nothing to model memory and
    // saves no build session: the graph threw before any of those ran.
    const { status, body } = decideFailure(err);
    return res.status(status).json(body);
  }
};
```

Two things to keep exactly: the graph invocation and the assistant-message save both sit inside the `try`, so an `AgentError` from an agent skips them. The user-message save sits **before** the graph call and inside the same `try`; if it throws, the catch answers the failure — the `axios.post` there already has its own inner catch, and `addMessage` swallows its own errors, so it cannot throw in practice.

- [ ] **Step 4: Wire the run route to the schema**

In `backend/services/agent/routes/agent.js`, change the run route:

```javascript
router.post("/run", validate({ body: runBodySchema }), runAgent);
```

and add `runBodySchema` to the existing import from `../schemas.js`.

- [ ] **Step 5: Give the rate-limit error its code**

`backend/services/agent/config/agentLimits.js:36-43` throws an error with `status`, `resetIn`, `agent` and `limit` but no `code`. The shared error handler's passthrough branch requires both a status and a code, so without this the error can only be recognised by its numeric status. Add one line after `err.limit = max;`:

```javascript
    err.code = "RATE_LIMITED";
```

The controller still answers a rate limit itself (Step 3), so this line makes the error self-describing for any other handler that catches it.

- [ ] **Step 6: Run the tests**

Run: `npm test`

Expected: 0 fail; the count includes the 3 new controller tests.

- [ ] **Step 7: Add the Review Focus test for the retry rule**

The save rule lives in the pure helper `shouldSaveUserMessage`, which Step 3 adds above `runAgent`:

```javascript
// True when this request must store the user's message. A retry re-sends
// the same prompt after a failure, and the message is already stored.
export function shouldSaveUserMessage({ retry, conversationId }) {
  return Boolean(conversationId) && retry !== true;
}
```

Append to `backend/services/agent/controllers/agentController.test.mjs`:

```javascript
test("Review Focus: a retry does not store the user's message twice", () => {
  assert.equal(shouldSaveUserMessage({ retry: false, conversationId: "c1" }), true);
  assert.equal(shouldSaveUserMessage({ retry: true, conversationId: "c1" }), false);
  assert.equal(shouldSaveUserMessage({ retry: false, conversationId: undefined }), false);
});
```

And change the import at the top of that test file to:

```javascript
import { decideFailure, shouldSaveUserMessage } from "./agentController.js";
```

- [ ] **Step 8: Run the tests again**

Run: `npm test`

Expected: 0 fail.

- [ ] **Step 9: Commit**

```bash
git add backend/services/agent/controllers/agentController.js backend/services/agent/controllers/agentController.test.mjs backend/services/agent/routes/agent.js backend/services/agent/config/agentLimits.js
git commit -m "feat(agent): answer failures with a typed error and save nothing"
```

## Task 6: The chat service closes the echo route

**Files:**
- Modify: `backend/services/chat/controllers/chatController.js:57-87`
- Test: `backend/services/chat/controllers/chatController.test.mjs`

**Interfaces:**
- Consumes: nothing.
- Produces: `POST /chat/conversations/:id/messages` answers 403 `FORBIDDEN` when the `x-from-agent` header is absent.

- [ ] **Step 1: Write the failing test**

`backend/services/chat/controllers/chatController.test.mjs`:

```javascript
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { isAgentWrite } from "./chatController.js";

test("a request without the agent header is not an agent write", () => {
  assert.equal(isAgentWrite({ headers: {} }), false);
});

test("a request with the agent header is an agent write", () => {
  assert.equal(isAgentWrite({ headers: { "x-from-agent": "true" } }), true);
});

test("the chat service no longer echoes the user", () => {
  // The service used to save "Echo: ... (wire LangChain here)" as an
  // assistant reply. This catches a reintroduction.
  const source = readFileSync(
    fileURLToPath(new URL("./chatController.js", import.meta.url)),
    "utf8"
  );
  assert.equal(source.includes("Echo:"), false, "the chat service echoes the user again");
  assert.equal(source.includes("wire LangChain"), false);
});
```

- [ ] **Step 2: Run the test to verify it fails**

Run from `backend/services/chat`: `node --test controllers/chatController.test.mjs`

Expected: FAIL with `isAgentWrite` is not exported.

- [ ] **Step 3: Write the implementation**

In `backend/services/chat/controllers/chatController.js`, add above `addMessage`:

```javascript
// Only the agent service may write a message. The gateway strips
// `x-from-agent` from every browser request, so a signed-in browser cannot
// forge it (sub-project 1). A browser that posts here gets 403 instead of
// a fabricated assistant reply.
export function isAgentWrite(req) {
  return Boolean(req.headers["x-from-agent"]);
}
```

and replace `addMessage` with:

```javascript
export const addMessage = async (req, res) => {
  const session = await getUserFromSession(req);
  if (!session) return res.status(401).json({ message: "Not authenticated" });
  if (!isAgentWrite(req)) {
    return res.status(403).json({
      message: "Messages are sent through /agent/run.",
      code: "FORBIDDEN",
      retryable: false,
    });
  }
  const conv = await Conversation.findOne({ _id: req.params.id, userId: session.userId });
  if (!conv) return res.status(404).json({ message: "Conversation not found" });
  const { content } = req.body;
  if (!content) return res.status(400).json({ message: "content is required" });

  const role = req.headers["x-role"] || "user";
  const artifacts = req.body.artifacts || [];
  const userMsg = await Message.create({ conversationId: conv._id, role, content, artifacts });
  conv.updatedAt = new Date();
  if (conv.title === "New chat" && content.length < 50 && role === "user") conv.title = content.slice(0, 50);
  await conv.save();
  return res.status(201).json({ userMsg });
};
```

The stub assistant reply (`Echo: ${content} (wire LangChain here)`) is gone: the agent service sends the assistant message itself, in a second call that also carries `x-from-agent`.

- [ ] **Step 4: Run the test to verify it passes**

Run: `node --test controllers/chatController.test.mjs`

Expected: 3 pass, 0 fail.

- [ ] **Step 5: Commit**

```bash
git add backend/services/chat/controllers/chatController.js backend/services/chat/controllers/chatController.test.mjs
git commit -m "feat(chat): close the direct message route that echoed the user"
```

## Task 7: The chat and auth services validate their input

**Files:**
- Create: `backend/services/chat/schemas.js`
- Test: `backend/services/chat/schemas.test.mjs`
- Modify: `backend/services/chat/routes/chat.js`
- Modify: `backend/services/chat/controllers/chatController.js` (the `x-role` guard)
- Test: `backend/services/chat/controllers/chatController.test.mjs` (the `x-role` guard)
- Modify: `backend/services/chat/package.json` (add `zod`, add a `test` script)
- Create: `backend/services/auth/schemas.js`
- Test: `backend/services/auth/schemas.test.mjs`
- Modify: `backend/services/auth/routes/auth.js`
- Modify: `backend/services/auth/package.json` (add `zod`, add a `test` script)

**Interfaces:**
- Consumes: `validate` (Task 1).
- Produces: `chatSchemas` from `backend/services/chat/schemas.js` and `authSchemas` from `backend/services/auth/schemas.js`.

- [ ] **Step 1: Write the failing tests**

`backend/services/chat/schemas.test.mjs`:

```javascript
import { test } from "node:test";
import assert from "node:assert/strict";
import { chatSchemas } from "./schemas.js";

const ok = (schema, value) => {
  const result = schema.safeParse(value);
  assert.equal(result.success, true, JSON.stringify(result.error?.issues));
  return result.data;
};
const bad = (schema, value) => {
  const result = schema.safeParse(value);
  assert.equal(result.success, false, `expected ${JSON.stringify(value)} to be rejected`);
  return result.error.issues;
};

test("a new conversation with a title is accepted", () => {
  assert.equal(ok(chatSchemas.createConversation.body, { title: "New chat" }).title, "New chat");
});

test("a conversation with no title is accepted", () => {
  assert.equal(ok(chatSchemas.createConversation.body, {}).title, undefined);
});

test("an over-long conversation title is rejected", () => {
  assert.ok(bad(chatSchemas.createConversation.body, { title: "x".repeat(201) }).length > 0);
});

test("a malformed conversation id is rejected", () => {
  assert.ok(bad(chatSchemas.conversationId.params, { id: "not-an-id" }).length > 0);
});

test("a valid conversation id is accepted", () => {
  assert.equal(ok(chatSchemas.conversationId.params, { id: "6a909b8f7438323b11ae7603" }).id, "6a909b8f7438323b11ae7603");
});

test("a build prompt is accepted and a long one is rejected", () => {
  ok(chatSchemas.createBuild.body, { prompt: "build me a landing page" });
  assert.ok(bad(chatSchemas.createBuild.body, { prompt: "x".repeat(20001) }).length > 0);
});

test("a build file list over 50 items is rejected", () => {
  const files = Array.from({ length: 51 }, (_, i) => ({ name: `f${i}.html`, content: "x" }));
  assert.ok(bad(chatSchemas.createBuild.body, { prompt: "p", files }).length > 0);
});

test("a build file over 1,000,000 characters is rejected", () => {
  assert.ok(bad(chatSchemas.createBuild.body, { prompt: "p", files: [{ name: "a.html", content: "x".repeat(1000001) }] }).length > 0);
});

test("unknown keys are dropped from a build body", () => {
  const body = ok(chatSchemas.createBuild.body, { prompt: "p", userId: "attacker" });
  assert.equal(body.userId, undefined);
});

// The message route is agent-only (§3.4), but the spec still bounds what the
// agent may store (§4.2 row 2): content 1-1,000,000 and artifact limits.
test("a message body with content is accepted", () => {
  assert.equal(ok(chatSchemas.addMessage.body, { content: "hello" }).content, "hello");
});

test("a message body with no content is rejected", () => {
  assert.ok(bad(chatSchemas.addMessage.body, {}).length > 0);
});

test("a message over 1,000,000 characters is rejected", () => {
  assert.ok(bad(chatSchemas.addMessage.body, { content: "x".repeat(1000001) }).length > 0);
});

test("more than 10 artifacts is rejected", () => {
  const artifacts = Array.from({ length: 11 }, () => ({ id: 1, type: "project", files: [] }));
  assert.ok(bad(chatSchemas.addMessage.body, { content: "c", artifacts }).length > 0);
});

test("a message artifact over 1,000,000 characters is rejected", () => {
  const artifacts = [{ id: 1, type: "project", files: [{ name: "a.html", content: "x".repeat(1000001) }] }];
  assert.ok(bad(chatSchemas.addMessage.body, { content: "c", artifacts }).length > 0);
});
```

`backend/services/auth/schemas.test.mjs`:

```javascript
import { test } from "node:test";
import assert from "node:assert/strict";
import { authSchemas } from "./schemas.js";

test("a google id token is accepted", () => {
  // `body` is a schema, not a parsed value: the token is only reachable
  // through a parse, so this asserts on the parse result.
  const result = authSchemas.googleLogin.body.safeParse({ idToken: "abc.def.ghi" });
  assert.equal(result.success, true);
  assert.equal(result.data.idToken, "abc.def.ghi");
});

test("a missing id token is rejected", () => {
  const result = authSchemas.googleLogin.body.safeParse({});
  assert.equal(result.success, false);
});

test("an over-long id token is rejected", () => {
  const result = authSchemas.googleLogin.body.safeParse({ idToken: "x".repeat(8193) });
  assert.equal(result.success, false);
});
```

Also append to `backend/services/chat/controllers/chatController.test.mjs` — it already has a
tripwire pattern that replaces `Conversation.findOne` and `Message.create`; reuse it:

```javascript
test("an x-role other than user or assistant is refused before any write", async () => {
  const realFindOne = Conversation.findOne;
  const realCreate = Message.create;
  let lookedUp = false;
  let wrote = false;
  Conversation.findOne = async () => {
    lookedUp = true;
    return { _id: "c1", title: "New chat", save: async () => {} };
  };
  Message.create = async () => {
    wrote = true;
    return {};
  };
  try {
    const req = {
      headers: { "x-user-id": "u1", "x-from-agent": "true", "x-role": "admin" },
      params: { id: "6a909b8f7438323b11ae7603" },
      body: { content: "hello" },
      // The handler reads the parsed body (spec §4.1), so the route's
      // `validate` output must be present even in a unit test.
      valid: {
        body: { content: "hello" },
        params: { id: "6a909b8f7438323b11ae7603" },
      },
    };
    const res = {
      statusCode: 0,
      body: null,
      status(code) {
        this.statusCode = code;
        return this;
      },
      json(body) {
        this.body = body;
        return this;
      },
    };

    await addMessage(req, res);

    assert.equal(res.statusCode, 400);
    assert.equal(res.body.code, "INVALID_INPUT");
    assert.equal(res.body.issues?.[0]?.path, "x-role");
    assert.equal(wrote, false, "a message was written with an invalid role");
  } finally {
    Conversation.findOne = realFindOne;
    Message.create = realCreate;
  }
});
```

- [ ] **Step 2: Run the tests to verify they fail**

Run from `backend/services/chat`: `node --test schemas.test.mjs`
Run from `backend/services/auth`: `node --test schemas.test.mjs`

Expected: FAIL with `Cannot find module './schemas.js'`.

- [ ] **Step 3: Install zod in both services, add test scripts, and drop the unused jsonwebtoken**

```bash
cd backend/services/chat && npm install zod@^4.6.7 && npm uninstall jsonwebtoken
cd backend/services/auth && npm install zod@^4.6.7
```

`jsonwebtoken` is removed from the chat service because it has been unused since sub-project 1 (Task 4 of that plan removed the per-service JWT verification). The agent service has the same unused dependency; remove it there too:

```bash
cd backend/services/agent && npm uninstall jsonwebtoken
```

Verify no source file still imports it:

```bash
git grep -n "jsonwebtoken" -- backend/services/chat backend/services/agent
```

Expected: no output.

Add `"test": "node --test"` to the chat service's `scripts` block. The auth service already has one.

- [ ] **Step 4: Write the chat schemas**

`backend/services/chat/schemas.js`:

```javascript
// Request schemas for the chat service (spec §4.2).
//
// The chat service stores what the agent service sends it. It never trusts
// a browser: the gateway strips `x-from-agent`, so only the agent service
// can reach the message-writing route.

import { z } from "zod";

const MAX_TITLE = 200;
const MAX_PROMPT = 20000;
const MAX_CONTENT = 1000000;
const MAX_FILES = 50;

const objectId = z.string().regex(/^[0-9a-f]{24}$/i, "must be a 24-character hex id");

const buildFile = z.object({
  name: z.string().min(1).max(200),
  content: z.string().max(MAX_CONTENT),
});

export const chatSchemas = {
  createConversation: {
    body: z.object({
      title: z.string().max(MAX_TITLE).optional(),
    }),
  },
  conversationId: {
    params: z.object({ id: objectId }),
  },
  createBuild: {
    body: z.object({
      prompt: z.string().min(1).max(MAX_PROMPT),
      files: z.array(buildFile).max(MAX_FILES).optional(),
      modelUsed: z.string().max(MAX_TITLE).optional(),
      title: z.string().max(MAX_TITLE).optional(),
    }),
  },
  // The agent service writes a message with the assistant's artifacts
  // attached. The artifact shape is the same as a build's files.
  addMessage: {
    body: z.object({
      content: z.string().min(1).max(MAX_CONTENT),
      artifacts: z
        .array(
          z.object({
            id: z.number().optional(),
            type: z.string().max(50).optional(),
            files: z.array(buildFile).max(MAX_FILES).optional(),
          })
        )
        .max(10)
        .optional(),
    }),
  },
};
```

- [ ] **Step 5: Write the auth schemas**

`backend/services/auth/schemas.js`:

```javascript
// Request schemas for the auth service (spec §4.2).
//
// A Google ID token is a few kilobytes at most. The cap stops a caller from
// using the sign-in route as free storage.

import { z } from "zod";

export const authSchemas = {
  googleLogin: {
    body: z.object({
      idToken: z.string().min(1).max(8192),
    }),
  },
};
```

- [ ] **Step 6: Wire the chat routes**

In `backend/services/chat/routes/chat.js`, replace the file with:

```javascript
import express from "express";
import { listConversations, createConversation, deleteConversation, getMessages, addMessage } from "../controllers/chatController.js";
import { listBuildSessions, createBuildSession, getBuildSession, deleteBuildSession } from "../controllers/buildSessionController.js";
import { validate } from "../../../shared/http/validate.mjs";
import { chatSchemas } from "../schemas.js";

const router = express.Router();

router.get("/api", (req, res) => res.json({ message: "Hello from Chat" }));

router.get("/conversations", listConversations);
router.post("/conversations", validate(chatSchemas.createConversation), createConversation);
router.delete("/conversations/:id", validate(chatSchemas.conversationId), deleteConversation);
router.get("/conversations/:id/messages", validate(chatSchemas.conversationId), getMessages);
router.post(
  "/conversations/:id/messages",
  validate({ params: chatSchemas.conversationId.params, body: chatSchemas.addMessage.body }),
  addMessage
);

// Build sessions - same shape as conversations but for the IDE view.
// Frontend list omits `files` (see controller comment).
router.get("/builds", listBuildSessions);
router.post("/builds", validate(chatSchemas.createBuild), createBuildSession);
router.get("/builds/:id", validate(chatSchemas.conversationId), getBuildSession);
router.delete("/builds/:id", validate(chatSchemas.conversationId), deleteBuildSession);

export default router;
```

The `POST /conversations/:id/messages` route validates the id and the body. The body is written
by the agent service, which sends `{ content, artifacts }`; §4.2 bounds it (`content` 1-1,000,000,
artifact limits), so it is validated here rather than trusted.

**Every handler that the route validates must read `req.valid`** (spec §4.1: "handlers read from
there", and "a body carrying `userId` or `role` never reaches a handler"). Three handlers still
read raw `req.body` today; switch them in the same commit:

- `chatController.createConversation` → `const { title } = req.valid.body;`
- `chatController.addMessage` → `const { content, artifacts } = req.valid.body;` (drop the separate
  `req.body.artifacts || []` line)
- `buildSessionController.createBuildSession` → `const { prompt, files, modelUsed, title } = req.valid.body;`

Nothing stored is lost. `Message`'s artifact schema is `{ id, type, files: [{ name, content }] }`
(`backend/services/chat/models/Message.js:4`) and the request schema covers exactly those fields;
`BuildSession` stores `title`, `prompt`, `modelUsed`, `files`, all of which `createBuild` covers.
And `modelUsed` was **never** persisted on a message artifact in the first place — the
model has no such path and Mongoose's strict mode drops it — so the earlier "validation would strip
`modelUsed`" concern was mistaken. The frontend reads `modelUsed` from the agent's response
(`Chat.jsx:265`), not from a stored message.

The route also constrains the `x-role` header (spec §4.2: `user` or `assistant`). A bad value
would otherwise reach the `Message` model's `role` enum and surface as a 500. Add this guard to
`backend/services/chat/controllers/chatController.js`, immediately after the `role` line in
`addMessage`:

```javascript
  if (role !== "user" && role !== "assistant") {
    return res.status(400).json({
      message: "x-role must be user or assistant",
      code: "INVALID_INPUT",
      retryable: false,
      // §4.1's error body names the offending field. `x-role` is a header, so
      // it is reported here rather than through `validate`'s schema issues.
      issues: [{ path: "x-role", message: "must be user or assistant" }],
    });
  }
```

It sits after the 403, so a browser request is still refused with `FORBIDDEN` regardless of what
it sends, and it sits before every write.

The `x-role` test below must also build `req.valid`, because the controller now reads it. Add
`valid: { body: reqBody, params: { id: "6a909b8f7438323b11ae7603" } }` to the request object and
assert `res.body.issues?.[0]?.path === "x-role"`.

- [ ] **Step 7: Wire the auth route**

In `backend/services/auth/routes/auth.js`, replace the file with:

```javascript
import express from "express";
import { googleLogin, logout, me } from "../controllers/authController.js";
import { validate } from "../../../shared/http/validate.mjs";
import { authSchemas } from "../schemas.js";

const router = express.Router();

// Sanity check (reachable via gateway at /auth/api)
router.get("/api", (req, res) => {
  res.json({ message: "Hello from Auth" });
});

// Google sign-in: frontend sends { idToken } from "Continue with Google"
router.post("/google", validate(authSchemas.googleLogin), googleLogin);

// Session management (cookie + Redis)
router.post("/logout", logout);
router.get("/me", me);

export default router;
```

- [ ] **Step 8: Run the tests**

Run from `backend/services/chat`: `npm test`
Run from `backend/services/auth`: `npm test`

Expected: 0 fail in both. The chat run discovers two files — 14 schema tests plus 5 controller
tests (4 existing plus the new `x-role` test) = 19. Auth is 3.

If `npm test` in chat picks up no controller test, check that `node --test` is discovering
`controllers/chatController.test.mjs`; the script is `"test": "node --test"` and discovery is
recursive from the service root.

- [ ] **Step 9: Commit**

```bash
git add backend/services/chat/schemas.js backend/services/chat/schemas.test.mjs backend/services/chat/routes/chat.js backend/services/chat/controllers/chatController.js backend/services/chat/controllers/chatController.test.mjs backend/services/chat/package.json backend/services/chat/package-lock.json backend/services/auth/schemas.js backend/services/auth/schemas.test.mjs backend/services/auth/routes/auth.js backend/services/auth/package.json backend/services/auth/package-lock.json backend/services/agent/package.json backend/services/agent/package-lock.json
git commit -m "feat(services): validate chat and auth input at the route"
```

## Task 8: Body limits, the JSON error handler, and the Cookbook models

**Files:**
- Modify: `backend/services/chat/index.js:14-15`
- Modify: `backend/services/agent/index.js:13-14`
- Modify: `backend/services/auth/index.js:17-18`
- Modify: `backend/services/cookbook/app.py` (two pydantic models)
- Modify: `backend/services/cookbook/test_download_cap.py` (new checks)
- Modify: `backend/services/agent/config/multer.js:26-32` (the upload-type rejection needs a status and a code)
- Modify: `backend/gateway/index.js:81-85` (the proxy must not buffer the request body)
- Modify: `backend/shared/http/errorHandler.mjs:43-49` (a rate limit must keep `resetIn`/`agent`/`limit`)
- Test: `backend/shared/http/errorHandler.test.mjs` (the rate-limit fields)

**Interfaces:**
- Consumes: `errorHandler` (Task 2).
- Produces: every Node service answers JSON errors; every service caps its request body.

- [ ] **Step 1: Write the failing test**

Append to `backend/services/cookbook/test_download_cap.py`:

Append to `backend/services/cookbook/test_download_cap.py`, immediately before the final `raise SystemExit(0 if all(results) else 1)` line:

```python
# --- Input validation (spec §4.5) -------------------------------------
# The two handlers that took a bare `dict` body get real pydantic models, so
# FastAPI answers 422 with the field name instead of the handler's own 400.
#
# POST /serve/active writes the active model, so the previous value is
# restored afterwards: the live stack must not be left pointing at a model
# that does not exist.

active_before = cookbook._ACTIVE_PATH.read_text(encoding="utf-8") if cookbook._ACTIVE_PATH.exists() else None

r = client.post("/serve/active", json={})
results.append(check("POST /serve/active with no name is refused",
                     r.status_code == 422 and "name" in str(r.json()), f"HTTP {r.status_code}"))

r = client.post("/serve/active", json={"name": "cb-model-x"})
results.append(check("POST /serve/active with a name is accepted",
                     r.status_code == 200, f"HTTP {r.status_code}"))

r = client.post("/serve/some-model/config", json={"backend": "not-a-backend"})
results.append(check("POST /serve/{name}/config with a bad backend is refused",
                     r.status_code == 422 and "backend" in str(r.json()), f"HTTP {r.status_code}"))

r = client.post("/serve/some-model/config", json={"backend": "ollama", "port": 99999})
results.append(check("POST /serve/{name}/config with an out-of-range port is refused",
                     r.status_code == 422 and "port" in str(r.json()), f"HTTP {r.status_code}"))

if active_before is None:
    if cookbook._ACTIVE_PATH.exists():
        cookbook._ACTIVE_PATH.unlink()
else:
    cookbook._ACTIVE_PATH.write_text(active_before, encoding="utf-8")
```

Also append to `backend/shared/http/errorHandler.test.mjs` — it already has a `run(err)` helper:

```javascript
// A rate limit carries three extra fields (spec §3.1). The chat view shows
// "wait N seconds" from resetIn, so dropping them turns a useful answer into
// a bare 429.
test("a rate limit keeps resetIn, agent and limit", async () => {
  const res = await run({
    status: 429,
    code: "RATE_LIMITED",
    message: "Rate limit reached for coding",
    retryable: true,
    resetIn: 42,
    agent: "coding",
    limit: 20,
  });
  assert.equal(res.statusCode, 429);
  assert.equal(res.body.code, "RATE_LIMITED");
  assert.equal(res.body.retryable, true);
  assert.equal(res.body.resetIn, 42);
  assert.equal(res.body.agent, "coding");
  assert.equal(res.body.limit, 20);
});
```

- [ ] **Step 2: Run the test to verify it fails**

Run from the repo root: `docker compose exec -T cookbook python test_download_cap.py`
Run from the repo root: `node --test backend/shared/http/errorHandler.test.mjs`

Expected: the new Cookbook checks FAIL — today `POST /serve/active` with `{}` returns 400 "name is required" (not 422) and `POST /serve/x/config` with a bad backend returns 400 (not 422). The script exits 1. The new error-handler test FAILS because the pass-through drops the three extra fields.

- [ ] **Step 3: Add the pydantic models**

In `backend/services/cookbook/app.py`, add after the `ServeRequest` class:

```python
class SetActiveRequest(BaseModel):
    """Body for POST /serve/active. A model name from the registry."""
    name: str = Field(min_length=1, max_length=200)


class SetRunConfigRequest(BaseModel):
    """Body for POST /serve/{name}/config.

    Only the keys the run-config UI sends are accepted. `options` holds the
    per-flag values; unknown flags are still filtered by the handler so the
    UI can report them.
    """
    backend: str = Field(default="ollama", max_length=32)
    port: int = Field(default=8000, ge=1, le=65535)
    options: dict = Field(default_factory=dict)
```

and add `from pydantic import BaseModel, Field` to the imports (the file already imports `BaseModel`; check the exact line and extend it).

Then change the two handlers:

```python
@app.post("/serve/active")
def set_active(req: SetActiveRequest):
    name = req.name.strip()
    if not name:
        raise HTTPException(400, "name is required")
    _ACTIVE_PATH.write_text(json.dumps({"name": name}), encoding="utf-8")
    return {"ok": True, "name": name}
```

```python
@app.post("/serve/{name}/config")
def set_run_config(name: str, req: SetRunConfigRequest):
    backend = (req.backend or "ollama").lower()
    if backend not in BACKENDS:
        raise HTTPException(400, f"backend must be one of {BACKENDS}")
    port = int(req.port)
    options, rejected = {}, []
    for k, v in (req.options or {}).items():
        if k in _SCHEMA_KEYS:
            options[k] = v
        else:
            rejected.append(k)
    reg = _load_registry()
    entry = reg.get(name, {})
    entry["config"] = {"backend": backend, "port": port, "options": options}
    reg[name] = entry
    _save_registry(reg)
    return {"ok": True, "config": _run_config(name), "rejected": rejected}
```

Note the pydantic models reject a bad port before the handler runs, so the old `try: int(...)` block is gone.

- [ ] **Step 4: Run the test to verify it passes**

Run: `docker compose up -d --build cookbook && docker compose exec -T cookbook python test_download_cap.py`

Expected: every check PASS, including the four new ones, and the script exits 0.

- [ ] **Step 5: Cap the request bodies and register the JSON error handler**

In `backend/services/chat/index.js`, replace the two body-parser lines with:

```javascript
// A request body over 5 MB is refused by the service with a JSON 413, not
// buffered. The gateway forwards the body unparsed (Step 8), so this is the
// only limit that answers on a large body.
app.use(express.json({ limit: '5mb' }));
app.use(express.urlencoded({ limit: '5mb', extended: true }));
```

and add before `app.listen`:

```javascript
import { errorHandler } from "../../shared/http/errorHandler.mjs";
```

```javascript
// One JSON error shape for every failure (spec §4.4). Registered last, so
// it sees everything the routes and the body parser threw.
app.use(errorHandler);
```

In `backend/services/agent/index.js`, the same two changes, with `5mb`.

In `backend/services/auth/index.js`, the same two changes, but with `64kb`:

```javascript
// A Google ID token is a few kilobytes. 64 KB is generous and still small.
app.use(express.json({ limit: '64kb' }));
app.use(express.urlencoded({ limit: '64kb', extended: true }));
```

Each service's import line is `import { errorHandler } from "../../shared/http/errorHandler.mjs";` (chat, agent and auth are all two levels below `backend/`).

- [ ] **Step 6: Keep a rate limit's extra fields**

`backend/shared/http/errorHandler.mjs:43-49` builds `{ message, code, retryable }` for a passed-through error and drops everything else. Spec §3.1 gives `RATE_LIMITED` three more fields. Thread them through when, and only when, they exist:

```javascript
  if (err?.status && err?.code && PASSTHROUGH_CODES.has(err.code)) {
    const body = {
      message: err.message,
      code: err.code,
      retryable: err.retryable === true,
    };
    if (err.resetIn !== undefined) body.resetIn = err.resetIn;
    if (err.agent !== undefined) body.agent = err.agent;
    if (err.limit !== undefined) body.limit = err.limit;
    return res.status(err.status).json(body);
  }
```

- [ ] **Step 7: Give the upload type rejection its error code**

`backend/services/agent/config/multer.js:26-32` rejects an unsupported MIME type with a bare `new Error(...)`. The shared error handler recognises body-parser and multer failures by `type` or `code`, so a bare error falls through to a 500 `INTERNAL` — but spec §4.4 says an unsupported upload type is a 400 `INVALID_INPUT`. Give the rejection a status and a code:

```javascript
const fileFilter = (req, file, cb) => {
  if (ACCEPTED[file.mimetype] || file.mimetype.startsWith("image/")) {
    cb(null, true);
  } else {
    const err = new Error(`Unsupported type: ${file.mimetype}. Allowed: PDF, PPTX, image.`);
    // The shared error handler passes a status+code error through unchanged,
    // so an unsupported upload is a 400 and not a 500.
    err.status = 400;
    err.code = "INVALID_INPUT";
    cb(err, false);
  }
};
```

- [ ] **Step 8: Check the gateway's proxy body limit**

Read `backend/gateway/index.js:81-85`. `express-http-proxy` buffers the request body itself with a default limit of `1mb` (`resolveOptions.js:44`), and the proxy's error path returns Express's HTML error page, not JSON. A live check confirms this: a 2 MB upload through the gateway returns `413 text/html` and malformed JSON returns `400 text/html`.

Fix it in the gateway: set `parseReqBody: false` so the proxy streams the request instead of buffering it, and let the service's own limit and error handler decide. The proxy then never produces a body-limit error of its own.

This was verified against the installed `express-http-proxy@2.1.2` before the change was planned: with `parseReqBody: false` a JSON body and a multipart body both still reach the upstream service with their content type and content length intact.

```javascript
const px = (target, prefix) => proxy(target, {
  proxyReqPathResolver: (req) => req.originalUrl.replace(prefix, "") || "/",
  proxyReqOptDecorator: sanitize,
  // The proxy must not buffer the body: it would apply its own 1 MB limit
  // and answer with an HTML error page. Each service caps its own body and
  // answers with JSON (spec §4.3).
  parseReqBody: false,
});
```

- [ ] **Step 9: Verify the change end to end**

Run: `docker compose up -d --build` then the live script from Task 11.

Expected: a 2 MB upload succeeds (the agent service's multer limit is 10 MB) and malformed JSON returns `400` with `application/json`.

- [ ] **Step 10: Commit**

```bash
git add backend/services/chat/index.js backend/services/agent/index.js backend/services/auth/index.js backend/services/agent/config/multer.js backend/services/cookbook/app.py backend/services/cookbook/test_download_cap.py backend/gateway/index.js backend/shared/http/errorHandler.mjs backend/shared/http/errorHandler.test.mjs
git commit -m "feat(services): cap request bodies and answer every failure as JSON"
```

## Task 9: The frontend shows the real error

**Files:**
- Create: `frontend/src/agentError.js`
- Test: `frontend/scripts/agent-error.test.mjs`
- Modify: `frontend/src/components/Chat.jsx`
- Modify: `frontend/src/components/BuildView.jsx`
- Modify: `frontend/src/slices/chatSlice.js`
- Modify: `frontend/package.json` (add a `test:errors` script)

**Interfaces:**
- Consumes: the error body `{ message, code, retryable }` and `resetIn` from the server.
- Produces: `describeAgentError(err)` → `{ text, retryable, code, status, resetIn }`.

- [ ] **Step 1: Write the failing test**

`frontend/scripts/agent-error.test.mjs`:

```javascript
import { test } from "node:test";
import assert from "node:assert/strict";
import { describeAgentError } from "../src/agentError.js";

const fromServer = (status, data) => ({ response: { status, data } });

test("a typed 503 is retryable and keeps the server's message", () => {
  const out = describeAgentError(fromServer(503, {
    message: "No coding model is available right now.",
    code: "MODEL_UNAVAILABLE",
    retryable: true,
  }));
  assert.equal(out.text, "No coding model is available right now.");
  assert.equal(out.retryable, true);
  assert.equal(out.code, "MODEL_UNAVAILABLE");
  assert.equal(out.status, 503);
  // A 503 means the agent had already stored the prompt before it ran.
  assert.equal(out.stored, true);
});

test("a 400 is not retryable and stored nothing", () => {
  const out = describeAgentError(fromServer(400, {
    message: "Invalid input",
    code: "INVALID_INPUT",
    retryable: false,
  }));
  assert.equal(out.retryable, false);
  assert.equal(out.code, "INVALID_INPUT");
  assert.equal(out.stored, false);
});

test("a rate limit keeps its wait time and stored nothing", () => {
  const out = describeAgentError(fromServer(429, {
    message: "Too many requests.",
    code: "RATE_LIMITED",
    retryable: true,
    resetIn: 42,
  }));
  assert.equal(out.retryable, true);
  assert.equal(out.resetIn, 42);
  assert.equal(out.text, "Too many requests. (wait 42s)");
  // The limiter runs before the store, so a retry must save the prompt.
  assert.equal(out.stored, false);
});

test("a rate limit whose message already names the wait does not repeat it", () => {
  const out = describeAgentError(fromServer(429, {
    message: "Rate limit exceeded for chat: 20 requests per minute. Try again in 42s.",
    code: "RATE_LIMITED",
    retryable: true,
    resetIn: 42,
  }));
  assert.equal(out.text, "Rate limit exceeded for chat: 20 requests per minute. Try again in 42s.");
  assert.equal(out.text.match(/42s/g).length, 1);
});

test("a 413 with no body names the size problem", () => {
  const out = describeAgentError(fromServer(413, undefined));
  assert.equal(out.text, "That request was too large.");
  assert.equal(out.retryable, false);
});

test("a gateway fault with no body is retryable", () => {
  const out = describeAgentError(fromServer(502, undefined));
  assert.equal(out.text, "The service answered badly. Try again.");
  assert.equal(out.retryable, true);
});

test("a network failure with no response is retryable and stored nothing", () => {
  const out = describeAgentError({ message: "Network Error" });
  assert.equal(out.text, "Network Error");
  assert.equal(out.retryable, true);
  // The request may never have reached the agent, so the retry must store.
  assert.equal(out.stored, false);
});

test("a response with no body still produces a usable message", () => {
  const out = describeAgentError(fromServer(500, undefined));
  assert.equal(out.text, "Something went wrong.");
  assert.equal(out.retryable, false);
  assert.equal(out.stored, true);
});
```

- [ ] **Step 2: Run the test to verify it fails**

Run from `frontend`: `node --test scripts/agent-error.test.mjs`

Expected: FAIL with `Cannot find module '../src/agentError.js'`.

- [ ] **Step 3: Write the implementation**

`frontend/src/agentError.js`:

```javascript
// Turns a failed request into what the user needs to see (spec §3.5).
//
// Every backend failure now answers `{ message, code, retryable }`. This
// reads that shape and falls back to the status when a body is missing, so
// an old or unexpected response still produces a readable line instead of
// an empty bubble.

const FALLBACKS = {
  400: "That request was not valid.",
  403: "You are not allowed to do that.",
  404: "That item no longer exists.",
  413: "That request was too large.",
  429: "Too many requests. Wait a moment and try again.",
  502: "The service answered badly. Try again.",
  503: "The service is unavailable right now.",
  504: "The service took too long to answer. Try again.",
};

export function describeAgentError(err) {
  const status = err?.response?.status ?? 0;
  const data = err?.response?.data;

  // A 429 body carries resetIn; a validation body carries issues.
  const message = typeof data?.message === "string" ? data.message : null;
  const resetIn = typeof data?.resetIn === "number" ? data.resetIn : null;
  const code = typeof data?.code === "string" ? data.code : null;

  let text = message || (status ? FALLBACKS[status] : null) || err?.message || "Something went wrong.";
  // The rate limiter's own text already ends "Try again in 42s."; appending
  // the wait again would print it twice. Only add it when the seconds are
  // not already in the sentence.
  if (resetIn !== null && !text.includes(`${resetIn}s`)) {
    text = `${text} (wait ${resetIn}s)`;
  }

  // The server says whether a retry can help. Without that answer, a
  // network failure, a rate limit and a gateway fault are worth retrying
  // and a client error is not.
  const retryable =
    typeof data?.retryable === "boolean"
      ? data.retryable
      : status === 0 || status === 429 || status === 502 || status === 503 || status === 504;

  // Did the agent already store the user's prompt? It stores it after the
  // rate-limit check and before it runs (agentController.js:90-111). A rate
  // limit, a validation refusal and a connection that never got an answer all
  // happen before that, so a retry must let the agent store; a failure after
  // the call was handled must not store it twice.
  const stored = status !== 0 && status !== 400 && status !== 403 && status !== 413 && status !== 429;

  return { text, retryable, code, status, resetIn, stored };
}
```

- [ ] **Step 4: Run the test to verify it passes**

Run: `node --test scripts/agent-error.test.mjs`

Expected: 10 pass, 0 fail.

- [ ] **Step 5: Add the test script**

In `frontend/package.json`, add to `scripts`:

```json
    "test:errors": "node --test scripts/agent-error.test.mjs",
```

- [ ] **Step 6: Store errors separately in the chat slice**

The chat slice stores messages per conversation. An error is not a message: it must not be sent to the server and must not be re-sent on retry. Add a separate slice of errors.

In `frontend/src/slices/chatSlice.js`, add to `initialState`:

```javascript
    errors: {}, // { [conversationId]: { text, retryable, code, prompt } }
```

and add these reducers:

```javascript
    setError: (state, action) => {
      const { conversationId, error } = action.payload;
      state.errors[conversationId] = error;
    },
    clearError: (state, action) => {
      // The call site is `dispatch(clearError(activeId))`, so the payload is
      // the id itself — not an object. A `{ conversationId }` payload would
      // delete `state.errors[undefined]` and leave the panel on screen.
      delete state.errors[action.payload];
    },
```

and extend the export line:

```javascript
export const { setConversations, setActiveId, setMessages, addConversation, addMessages, updateConversationTitle, removeConversation, setView, setError, clearError } =
  chatSlice.actions;
```

Also make `removeConversation` drop the conversation's error. Do **not** replace the whole reducer —
it currently removes the conversation from `state.conversations` and clears `activeId`, and both
must stay. Add one line to the existing body, after `delete state.messages[id];`:

```javascript
      delete state.errors[id];
```

The reducer then reads:

```javascript
    removeConversation: (state, action) => {
      const id = action.payload;
      state.conversations = state.conversations.filter((c) => c._id !== id);
      if (state.activeId === id) state.activeId = null;
      delete state.messages[id];
      delete state.errors[id];
    },
```

`addMessages` must also tolerate a missing message, because a failed turn adds the user's message without an assistant reply, and a retry adds the assistant reply without a second user message. Replace it with:

```javascript
    addMessages: (state, action) => {
      const { conversationId, userMsg, assistantMsg } = action.payload;
      if (!state.messages[conversationId]) state.messages[conversationId] = [];
      if (userMsg) state.messages[conversationId].push(userMsg);
      if (assistantMsg) state.messages[conversationId].push(assistantMsg);
    },
```

- [ ] **Step 7: Render the error in the chat view**

In `frontend/src/components/Chat.jsx`:

1. Import the new pieces:

```javascript
import { describeAgentError } from "../agentError";
```

and add `setError, clearError` to the `chatSlice` import.

2. **Move the request body out of the `try` block first.** `handleSend` builds `const body = { ... }` inside `try` today, and the new `catch` reads `body.model`, `body.fileName` and `body.fileType`. A `const` declared inside a `try` block is not in scope in the matching `catch`, so leaving it there makes the error path throw a `ReferenceError` and the panel never renders. Hoist the construction above `try`, so the function reads:

```javascript
    setSending(true);
    const body = {
      prompt: content,
      conversationId: activeId,
      agent,
      ...(upload ? { fileName: upload.fileName, fileType: upload.fileType } : {}),
    };
    if (agent === "local" && selectedLocalModel !== "auto") body.model = selectedLocalModel;
    try {
      const agentRes = await api.post("/agent/run", body);
      // ... unchanged ...
```

3. In `handleSend`, replace the `catch` block (currently `console.error("agent error:", e); ... dispatch(addMessages({ conversationId: activeId, userMsg, assistantMsg })); toast.error("Request failed", serverMsg || e.message);`) with:

```javascript
    } catch (e) {
      console.error("agent error:", e);
      // Keep the user's message on screen. The agent stores it before it runs,
      // so for a model failure it already exists in the transcript; for a
      // request refused before that (400/403/413/429) it was never stored, so
      // the bubble is local only. The reply is never shown as an assistant
      // answer. `status` is kept because a rate-limited retry must store the
      // prompt the first refusal skipped.
      const info = describeAgentError(e);
      dispatch(addMessages({
        conversationId: activeId,
        userMsg: { _id: `u-${Date.now()}`, role: "user", content, createdAt: new Date().toISOString() },
      }));
      dispatch(setError({
        conversationId: activeId,
        error: {
          text: info.text,
          retryable: info.retryable,
          code: info.code,
          status: info.status,
          stored: info.stored,
          prompt: content,
          agent,
          model: body.model,
          fileName: body.fileName,
          fileType: body.fileType,
        },
      }));
      toast.error("Request failed", info.text);
    }
```

The user message **is** dispatched locally on failure, and that is deliberate: nothing refetches the list in the catch, so without it the prompt would vanish from the screen. For a model failure the agent already stored it, but the local copy is replaced by the server's list on the next refetch, so it cannot double. For a request refused before the agent ran (400/403/413) it was never stored, the bubble is local only, and no Retry control appears because those failures are not retryable.

`describeAgentError` also answers whether the agent stored the prompt: it stores it after the rate-limit check and before it runs, so a 429, a validation refusal or a connection that never got an answer did not store, and the retry must let it store. That is what `stored` is for; without it a rate-limited retry would skip the store it never performed and the transcript would keep the answer without the question.

4. Add a retry handler next to `handleSend`:

```javascript
  const handleRetry = async () => {
    const error = errors[activeId];
    if (!error) return;
    setSending(true);
    try {
      const res = await api.post("/agent/run", {
        prompt: error.prompt,
        conversationId: activeId,
        agent: error.agent,
        ...(error.model ? { model: error.model } : {}),
        ...(error.fileName ? { fileName: error.fileName, fileType: error.fileType } : {}),
        // `/agent/run` stores the prompt unless `retry: true`, and the error
        // says whether the failed attempt already stored it.
        ...(error.stored ? { retry: true } : {}),
      });
      const assistantMsg = {
        _id: `a-${Date.now()}`,
        role: "assistant",
        content: requireReply(res.data),
        artifacts: res.data.artifacts || [],
        createdAt: new Date().toISOString(),
      };
      dispatch(addMessages({ conversationId: activeId, assistantMsg }));
      dispatch(clearError(activeId));
      const messages = await api.get(`/chat/conversations/${activeId}/messages`).catch(() => null);
      if (messages?.data?.messages) {
        dispatch(setMessages({ conversationId: activeId, messages: messages.data.messages }));
      }
    } catch (e) {
      const info = describeAgentError(e);
      dispatch(setError({
        conversationId: activeId,
        error: { ...error, text: info.text, retryable: info.retryable, code: info.code, status: info.status, stored: info.stored },
      }));
      toast.error("Retry failed", info.text);
    } finally {
      setSending(false);
    }
  };
```

5. Render the error panel from one definition, used by both branches of the thread. A request refused before the agent ran leaves no stored message, so reselecting the thread empties the transcript while the error is still what the user needs to see; a panel inside the populated branch alone would vanish. Add a helper next to `activeMessages`:

```jsx
  const activeError = errors[activeId];

  function errorPanel() {
    if (!activeError) return null;
    return (
      <div className="mx-auto flex max-w-thread gap-3">
        <Mark size={27} />
        <div className="min-w-0 flex-1 rounded-xl border border-[color:var(--danger-line)] bg-[color:var(--danger-soft)] px-4 py-3">
          <p className="text-[13px] leading-relaxed text-ink">{activeError.text}</p>
          {activeError.retryable && (
            <button
              type="button"
              onClick={handleRetry}
              disabled={sending}
              className="mt-2 text-[12px] font-medium text-danger underline underline-offset-2 disabled:opacity-50"
            >
              Retry
            </button>
          )}
        </div>
      </div>
    );
  }
```

then call it after `activeMessages.map(...)` in the populated branch and above the empty-state block in the `activeMessages.length === 0` branch.

6. Select the errors from the store. `Chat.jsx` already reads the chat slice with `const { conversations, activeId, messages, view } = useSelector((s) => s.chat);` (line 79), so extend that line:

```javascript
  const { conversations, activeId, messages, view, errors } = useSelector((s) => s.chat);
```

7. Remove the invented answer: `const realContent = agentRes.data.aiResponse || "No response";` becomes `const realContent = requireReply(agentRes.data);` (spec §3.5 removes the fallback). The same helper guards a retry's reply. Add near the other module helpers:

```javascript
function requireReply(data) {
  const reply = data?.aiResponse;
  if (typeof reply === "string" && reply.trim()) return reply;
  const err = new Error("The service answered without a reply.");
  err.response = {
    status: 502,
    data: { message: "The service answered without a reply.", code: "MODEL_UNAVAILABLE", retryable: true },
  };
  throw err;
}
```

and dispatch `clearError(activeId)` after a successful send, so an earlier failure does not linger beside a fresh answer.

- [ ] **Step 8: Show the error in the build view**

In `frontend/src/components/BuildView.jsx`:

1. Import `describeAgentError`.
2. Replace the `catch` in `handleGenerate`:

```javascript
    } catch (err) {
      const info = describeAgentError(err);
      setBuildError({
        text: info.text,
        retryable: info.retryable,
        code: info.code,
        // The retry needs the same request that just failed. `request`,
        // `ref` and `refName` are declared above `try`, so they are in scope.
        prompt: request,
        model: selectedModel,
        fileName: ref ? refName : undefined,
        extractedText: ref,
        stored: info.stored,
      });
      toast.error("Generation failed", info.text);
    }
```

3. Replace the "No code generated" branch so it no longer invents a message:

```javascript
      } else {
        setBuildError({
          text: "The model answered, but it produced no code. Try being more specific about the site you want.",
          retryable: true,
          code: "NO_CODE",
          prompt: request,
          model: selectedModel,
          fileName: ref ? refName : undefined,
          extractedText: ref,
          stored: true,
        });
      }
```

4. Add the state, the retry handler and the panel:

```javascript
  const [buildError, setBuildError] = useState(null);

  const handleRetryBuild = async () => {
    if (!buildError) return;
    const attempt = buildError;
    setSending(true);
    try {
      // `/agent/run` stores the prompt unless `retry: true`, and the error
      // says whether the failed attempt already stored it.
      const res = await api.post("/agent/run", {
        prompt: attempt.prompt,
        agent: "coding",
        model: attempt.model || selectedModel,
        // A document-backed build must send its reference material again:
        // `extractedText` is what carried the file into the first attempt,
        // and `/agent/run` accepts it (`agent/schemas.js` runBodySchema).
        ...(attempt.extractedText
          ? { extractedText: attempt.extractedText, fileName: attempt.fileName }
          : {}),
        ...(attempt.stored ? { retry: true } : {}),
      });
      const gen = res.data.artifacts?.[0];
      const buildId = res.data.buildId;
      if (gen?.files?.length) {
        dispatch(addBuild({
          _id: buildId || `local-${Date.now()}`,
          title: attempt.prompt.slice(0, 60),
          prompt: attempt.prompt,
          modelUsed: gen.modelUsed || attempt.model || selectedModel,
          files: gen.files,
          ...(buildId
            ? { createdAt: new Date().toISOString(), updatedAt: new Date().toISOString() }
            : { _ephemeral: true }),
        }));
        setActiveIdx(0);
        setTab("preview");
        setPreviewKey((k) => k + 1);
        setBuildError(null);
      } else {
        setBuildError({
          ...attempt,
          text: "The model answered, but it produced no code. Try being more specific about the site you want.",
          retryable: true,
          code: "NO_CODE",
          status: 0,
          // The agent ran this attempt, so the prompt is stored by now —
          // including when it was this retry that stored it.
          stored: true,
        });
      }
    } catch (err) {
      const info = describeAgentError(err);
      setBuildError({ ...attempt, text: info.text, retryable: info.retryable, code: info.code, status: info.status, stored: info.stored });
      toast.error("Retry failed", info.text);
    } finally {
      setSending(false);
    }
  };
```

Both the catch and the "no code" branch above also store `model: selectedModel`, `stored` and, in the catch, `status: info.status`; that is what `handleRetryBuild` reads. Do not drop `extractedText`: without it a retry of a document-backed build silently generates from the prompt alone. `stored` decides whether the retry may skip the agent's message store, and `model` keeps the retry literally the same request when the picker has moved on. A successful retry adopts the server's `buildId` when it returns one, and a 200 that produced no files keeps the panel instead of clearing it. A successful new generate also clears `buildError`.

5. Show the panel under the preview area:

```jsx
{buildError && (
  <div className="rounded-xl border border-[color:var(--danger-line)] bg-[color:var(--danger-soft)] px-4 py-3">
    <p className="text-[13px] leading-relaxed text-ink">{buildError.text}</p>
    {buildError.retryable && (
      <button
        type="button"
        onClick={handleRetryBuild}
        disabled={sending}
        className="mt-2 text-[12px] font-medium text-danger underline underline-offset-2 disabled:opacity-50"
      >
        Retry
      </button>
    )}
  </div>
)}
```

6. Also show a PDF upload's `vectorError`, which the agent service returns (sub-project 1). Where the upload response is read (`const { fileName, fileType, extractedText } = res.data;`), add:

```javascript
      if (res.data.vectorError) {
        toast.error("Not added to your library", res.data.vectorError);
      }
```

- [ ] **Step 9: Run the tests and the build**

Run from `frontend`: `npm run test:errors`, `npm run test:session`, `npm run test:gate`, `npm run build`

Expected: 10 pass, 3 pass, 5/5 cases, and the build succeeds.

- [ ] **Step 10: Commit**

```bash
git add frontend/src/agentError.js frontend/scripts/agent-error.test.mjs frontend/src/components/Chat.jsx frontend/src/components/BuildView.jsx frontend/src/slices/chatSlice.js frontend/package.json
git commit -m "feat(frontend): show the real error and offer a retry"
```

## Task 10: The live check script

**Files:**
- Create: `frontend/scripts/verify-input.mjs`
- Modify: `frontend/package.json` (add a `verify:input` script)

**Interfaces:**
- Consumes: `createTestSession` from `frontend/scripts/test-session.mjs` (sub-project 1).
- Produces: `npm run verify:input`.

- [ ] **Step 1: Write the script**

`frontend/scripts/verify-input.mjs`:

```javascript
// Live checks for input validation and honest errors (spec §5).
// Needs the stack running.
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { createTestSession } from "./test-session.mjs";

const root = resolve(fileURLToPath(new URL(".", import.meta.url)), "..", "..");
const GATEWAY = "http://127.0.0.1:8005";
const steps = [];
const step = (name, ok, detail = "") => {
  steps.push(ok);
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${detail ? ` — ${detail}` : ""}`);
};

const call = async (path, { cookie, method = "GET", body, headers = {}, raw } = {}) => {
  const res = await fetch(`${GATEWAY}${path}`, {
    method,
    headers: {
      ...(cookie ? { Cookie: `sessionId=${cookie}` } : {}),
      // `raw` needs the type too: without it `express.json()` skips the body,
      // `req.body` is undefined, and the request is refused by the schema
      // instead of by the malformed-JSON handler this script is checking.
      ...(body !== undefined || raw !== undefined ? { "Content-Type": "application/json" } : {}),
      ...headers,
    },
    body: raw !== undefined ? raw : body !== undefined ? JSON.stringify(body) : undefined,
  });
  let json = null;
  try { json = await res.json(); } catch { /* not JSON */ }
  return { status: res.status, json, type: res.headers.get("content-type") || "" };
};

const session = await createTestSession({ root, userId: "input-test-user", name: "Input", email: "input@test.local" });
const { token } = session;

try {
  // Malformed JSON must be a JSON 400, not an HTML error page.
  const malformed = await call("/agent/run", { cookie: token, method: "POST", raw: "{bad" });
  step("1. malformed JSON is refused with JSON", malformed.status === 400 && malformed.type.includes("json"), `status ${malformed.status} ${malformed.type}`);
  step("1b. the malformed-JSON body carries the standard code", malformed.json?.code === "INVALID_INPUT", String(malformed.json?.code));

  // A wrong-shaped body.
  const wrongShape = await call("/agent/run", { cookie: token, method: "POST", body: { prompt: 42 } });
  step("2. a non-text prompt is refused", wrongShape.status === 400 && wrongShape.json?.code === "INVALID_INPUT", `status ${wrongShape.status}`);
  step("2b. the refusal names the field", Array.isArray(wrongShape.json?.issues) && wrongShape.json.issues.some((i) => i.path === "prompt"), JSON.stringify(wrongShape.json?.issues));

  // An unknown agent.
  const badAgent = await call("/agent/run", { cookie: token, method: "POST", body: { prompt: "hi", agent: "rm -rf" } });
  step("3. an unknown agent is refused", badAgent.status === 400, `status ${badAgent.status}`);

  // A traversing file name.
  const traversal = await call("/agent/run", { cookie: token, method: "POST", body: { prompt: "hi", agent: "image-analyzer", fileName: "../../etc/passwd" } });
  step("4. a traversing file name is refused", traversal.status === 400, `status ${traversal.status}`);

  // A missing file name for the image analyzer.
  const noFile = await call("/agent/run", { cookie: token, method: "POST", body: { prompt: "hi", agent: "image-analyzer" } });
  step("5. image-analyzer without a file name is refused", noFile.status === 400, `status ${noFile.status}`);

  // k above the cap.
  const bigK = await call("/agent/vector/search", { cookie: token, method: "POST", body: { query: "x", k: 1000 } });
  step("6. k above 20 is refused", bigK.status === 400, `status ${bigK.status}`);

  // A malformed conversation id.
  const badId = await call("/chat/conversations/not-an-id/messages", { cookie: token });
  step("7. a malformed conversation id is refused", badId.status === 400, `status ${badId.status}`);

  // The direct message route is closed to browsers.
  const direct = await call("/chat/conversations/6a909b8f7438323b11ae7603/messages", { cookie: token, method: "POST", body: { content: "hello" } });
  step("8. posting a message directly is refused", direct.status === 403 && direct.json?.code === "FORBIDDEN", `status ${direct.status}`);

  // An oversized body is refused as JSON.
  const huge = await call("/agent/run", { cookie: token, method: "POST", body: { prompt: "x".repeat(6 * 1024 * 1024) } });
  step("9. an oversized body is refused with JSON", huge.status === 413 && huge.type.includes("json"), `status ${huge.status} ${huge.type}`);

  // A forced model failure must be a typed 503 and must not create a reply.
  const conversation = await call("/chat/conversations", { cookie: token, method: "POST", body: { title: "input check" } });
  const conversationId = conversation.json?.conversation?._id;
  step("10. a conversation can be created", conversation.status === 201 && Boolean(conversationId), `status ${conversation.status}`);

  const failed = await call("/agent/run", {
    cookie: token,
    method: "POST",
    body: { prompt: "this will not find a model", conversationId, agent: "local", model: "local:definitely-not-running" },
  });
  step("11. a model failure is a typed 503", failed.status === 503 && failed.json?.code === "LOCAL_MODEL_NOT_RUNNING", `status ${failed.status} ${failed.json?.code}`);
  step("11b. the failure says whether to retry", typeof failed.json?.retryable === "boolean", String(failed.json?.retryable));

  if (conversationId) {
    const messages = await call(`/chat/conversations/${conversationId}/messages`, { cookie: token });
    const list = messages.json?.messages || [];
    const assistant = list.filter((m) => m.role === "assistant");
    step("12. a failed turn saves no assistant message", assistant.length === 0, `${assistant.length} assistant message(s)`);
    step("12b. the user's message is still saved", list.some((m) => m.role === "user"), `${list.length} message(s)`);

    await call(`/chat/conversations/${conversationId}`, { cookie: token, method: "DELETE" });
  }
} finally {
  await session.close();
}

const failed = steps.filter((ok) => !ok).length;
console.log(`\n${steps.length - failed}/${steps.length} checks passed`);
process.exit(failed ? 1 : 0);
```

- [ ] **Step 2: Add the script**

In `frontend/package.json`, add to `scripts`:

```json
    "verify:input": "node scripts/verify-input.mjs",
```

- [ ] **Step 3: Run it against the rebuilt stack**

Run: `docker compose up -d --build` then from `frontend`: `npm run verify:input`

Expected: every line PASS, ending `N/N checks passed`.

If check 11 fails because a local model with that name actually exists, change the model name in the script to a name that cannot exist and re-run.

- [ ] **Step 4: Run the regressions**

Run from `frontend`: `npm run verify:access`, `npm run smoke`, `npm run smoke:electron`
Run from `backend/gateway`: `npm test`
Run from `backend/services/auth`: `npm test`
Run from `backend/services/agent`: `npm test`
Run from `backend/shared/redis`: `node --test sessions.test.mjs`
Run from `desktop`: `npm test`

Expected: verify:access 14/14, smoke 8/8, smoke:electron 14/14, and every unit suite green.

- [ ] **Step 5: Commit**

```bash
git add frontend/scripts/verify-input.mjs frontend/package.json
git commit -m "test: add live checks for input validation and honest errors"
```

## Task 11: The paper, the deck and the setup guide

**Files:**
- Modify: `paper/paper.tex`
- Modify: `paper/paper.md`
- Modify: `paper/update_deck_v12.py`
- Modify: `paper/Nexus_AI_Second_Review_v1.2.pptx` (regenerated)
- Modify: `SETUP.md`

**Interfaces:**
- Consumes: nothing.
- Produces: the paper and the deck state that S6 is verified and the echo fallback is gone.

- [ ] **Step 1: Update the paper's finding table**

In `paper/paper.tex`, replace the S6 row:

```
S6 & No schema validation & Open & Malformed input reaches providers; validate routes \\
```

with:

```
S6 & No schema validation & Verified remediated & Every route schema-checked; malformed input \refused with 400 before any provider \\
```

Do the same in `paper/paper.md`:

```
| S6 | No schema validation | Verified remediated | Every route schema-checked; malformed input refused with 400 before any provider |
```

- [ ] **Step 2: Update the paper's degradation section**

The section "Failure Semantics" (`paper.tex:231-242`, `paper.md:172-181`) lists what the first version did. Keep that list — it is the paper's transferable lesson — and add a paragraph after the closing sentence of that section in both files:

```latex
Those four behaviours are corrected in the current build. The chat service no longer returns the user's prompt as an answer: when no model can reply, the agent throws a typed error, the gateway answers \texttt{503} with an explicit code and a retry flag, and the interface renders that error instead of a message. A failed turn saves no assistant message, so the transcript cannot show a fabricated reply either. The same discipline applies to input: every route in the chat, agent and authentication services validates its request against a schema and refuses malformed input with \texttt{400} before it reaches a database or a provider.
```

and in `paper.md`:

```markdown
Those four behaviours are corrected in the current build. The chat service no longer returns the user's prompt as an answer: when no model can reply, the agent throws a typed error, the gateway answers `503` with an explicit code and a retry flag, and the interface renders that error instead of a message. A failed turn saves no assistant message, so the transcript cannot show a fabricated reply either. The same discipline applies to input: every route in the chat, agent and authentication services validates its request against a schema and refuses malformed input with `400` before it reaches a database or a provider.
```

- [ ] **Step 3: Update the paper's abstract, contribution and limitations**

In `paper/paper.tex`, replace the abstract phrase:

```
validates ingress-header stripping, a gateway-enforced revocable session, per-user document isolation, loopback-only data stores, and isolated generated-page previews
```

with:

```
validates ingress-header stripping, a gateway-enforced revocable session, per-user document isolation, loopback-only data stores, route-level input validation, and isolated generated-page previews
```

Replace the C5 line:

```
\item \textbf{C5.} An analysed threat model with seven enumerated weaknesses, including six verified remediations and one remaining work item, route-level input validation (Section~\ref{sec:security}).
```

with:

```
\item \textbf{C5.} An analysed threat model with seven enumerated weaknesses, all seven verified remediated (Section~\ref{sec:security}).
```

Replace the limitations bullet:

```
\item \textbf{Security debt remains.} Route-level input validation (S6) is open; the other six findings are verified locally.
```

with:

```
\item \textbf{Content trust is a prompt-level mitigation.} Uploaded documents are quoted into the prompt with an instruction not to invent facts. That reduces accidental hallucination but is not a security boundary: a document that contains instructions can still attempt to override them. Treating reference content as data by construction, and screening generated output for instruction-like artefacts, is specified but not implemented.
```

Replace the conclusion phrase (sub-project 1 already shortened it, so this is the
current text):

```
The remaining work is equally concrete: validate every route's input, and either stop calling the dispatcher a graph or build one.
```

with:

```
The remaining work is equally concrete: treat uploaded content as data rather than instruction, and either stop calling the dispatcher a graph or build one.
```

Apply the same five replacements in `paper/paper.md`. The C5 line there is:

```
- **C5.** An analysed threat model with seven enumerated security findings, including six verified remediations and one remaining work item, route-level input validation (Section VII).
```

becomes:

```
- **C5.** An analysed threat model with seven enumerated security findings, all seven verified remediated (Section VII).
```

- [ ] **Step 4: Fix the two stale retrieval claims**

Both files still claim the collection is global, which sub-project 1 made false. In `paper/paper.tex` replace:

```
\item \textbf{Retrieval is not user-isolated.} The collection is global in the current build.
```

with:

```
\item \textbf{Retrieval is per-user but not versioned.} Every chunk carries its owner's identifier and every query filters on it, so one user cannot read another's documents. There is no index rebuild path yet, which matters only at a scale this build does not reach.
```

In `paper/paper.md` replace:

```
- **Retrieval is not user-isolated.** The collection is global in the current build.
```

with:

```
- **Retrieval is per-user but not versioned.** Every chunk carries its owner's identifier and every query filters on it, so one user cannot read another's documents. There is no index rebuild path yet, which matters only at a scale this build does not reach.

- [ ] **Step 4b: Correct the test-state claims**

Sub-projects 1 and 2 added checked-in tests, so several "no test runner" statements are now false. Counts measured on this branch: contract 43 (chat 19, auth 9, gateway 15), unit 73 (agent 55, shared http 13, shared redis 5), frontend scripts 18 (errors 10, session 3, gate 5), desktop 43, Cookbook 11 — 188 checks in 20 test files, all passing.

In `paper/paper.tex` replace:

```
Tests & Absent & No test runner in any package \\
```

with:

```
Tests & Partial & Node test runner in every service; no end-to-end suite \\
```

and replace the first two sentences of the Engineering Debt paragraph (`paper.tex:449`):

```
Three items dominate. There is no unit-test runner or linter. The new browser smoke harness catches a small set of end-to-end regressions, but it is not a replacement for provider-chain, authorisation and component tests.
```

with:

```
Three items dominate. The unit-test gap is closed: every service ships a Node test runner with contract and error-path suites, and the desktop shell and Cookbook have their own, for 188 passing checks in 20 files. What remains thin is breadth rather than presence: there is no end-to-end browser suite, no provider-chain test that exercises a real fall-through, and no linter. The browser smoke harness catches a small set of live regressions, but it is not a replacement for those.
```

In `paper/paper.md`, replace:

```
| Tests | Partial | Browser smoke harness covers the live critical path; no unit or component suite |
```

with:

```
| Tests | Partial | Every service has a Node test runner with contract and error-path suites; no end-to-end browser suite |
```

and replace the same first two sentences in `paper.md:354` (note the `.md` already says `VITE_SERVER_URL`, keep that):

```
Three items dominate. There is no unit-test runner or linter. The browser smoke harness catches a small set of end-to-end regressions, but it is not a replacement for provider-chain, authorisation and component tests.
```

with the same paragraph as above.

- [ ] **Step 4c: Correct the deck's test slide**

Slide 28 is now false in six places. Add these `INDEX_REPLACEMENTS[28]` entries:

| Node | Current text | New text |
|---|---|---|
| 1 | `A working system with a thin test suite` | `A working system whose test suite now exists` |
| 2 | `One browser smoke suite covers the live path. Unit and component coverage remain the main maturity gap.` | `Every service ships contract and error-path tests. End-to-end and provider-chain coverage remain the main gap.` |
| 6 | `1` | `188` |
| 7 | `one Playwright smoke suite; no unit or component suite` | `test files across every service, the desktop shell and the Cookbook` |
| 36 | `0 / 12 tests` | `43 / 12 tests` |
| 39 | `0 / 25 tests` | `73 / 25 tests` |

Leave nodes 30 (`1 / 6 flows`) and 33 (`1 / 3 suites`) alone: the counts are still accurate. Node 23 is already changed by the Step 6 table (`S1-S7 verified locally`).

- [ ] **Step 5: Recompile the paper**

Run from `paper`:

```powershell
$tex = 'C:\Users\mohan\AppData\Local\texlive\TinyTeX\bin\windows'
& "$tex\pdflatex.exe" -interaction=nonstopmode paper.tex *> $null; & "$tex\bibtex.exe" paper *> $null
& "$tex\pdflatex.exe" -interaction=nonstopmode paper.tex *> $null; & "$tex\pdflatex.exe" -interaction=nonstopmode paper.tex 2>&1 | Select-String "Output written"
"issues: " + (Select-String -Path paper.log -Pattern "Undefined references|Overfull|LaTeX Error" | Measure-Object).Count
git checkout -- paper.aux paper.bbl paper.blg paper.out 2>$null
```

Expected: 9 or 10 pages; `issues: 0`.

- [ ] **Step 6: Update the deck**

`paper/update_deck_v12.py` has two tables: `INDEX_REPLACEMENTS[slide][i]` sets text node `i`, and `REPLACEMENTS[slide]` maps a node's original v1.1 text to its new text. Both are needed, because a node that was already replaced in v1.2 has a new text value while a node that was not has its original one.

The slides that still claim S6 is open or that the echo fallback remains:

| Slide | Node (v1.2 index) | Current text | New text |
|---|---|---|---|
| 12 | 38 | `Target: typed 503 · Current: echo` | `Typed 503 + retry affordance` |
| 12 | 43 | `Chat still returns an echo on total failure. Typed errors are a Phase 2 fix.` | `Chat now fails with a typed 503. The interface shows the error and offers a retry.` |
| 16 | 2 | `Seven findings: S1–S5 and S7 fixed; S6 open.` | `Seven findings: all seven verified locally.` |
| 16 | 38 | `Medium` | `Fixed` |
| 16 | 39 | `Validate every route` | `Every route schema-checked` |
| 16 | 59 | `S6 next` | `S6 input` |
| 25 | 36 | `PDF renderer stub · chat echo fallback · in-memory ledger · route input validation (S6). Each has an owner and a next step.` | `PDF renderer stub · in-memory ledger · content trust is prompt-level only. Each has an owner and a next step.` |
| 28 | 23 | `S1–S5 and S7 verified locally` | `S1–S7 verified locally` |
| 32 | 2 | `S1–S5 and S7 verified locally. S6 remains open.` | `S1–S7 verified locally.` |
| 32 | 42 | `code: no schema validation` | `code: bad payload → 400` |
| 32 | 43 | `schema validation per route` | `schema validation per route` (unchanged) |
| 32 | 44 | `bad payload → 400` | `bad payload → 400 verified` |
| 33 | 23 | `S1–S5 and S7 remediations verified` | `S1–S7 remediations verified` |
| 35 | 24 | `S6 open; no deploy` | `S6 closed; no deploy` |
| 36 | 27 | `Typed chat failure` | `DONE · typed chat failure` |
| 36 | 28 | `Remove the echo fallback; surface retry.` | `Typed 503 + retry affordance.` |
| 36 | 29 | `gate: total failure → 503` | `gate: total failure → 503 verified` |
| 38 | 13 | `Chat echo fallback on total failure` | `Uploaded content is prompt-level trust` |
| 38 | 45 | `Two release blockers remain for real users: the chat echo fallback and route input validation (S6). Both are in the 0–4 week horizon.` | `One release blocker remains for real users: the PDF renderer stub. The chat echo fallback and route input validation are shipped.` |
| 39 | 5 | `A six-provider chain and a local floor. The remaining echo fallback is named, not hidden.` | `A six-provider chain and a local floor. Failure is typed, not disguised as an answer.` |

Apply each change as an `INDEX_REPLACEMENTS` entry for that slide and index. For slide 12's node 43 and slide 25's node 36, the current text is the v1.2 text, so they need `REPLACEMENTS[12]` and `REPLACEMENTS[25]` entries keyed by the v1.1 text, which is:

- slide 12, node 43 in v1.1: `Chat still returns an echo on total failure. Typed errors are a Phase 2 fix.` — identical to v1.2, so use `INDEX_REPLACEMENTS[12][43]`.
- slide 25, node 36 in v1.1: `Global Chroma collection · PDF renderer stub · chat echo fallback · in-memory ledger · no test suite. Each has an owner and a next step.` — this is the v1.1 text, and `update_deck_v12.py` already replaced it with the v1.2 text in `REPLACEMENTS[25]`. Change that existing entry's value to the new text.

Before editing, confirm each index with the same dump used for the v1.1 deck:

```powershell
python -c "import sys; sys.stdout.reconfigure(encoding='utf-8'); from zipfile import ZipFile; from xml.etree import ElementTree as ET; ns={'a':'http://schemas.openxmlformats.org/drawingml/2006/main'}; z=ZipFile(r'paper\Nexus_AI_Second_Review.pptx'); nodes=ET.fromstring(z.read('ppt/slides/slide16.xml')).findall('.//a:t',ns); [print(i, repr(n.text or '')) for i,n in enumerate(nodes)]"
```

Repeat for each slide in the table, then write the new `update_deck_v12.py`.

- [ ] **Step 7: Regenerate the deck and verify every string landed**

Run from `paper`: `python update_deck_v12.py`

Then verify:

```powershell
python -c "from zipfile import ZipFile; from xml.etree import ElementTree as ET; import sys; sys.stdout.reconfigure(encoding='utf-8'); ns={'a':'http://schemas.openxmlformats.org/drawingml/2006/main'}; z=ZipFile('Nexus_AI_Second_Review_v1.2.pptx'); want={12:'Typed 503 + retry affordance',16:'all seven verified locally',25:'content trust is prompt-level only',28:'S1–S7 verified locally',32:'bad payload → 400 verified',33:'S1–S7 remediations verified',35:'S6 closed; no deploy',36:'gate: total failure → 503 verified',38:'One release blocker remains for real users',39:'Failure is typed, not disguised as an answer.'}; [print(s, 'OK' if any(w in (n.text or '') for n in ET.fromstring(z.read(f'ppt/slides/slide{s}.xml')).findall('.//a:t',ns)) else 'MISSING', w) for s,w in want.items()]"
```

Expected: 9 lines, all `OK`.

- [ ] **Step 8: Render the changed slides and check for overflow**

Render slides 12, 16, 25, 28, 32, 33, 35, 36, 38 and 39 to PNG using the same PowerPoint COM approach used for slide 18 in sub-project 1, read each image back, and confirm no text overflows its box. If any string overflows, shorten it and repeat Step 6.

- [ ] **Step 9: Document the error shape in SETUP.md**

In `SETUP.md`, in the `## Run the full stack` → `### Docker (recommended)` section, after the paragraph added in sub-project 1, add:

```markdown
Every failure answers with the same JSON shape:

```json
{ "message": "No coding model is available right now.", "code": "MODEL_UNAVAILABLE", "retryable": true }
```

`code` is one of `MODEL_UNAVAILABLE`, `LOCAL_MODEL_NOT_RUNNING`, `FILE_NOT_FOUND`,
`VECTOR_UNAVAILABLE`, `INVALID_INPUT`, `FORBIDDEN`, `PAYLOAD_TOO_LARGE`,
`RATE_LIMITED` or `INTERNAL`. `retryable` says whether retrying can help.
A malformed request answers `400` with `code: "INVALID_INPUT"` and an `issues`
array naming the field that was wrong.
```
```

- [ ] **Step 10: Commit**

```bash
git add paper/paper.tex paper/paper.md paper/paper.pdf paper/update_deck_v12.py paper/Nexus_AI_Second_Review_v1.2.pptx SETUP.md
git commit -m "docs: record the honest-error and input-validation work (S6)"
```

---

## After the plan (handoff, not a task)

The plan is complete when Task 11's paper and deck changes are committed and `npm run verify:input` passes. Then:

1. Merge the branch to `main` the same way sub-project 1 was merged.
2. Rebuild `D:\NexusAI-Share` from `main` — the root `.env` carries `REDIS_PASSWORD` and the gateway `.env` carries `JWT_SECRET`.
3. Rebuild the desktop installer: `npm run build` in `desktop/` after `npm run build` in `frontend/` (the build script does the frontend build itself).
4. Start sub-project 3: the 200-prompt router baseline, then Laya, then Needle.
