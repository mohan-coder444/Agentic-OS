// Build-time exporter for the reviewed attendance templates.
//
// Writes the three exact source strings from ./template.mjs into the output
// directory (Rust's OUT_DIR). This is the ONLY way the reviewed sources reach
// Rust: they are never retyped by hand. Candidate code is never imported or
// evaluated here; template.mjs only renders its own reviewed operations.

import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { renderAttendance } from "./template.mjs";

const outDir = process.argv[2];
if (!outDir) throw new Error("usage: node export-reviewed.mjs <outDir>");

const reviewed = [
  ["base.mjs", renderAttendance(null).source],
  ["absent.mjs", renderAttendance({ operation: "add-status-filter", status: "absent" }).source],
  ["present.mjs", renderAttendance({ operation: "add-status-filter", status: "present" }).source],
];

mkdirSync(outDir, { recursive: true });
for (const [name, source] of reviewed) {
  const target = join(outDir, name);
  rmSync(target, { force: true });
  writeFileSync(target, source, { encoding: "utf8", flag: "wx" });
}
