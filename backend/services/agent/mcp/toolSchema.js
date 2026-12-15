// Tool definitions and arguments, checked before anything is sent.
//
// A tool's `inputSchema` comes from the MCP server and is untrusted. This
// module validates arguments against the subset of JSON Schema that tool
// definitions use in practice (types, properties, required,
// additionalProperties, enum, const, string and number bounds, arrays). A
// schema that relies on keywords outside that subset is still accepted, but
// only the keywords listed here are enforced; Nexus never treats an argument
// as valid because it did not understand the schema.

const MAX_SCHEMA_BYTES = 32 * 1024;
export const MAX_ARGS_BYTES = 16 * 1024;
const MAX_DEPTH = 8;
const TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
const CONTROL = /[\x00-\x08\x0B\x0C\x0E-\x1F\x7F]/g;
const HAS_CONTROL = /[\x00-\x1F\x7F]/;

export function cleanText(value, max) {
  if (typeof value !== "string") return "";
  return value.replace(CONTROL, "").slice(0, max);
}

function typeOf(value) {
  if (value === null) return "null";
  if (Array.isArray(value)) return "array";
  if (Number.isInteger(value)) return "integer";
  return typeof value;
}

function matchesType(value, type) {
  const actual = typeOf(value);
  if (type === "number") return actual === "number" || actual === "integer";
  return actual === type;
}

function check(schema, value, path, issues, depth) {
  if (issues.length >= 20) return;
  const at = path || "(arguments)";
  if (depth > MAX_DEPTH) {
    issues.push({ path: at, message: "Arguments are nested too deeply" });
    return;
  }
  if (!schema || typeof schema !== "object" || Array.isArray(schema)) return;

  if (schema.type !== undefined) {
    const types = Array.isArray(schema.type) ? schema.type : [schema.type];
    if (!types.some((t) => matchesType(value, t))) {
      issues.push({ path: at, message: `Must be ${types.join(" or ")}` });
      return;
    }
  }
  if (Array.isArray(schema.enum) && !schema.enum.some((v) => JSON.stringify(v) === JSON.stringify(value))) {
    issues.push({ path: at, message: `Must be one of: ${schema.enum.map((v) => JSON.stringify(v)).join(", ").slice(0, 200)}` });
  }
  if ("const" in schema && JSON.stringify(schema.const) !== JSON.stringify(value)) {
    issues.push({ path: at, message: `Must be ${JSON.stringify(schema.const).slice(0, 100)}` });
  }
  if (typeof value === "string") {
    if (Number.isInteger(schema.minLength) && [...value].length < schema.minLength) {
      issues.push({ path: at, message: `Must be at least ${schema.minLength} characters` });
    }
    if (Number.isInteger(schema.maxLength) && [...value].length > schema.maxLength) {
      issues.push({ path: at, message: `Must be at most ${schema.maxLength} characters` });
    }
    if (typeof schema.pattern === "string" && schema.pattern.length <= 200) {
      let re = null;
      try {
        re = new RegExp(schema.pattern, "u");
      } catch {
        re = null;
      }
      if (re && !re.test(value)) issues.push({ path: at, message: "Does not match the required pattern" });
    }
  }
  if (typeof value === "number") {
    if (typeof schema.minimum === "number" && value < schema.minimum) issues.push({ path: at, message: `Must be ≥ ${schema.minimum}` });
    if (typeof schema.maximum === "number" && value > schema.maximum) issues.push({ path: at, message: `Must be ≤ ${schema.maximum}` });
  }
  if (Array.isArray(value)) {
    if (Number.isInteger(schema.minItems) && value.length < schema.minItems) issues.push({ path: at, message: `Needs at least ${schema.minItems} items` });
    if (Number.isInteger(schema.maxItems) && value.length > schema.maxItems) issues.push({ path: at, message: `Allows at most ${schema.maxItems} items` });
    if (schema.items && typeof schema.items === "object" && !Array.isArray(schema.items)) {
      value.forEach((item, i) => check(schema.items, item, `${path}[${i}]`, issues, depth + 1));
    }
  }
  if (typeOf(value) === "object") {
    const props = schema.properties && typeof schema.properties === "object" ? schema.properties : {};
    for (const key of Array.isArray(schema.required) ? schema.required : []) {
      if (!Object.hasOwn(value, key)) issues.push({ path: path ? `${path}.${key}` : key, message: "Required" });
    }
    for (const [key, v] of Object.entries(value)) {
      const child = path ? `${path}.${key}` : key;
      if (Object.hasOwn(props, key)) check(props[key], v, child, issues, depth + 1);
      else if (schema.additionalProperties === false) issues.push({ path: child, message: "Not an argument of this tool" });
      else if (schema.additionalProperties && typeof schema.additionalProperties === "object") {
        check(schema.additionalProperties, v, child, issues, depth + 1);
      }
    }
  }
}

