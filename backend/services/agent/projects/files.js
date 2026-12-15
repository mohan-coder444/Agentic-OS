// Deterministic bundle for a validated definition. server.js, public/app.js
// and public/styles.css are fixed sources; the definition only reaches the
// bundle as JSON data (app.json) and as escaped text in index.html. Nexus
// never runs these files; they are for the user to inspect and download.

export const BUNDLE_FILES = Object.freeze([
  "README.md",
  "package.json",
  "app.json",
  "server.js",
  "public/index.html",
  "public/styles.css",
  "public/app.js",
]);

export function escapeHtml(text) {
  return String(text)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

function packageName(title) {
  const slug = title.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 50);
  return slug || "data-app";
}

export const SERVER_SOURCE = String.raw`// Standalone data app: a record API and a static UI, no dependencies.
// Listens on 127.0.0.1 only. Records are stored in data/records.json.
import http from "node:http";
import { readFileSync, existsSync } from "node:fs";
import { mkdir, readFile, writeFile, rename } from "node:fs/promises";
import { randomBytes } from "node:crypto";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = path.dirname(fileURLToPath(import.meta.url));
const DATA_FILE = path.join(ROOT, "data", "records.json");
const DEFINITION = JSON.parse(readFileSync(path.join(ROOT, "app.json"), "utf8"));
const FIELDS = new Map(DEFINITION.fields.map((field) => [field.id, field]));
const PORT = Number(process.env.PORT ?? 3000);
const MAX_BODY = 64 * 1024;
const MAX_RECORDS = 5000;
const VALUE_LIMIT = 2000;

const STATIC = {
  "/": ["index.html", "text/html; charset=utf-8"],
  "/index.html": ["index.html", "text/html; charset=utf-8"],
  "/app.js": ["app.js", "text/javascript; charset=utf-8"],
  "/styles.css": ["styles.css", "text/css; charset=utf-8"],
};
const SECURITY_HEADERS = {
  "content-security-policy": "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'",
  "x-content-type-options": "nosniff",
  "referrer-policy": "no-referrer",
};

let queue = Promise.resolve();
function serialized(task) {
  const run = queue.then(task, task);
  queue = run.catch(() => {});
  return run;
}

async function loadRecords() {
  if (!existsSync(DATA_FILE)) return [];
  const data = JSON.parse(await readFile(DATA_FILE, "utf8"));
  return Array.isArray(data.records) ? data.records : [];
}

async function saveRecords(records) {
  await mkdir(path.dirname(DATA_FILE), { recursive: true });
  const temp = DATA_FILE + "." + randomBytes(6).toString("hex") + ".tmp";
  await writeFile(temp, JSON.stringify({ records }, null, 2));
  for (let attempt = 0; ; attempt += 1) {
    try {
      await rename(temp, DATA_FILE);
      return;
    } catch (error) {
      if (attempt >= 5 || !["EPERM", "EBUSY", "EACCES"].includes(error.code)) throw error;
      await new Promise((resolve) => setTimeout(resolve, 20 * (attempt + 1)));
    }
  }
}

class BadRequest extends Error {}

// DNS rebinding and cross-site requests: only loopback Host names are served,
// and a write must be JSON with either no Origin or this server's own origin.
const LOOPBACK_HOST = /^(127\.0\.0\.1|localhost|\[::1\])(:\d{1,5})?$/i;

function guard(req, res) {
  const host = String(req.headers.host || "");
  if (!LOOPBACK_HOST.test(host)) {
    send(res, 421, { message: "This app only answers on 127.0.0.1." });
    return false;
  }
  if (req.method === "GET" || req.method === "HEAD") return true;
  const origin = req.headers.origin;
  if (origin !== undefined && origin !== "http://" + host.toLowerCase()) {
    send(res, 403, { message: "Cross-site requests are not allowed." });
    return false;
  }
  if (req.method === "POST") {
    const type = String(req.headers["content-type"] || "").split(";")[0].trim().toLowerCase();
    if (type !== "application/json") {
      send(res, 415, { message: "Send JSON with Content-Type: application/json." });
      return false;
    }
  }
  return true;
}

function cleanValues(values) {
  if (values === null || typeof values !== "object" || Array.isArray(values)) throw new BadRequest("values must be an object.");
  const clean = {};
  for (const key of Object.keys(values)) {
    const field = FIELDS.get(key);
    if (!field) throw new BadRequest("Unknown field: " + key);
    const value = values[key];
    if (value === null || value === undefined || value === "") continue;
    if (field.type === "number") {
      if (typeof value !== "number" || !Number.isFinite(value)) throw new BadRequest(field.label + " must be a finite number.");
    } else {
      if (typeof value !== "string") throw new BadRequest(field.label + " must be text.");
      if (value.length > VALUE_LIMIT) throw new BadRequest(field.label + " is too long.");
      if (field.type === "choice" && !field.options.includes(value)) throw new BadRequest(field.label + " must be one of its choices.");
    }
    clean[key] = value;
  }
  if (Object.keys(clean).length === 0) throw new BadRequest("Fill in at least one field.");
  return clean;
}

function matches(record, query) {
  const field = FIELDS.get(DEFINITION.filterField);
  if (!field || !query) return true;
  const value = Object.hasOwn(record.values, field.id) ? record.values[field.id] : undefined;
  if (value === undefined) return false;
  if (field.type === "choice") return value === query;
  if (field.type === "number") return value === Number(query);
  return value.toLowerCase().includes(query.toLowerCase());
}

function send(res, status, body) {
  res.writeHead(status, { "content-type": "application/json; charset=utf-8", ...SECURITY_HEADERS });
  res.end(JSON.stringify(body));
}

function readBody(req) {
  return new Promise((resolve, reject) => {
    let size = 0;
    const chunks = [];
    req.on("data", (chunk) => {
      size += chunk.length;
      if (size > MAX_BODY) {
        reject(new BadRequest("Request body is too large."));
        req.destroy();
      } else chunks.push(chunk);
    });
    req.on("end", () => {
      try {
        resolve(JSON.parse(Buffer.concat(chunks).toString("utf8")));
      } catch {
        reject(new BadRequest("Body is not valid JSON."));
      }
    });
    req.on("error", reject);
  });
}

async function handle(req, res) {
  if (!guard(req, res)) return;
  const url = new URL(req.url, "http://127.0.0.1");
  const route = url.pathname;
  if (req.method === "GET" && Object.hasOwn(STATIC, route)) {
    const [file, type] = STATIC[route];
    res.writeHead(200, { "content-type": type, ...SECURITY_HEADERS });
    res.end(await readFile(path.join(ROOT, "public", file)));
    return;
  }
  if (req.method === "GET" && route === "/api/definition") return send(res, 200, { definition: DEFINITION });
  if (route === "/api/records" && req.method === "GET") {
    const query = (url.searchParams.get("q") || "").trim();
    const records = await serialized(loadRecords);
    return send(res, 200, { records: records.filter((record) => matches(record, query)) });
  }
  if (route === "/api/records" && req.method === "POST") {
    const body = await readBody(req);
    const values = cleanValues(body && body.values);
    const record = await serialized(async () => {
      const records = await loadRecords();
      if (records.length >= MAX_RECORDS) throw new BadRequest("This app is limited to " + MAX_RECORDS + " records.");
      const created = { id: randomBytes(12).toString("hex"), values };
      await saveRecords([...records, created]);
      return created;
    });
    return send(res, 201, { record });
  }
  const match = /^\/api\/records\/([a-f0-9]{24})$/.exec(route);
  if (match && req.method === "DELETE") {
    const removed = await serialized(async () => {
      const records = await loadRecords();
      const kept = records.filter((record) => record.id !== match[1]);
      if (kept.length === records.length) return false;
      await saveRecords(kept);
      return true;
    });
    return removed ? send(res, 200, { ok: true }) : send(res, 404, { message: "Record not found." });
  }
  return send(res, 404, { message: "Not found." });
}

const server = http.createServer((req, res) => {
  handle(req, res).catch((error) => {
    if (error instanceof BadRequest) return send(res, 400, { message: error.message });
    console.error(error);
    send(res, 500, { message: "Something went wrong." });
  });
});

server.listen(PORT, "127.0.0.1", () => {
  console.log("Listening on http://127.0.0.1:" + server.address().port);
});
`;

