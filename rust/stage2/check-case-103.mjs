// Shape checker for the hardware-bound case 103-cookbook-models (owner
// ruling, 2026-12-15): the Cookbook ranks models by the Docker VM's free
// RAM at request time, so the `models` list contents may differ from the
// recording. What must not differ is the shape: only a body difference
// inside `models` is allowed (status and headers matching the recording
// exactly, so 103 must not report any other problem field), a `system`
// object with the recorded keys, and a `models` array of exactly 5 objects
// each with the recorded key set. The run must be a complete 98-case
// replay whose only failure is 103 (or a clean 98/98); the top-level,
// `system` and per-model (`scores`, `gguf_sources` entries) key sets must
// match the recording recursively — only values may differ.
//
// Reads a `rust-anything app replay --json` report and the recorded
// `.body`. This tool's --json failures carry `case`, `args` and `problems`
// (field/detail/at) — no separate status or body field — so the actual
// body is taken from the body problem's diff detail (`+ ` line), and the
// absence of any non-body problem is the status/headers-match evidence.
// Prints `103: shape ok`, or the shape differences (exit 1).
import { readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const CASE = "103-cookbook-models";
const repo = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const reportPath = process.argv[2];
if (!reportPath) {
  console.error(`usage: node rust/stage2/check-case-103.mjs <replay --json output>`);
  process.exit(1);
}

// Wildcards are `[..]` placeholders; drop them where they stand in an
// object/array, or neutralise a standalone one, to recover JSON.
function stripWildcards(raw) {
  return raw
    .replace(/\[..]\s*,/g, "")
    .replace(/,\s*\[..]/g, "")
    .replace(/\[..]/g, "null");
}

function parseRecordedBody() {
  return JSON.parse(stripWildcards(readFileSync(join(repo, "rust/app-cases/http", `${CASE}.body`), "utf8")));
}

const sortedKeys = (obj) => Object.keys(obj).sort();
const sameKeys = (a, b) => {
  const ka = sortedKeys(a);
  const kb = sortedKeys(b);
  return ka.length === kb.length && ka.every((k, i) => k === kb[i]);
};

function bodyFromDetail(detail) {
  if (typeof detail !== "string") return null;
  for (const line of detail.split(/\r?\n/)) {
    if (!line.startsWith("+ ")) continue;
    try {
      const value = JSON.parse(stripWildcards(line.slice(2)));
      if (value && typeof value === "object" && "system" in value && "models" in value) return value;
    } catch {}
  }
  return null;
}

// Recursive key-set comparison: objects must have exactly the recorded
// keys, arrays are compared element-wise over the indices both sides
// have, and scalar values are free to differ (model ranking is values).
function compareShape(actual, want, path, pushDiff) {
  if (Array.isArray(want)) {
    if (!Array.isArray(actual)) {
      pushDiff(`${path} is not an array`);
      return;
    }
    const n = Math.min(actual.length, want.length);
    for (let i = 0; i < n; i++) compareShape(actual[i], want[i], `${path}[${i}]`, pushDiff);
    return;
  }
  if (want && typeof want === "object") {
    if (!actual || typeof actual !== "object" || Array.isArray(actual)) {
      pushDiff(`${path} is not an object`);
      return;
    }
    if (!sameKeys(actual, want)) {
      pushDiff(`${path} keys differ: actual [${sortedKeys(actual).join(", ")}] vs recorded [${sortedKeys(want).join(", ")}]`);
    }
    for (const key of sortedKeys(want)) {
      if (key in actual) compareShape(actual[key], want[key], `${path}.${key}`, pushDiff);
    }
  }
}

const differences = [];
const diff = (message) => differences.push(message);
const recorded = parseRecordedBody();
const report = JSON.parse(readFileSync(reportPath, "utf8"));

// The run must be complete and 103 its only failure (or a clean 98/98):
// the exception is bounded by an auditable run, not a partial report.
if (typeof report.passed !== "number" || typeof report.total !== "number") {
  console.log("103: report is missing passed/total");
  process.exit(1);
}
if (report.total !== 98) {
  console.log(`103: not a full replay (total=${report.total})`);
  process.exit(1);
}
const failures = Array.isArray(report.failures) ? report.failures : [];
if (!Array.isArray(report.failures) || failures.length !== report.total - report.passed) {
  diff(
    `failures length (${Array.isArray(report.failures) ? failures.length : "not an array"}) ` +
      `does not equal total - passed (${report.total - report.passed})`,
  );
}
const failure = failures.find((f) => f && f.case === CASE);
if (failure) {
  if (failures.length !== 1) {
    const others = failures.filter((f) => f !== failure).map((f) => String(f?.case ?? "?"));
    diff(`103 is not the only failure; other failing case(s): ${others.join(", ")}`);
  }
} else if (report.passed !== report.total) {
  diff(`103 is not in failures but the run is not a clean 98/98 (passed=${report.passed}, total=${report.total})`);
}

let actual = null;
if (failure) {
  const problems = Array.isArray(failure.problems) ? failure.problems : [];
  const nonBody = problems.map((p) => p.field).filter((field) => field !== "body");
  if (nonBody.length) {
    diff(`non-body problem(s) present [${nonBody.join(", ")}]; status/headers must match the recording exactly`);
  }
  for (const problem of problems) {
    actual = bodyFromDetail(problem.detail) ?? actual;
  }
  if (!actual) diff("no actual response body found in the 103 problem detail");
}
// No failure entry on a clean 98/98: 103 matched the recording exactly.

if (actual) {
  if (!sameKeys(actual, recorded)) {
    diff(
      `top-level keys differ: actual [${sortedKeys(actual).join(", ")}] vs recorded [${sortedKeys(recorded).join(", ")}]`,
    );
  }
  compareShape(actual.system, recorded.system, "body.system", diff);
  if (!Array.isArray(actual.models)) {
    diff("body.models is not an array");
  } else {
    if (actual.models.length !== 5) diff(`models has ${actual.models.length} entries, expected 5`);
    // Every actual model is compared against recorded.models[0]'s key
    // set (all recorded models share it), recursing into nested objects
    // such as `scores`. `gguf_sources` entries are compared where the
    // recording has an entry shape to compare against (its first entry).
    const ggufEntry = recorded.models.flatMap((m) => (Array.isArray(m.gguf_sources) ? m.gguf_sources : []))[0];
    const template = ggufEntry ? { ...recorded.models[0], gguf_sources: [ggufEntry] } : recorded.models[0];
    actual.models.forEach((model, i) => {
      compareShape(model, template, `body.models[${i}]`, diff);
    });
  }
}

if (differences.length) {
  for (const d of differences) console.log(`103: shape difference: ${d}`);
  process.exit(1);
}
console.log("103: shape ok");
