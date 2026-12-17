// Compares two recorded case folders (old vs new) case by case: every
// `.toml` (request line/headers/body and response status/headers) and every
// `.body` must be byte-identical, and `rust-anything.json` must be equal as
// parsed JSON. `.effects` files are deliberately NOT compared — re-recording
// to repair effects is the whole point of a re-record. Any other difference
// is reported (file names and sizes/offsets only, never file contents, which
// include session cookies) and makes the CLI exit 1.
//
// Usage: node rust/stage3/compare-recordings.mjs <oldDir> <newDir>
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { isMainScript } from "./is-main.mjs";

function caseNames(dir) {
  const httpDir = join(dir, "http");
  if (!existsSync(httpDir)) return new Set();
  return new Set(
    readdirSync(httpDir)
      .filter((name) => name.endsWith(".toml"))
      .map((name) => name.slice(0, -".toml".length)),
  );
}

function readOrNull(path) {
  return existsSync(path) ? readFileSync(path) : null;
}

function describeDiff(a, b) {
  if (a === null || b === null) return `presence differs (old=${a ? a.length : "missing"}B new=${b ? b.length : "missing"}B)`;
  let offset = 0;
  const limit = Math.min(a.length, b.length);
  while (offset < limit && a[offset] === b[offset]) offset += 1;
  return `length old=${a.length}B new=${b.length}B, first difference at byte ${offset}`;
}

export function compareRecordings(oldDir, newDir) {
  const differences = [];
  const oldCases = caseNames(oldDir);
  const newCases = caseNames(newDir);
  for (const name of [...new Set([...oldCases, ...newCases])].sort()) {
    if (!oldCases.has(name)) {
      differences.push(`${name} only in new`);
      continue;
    }
    if (!newCases.has(name)) {
      differences.push(`${name} only in old`);
      continue;
    }
    for (const ext of [".toml", ".body"]) {
      const before = readOrNull(join(oldDir, "http", `${name}${ext}`));
      const after = readOrNull(join(newDir, "http", `${name}${ext}`));
      if (before === null || after === null || !before.equals(after)) {
        differences.push(`${name}${ext}: ${describeDiff(before, after)}`);
      }
    }
  }
  const beforeJson = readOrNull(join(oldDir, "rust-anything.json"));
  const afterJson = readOrNull(join(newDir, "rust-anything.json"));
  if (beforeJson === null || afterJson === null) {
    differences.push(`rust-anything.json: ${describeDiff(beforeJson, afterJson)}`);
  } else {
    let before, after, parseError = null;
    try {
      before = JSON.parse(beforeJson.toString("utf8"));
      after = JSON.parse(afterJson.toString("utf8"));
    } catch (error) {
      parseError = error;
    }
    if (parseError) {
      differences.push(`rust-anything.json: unparseable (${parseError.message})`);
    } else if (JSON.stringify(before) !== JSON.stringify(after)) {
      const keys = [...new Set([...Object.keys(before), ...Object.keys(after)])].sort();
      const changed = keys.filter((k) => JSON.stringify(before[k]) !== JSON.stringify(after[k]));
      differences.push(`rust-anything.json: parsed value differs in ${changed.join(", ") || "(nested)"}`);
    }
  }
  return { cases: [...oldCases].sort(), differences };
}

if (isMainScript(import.meta.url)) {
  const [oldDir, newDir] = process.argv.slice(2);
  if (!oldDir || !newDir) {
    process.stderr.write("usage: node rust/stage3/compare-recordings.mjs <oldDir> <newDir>\n");
    process.exit(2);
  }
  const { cases, differences } = compareRecordings(oldDir, newDir);
  for (const difference of differences) process.stdout.write(`DIFF ${difference}\n`);
  process.stdout.write(
    differences.length
      ? `${differences.length} non-effects difference(s) across ${cases.length} old cases\n`
      : `no non-effects differences across ${cases.length} cases\n`,
  );
  process.exit(differences.length ? 1 : 0);
}