export const CLIENT_SOURCE = String.raw`// Browser UI for the data app. Values are rendered with textContent only.
(function () {
  "use strict";
  var NUMBER = /^[+-]?(\d+(\.\d*)?|\.\d+)(e[+-]?\d+)?$/i;
  var definition = null;
  var inputs = {};
  var form = document.getElementById("record-form");
  var list = document.getElementById("records");
  var filter = document.getElementById("filter");
  var message = document.getElementById("message");

  function say(text) {
    message.textContent = text || "";
  }

  function request(url, init) {
    return fetch(url, init).then(function (res) {
      return res.json().then(function (body) {
        if (!res.ok) throw new Error((body && body.message) || "Request failed.");
        return body;
      });
    });
  }

  function buildForm() {
    var nodes = [];
    definition.fields.forEach(function (field) {
      var label = document.createElement("label");
      var caption = document.createElement("span");
      caption.textContent = field.label;
      var input;
      if (field.type === "choice") {
        input = document.createElement("select");
        var blank = document.createElement("option");
        blank.value = "";
        blank.textContent = "Choose…";
        input.append(blank);
        field.options.forEach(function (choice) {
          var option = document.createElement("option");
          option.value = choice;
          option.textContent = choice;
          input.append(option);
        });
      } else {
        input = document.createElement("input");
        input.type = "text";
        if (field.type === "number") input.inputMode = "decimal";
      }
      input.name = field.id;
      inputs[field.id] = input;
      label.append(caption, input);
      nodes.push(label);
    });
    var submit = document.createElement("button");
    submit.type = "submit";
    submit.textContent = "Add record";
    nodes.push(submit);
    form.replaceChildren.apply(form, nodes);
  }

  function buildFilter() {
    var field = definition.fields.filter(function (f) { return f.id === definition.filterField; })[0];
    var caption = document.getElementById("filter-label");
    if (!field) {
      caption.textContent = "";
      return;
    }
    caption.textContent = "Filter by " + field.label;
    if (field.type === "choice") {
      var all = document.createElement("option");
      all.value = "";
      all.textContent = "All";
      var options = [all];
      field.options.forEach(function (choice) {
        var option = document.createElement("option");
        option.value = choice;
        option.textContent = choice;
        options.push(option);
      });
      filter.replaceChildren.apply(filter, options);
    }
  }

  function renderRecords(records) {
    var items = records.map(function (record) {
      var item = document.createElement("li");
      definition.fields.forEach(function (field) {
        if (!Object.prototype.hasOwnProperty.call(record.values, field.id)) return;
        var row = document.createElement("span");
        row.textContent = field.label + ": " + String(record.values[field.id]);
        item.append(row);
      });
      var remove = document.createElement("button");
      remove.type = "button";
      remove.textContent = "Delete";
      remove.addEventListener("click", function () {
        request("/api/records/" + encodeURIComponent(record.id), { method: "DELETE" })
          .then(loadRecords)
          .catch(function (error) { say(error.message); });
      });
      item.append(remove);
      return item;
    });
    list.replaceChildren.apply(list, items);
  }

  function loadRecords() {
    var query = String(filter.value || "").trim();
    var url = "/api/records" + (query ? "?q=" + encodeURIComponent(query) : "");
    return request(url).then(function (body) { renderRecords(body.records || []); });
  }

  function collect() {
    var values = {};
    var problems = [];
    definition.fields.forEach(function (field) {
      var text = String(inputs[field.id].value || "").trim();
      if (!text) return;
      if (field.type === "number") {
        var number = NUMBER.test(text) ? Number(text) : NaN;
        if (!isFinite(number)) problems.push(field.label + " must be a number.");
        else values[field.id] = number;
      } else {
        values[field.id] = text;
      }
    });
    return { values: values, problems: problems };
  }

  form.addEventListener("submit", function (event) {
    event.preventDefault();
    var result = collect();
    if (result.problems.length) return say(result.problems.join(" "));
    if (!Object.keys(result.values).length) return say("Fill in at least one field.");
    say("");
    request("/api/records", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ values: result.values }),
    })
      .then(function () {
        Object.keys(inputs).forEach(function (id) { inputs[id].value = ""; });
        return loadRecords();
      })
      .catch(function (error) { say(error.message); });
  });

  function onFilter() {
    loadRecords().catch(function (error) { say(error.message); });
  }
  filter.addEventListener("input", onFilter);
  filter.addEventListener("change", onFilter);

  request("/api/definition")
    .then(function (body) {
      definition = body.definition;
      document.getElementById("title").textContent = definition.title;
      buildForm();
      buildFilter();
      return loadRecords();
    })
    .catch(function (error) { say(error.message); });
})();
`;