// Validates `args` for `tool`. Returns { ok, args, issues }.
export function validateArguments(tool, args) {
  if (args === undefined || args === null) args = {};
  if (typeOf(args) !== "object") return { ok: false, issues: [{ path: "arguments", message: "Arguments must be an object" }] };
  let text;
  try {
    text = JSON.stringify(args);
  } catch {
    return { ok: false, issues: [{ path: "arguments", message: "Arguments must be plain JSON" }] };
  }
  if (Buffer.byteLength(text, "utf8") > MAX_ARGS_BYTES) {
    return { ok: false, issues: [{ path: "arguments", message: `Arguments must be under ${MAX_ARGS_BYTES / 1024} KB` }] };
  }
  const normalized = JSON.parse(text);
  const issues = [];
  check(tool.inputSchema, normalized, "", issues, 0);
  return issues.length ? { ok: false, issues } : { ok: true, args: normalized };
}

// Collects `x-mcp-header` annotations. Returns the [path, name] pairs, or
// null when an annotation breaks the rules in the transport spec, in which
// case the tool must be excluded.
function headerParams(schema) {
  const found = [];
  const names = new Set();
  let valid = true;

  function walk(node, path, reachable) {
    if (!node || typeof node !== "object") return;
    if (Object.hasOwn(node, "x-mcp-header")) {
      const name = node["x-mcp-header"];
      const type = node.type;
      if (!reachable || path.length === 0 || typeof name !== "string" || !name || !TOKEN.test(name)
        || names.has(name.toLowerCase()) || !["string", "integer", "boolean"].includes(type)) {
        valid = false;
      } else {
        names.add(name.toLowerCase());
        found.push([path, name]);
      }
    }
    for (const [key, child] of Object.entries(node)) {
      if (key === "properties" && child && typeof child === "object") {
        for (const [prop, sub] of Object.entries(child)) walk(sub, [...path, prop], reachable);
      } else if (child && typeof child === "object" && key !== "x-mcp-header") {
        walk(child, path, false);
      }
    }
  }
  walk(schema, [], true);
  return valid ? found : null;
}

// Turns one untrusted tool definition into what Nexus stores and shows.
// Returns null when the definition cannot be used.
export function normalizeTool(raw) {
  if (!raw || typeof raw !== "object" || typeof raw.name !== "string") return null;
  const name = raw.name;
  if (!name || name.length > 128 || HAS_CONTROL.test(name)) return null;
  let schema = raw.inputSchema;
  if (!schema || typeof schema !== "object" || Array.isArray(schema)) return null;
  let text;
  try {
    text = JSON.stringify(schema);
  } catch {
    return null;
  }
  if (Buffer.byteLength(text, "utf8") > MAX_SCHEMA_BYTES) return null;
  schema = JSON.parse(text);
  if (schema.type !== undefined && schema.type !== "object") return null;
  const params = headerParams(schema);
  if (params === null) return null;
  const annotations = raw.annotations && typeof raw.annotations === "object" ? raw.annotations : {};
  return {
    name,
    title: cleanText(raw.title || annotations.title || "", 120),
    description: cleanText(raw.description || "", 1000),
    inputSchema: schema,
    // Self-reported by the server. Shown as a hint only; every call needs
    // approval whatever this says.
    readOnlyHint: annotations.readOnlyHint === true,
    headerParams: params,
  };
}
