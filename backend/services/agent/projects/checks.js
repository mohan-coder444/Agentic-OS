// Pre-save checks, computed by Nexus from the definition alone. Nothing here
// runs generated source: the bundle is inspected as text, and record
// behavior is exercised through the trusted records module on an in-memory
// synthetic fixture that is never stored with the user's records.

import { validateDefinition, compatibilityProblems } from "./definition.js";
import { validateValues, filterRecords } from "./records.js";
import { renderFiles, escapeHtml, BUNDLE_FILES, SERVER_SOURCE, CLIENT_SOURCE, STYLES_SOURCE } from "./files.js";

function attempt(fn) {
  try {
    return fn() !== false;
  } catch {
    return false;
  }
}

function sampleValue(field, index) {
  if (field.type === "number") return index + 1.5;
  if (field.type === "choice") return field.options[index % field.options.length];
  return `Sample ${field.id} ${index}`;
}

// Returns `base`, or `base` with a numeric suffix, that is not in `taken`.
function unusedName(base, taken) {
  const used = new Set(taken);
  let name = base;
  for (let n = 2; used.has(name); n += 1) name = `${base}${n}`;
  return name;
}

function badValues(field) {
  if (field.type === "number") return ["12", Number.POSITIVE_INFINITY, true];
  if (field.type === "choice") return [unusedName(`${field.options[0]}?`, field.options), 1];
  return [42, "x".repeat(2001), {}];
}

function checkFiles(definition, files) {
  const names = files.map((file) => file.name);
  if (names.length !== BUNDLE_FILES.length || names.some((name, i) => name !== BUNDLE_FILES[i])) return false;
  const byName = Object.fromEntries(files.map((file) => [file.name, file.content]));
  if (JSON.stringify(validateDefinition(JSON.parse(byName["app.json"]))) !== JSON.stringify(definition)) return false;
  const pkg = JSON.parse(byName["package.json"]);
  if (pkg.dependencies || pkg.devDependencies || pkg.scripts?.start !== "node server.js" || Object.keys(pkg.scripts).length !== 1) return false;
  const html = byName["public/index.html"];
  for (const marker of ['id="record-form"', 'id="records"', 'id="filter"', 'id="message"', '<script src="app.js"></script>']) {
    if (!html.includes(marker)) return false;
  }
  if (!html.includes(`<h1 id="title">${escapeHtml(definition.title)}</h1>`)) return false;
  if ((html.match(/<script/g) || []).length !== 1) return false;
  return true;
}

function checkRuntime(files) {
  const byName = Object.fromEntries(files.map((file) => [file.name, file.content]));
  return (
    byName["server.js"] === SERVER_SOURCE &&
    byName["public/app.js"] === CLIENT_SOURCE &&
    byName["public/styles.css"] === STYLES_SOURCE &&
    SERVER_SOURCE.includes('server.listen(PORT, "127.0.0.1"')
  );
}

function checkRecords(definition) {
  const fixture = [];
  for (const [i, field] of definition.fields.entries()) {
    const values = validateValues(definition, { [field.id]: sampleValue(field, i) });
    fixture.push({ id: `fixture-${i}`, values });
    for (const bad of badValues(field)) {
      if (attempt(() => validateValues(definition, { [field.id]: bad }))) return false;
    }
  }
  const full = Object.fromEntries(definition.fields.map((field, i) => [field.id, sampleValue(field, i)]));
  fixture.push({ id: "fixture-full", values: validateValues(definition, full) });
  if (attempt(() => validateValues(definition, {}))) return false;
  const unknown = unusedName("not_a_field", definition.fields.map((field) => field.id));
  if (attempt(() => validateValues(definition, { [unknown]: "x" }))) return false;
  const kept = fixture.filter((record) => record.id !== "fixture-0");
  return fixture.length === definition.fields.length + 1 && kept.length === fixture.length - 1;
}

function checkFilter(definition) {
  const field = definition.fields.find((f) => f.id === definition.filterField);
  if (!field) return true;
  const value = sampleValue(field, 0);
  const records = [
    { id: "a", values: { [field.id]: value } },
    { id: "b", values: {} },
  ];
  if (filterRecords(definition, records, "").length !== 2) return false;
  const hits = filterRecords(definition, records, String(value));
  return hits.length === 1 && hits[0].id === "a";
}

/**
 * Runs every check and returns `[{name, ok}]`. `previous` is the saved
 * definition on an edit; `records` are the user's saved records, which must
 * all stay valid under the new definition.
 */
export function runChecks(definition, { previous, records = [] } = {}) {
  let normalized = null;
  const checks = [];
  checks.push({
    name: "definition schema",
    ok: attempt(() => {
      normalized = validateDefinition(definition);
    }),
  });
  if (!normalized) return checks;
  let files = [];
  checks.push({ name: "files rendered", ok: attempt(() => checkFiles(normalized, (files = renderFiles(normalized)))) });
  checks.push({ name: "fixed runtime sources", ok: attempt(() => checkRuntime(files)) });
  checks.push({ name: "record operations", ok: attempt(() => checkRecords(normalized)) });
  checks.push({ name: "filter", ok: attempt(() => checkFilter(normalized)) });
  if (previous) {
    checks.push({ name: "compatible change", ok: attempt(() => compatibilityProblems(validateDefinition(previous), normalized).length === 0) });
    checks.push({
      name: "existing records",
      ok: attempt(() => records.every((record) => JSON.stringify(validateValues(normalized, record.values)) === JSON.stringify(record.values))),
    });
  }
  return checks;
}

const CREATE_CHECKS = Object.freeze(["definition schema", "files rendered", "fixed runtime sources", "record operations", "filter"]);
const EDIT_CHECKS = Object.freeze([...CREATE_CHECKS, "compatible change", "existing records"]);

/** The check names that must all be present and pass before a save. */
export function requiredChecks(isEdit) {
  return isEdit ? EDIT_CHECKS : CREATE_CHECKS;
}

/**
 * Fails closed: true only when `checks` holds exactly the required names,
 * once each, every one with `ok === true`. A missing, duplicate, extra or
 * non-boolean entry blocks promotion.
 */
export function checksPassed(checks, required) {
  if (!Array.isArray(checks) || checks.length !== required.length) return false;
  const seen = new Set();
  for (const check of checks) {
    if (!check || typeof check.name !== "string" || check.ok !== true) return false;
    if (!required.includes(check.name) || seen.has(check.name)) return false;
    seen.add(check.name);
  }
  return seen.size === required.length;
}
