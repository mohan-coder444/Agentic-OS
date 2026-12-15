// Shape checker for the hardware-bound case 103-cookbook-models (owner
// ruling, 2026-12-15): the Cookbook ranks models by the Docker VM's free
// RAM at request time, so the `models` list contents may differ from the
// recording. What must not differ is the shape: only a body difference
// inside `models` is allowed (status and headers matching the recording
// exactly, so 103 must not report any other problem field), a `system`
// object with the recorded keys, and a `models` array of exactly 5 objects
// each with the recorded key set.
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

const differences = [];
const recorded = parseRecordedBody();
const report = JSON.parse(readFileSync(reportPath, "utf8"));
const failures = Array.isArray(report.failures) ? report.failures : [];
const failure = failures.find((f) => f && f.case === CASE);

let actual = null;
if (!failure) {
  // No failure entry: 103 matched the recording exactly (shape included),
  // provided the run actually included every case.
  if (typeof report.passed === "number" && typeof report.total === "number" && report.passed < report.total) {
    differences.push(`${CASE} not in failures but passed (${report.passed}) < total (${report.total}); cannot verify`);
  }
} else {
  const problems = Array.isArray(failure.problems) ? failure.problems : [];
  const nonBody = problems.map((p) => p.field).filter((field) => field !== "body");
  if (nonBody.length) {
    differences.push(
      `non-body problem(s) present [${nonBody.join(", ")}]; status/headers must match the recording exactly`,
    );
  }
  for (const problem of problems) {
    actual = bodyFromDetail(problem.detail) ?? actual;
  }
  if (!actual) differences.push("no actual response body found in the 103 problem detail");
}

if (actual) {
  if (!actual.system || typeof actual.system !== "object" || Array.isArray(actual.system)) {
    differences.push("body.system is not an object");
  } else if (!sameKeys(actual.system, recorded.system)) {
    differences.push(
      `system keys differ: actual [${sortedKeys(actual.system).join(", ")}] vs recorded [${sortedKeys(recorded.system).join(", ")}]`,
    );
  }
  if (!Array.isArray(actual.models)) {
    differences.push("body.models is not an array");
  } else {
    if (actual.models.length !== 5) differences.push(`models has ${actual.models.length} entries, expected 5`);
    actual.models.forEach((model, i) => {
      const want = recorded.models[Math.min(i, recorded.models.length - 1)];
      if (!model || typeof model !== "object" || Array.isArray(model)) {
        differences.push(`models[${i}] is not an object`);
      } else if (want && !sameKeys(model, want)) {
        differences.push(
          `models[${i}] keys differ: actual [${sortedKeys(model).join(", ")}] vs recorded [${sortedKeys(want).join(", ")}]`,
        );
      }
    });
  }
}

if (differences.length) {
  for (const d of differences) console.log(`103: shape difference: ${d}`);
  process.exit(1);
}
console.log("103: shape ok");
