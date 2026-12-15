// Ensures the root .env carries NEXUS_SERVICE_KEY (32 random bytes,
// base64url, 43 chars). Prints only "created" or "present" — never the
// value. Existing line endings (CRLF or LF) are preserved; an existing
// empty NEXUS_SERVICE_KEY= line is filled in place, not duplicated.
//
//   node scripts/ensure-service-key.mjs <path-to-root-.env>
import { randomBytes } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";

const file = process.argv[2];
if (!file) {
  process.stderr.write("usage: node scripts/ensure-service-key.mjs <path-to-root-.env>\n");
  process.exit(1);
}

const content = existsSync(file) ? readFileSync(file, "utf8") : "";
const eol = content.includes("\r\n") ? "\r\n" : "\n";
const lines = content.split(/\r?\n/);
const existingAt = lines.findIndex((l) => l.startsWith("NEXUS_SERVICE_KEY="));

if (existingAt >= 0 && lines[existingAt].slice("NEXUS_SERVICE_KEY=".length).trim()) {
  console.log("present");
  process.exit(0);
}

const value = randomBytes(32).toString("base64url");
const line = `NEXUS_SERVICE_KEY=${value}`;

if (existingAt >= 0) {
  lines[existingAt] = line;
  writeFileSync(file, lines.join(eol), "utf8");
} else {
  let out = content;
  if (out.length && !out.endsWith("\n")) out += eol;
  out += line + eol;
  writeFileSync(file, out, "utf8");
}
console.log("created");
