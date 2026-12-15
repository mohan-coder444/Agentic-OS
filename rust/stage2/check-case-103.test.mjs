// Tests for check-case-103.mjs (owner ruling: case 103 may differ only
// inside `models`, and only when it is the sole failure of a complete
// 98-case replay). Each test writes a synthetic `--json` report to a temp
// file and runs the checker as a child process.
//
// Report format (as emitted by `rust-anything app replay --json`):
// failures carry {case, args, problems:[{field, detail, at}]}, and a body
// problem's detail is a text diff whose `+ ` line is the actual body.
// The synthetic actual body below is the recorded body with model VALUES
// changed (reordered, renamed, rescored) — values are free to differ,
// shape is not. The recorded .body contains no secrets.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const checker = join(here, "check-case-103.mjs");
const repo = resolve(here, "..", "..");
const CASE = "103-cookbook-models";

const recordedRaw = readFileSync(join(repo, "rust/app-cases/http", `${CASE}.body`), "utf8").trim();
function stripWildcards(raw) {
  return raw
    .replace(/\[..]\s*,/g, "")
    .replace(/,\s*\[..]/g, "")
    .replace(/\[..]/g, "null");
}
const recorded = JSON.parse(stripWildcards(recordedRaw));

function syntheticActual(mutate) {
  const body = structuredClone(recorded);
  // Values only: reorder the ranked list and change names/scores.
  body.models.reverse();
  body.models[0].name = "synthetic/model";
  body.models[0].score = 1.5;
  body.models[0].scores.quality = 2.5;
  if (mutate) mutate(body);
  return body;
}

function bodyProblem(actual, extraProblems = []) {
  return {
    case: CASE,
    args: ["GET", "/cookbook/models?limit=5&gpu_count=0"],
    problems: [
      { field: "body", detail: `- ${recordedRaw}\n+ ${JSON.stringify(actual)}\n`, at: { channel: "body" } },
      ...extraProblems,
    ],
  };
}

function run(report) {
  const dir = mkdtempSync(join(tmpdir(), "check103-"));
  const file = join(dir, "report.json");
  writeFileSync(file, JSON.stringify(report));
  const result = spawnSync(process.execPath, [checker, file], { encoding: "utf8" });
  return { status: result.status, stdout: result.stdout ?? "", stderr: result.stderr ?? "" };
}

function expectOk(report) {
  const { status, stdout } = run(report);
  assert.equal(status, 0, `expected exit 0, stdout: ${stdout}`);
  assert.ok(stdout.includes("103: shape ok"), `expected shape ok, stdout: ${stdout}`);
}

function expectFail(report, messagePart) {
  const { status, stdout } = run(report);
  assert.equal(status, 1, `expected exit 1, stdout: ${stdout}`);
  assert.ok(!stdout.includes("103: shape ok"), `stdout must not claim shape ok: ${stdout}`);
  if (messagePart) assert.ok(stdout.includes(messagePart), `expected ${JSON.stringify(messagePart)} in stdout: ${stdout}`);
}

test("103 only failing, model values changed, shape same -> ok", () => {
  expectOk({ passed: 97, total: 98, failures: [bodyProblem(syntheticActual())] });
});

test("103 failing plus another case -> fail, names the other case", () => {
  expectFail(
    {
      passed: 96,
      total: 98,
      failures: [
        bodyProblem(syntheticActual()),
        { case: "100-cookbook-api", args: ["GET", "/cookbook/api"], problems: [{ field: "body", detail: "- a\n+ b\n" }] },
      ],
    },
    "100-cookbook-api",
  );
});

test("clean 98/98, no failures -> ok", () => {
  expectOk({ passed: 98, total: 98, failures: [] });
});

test("passed < total with 103 absent from failures -> fail", () => {
  expectFail({
    passed: 97,
    total: 98,
    failures: [{ case: "100-cookbook-api", args: ["GET", "/cookbook/api"], problems: [{ field: "body", detail: "- a\n+ b\n" }] }],
  });
});

test("empty report {} -> fail", () => {
  expectFail({}, "103: report is missing passed/total");
});

test("total 97 (partial run) -> fail", () => {
  expectFail({ passed: 96, total: 97, failures: [bodyProblem(syntheticActual())] }, "not a full replay");
});

test("failures.length != total - passed -> fail", () => {
  expectFail({ passed: 98, total: 98, failures: [bodyProblem(syntheticActual())] });
});

test("non-body problem field on 103 (status) -> fail", () => {
  expectFail({
    passed: 97,
    total: 98,
    failures: [bodyProblem(syntheticActual(), [{ field: "status", detail: "- 200\n+ 503\n" }])],
  });
});

test("actual body with an extra top-level key -> fail", () => {
  expectFail({
    passed: 97,
    total: 98,
    failures: [bodyProblem(syntheticActual((b) => { b.extra = true; }))],
  });
});

test("actual system with a key removed -> fail", () => {
  expectFail({
    passed: 97,
    total: 98,
    failures: [bodyProblem(syntheticActual((b) => { delete b.system.cpu_cores; }))],
  });
});

test("4 models instead of 5 -> fail", () => {
  expectFail({
    passed: 97,
    total: 98,
    failures: [bodyProblem(syntheticActual((b) => { b.models = b.models.slice(0, 4); }))],
  });
});

test("a model whose scores object is missing a key -> fail", () => {
  expectFail({
    passed: 97,
    total: 98,
    failures: [bodyProblem(syntheticActual((b) => { delete b.models[1].scores.speed; }))],
  });
});

test("a gguf_sources entry missing a key -> fail", () => {
  expectFail({
    passed: 97,
    total: 98,
    failures: [
      bodyProblem(
        syntheticActual((b) => {
          // Template comparison only bites where the recorded side also
          // has entries; give every model one complete gguf entry, then
          // drop a key from one entry.
          for (const m of b.models) m.gguf_sources = [{ repo: "synthetic/repo", provider: "synthetic" }];
          delete b.models[2].gguf_sources[0].provider;
        }),
      ),
    ],
  });
});
