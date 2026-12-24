// The Stage 5 extras template and its builder, without a recorder, Docker,
// Ollama or a real JWT secret: synthetic tokens stand in for the fixed
// recording sessions, and only the pure substitution and fixture building run.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { renderLines, buildUploadMultipart, UPLOAD_FILE } from "./build-extra.mjs";
import { EMBED_FAIL_MARKER } from "../stage0/model-stub.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const template = readFileSync(resolve(here, "inputs-extra.jsonl"), "utf8");
const gitignore = readFileSync(resolve(here, ".gitignore"), "utf8");

const CASES = [
  "search_rate_limit_sixth_call_429",
  "memory_reused_within_conversation",
  "vector_ingest_ok",
  "vector_search_other_user_empty",
  "vector_metadata_cannot_set_owner",
  "vector_foreign_write_lands_under_writer",
  "vector_k_respected",
  "vector_docs_count_after_ingest",
  "upload_pdf_chunks_counted",
  "vector_embedder_down_503",
];

function requests() {
  return template
    .split(/\r?\n/)
    .filter((line) => line.trim())
    .map((line) => JSON.parse(line));
}

// "305-vector_k_respected-k5" -> { number: 305, name: "vector_k_respected", step: "k5" }
function parse(entry) {
  const m = /^(\d{3})-([a-z0-9_]+)(?:-([a-z0-9-]+))?$/.exec(entry.name);
  assert.ok(m, `${entry.name} follows NNN-case_name[-step]`);
  return { number: Number(m[1]), name: m[2], step: m[3] ?? "" };
}

function ofCase(name) {
  return requests().filter((entry) => parse(entry).name === name);
}

const body = (entry) => JSON.parse(entry.body);

const SYNTHETIC = {
  __TOKEN_A__: "synthetic-session-token-a",
  __TOKEN_B__: "synthetic-session-token-b",
};

test("the template holds exactly the ten Stage 5 cases, in flow order, numbered from 300", () => {
  const entries = requests();
  const names = entries.map((entry) => entry.name);
  assert.equal(new Set(names).size, names.length, "request names are unique");
  const numbers = entries.map((entry) => parse(entry).number);
  assert.deepEqual(numbers, numbers.map((_, i) => 300 + i), "numbers are consecutive from 300");
  const caseOrder = [...new Set(entries.map((entry) => parse(entry).name))];
  assert.deepEqual(caseOrder, CASES);
});

test("every request carries a session cookie of user A or B and a stage5 marker", () => {
  for (const entry of requests()) {
    assert.match(entry.headers.Cookie, /^sessionId=__TOKEN_[AB]__$/, entry.name);
    assert.ok(Number.isInteger(entry.flow.expect_status), entry.name);
    if (entry.body !== undefined) {
      assert.equal(entry.headers["Content-Type"], "application/json", entry.name);
      assert.match(entry.body, /stage5/, `${entry.name} has marker text`);
    }
  }
  const used = new Set(template.match(/__TOKEN_[A-Z]+__/g) ?? []);
  assert.deepEqual([...used].sort(), ["__TOKEN_A__", "__TOKEN_B__"]);
});

test("search_rate_limit_sixth_call_429: six search runs, the sixth is refused", () => {
  const runs = ofCase("search_rate_limit_sixth_call_429");
  assert.equal(runs.length, 6);
  for (const run of runs) {
    assert.equal(run.method, "POST");
    assert.equal(run.path, "/agent/run");
    assert.equal(body(run).agent, "search");
    assert.equal(run.headers.Cookie, "sessionId=__TOKEN_A__");
  }
  assert.equal(runs[5].flow.expect_status, 429);
  for (const run of runs.slice(0, 5)) assert.notEqual(run.flow.expect_status, 429, run.name);
});

test("memory_reused_within_conversation: two local runs in one seeded conversation", () => {
  const runs = ofCase("memory_reused_within_conversation");
  assert.equal(runs.length, 2);
  const [first, second] = runs.map(body);
  assert.equal(first.agent, "local");
  assert.equal(second.agent, "local");
  assert.match(first.conversationId, /^[0-9a-f]{24}$/);
  assert.equal(first.conversationId, second.conversationId);
  assert.notEqual(first.prompt, second.prompt);
  for (const run of runs) assert.equal(run.flow.expect_status, 200);
});

