import { test } from "node:test";
import assert from "node:assert/strict";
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
  for (const agent of ["auto", "chat", "local", "search", "coding", "pdf", "ppt", "image", "image_gen", "pdf-rag", "image-analyzer"]) {
    // image-analyzer additionally needs a file name to analyse — the
    // agent NAME itself is still accepted (see the next test).
    const extra = agent === "image-analyzer" ? { fileName: "shot.png" } : {};
    ok(runBodySchema, { prompt: "x", agent, ...extra });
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

test("the ingest schema rejects an empty document list", () => {
  // The route prefers `documents` over `content`, so an empty list would
  // ingest nothing and still answer 200. The spec says 1–100 items.
  assert.ok(bad(vectorIngestSchema, { documents: [] }).length > 0);
  assert.ok(bad(vectorIngestSchema, { content: "hello", documents: [] }).length > 0);
});

test("the ingest schema accepts an owner-less metadata map but rejects a nested object", () => {
  ok(vectorIngestSchema, { content: "hello", metadata: { source: "a.pdf", page: 3 } });
  assert.ok(bad(vectorIngestSchema, { content: "hello", metadata: { nested: { a: 1 } } }).length > 0);
});

test("the ingest schema drops an unknown top-level userId but keeps a metadata userId", () => {
  const body = ok(vectorIngestSchema, { content: "hello", userId: "attacker" });
  assert.equal(body.userId, undefined);
  // A `userId` inside metadata must survive to the store: the store writes
  // the owner LAST, so it overrides the client's value. Dropping it here
  // would change what the store sees.
  const withMeta = ok(vectorIngestSchema, {
    content: "hello",
    metadata: { userId: "attacker", source: "a.pdf" },
  });
  assert.equal(withMeta.metadata.userId, "attacker");
});

test("the search schema refuses k outside 1 to 20", () => {
  assert.ok(bad(vectorSearchSchema, { query: "q", k: 0 }).length > 0);
  assert.ok(bad(vectorSearchSchema, { query: "q", k: 21 }).length > 0);
  assert.equal(ok(vectorSearchSchema, { query: "q", k: 1 }).k, 1);
  assert.equal(ok(vectorSearchSchema, { query: "q", k: 20 }).k, 20);
});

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

test("every file type the system produces is accepted", () => {
  for (const fileType of ["pdf", "pptx", "ppt", "image", "reference"]) {
    ok(runBodySchema, { prompt: "x", fileType });
  }
  assert.ok(bad(runBodySchema, { prompt: "x", fileType: "exe" }).length > 0);
});

test("an empty file name is rejected", () => {
  assert.ok(bad(runBodySchema, { prompt: "x", fileName: "" }).length > 0);
});

test("a document without any text is rejected", () => {
  assert.ok(bad(vectorIngestSchema, { documents: [{ metadata: { source: "a.pdf" } }] }).length > 0);
  ok(vectorIngestSchema, { documents: [{ pageContent: "hello" }] });
});
