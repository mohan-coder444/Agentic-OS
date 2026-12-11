// Validates a recording inputs file (the template or the built inputs.jsonl).
// Usage: node rust/stage0/check-inputs.mjs [inputs.jsonl] [routes.txt] [EXCLUDED.md]
// routes.txt holds one "METHOD /path" per line, every route of
// backend/*/routes/*.js and backend/services/cookbook/app.py.
// Exit code 0 when every check passes, 1 otherwise.
import { readFileSync, existsSync } from "node:fs";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const inputsPath = resolve(process.argv[2] || resolve(here, "inputs.jsonl"));
const routesPath = resolve(process.argv[3] || resolve(here, "routes.txt"));
const excludedPath = resolve(process.argv[4] || resolve(here, "EXCLUDED.md"));

const errors = [];
const warnings = [];
const BODY_FIELDS = ["body", "body_base64", "body_file"];
const KNOWN_FIELDS = new Set(["name", "method", "path", "headers", ...BODY_FIELDS, "flow"]);
const FLOW_FIELDS = new Set(["expect_status", "capture", "response_refs"]);
const BANNED_WORDS = ["search", "amazon", "trending", "news", "image", "picture", "photo"];
const LLM_PATHS = ["/agent/run", "/agent/upload", "/agent/vector/ingest", "/agent/vector/search"];

// 1. Parse every line.
const cases = [];
readFileSync(inputsPath, "utf8").split(/\r?\n/).forEach((line, i) => {
  if (!line.trim()) return;
  try {
    cases.push({ line: i + 1, ...JSON.parse(line) });
  } catch (e) {
    errors.push(`line ${i + 1}: not JSON (${e.message})`);
  }
});

// 2. Fields, names, bodies, flow, path bindings.
const names = [];
const captured = new Set();
for (const c of cases) {
  const at = `line ${c.line} (${c.name ?? "?"})`;
  for (const k of Object.keys(c)) if (k !== "line" && !KNOWN_FIELDS.has(k)) errors.push(`${at}: unknown field "${k}"`);
  if (typeof c.name !== "string" || !/^\d{3}-[a-z0-9]+(-[a-z0-9]+)*$/.test(c.name)) errors.push(`${at}: name must be NNN-service-what`);
  names.push(c.name);
  if (typeof c.method !== "string" || c.method !== c.method.toUpperCase()) errors.push(`${at}: method missing or not uppercase`);
  if (typeof c.path !== "string" || !c.path.startsWith("/")) errors.push(`${at}: path must start with /`);
  if (c.headers !== undefined && (typeof c.headers !== "object" || Object.values(c.headers).some((v) => typeof v !== "string")))
    errors.push(`${at}: headers must map strings to strings`);
  const bodies = BODY_FIELDS.filter((k) => c[k] !== undefined);
  if (bodies.length > 1) errors.push(`${at}: more than one of ${bodies.join(", ")}`);
  if (c.body_file && !existsSync(resolve(dirname(inputsPath), c.body_file)))
    warnings.push(`${at}: body_file ${c.body_file} not found next to the inputs (run make-upload.mjs)`);
  if (c.flow !== undefined) {
    for (const k of Object.keys(c.flow)) if (!FLOW_FIELDS.has(k)) errors.push(`${at}: unknown flow field "${k}"`);
    const s = c.flow.expect_status;
    if (!Number.isInteger(s) || s < 100 || s > 599) errors.push(`${at}: flow.expect_status must be an integer 100-599`);
  }
  // {{var}} only as a whole path segment, before the query, and captured earlier.
  const [pathOnly, query = ""] = String(c.path).split("?");
  if (query.includes("{{")) errors.push(`${at}: {{var}} in the query string`);
  for (const [k, v] of Object.entries(c.headers || {})) if (v.includes("{{")) errors.push(`${at}: {{var}} in header ${k}`);
  if (typeof c.body === "string" && c.body.includes("{{")) errors.push(`${at}: {{var}} in the body`);
  for (const seg of pathOnly.split("/")) {
    if (!seg.includes("{{")) continue;
    const m = /^\{\{([A-Za-z0-9_]+)\}\}$/.exec(seg);
    if (!m) errors.push(`${at}: {{var}} must be a whole path segment ("${seg}")`);
    else if (!captured.has(m[1])) errors.push(`${at}: {{${m[1]}}} is not captured by an earlier case`);
  }
  for (const v of Object.values(c.flow?.response_refs || {}))
    if (!captured.has(v)) errors.push(`${at}: response_refs uses ${v} before it is captured`);
  for (const v of Object.keys(c.flow?.capture || {})) captured.add(v);
}
const sorted = [...names].sort();
if (names.some((n, i) => n !== sorted[i])) errors.push("names are not in sorted order");
const dupes = names.filter((n, i) => names.indexOf(n) !== i);
if (dupes.length) errors.push(`duplicate names: ${[...new Set(dupes)].join(", ")}`);