export const STYLES_SOURCE = `:root { color-scheme: light dark; font-family: system-ui, sans-serif; }
body { margin: 0 auto; max-width: 720px; padding: 24px; line-height: 1.4; }
h1 { font-size: 1.5rem; }
form { display: grid; gap: 12px; margin-bottom: 24px; }
label { display: grid; gap: 4px; }
input, select, button { font: inherit; padding: 6px 8px; }
button { cursor: pointer; justify-self: start; }
.filter { display: grid; gap: 4px; margin-bottom: 12px; }
#records { list-style: none; padding: 0; display: grid; gap: 8px; }
#records li { border: 1px solid #8884; border-radius: 6px; padding: 8px 12px; display: grid; gap: 2px; }
#message { min-height: 1.4em; color: #c33; }
`;

function indexHtml(definition) {
  const title = escapeHtml(definition.title);
  const filter = definition.fields.find((field) => field.id === definition.filterField);
  const control = filter?.type === "choice" ? `<select id="filter"></select>` : `<input id="filter" type="search" autocomplete="off">`;
  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>${title}</title>
<link rel="stylesheet" href="styles.css">
</head>
<body>
<h1 id="title">${title}</h1>
<form id="record-form" autocomplete="off"></form>
<p id="message" role="status"></p>
<label class="filter"><span id="filter-label"></span>${control}</label>
<ul id="records"></ul>
<script src="app.js"></script>
</body>
</html>
`;
}

function readme(definition) {
  const fields = definition.fields
    .map((field) => `- \`${field.id}\` (${field.type})${field.type === "choice" ? `: ${field.options.join(", ")}` : ""}`)
    .join("\n");
  return `# ${definition.title}

A small data app exported from Nexus. It has no dependencies.

## Run

\`\`\`
node server.js
\`\`\`

Then open http://127.0.0.1:3000. Set \`PORT\` to use another port. The server
listens on 127.0.0.1 only and stores records in \`data/records.json\`.

## Fields

${fields}

## API

- \`GET /api/definition\` returns \`{ definition }\`.
- \`GET /api/records?q=\` returns \`{ records }\`, filtered by the filter field.
- \`POST /api/records\` with \`{ values }\` returns \`{ record }\`.
- \`DELETE /api/records/:id\` returns \`{ ok: true }\`.

Requires Node.js 18 or later.
`;
}

/** Returns `[{name, content}]` for a definition that already passed validateDefinition. */
export function renderFiles(definition) {
  const pkg = {
    name: packageName(definition.title),
    version: "1.0.0",
    private: true,
    type: "module",
    scripts: { start: "node server.js" },
    engines: { node: ">=18" },
  };
  const content = {
    "README.md": readme(definition),
    "package.json": `${JSON.stringify(pkg, null, 2)}\n`,
    "app.json": `${JSON.stringify(definition, null, 2)}\n`,
    "server.js": SERVER_SOURCE,
    "public/index.html": indexHtml(definition),
    "public/styles.css": STYLES_SOURCE,
    "public/app.js": CLIENT_SOURCE,
  };
  return BUNDLE_FILES.map((name) => ({ name, content: content[name] }));
}
