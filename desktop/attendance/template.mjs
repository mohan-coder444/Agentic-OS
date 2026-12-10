import { createHash } from "node:crypto";

// The reviewed attendance service. This array is a byte-for-byte copy of the
// fixture the isolated runner accepted; the hash check below refuses to load if
// it ever drifts. Only the GET /attendance handler is rendered from an operation.
export const BASE_SHA256 =
  "d2adfe2530993e02827655b528226ca2c21e0302eba920cb3fe4fc55797c375a";
export const BASE_REVISION_ID = "base";

const BASE_SOURCE = [
  "// Negative control: identical to attendance-good except the Absent filter",
  "// renders its control but ignores the selection. The runner must fail only",
  "// the absent-filter check.",
  "import { randomUUID } from \"node:crypto\";",
  "import { readFileSync, renameSync, writeFileSync } from \"node:fs\";",
  "import { createServer } from \"node:http\";",
  "import { join } from \"node:path\";",
  "",
  "const port = Number(process.env.PORT);",
  "const dataDir = process.env.DATA_DIR ?? \"/data\";",
  "if (!Number.isInteger(port) || port < 1 || port > 65535) throw new Error(\"PORT required\");",
  "if (!dataDir.startsWith(\"/data\")) throw new Error(\"DATA_DIR must be the run-owned data mount\");",
  "",
  "const accounts = new Map([[\"room-north\", \"north-demo\"], [\"room-south\", \"south-demo\"]]);",
  "const sessions = new Map();",
  "const recordsPath = join(dataDir, \"records.json\");",
  "const pendingPath = join(dataDir, \"records.pending\");",
  "const statuses = new Map([[\"present\", \"Present\"], [\"absent\", \"Absent\"]]);",
  "const csp = \"default-src 'none'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'\";",
  "const escape = (input) => input.replace(/[&<>\"']/g, (char) => ({",
  "  \"&\": \"&amp;\", \"<\": \"&lt;\", \">\": \"&gt;\", '\"': \"&quot;\", \"'\": \"&#39;\",",
  "})[char]);",
  "",
  "function records() {",
  "  try {",
  "    return JSON.parse(readFileSync(recordsPath, \"utf8\"));",
  "  } catch (error) {",
  "    if (error.code !== \"ENOENT\") throw error;",
  "    return [];",
  "  }",
  "}",
  "",
  "function send(response, status, body, contentType = \"text/plain; charset=utf-8\") {",
  "  response.writeHead(status, {",
  "    \"Content-Type\": contentType,",
  "    \"Content-Security-Policy\": csp,",
  "    \"Cache-Control\": \"no-store\",",
  "    \"X-Content-Type-Options\": \"nosniff\",",
  "  }).end(body);",
  "}",
  "",
  "function html(response, markup) {",
  "  send(response, 200, `<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">",
  "    <title>Attendance reference</title></head><body><main>${markup}</main></body></html>`, \"text/html; charset=utf-8\");",
  "}",
  "",
  "function redirect(response, target) {",
  "  response.writeHead(303, { Location: target, \"Cache-Control\": \"no-store\" }).end();",
  "}",
  "",
  "async function form(request) {",
  "  if (request.headers[\"content-type\"]?.split(\";\")[0] !== \"application/x-www-form-urlencoded\") return null;",
  "  const chunks = [];",
  "  let size = 0;",
  "  for await (const chunk of request) {",
  "    size += chunk.length;",
  "    if (size > 4096) return null;",
  "    chunks.push(chunk);",
  "  }",
  "  return new URLSearchParams(Buffer.concat(chunks).toString(\"utf8\"));",
  "}",
  "",
  "function signedInAccount(request) {",
  "  const cookie = request.headers.cookie?.split(/;\\s*/).find((part) => part.startsWith(\"attendance_session=\"));",
  "  return sessions.get(cookie?.slice(\"attendance_session=\".length));",
  "}",
  "",
  "function attendance(response, account, saved) {",
  "  const rows = saved.map(({ student, status: state }) => `<tr><td>${escape(student)}</td><td>${statuses.get(state)}</td></tr>`).join(\"\");",
  "  html(response, `<h1>Attendance</h1><p>Signed in as ${escape(account)}</p>",
  "    <form method=\"post\" action=\"/attendance\">",
  "      <label>Student <input name=\"student\" maxlength=\"80\" required></label>",
  "      <label for=\"status\">Status</label>",
  "      <select id=\"status\" name=\"status\"><option value=\"present\">Present</option><option value=\"absent\">Absent</option></select>",
  "      <button>Record attendance</button>",
  "    </form><nav aria-label=\"Attendance filter\">",
  "      <a href=\"/attendance\">All</a> <a href=\"/attendance?status=absent\">Absent</a></nav>",
  "    <table><caption>Attendance records</caption>",
  "      <thead><tr><th scope=\"col\">Student</th><th scope=\"col\">Status</th></tr></thead><tbody>${rows}</tbody>",
  "    </table>`);",
  "}",
  "",
  "async function handle(request, response) {",
  "  const origin = `127.0.0.1:${server.address().port}`;",
  "  if (request.headers.host !== origin) return send(response, 403, \"Loopback only\");",
  "  const { pathname } = new URL(request.url, `http://${origin}`);",
  "  const account = signedInAccount(request);",
  "  if (request.method === \"GET\" && pathname === \"/\") {",
  "    if (account) return redirect(response, \"/attendance\");",
  "    return html(response, `<h1>Sign in</h1>",
  "      <form method=\"post\" action=\"/sign-in\">",
  "        <label>Account <input name=\"account\" required></label>",
  "        <label>Demo code <input type=\"password\" name=\"code\" required></label>",
  "        <button>Sign in</button>",
  "      </form>`);",
  "  }",
  "  if (request.method === \"POST\" && pathname === \"/sign-in\") {",
  "    const fields = await form(request);",
  "    const user = fields?.get(\"account\");",
  "    if (!accounts.has(user) || accounts.get(user) !== fields.get(\"code\")) {",
  "      return send(response, 401, \"Invalid sign-in\");",
  "    }",
  "    const session = randomUUID();",
  "    sessions.set(session, user);",
  "    response.setHeader(\"Set-Cookie\", `attendance_session=${session}; Path=/; HttpOnly; SameSite=Strict`);",
  "    return redirect(response, \"/attendance\");",
  "  }",
  "  if (request.method === \"GET\" && pathname === \"/api/attendance\") {",
  "    if (!account) return send(response, 401, \"Sign in required\");",
  "    const owned = records().filter((record) => record.owner === account);",
  "    return send(response, 200, JSON.stringify(owned.map(({ student, status }) => ({",
  "      student, status: statuses.get(status),",
  "    }))), \"application/json; charset=utf-8\");",
  "  }",
  "  if (pathname === \"/attendance\" && (request.method === \"GET\" || request.method === \"POST\")) {",
  "    if (!account) return redirect(response, \"/\");",
  "    if (request.method === \"GET\") {",
  "      // The reviewed defect: the filter control is rendered but not applied.",
  "      return attendance(response, account, records().filter((record) => record.owner === account));",
  "    }",
  "    const fields = await form(request);",
  "    const student = fields?.get(\"student\")?.trim();",
  "    const status = fields?.get(\"status\");",
  "    if (!student || student.length > 80 || !statuses.has(status)) return send(response, 400, \"Invalid record\");",
  "    const next = [...records(), { owner: account, student, status }];",
  "    writeFileSync(pendingPath, JSON.stringify(next));",
  "    renameSync(pendingPath, recordsPath);",
  "    return redirect(response, \"/attendance\");",
  "  }",
  "  return send(response, 404, \"Not found\");",
  "}",
  "",
  "const server = createServer({ requestTimeout: 5_000, headersTimeout: 5_000 }, (request, response) => {",
  "  void handle(request, response).catch((error) => {",
  "    console.error(error);",
  "    if (!response.headersSent) send(response, 500, \"Candidate error\");",
  "    else response.destroy();",
  "  });",
  "});",
  "",
  "server.listen(port, \"127.0.0.1\");",
  "",
].join("\n");