// 3. Tokens: either all placeholders (template) or none (built file).
const text = readFileSync(inputsPath, "utf8");
const placeholders = [...new Set(text.match(/__TOKEN_[A-Z]+__/g) || [])];
const mode = placeholders.length ? "template" : "built";
const KNOWN_PLACEHOLDERS = ["__TOKEN_A__", "__TOKEN_B__", "__TOKEN_LOGOUT__", "__TOKEN_NOSID__"];
for (const p of placeholders) if (!KNOWN_PLACEHOLDERS.includes(p)) errors.push(`unknown placeholder ${p}`);
for (const c of cases) {
  const cookie = c.headers?.Cookie;
  if (cookie !== undefined && !/^sessionId=[^;\s]+$/.test(cookie)) errors.push(`line ${c.line}: Cookie must be sessionId=<token>`);
}

// 4. Safety rules for the agent.
const firstLedger = cases.findIndex((c) => c.method === "GET" && c.path === "/agent/ledger");
const firstModelCall = cases.findIndex((c) => c.method === "POST" && LLM_PATHS.includes(c.path));
if (firstLedger < 0) errors.push("GET /agent/ledger is missing");
else if (firstModelCall >= 0 && firstModelCall < firstLedger) errors.push("GET /agent/ledger must come before any LLM or embed call");
for (const c of cases.filter((c) => c.path === "/agent/run")) {
  const at = `line ${c.line} (${c.name})`;
  let body;
  try { body = JSON.parse(c.body); } catch { errors.push(`${at}: /agent/run body must be JSON`); continue; }
  if (body.model !== "local:qwen2.5-coder") errors.push(`${at}: /agent/run must send model local:qwen2.5-coder`);
  if (["image", "image_gen", "search"].includes(String(body.agent).toLowerCase())) errors.push(`${at}: agent ${body.agent} is unsafe`);
  if (body.agent === undefined || ["auto", "chat"].includes(String(body.agent).toLowerCase())) errors.push(`${at}: agent must route to the local model`);
  const words = BANNED_WORDS.filter((w) => String(c.body).toLowerCase().includes(w));
  if (words.length) errors.push(`${at}: body contains ${words.join(", ")}`);
}
const logoutCalls = cases.filter((c) => c.method === "POST" && c.path === "/auth/logout" && c.headers?.Cookie);
for (const c of logoutCalls) {
  if (mode === "template" && c.headers.Cookie !== "sessionId=__TOKEN_LOGOUT__") errors.push(`line ${c.line}: logout must use the throwaway session`);
}

// 5. Route coverage against the research table.
function routeRegex(path) {
  const parts = path.split("/").map((seg) => {
    if (/^:[A-Za-z_]+$/.test(seg) || /^\{[A-Za-z_]+\}$/.test(seg)) return "[^/]+";
    if (/^\{[A-Za-z_]+:path\}$/.test(seg)) return ".+";
    return seg.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  });
  return new RegExp(`^${parts.join("/")}$`);
}
const routes = [];
readFileSync(routesPath, "utf8").split(/\r?\n/).forEach((line, i) => {
  if (!line.trim()) return;
  const m = /^([A-Z]+) (\/\S*)$/.exec(line.trim());
  if (m) routes.push({ n: i + 1, method: m[1], path: m[2] });
  else errors.push(`${routesPath} line ${i + 1}: expected "METHOD /path"`);
});
if (routes.length === 0) errors.push(`no route table found in ${routesPath}`);
const excluded = existsSync(excludedPath) ? readFileSync(excludedPath, "utf8") : "";
if (!excluded) errors.push(`${excludedPath} is missing`);
const uncovered = [];
let inInputs = 0;
let onlyExcluded = 0;
for (const r of routes) {
  const re = routeRegex(r.path);
  const hit = cases.some((c) => c.method === r.method && re.test(String(c.path).split("?")[0]));
  const listed = excluded.includes(`${r.method} \`${r.path}\``);
  if (hit) inInputs++;
  else if (listed) onlyExcluded++;
  else uncovered.push(`#${r.n} ${r.method} ${r.path}`);
}
if (uncovered.length) errors.push(`routes in neither inputs nor EXCLUDED.md: ${uncovered.join("; ")}`);
if (!cases.some((c) => c.method === "OPTIONS" && c.headers?.Origin === "http://localhost:4321")) errors.push("CORS preflight from http://localhost:4321 is missing");

for (const w of warnings) console.log(`warn: ${w}`);
for (const e of errors) console.log(`error: ${e}`);
console.log(
  `${errors.length ? "FAIL" : "OK"}: ${cases.length} cases (${mode}), ${captured.size} captures, ` +
    `${routes.length} routes: ${inInputs} in inputs, ${onlyExcluded} only in EXCLUDED.md, ${uncovered.length} uncovered; ` +
    `${errors.length} errors, ${warnings.length} warnings`,
);
process.exit(errors.length ? 1 : 0);