test("the access-control cases 5a, 5b, 6a and 6b keep the check's users and wording", () => {
  const ingestOk = ofCase("vector_ingest_ok");
  assert.equal(ingestOk.length, 2);
  assert.equal(ingestOk[0].path, "/agent/vector/ingest");
  assert.equal(ingestOk[0].headers.Cookie, "sessionId=__TOKEN_A__");
  assert.match(body(ingestOk[0]).content, /stage5-access-check belongs to A/);
  assert.equal(ingestOk[0].flow.expect_status, 200);
  assert.equal(ingestOk[1].path, "/agent/vector/search");
  assert.equal(ingestOk[1].headers.Cookie, "sessionId=__TOKEN_A__");

  const other = ofCase("vector_search_other_user_empty");
  assert.equal(other.length, 1);
  assert.equal(other[0].path, "/agent/vector/search");
  assert.equal(other[0].headers.Cookie, "sessionId=__TOKEN_B__");
  assert.equal(body(other[0]).k, 10);

  const forged = ofCase("vector_metadata_cannot_set_owner");
  assert.equal(forged.length, 2);
  assert.equal(forged[0].path, "/agent/vector/ingest");
  assert.equal(forged[0].headers.Cookie, "sessionId=__TOKEN_B__");
  assert.match(body(forged[0]).content, /stage5-access-check written by B/);
  assert.deepEqual(body(forged[0]).metadata, { userId: "access-test-a" });
  assert.equal(forged[1].path, "/agent/vector/search");
  assert.equal(forged[1].headers.Cookie, "sessionId=__TOKEN_A__");

  const landed = ofCase("vector_foreign_write_lands_under_writer");
  assert.equal(landed.length, 1);
  assert.equal(landed[0].path, "/agent/vector/search");
  assert.equal(landed[0].headers.Cookie, "sessionId=__TOKEN_B__");
});

test("vector_k_respected: six documents, then k 1 and k 5", () => {
  const steps = ofCase("vector_k_respected");
  assert.equal(steps.length, 3);
  assert.equal(steps[0].path, "/agent/vector/ingest");
  assert.equal(body(steps[0]).documents.length, 6);
  assert.deepEqual(steps.slice(1).map((step) => body(step).k), [1, 5]);
  for (const step of steps.slice(1)) assert.equal(step.path, "/agent/vector/search");
  for (const step of steps) assert.equal(step.flow.expect_status, 200);
});

test("vector_docs_count_after_ingest reads the document count", () => {
  const [docs, ...rest] = ofCase("vector_docs_count_after_ingest");
  assert.equal(rest.length, 0);
  assert.equal(docs.method, "GET");
  assert.equal(docs.path, "/agent/vector/docs");
  assert.equal(docs.flow.expect_status, 200);
});

test("upload_pdf_chunks_counted uploads the generated multi-chunk PDF, then reads the count", () => {
  const [upload, docs] = ofCase("upload_pdf_chunks_counted");
  assert.equal(upload.method, "POST");
  assert.equal(upload.path, "/agent/upload");
  assert.equal(upload.body_file, UPLOAD_FILE);
  assert.match(upload.headers["Content-Type"], /^multipart\/form-data; boundary=RAFormBoundary0123$/);
  assert.equal(upload.flow.expect_status, 200);
  assert.equal(docs.path, "/agent/vector/docs");
});

test("vector_embedder_down_503: the stub failure marker makes ingest and search answer 503", () => {
  const [ingest, search, ...rest] = ofCase("vector_embedder_down_503");
  assert.equal(rest.length, 0);
  assert.equal(ingest.path, "/agent/vector/ingest");
  assert.equal(search.path, "/agent/vector/search");
  assert.ok(body(ingest).content.includes(EMBED_FAIL_MARKER));
  assert.ok(body(search).query.includes(EMBED_FAIL_MARKER));
  assert.equal(ingest.flow.expect_status, 503);
  assert.equal(search.flow.expect_status, 503);
  // Runs last, so no later case sees a failing embedder.
  assert.equal(parse(requests().at(-1)).name, "vector_embedder_down_503");
});

test("the generated upload fixture is a multipart PDF that needs more than one chunk", () => {
  const bytes = buildUploadMultipart();
  const text = bytes.toString("latin1");
  assert.ok(text.startsWith("--RAFormBoundary0123\r\n"));
  assert.ok(text.endsWith("\r\n--RAFormBoundary0123--\r\n"));
  assert.match(text, /name="file"; filename="stage5-chunks\.pdf"/);
  assert.match(text, /Content-Type: application\/pdf/);
  assert.ok(text.includes("%PDF-"));
  assert.deepEqual(buildUploadMultipart(), bytes, "deterministic bytes");
});

test("render substitutes the tokens and emits one JSON line per request", () => {
  const out = renderLines(template, SYNTHETIC);
  assert.equal(out.length, requests().length);
  assert.ok(out.every((line) => !line.includes("__TOKEN_")));
  const parsed = out.map((line) => JSON.parse(line));
  assert.deepEqual(
    parsed.map(({ name, method, path, body: b }) => ({ name, method, path, body: b })),
    requests().map(({ name, method, path, body: b }) => ({ name, method, path, body: b })),
  );
  assert.ok(parsed.some((entry) => entry.headers.Cookie === "sessionId=synthetic-session-token-b"));
});

test("render refuses a leftover placeholder instead of recording it", () => {
  assert.throws(
    () => renderLines('{"name":"x","cookie":"__TOKEN_ZZZ__"}\n', SYNTHETIC),
    /line 1: unknown token placeholder/,
  );
});

test("render refuses a line that is not JSON", () => {
  assert.throws(() => renderLines("not json\n", SYNTHETIC), SyntaxError);
});

test("the built file and the generated upload are gitignored", () => {
  assert.match(gitignore, /^inputs-extra\.built\.jsonl$/m);
  assert.match(gitignore, new RegExp(`^${UPLOAD_FILE.replace(/\./g, "\\.")}$`, "m"));
});