const STATUS_FILTER = "add-status-filter";
const FILTER_STATUSES = ["absent", "present"];
const GET_BRANCH = /(^    if \(request\.method === "GET"\) \{\r?\n)([\s\S]*?)(\r?\n    \}\r?\n    const fields = await form\(request\);)/gm;

function sha256(value) {
  return createHash("sha256").update(value).digest("hex");
}

function unsupported(message) {
  const error = new Error(message);
  error.code = "unsupported-input";
  return error;
}

if (sha256(BASE_SOURCE) !== BASE_SHA256) {
  throw new Error("reviewed attendance template changed");
}

function handlerMatch(source) {
  const matches = [...source.matchAll(GET_BRANCH)];
  if (matches.length !== 1) throw new Error("expected exactly one attendance GET handler");
  return matches[0];
}

function isOperation(operation) {
  return operation !== null && typeof operation === "object" && !Array.isArray(operation)
    && Object.keys(operation).length === 2
    && Object.hasOwn(operation, "operation") && Object.hasOwn(operation, "status")
    && operation.operation === STATUS_FILTER
    && FILTER_STATUSES.includes(operation.status);
}

// Render the reviewed base (null) or the candidate that adds one status view.
// The caller supplies only the operation; source bytes never come from it.
export function renderAttendance(operation) {
  if (operation === null) return { source: BASE_SOURCE, revisionId: BASE_REVISION_ID };
  if (!isOperation(operation)) throw unsupported("unsupported attendance operation");
  const match = handlerMatch(BASE_SOURCE);
  const newline = match[1].endsWith("\r\n") ? "\r\n" : "\n";
  const body = [
    'const selectedStatus = new URL(request.url, `http://${origin}`).searchParams.get("status");',
    `const filterStatus = ${JSON.stringify(operation.status)};`,
    "const ownedRows = records().filter((record) => record.owner === account);",
    "const visibleRows = selectedStatus === filterStatus",
    "  ? ownedRows.filter((record) => record.status === filterStatus)",
    "  : ownedRows;",
    "return attendance(response, account, visibleRows);",
  ].map((line) => `      ${line}`).join(newline);
  const start = match.index + match[1].length;
  const rendered = BASE_SOURCE.slice(0, start) + body + BASE_SOURCE.slice(start + match[2].length);
  return { source: rendered, revisionId: sha256(rendered) };
}
