// Record values: strings for text and choice fields, finite numbers for
// number fields. Keys are field ids from a validated definition, so records
// keep their original keys across additive edits.

import { invalid } from "./definition.js";

export const VALUE_LIMIT = 2000;

/** Returns the cleaned values (empty inputs dropped) or throws a 400 error. */
export function validateValues(definition, values) {
  if (values === null || typeof values !== "object" || Array.isArray(values)) throw invalid("values must be an object.");
  const fields = new Map(definition.fields.map((field) => [field.id, field]));
  const clean = {};
  for (const key of Reflect.ownKeys(values)) {
    if (typeof key !== "string" || !fields.has(key)) throw invalid(`values has an unknown field "${String(key)}".`);
    const field = fields.get(key);
    const value = values[key];
    if (value === null || value === undefined || value === "") continue;
    if (field.type === "number") {
      if (typeof value !== "number" || !Number.isFinite(value)) throw invalid(`${field.label} must be a finite number.`);
    } else {
      if (typeof value !== "string") throw invalid(`${field.label} must be text.`);
      if (value.length > VALUE_LIMIT) throw invalid(`${field.label} is limited to ${VALUE_LIMIT} characters.`);
      if (field.type === "choice" && !field.options.includes(value)) throw invalid(`${field.label} must be one of its choices.`);
    }
    clean[key] = value;
  }
  if (Object.keys(clean).length === 0) throw invalid("Fill in at least one field.");
  return clean;
}

/** Filters by the definition's filterField: exact for choices and numbers, substring for text. */
export function filterRecords(definition, records, query) {
  const field = definition.fields.find((f) => f.id === definition.filterField);
  const needle = typeof query === "string" ? query.trim() : "";
  if (!field || !needle) return records;
  return records.filter((record) => {
    const value = Object.hasOwn(record.values, field.id) ? record.values[field.id] : undefined;
    if (value === undefined) return false;
    if (field.type === "choice") return value === needle;
    if (field.type === "number") return value === Number(needle);
    return value.toLowerCase().includes(needle.toLowerCase());
  });
}
