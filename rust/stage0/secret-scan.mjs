// One-off: search rust/app-cases for every secret-like value from the test-root .env files.
// Prints only counts and matching file names, never values.
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join, relative } from "node:path";

const root = process.env.NEXUS_TEST_ROOT || "D:/MY PROJECTS/CLG projects/Multi Agentic platform/1.cortexAI";
const repo = new URL("../../", import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1");
const envFiles = [".env", "backend/gateway/.env", "backend/services/agent/.env", "backend/services/auth/.env",
  "backend/services/chat/.env", "backend/services/cookbook/.env", "frontend/.env", "frontend/.env.desktop"];
const SECRET_NAME = /MONGO|URI|SECRET|PASSWORD|TOKEN|KEY|CREDENTIAL|PRIVATE/i;

const secrets = new Set();
for (const f of envFiles) {
  let text;
  try { text = readFileSync(join(root, f), "utf8"); } catch { continue; }
  for (const line of text.split(/\r?\n/)) {
    const m = /^\s*(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*)$/.exec(line);
    if (!m || !SECRET_NAME.test(m[1])) continue;
    let v = m[2].trim().replace(/^(['"])(.*)\1$/, "$2");
    if (v.length < 8) continue;
    secrets.add(v);
    // Also the credential part of a Mongo URI (user:pass@), in case only that leaks.
    const cred = /^mongodb(?:\+srv)?:\/\/([^@/]+)@/.exec(v);
    if (cred) for (const part of cred[1].split(":")) if (part.length >= 8) secrets.add(decodeURIComponent(part));
  }
}
// The service-account private key file content (case 018 mounts it).
try {
  const sa = JSON.parse(readFileSync(join(root, "backend/services/auth/serviceAccountKey.json"), "utf8"));
  for (const k of ["private_key", "private_key_id", "client_id"]) if (sa[k] && String(sa[k]).length >= 8) secrets.add(String(sa[k]));
} catch {}

function walk(dir, out = []) {
  for (const e of readdirSync(dir)) {
    const p = join(dir, e);
    statSync(p).isDirectory() ? walk(p, out) : out.push(p);
  }
  return out;
}
const files = walk(join(repo, "rust/app-cases"));
const matches = new Set();
let m = 0;
for (const f of files) {
  const text = readFileSync(f).toString("latin1");
  for (const s of secrets) if (text.includes(Buffer.from(s, "utf8").toString("latin1"))) { m++; matches.add(relative(repo, f)); }
}
console.log(`${secrets.size} secrets checked, ${m} matches in ${files.length} files`);
for (const f of matches) console.log(`match: ${f}`);
