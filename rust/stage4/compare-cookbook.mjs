// The Stage 4 Cookbook gate over a `rust-anything app replay --json` report.
//
// Stage 3 carried a shape-only exception for case 103 (the Cookbook ranked
// models by the Docker VM's free RAM, so the `models` list differed). Stage 4
// pins the hardware profile (`rust/stage4/profiles/case-103.json`,
// `available_ram_gb = 6.2`) and serves the Cookbook from Rust, so the
// exception is gone: all 25 Cookbook cases 100-124 must pass exactly, and any
// report that still marks a difference as tolerated is refused.
//
// Usage: node rust/stage4/compare-cookbook.mjs <replay --json report>
// Exit 0 only when the report is a complete originals replay (98 cases, no
// skips) with none of the 25 Cookbook cases failing and no shape-only
// exception flag anywhere. Only case names are printed, never response data.
import { readFileSync } from "node:fs";
import { isMainScript } from "../stage3/is-main.mjs";

export const FIRST_CASE = 100;
export const LAST_CASE = 124;

// Every spelling a "this difference is tolerated" marker has used, or could
// plausibly use, in a replay report. Any one of them fails the gate.
const EXCEPTION_KEYS = [
  "exception",
  "exceptions",
  "shape_only",
  "shape-only",
  "shapeOnly",
  "shape_only_exception",
  "shape_only_exceptions",
  "expectedFailure",
  "expected_failure",
  "tolerated",
  "allowed_difference",
];

// The originals replay is exactly these 98 cases (see rust/app-cases/http).
const ORIGINALS_TOTAL = 98;

function caseId(value) {
  if (typeof value === "number" && Number.isFinite(value)) return Math.trunc(value);
  const text =
    typeof value === "string"
      ? value
      : typeof value?.case === "string"
        ? value.case
        : typeof value?.case === "number"
          ? String(value.case)
          : "";
  const match = /^(\d+)(?:-|$)/.exec(text.trim());
  return match ? Number(match[1]) : null;
}

function isCookbookCase(id) {
  return id !== null && id >= FIRST_CASE && id <= LAST_CASE;
}

function describeFailure(failure) {
  const problems = Array.isArray(failure?.problems) ? failure.problems : [];
  const fields = problems
    .map((problem) => String(problem?.field ?? "").trim())
    .filter(Boolean);
  return fields.length ? ` (problems: ${fields.join(", ")})` : "";
}

function exceptionKeysOwnedBy(value) {
  if (!value || typeof value !== "object") return [];
  return EXCEPTION_KEYS.filter((key) => {
    if (!(key in value)) return false;
    // An empty list authorises nothing; only a non-empty one is an
    // exception. A scalar marker fails on presence.
    if (Array.isArray(value[key])) return value[key].length > 0;
    return true;
  });
}

// The replay JSON is written by the harness, which may emit UTF-16 with a
// BOM (Stage 3 needed a UTF-8 copy for its checker). Decode all three forms
// so the gate reads the report as written.
export function decodeReport(bytes) {
  const buffer = Buffer.isBuffer(bytes) ? bytes : Buffer.from(bytes);
  if (buffer.length >= 3 && buffer[0] === 0xef && buffer[1] === 0xbb && buffer[2] === 0xbf) {
    return buffer.subarray(3).toString("utf8");
  }
  if (buffer.length >= 2 && buffer[0] === 0xff && buffer[1] === 0xfe) {
    return buffer.subarray(2).toString("utf16le");
  }
  if (buffer.length >= 2 && buffer[0] === 0xfe && buffer[1] === 0xff) {
    const body = Buffer.from(buffer.subarray(2));
    if (body.length % 2 === 0) body.swap16();
    return body.toString("utf16le");
  }
  return buffer.toString("utf8");
}

// Returns the reasons the report does not prove a clean Cookbook replay. An
// empty array is the gate passing.
export function checkCookbookReport(report) {
  if (!report || typeof report !== "object" || Array.isArray(report)) {
    return ["the report is not a JSON object"];
  }
  const { passed, total } = report;
  if (typeof passed !== "number" || typeof total !== "number") {
    return ["the report is missing passed/total"];
  }
  const problems = [];
  const failures = Array.isArray(report.failures) ? report.failures : [];
  if (!Array.isArray(report.failures)) {
    problems.push("the report's failures is not an array");
  }
  if (failures.length !== total - passed) {
    problems.push(
      `failures length (${failures.length}) does not equal total - passed (${total - passed})`,
    );
  }
  if (total !== ORIGINALS_TOTAL) {
    problems.push(
      `not the full originals replay: total=${total}, expected ${ORIGINALS_TOTAL}`,
    );
  }
  if ("skipped" in report) {
    if (typeof report.skipped !== "number") {
      problems.push("the report's skipped is not a number; a count is the only evidence");
    } else if (report.skipped !== 0) {
      problems.push(`the run skipped ${report.skipped} case(s); a skip is not a pass`);
    }
  }

  // No shape-only exception, at the top level or on any failure.
  for (const key of exceptionKeysOwnedBy(report)) {
    problems.push(`the report carries ${key}; Stage 4 carries no shape-only exception`);
  }

  for (const failure of failures) {
    const id = caseId(failure);
    const name = String(failure?.case ?? "?");
    for (const key of exceptionKeysOwnedBy(failure)) {
      problems.push(
        `${name} carries ${key}; Stage 4 carries no shape-only exception (the pin makes every case exact)`,
      );
    }
    if (id === null) {
      problems.push(`failure ${name} is not a case name`);
      continue;
    }
    if (isCookbookCase(id)) {
      const why =
        id === 103
          ? "; Stage 4 carries no shape-only exception for case 103, it must pass exactly with the pinned profile"
          : "";
      problems.push(`cookbook case ${name} failed${describeFailure(failure)}; no exception may rescue it${why}`);
    }
  }

  // When the report lists the cases it ran, every one of the 25 must be in
  // it: a missing case is not a pass. A report without such a list is fine —
  // the 98-case total and the failure list are then the evidence. An empty
  // list, however, lists no case that ran and proves nothing.
  if (Array.isArray(report.cases)) {
    if (report.cases.length === 0) {
      problems.push("the report's cases list is empty; it lists no case that ran");
    } else {
      const listed = new Set(report.cases.map(caseId).filter((id) => id !== null));
      if (listed.size) {
        for (let id = FIRST_CASE; id <= LAST_CASE; id++) {
          if (!listed.has(id)) problems.push(`cookbook case ${id}-* is missing from the report`);
        }
      }
    }
  }
  return problems;
}

if (isMainScript(import.meta.url)) {
  const reportPath = process.argv[2];
  if (!reportPath) {
    process.stderr.write(
      "usage: node rust/stage4/compare-cookbook.mjs <replay --json report>\n",
    );
    process.exit(2);
  }
  let report;
  try {
    report = JSON.parse(decodeReport(readFileSync(reportPath)));
  } catch {
    process.stderr.write("compare-cookbook: the report is not readable JSON\n");
    process.exit(2);
  }
  const problems = checkCookbookReport(report);
  if (problems.length) {
    for (const problem of problems) process.stdout.write(`cookbook: ${problem}\n`);
    process.exit(1);
  }
  process.stdout.write(
    `cookbook: all ${LAST_CASE - FIRST_CASE + 1} cases (${FIRST_CASE}-${LAST_CASE}) passed; ` +
      `report ${report.passed}/${report.total} with no shape-only exception\n`,
  );
}
