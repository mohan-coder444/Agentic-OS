// Data-app definitions: the only thing a model (or a user) gets to choose.
// Everything Nexus runs or ships is derived from a definition that passed
// validateDefinition, so this file is the trust boundary for the project API.

export const LIMITS = Object.freeze({ fields: 12, choices: 16, text: 80, idLength: 40 });
export const FIELD_TYPES = Object.freeze(["text", "number", "choice"]);

const ID_PATTERN = /^[a-z][a-z0-9]*(_[a-z0-9]+)*$/;
const RESERVED_IDS = new Set(["id", "constructor", "prototype", "hasownproperty", "tostring", "valueof", "__proto__"]);
const FORBIDDEN_KEYS = new Set(["__proto__", "constructor", "prototype"]);
// Control characters and angle brackets never belong in a title, label or
// choice, and refusing them keeps generated HTML and JSON free of markup.
const UNSAFE_TEXT = /[\u0000-\u001f\u007f<>]/;

const DEFINITION_KEYS = new Set(["title", "fields", "filterField"]);
const FIELD_KEYS = new Set(["id", "label", "type", "options"]);

export function invalid(message, extra) {
  const err = new Error(message);
  err.status = 400;
  err.code = "INVALID_INPUT";
  if (extra) Object.assign(err, extra);
  return err;
}

function isPlainObject(value) {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return false;
  const proto = Object.getPrototypeOf(value);
  return proto === Object.prototype || proto === null;
}

function checkKeys(value, allowed, where) {
  for (const key of Reflect.ownKeys(value)) {
    if (typeof key !== "string") throw invalid(`${where} has a non-string key.`);
    if (FORBIDDEN_KEYS.has(key)) throw invalid(`${where} must not contain "${key}".`);
    if (!allowed.has(key)) throw invalid(`${where} has an unknown key "${key}".`);
  }
}

function cleanText(value, where) {
  if (typeof value !== "string") throw invalid(`${where} must be a string.`);
  const text = value.trim();
  if (!text) throw invalid(`${where} must not be empty.`);
  if (text.length > LIMITS.text) throw invalid(`${where} is limited to ${LIMITS.text} characters.`);
  if (UNSAFE_TEXT.test(text)) throw invalid(`${where} contains characters that are not allowed.`);
  return text;
}

function cleanField(raw, index) {
  const where = `fields[${index}]`;
  if (!isPlainObject(raw)) throw invalid(`${where} must be an object.`);
  checkKeys(raw, FIELD_KEYS, where);
  const { id } = raw;
  if (typeof id !== "string" || id.length > LIMITS.idLength || !ID_PATTERN.test(id) || RESERVED_IDS.has(id)) {
    throw invalid(`${where}.id must be lower snake case (letters, digits, single underscores), up to ${LIMITS.idLength} characters.`);
  }
  const label = cleanText(raw.label, `${where}.label`);
  if (!FIELD_TYPES.includes(raw.type)) throw invalid(`${where}.type must be one of ${FIELD_TYPES.join(", ")}.`);
  const field = { id, label, type: raw.type };
  if (raw.type === "choice") {
    if (!Array.isArray(raw.options) || raw.options.length === 0) throw invalid(`${where}.options must list at least one choice.`);
    if (raw.options.length > LIMITS.choices) throw invalid(`${where}.options is limited to ${LIMITS.choices} choices.`);
    const options = raw.options.map((option, i) => cleanText(option, `${where}.options[${i}]`));
    if (new Set(options).size !== options.length) throw invalid(`${where}.options has a duplicate choice.`);
    field.options = options;
  } else if (Object.hasOwn(raw, "options")) {
    throw invalid(`${where}.options is only allowed on choice fields.`);
  }
  return field;
}

/**
 * Returns a fresh, normalized copy of a valid definition or throws a 400
 * error (`status`, `code: "INVALID_INPUT"`, `message`).
 */
export function validateDefinition(value) {
  if (!isPlainObject(value)) throw invalid("The definition must be an object.");
  checkKeys(value, DEFINITION_KEYS, "The definition");
  const title = cleanText(value.title, "title");
  if (!Array.isArray(value.fields) || value.fields.length === 0) throw invalid("fields must list at least one field.");
  if (value.fields.length > LIMITS.fields) throw invalid(`fields is limited to ${LIMITS.fields} entries.`);
  const fields = value.fields.map(cleanField);
  const ids = fields.map((field) => field.id);
  if (new Set(ids).size !== ids.length) throw invalid("fields has a duplicate id.");
  const definition = { title, fields };
  if (Object.hasOwn(value, "filterField") && value.filterField !== undefined) {
    if (typeof value.filterField !== "string" || !ids.includes(value.filterField)) {
      throw invalid("filterField must name one of the fields.");
    }
    definition.filterField = value.filterField;
  }
  return definition;
}

/**
 * Lists why `next` would break records saved under `previous`. Allowed:
 * title and label edits, new fields (all fields are optional) and added
 * choices. Refused: removing a field, changing its type, dropping a choice.
 * Both arguments must already be validated.
 */
export function compatibilityProblems(previous, next) {
  const problems = [];
  const byId = new Map(next.fields.map((field) => [field.id, field]));
  for (const field of previous.fields) {
    const updated = byId.get(field.id);
    if (!updated) {
      problems.push(`Field "${field.id}" was removed; saved fields must stay.`);
      continue;
    }
    if (updated.type !== field.type) {
      problems.push(`Field "${field.id}" changed type from ${field.type} to ${updated.type}.`);
      continue;
    }
    if (field.type === "choice") {
      for (const option of field.options) {
        if (!updated.options.includes(option)) problems.push(`Field "${field.id}" dropped the choice "${option}".`);
      }
    }
  }
  return problems;
}

/**
 * Validates `next` and, when `previous` is given, requires an additive change.
 * Returns the normalized definition or throws a 400 error listing problems.
 */
export function validateChange(previous, next) {
  const definition = validateDefinition(next);
  if (previous) {
    const problems = compatibilityProblems(validateDefinition(previous), definition);
    if (problems.length) throw invalid(`This change would break saved records: ${problems.join(" ")}`, { problems });
  }
  return definition;
}
