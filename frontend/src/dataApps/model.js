// Pure helpers for the Data app builder. No React, no network: everything here
// is exercised directly by scripts/dataApps.test.mjs.

export const LIMITS = { fields: 12, choices: 16, text: 80, value: 2000, prompt: 2000 };

export const FIELD_TYPES = ["text", "number", "choice"];

const RESERVED_IDS = new Set([
  "__proto__",
  "constructor",
  "prototype",
  "hasownproperty",
  "tostring",
  "valueof",
  "id",
]);

const NUMBER_PATTERN = /^[+-]?(\d+(\.\d*)?|\.\d+)(e[+-]?\d+)?$/i;

function own(object, key) {
  return object != null && Object.prototype.hasOwnProperty.call(object, key);
}

/**
 * Converts raw form input (all strings) into the values the record API accepts.
 * Empty inputs are omitted; numbers must be finite decimals; choices must be
 * one of the field's options. Keys outside the definition are ignored.
 */
export function toRecordValues(fields, input) {
  const values = {};
  const errors = {};
  for (const field of fields || []) {
    const raw = own(input, field.id) ? input[field.id] : "";
    const text = typeof raw === "string" ? raw.trim() : raw == null ? "" : String(raw).trim();
    if (text === "") continue;
    if (field.type === "number") {
      const number = NUMBER_PATTERN.test(text) ? Number(text) : NaN;
      if (!Number.isFinite(number)) errors[field.id] = `${field.label} must be a number.`;
      else values[field.id] = number;
    } else if (field.type === "choice") {
      if ((field.options || []).includes(text)) values[field.id] = text;
      else errors[field.id] = `Pick one of the ${field.label} options.`;
    } else if (text.length > LIMITS.value) {
      errors[field.id] = `${field.label} is limited to ${LIMITS.value} characters.`;
    } else {
      values[field.id] = text;
    }
  }
  if (Object.keys(errors).length) return { values: {}, errors };
  return { values, errors };
}

/** Values are shown as text only; anything that is not a string or number shows blank. */
export function formatValue(value) {
  if (typeof value === "string") return value;
  if (typeof value === "number" && Number.isFinite(value)) return String(value);
  return "";
}

/**
 * Filters records by one field. Text matches a case-insensitive substring,
 * choices match exactly, numbers match by numeric value.
 */
export function filterRecords(records, field, query) {
  const list = Array.isArray(records) ? records : [];
  const needle = typeof query === "string" ? query.trim() : "";
  if (!field || needle === "") return list;
  return list.filter((record) => {
    const value = own(record?.values, field.id) ? record.values[field.id] : undefined;
    if (value === undefined || value === null || value === "") return false;
    if (field.type === "choice") return value === needle;
    if (field.type === "number") {
      const target = NUMBER_PATTERN.test(needle) ? Number(needle) : NaN;
      return Number.isFinite(target) && value === target;
    }
    return formatValue(value).toLowerCase().includes(needle.toLowerCase());
  });
}

/** Derives a safe, unique lower_snake_case id for a new field. */
export function fieldIdFromLabel(label, existingIds = []) {
  let base = String(label || "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "_")
    .replace(/^_+|_+$/g, "")
    .slice(0, 32)
    .replace(/_+$/g, "");
  if (!base) base = "field";
  if (!/^[a-z]/.test(base)) base = `f_${base}`;
  if (RESERVED_IDS.has(base)) base = `${base}_field`;
  const taken = new Set(existingIds);
  let id = base;
  for (let n = 2; taken.has(id); n += 1) id = `${base}_${n}`;
  return id.slice(0, 40);
}

/** Parses a comma-separated choice list: trimmed, deduplicated, bounded. */
export function parseChoices(text) {
  const seen = [];
  for (const part of String(text || "").split(",")) {
    const choice = part.trim().slice(0, LIMITS.text);
    if (choice && !seen.includes(choice)) seen.push(choice);
    if (seen.length === LIMITS.choices) break;
  }
  return seen;
}

/**
 * Lists the reasons a draft would break saved records. The server enforces the
 * same rule; this only lets the editor say so before a round trip.
 */
export function checkAdditiveEdit(saved, draft) {
  if (!saved) return [];
  const problems = [];
  const next = new Map((draft?.fields || []).map((field) => [field.id, field]));
  for (const field of saved.fields || []) {
    const updated = next.get(field.id);
    if (!updated) {
      problems.push(`"${field.label}" was removed. Saved fields must stay.`);
      continue;
    }
    if (updated.type !== field.type) {
      problems.push(`"${field.label}" changed type from ${field.type} to ${updated.type}.`);
      continue;
    }
    if (field.type === "choice") {
      for (const option of field.options || []) {
        if (!(updated.options || []).includes(option)) {
          problems.push(`"${field.label}" dropped the choice "${option}".`);
        }
      }
    }
  }
  return problems;
}

function cleanChecks(checks) {
  if (!Array.isArray(checks)) return [];
  return checks
    .filter((check) => check && typeof check === "object" && typeof check.name === "string" && check.name)
    .map((check) => ({ name: check.name.slice(0, 120), ok: check.ok === true }));
}

/** Normalises an axios error into `{message, checks, stale, cancelled}`. */
export function describeProjectError(error) {
  if (error?.code === "ERR_CANCELED" || error?.name === "CanceledError" || error?.name === "AbortError") {
    return { message: "Cancelled.", checks: [], stale: false, cancelled: true };
  }
  const response = error?.response;
  if (!response) {
    return {
      message: "The project service could not be reached. Your draft is kept; try again.",
      checks: [],
      stale: false,
      cancelled: false,
    };
  }
  const data = response.data && typeof response.data === "object" ? response.data : {};
  const stale = response.status === 409;
  let message = typeof data.message === "string" && data.message.trim() ? data.message.trim().slice(0, 400) : "";
  if (!message) {
    if (stale) message = "This project changed since you opened it. Reload it, then apply your edit again.";
    else if (response.status === 401) message = "Your session ended. Sign in again.";
    else if (response.status === 404) message = "This project was not found for your account.";
    else if (response.status >= 500) message = "The project service failed. Your draft is kept; try again.";
    else message = "The request was not accepted.";
  }
  return { message, checks: cleanChecks(data.checks), stale, cancelled: false };
}

export function normalizeChecks(checks) {
  return cleanChecks(checks);
}

/** Returns a relative, forward-slash path or null if it could leave the folder. */
export function safeFileName(name) {
  if (typeof name !== "string") return null;
  const path = name.replace(/\\/g, "/");
  if (!path || path.length > 200 || path.startsWith("/") || /^[a-z]:/i.test(path)) return null;
  const parts = path.split("/");
  if (parts.some((part) => part === "" || part === "." || part === "..")) return null;
  return path;
}

let CRC_TABLE;
export function crc32(bytes) {
  if (!CRC_TABLE) {
    CRC_TABLE = new Uint32Array(256);
    for (let n = 0; n < 256; n += 1) {
      let c = n;
      for (let k = 0; k < 8; k += 1) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
      CRC_TABLE[n] = c >>> 0;
    }
  }
  let crc = 0xffffffff;
  for (let i = 0; i < bytes.length; i += 1) crc = CRC_TABLE[(crc ^ bytes[i]) & 0xff] ^ (crc >>> 8);
  return (crc ^ 0xffffffff) >>> 0;
}

/** Builds an uncompressed (stored) zip from `[{name, content}]`, skipping unsafe names. */
export function buildZip(files) {
  const encoder = new TextEncoder();
  const entries = [];
  for (const file of files || []) {
    const name = safeFileName(file?.name);
    if (!name || typeof file.content !== "string") continue;
    const nameBytes = encoder.encode(name);
    const data = encoder.encode(file.content);
    entries.push({ nameBytes, data, crc: crc32(data) });
  }
  const DOS_TIME = 0;
  const DOS_DATE = (2026 - 1980) << 9 | 1 << 5 | 1;
  const FLAGS = 0x0800; // UTF-8 names
  let localSize = 0;
  let centralSize = 0;
  for (const e of entries) {
    localSize += 30 + e.nameBytes.length + e.data.length;
    centralSize += 46 + e.nameBytes.length;
  }
  const out = new Uint8Array(localSize + centralSize + 22);
  const view = new DataView(out.buffer);
  let offset = 0;
  const offsets = [];
  for (const e of entries) {
    offsets.push(offset);
    view.setUint32(offset, 0x04034b50, true);
    view.setUint16(offset + 4, 20, true);
    view.setUint16(offset + 6, FLAGS, true);
    view.setUint16(offset + 8, 0, true);
    view.setUint16(offset + 10, DOS_TIME, true);
    view.setUint16(offset + 12, DOS_DATE, true);
    view.setUint32(offset + 14, e.crc, true);
    view.setUint32(offset + 18, e.data.length, true);
    view.setUint32(offset + 22, e.data.length, true);
    view.setUint16(offset + 26, e.nameBytes.length, true);
    view.setUint16(offset + 28, 0, true);
    out.set(e.nameBytes, offset + 30);
    out.set(e.data, offset + 30 + e.nameBytes.length);
    offset += 30 + e.nameBytes.length + e.data.length;
  }
  const centralStart = offset;
  entries.forEach((e, i) => {
    view.setUint32(offset, 0x02014b50, true);
    view.setUint16(offset + 4, 20, true);
    view.setUint16(offset + 6, 20, true);
    view.setUint16(offset + 8, FLAGS, true);
    view.setUint16(offset + 10, 0, true);
    view.setUint16(offset + 12, DOS_TIME, true);
    view.setUint16(offset + 14, DOS_DATE, true);
    view.setUint32(offset + 16, e.crc, true);
    view.setUint32(offset + 20, e.data.length, true);
    view.setUint32(offset + 24, e.data.length, true);
    view.setUint16(offset + 28, e.nameBytes.length, true);
    view.setUint32(offset + 42, offsets[i], true);
    out.set(e.nameBytes, offset + 46);
    offset += 46 + e.nameBytes.length;
  });
  view.setUint32(offset, 0x06054b50, true);
  view.setUint16(offset + 8, entries.length, true);
  view.setUint16(offset + 10, entries.length, true);
  view.setUint32(offset + 12, offset - centralStart, true);
  view.setUint32(offset + 16, centralStart, true);
  return out;
}

let rowSeq = 0;
export function newRowKey() {
  rowSeq += 1;
  return `row-${Date.now().toString(36)}-${rowSeq}`;
}

/** Editor rows for a definition. `saved` marks fields that existing records may use. */
export function rowsFromDefinition(definition, savedDefinition) {
  const savedIds = new Set((savedDefinition?.fields || []).map((field) => field.id));
  return (definition?.fields || []).map((field) => ({
    key: newRowKey(),
    id: field.id,
    label: field.label,
    type: field.type,
    optionsText: (field.options || []).join(", "),
    saved: savedIds.has(field.id),
  }));
}

/** Builds a definition from editor rows, assigning ids to new rows. */
export function definitionFromDraft({ title, rows, filterField }) {
  const ids = (rows || []).filter((row) => row.id).map((row) => row.id);
  const fields = (rows || []).map((row) => {
    const label = String(row.label || "").trim().slice(0, LIMITS.text);
    let id = row.id;
    if (!id) {
      id = fieldIdFromLabel(label, ids);
      ids.push(id);
    }
    const field = { id, label, type: row.type };
    if (row.type === "choice") field.options = parseChoices(row.optionsText);
    return field;
  });
  const definition = { title: String(title || "").trim().slice(0, LIMITS.text), fields };
  if (filterField && fields.some((field) => field.id === filterField)) definition.filterField = filterField;
  return definition;
}

/**
 * Runs one record mutation. Its outcome is applied whenever the component is
 * still mounted, independent of any list reload that started meanwhile, so a
 * busy flag can never be left set.
 */
export async function runMutation({ request, alive, onSuccess, onError, onSettled }) {
  try {
    const value = await request();
    if (alive()) onSuccess?.(value);
  } catch (error) {
    if (alive()) onError?.(error);
  } finally {
    if (alive()) onSettled?.();
  }
}

/** Adds or replaces a record by id. */
export function upsertRecord(list, record) {
  if (!record || typeof record.id !== "string") return list;
  const index = list.findIndex((item) => item.id === record.id);
  if (index === -1) return [...list, record];
  const next = list.slice();
  next[index] = record;
  return next;
}

/** The project id the selector should show once an open request settles. */
export function selectionAfterOpen({ requestedId, ok, current }) {
  return ok ? requestedId : current?.id || "";
}

export function sameDefinition(a, b) {
  if (!a || !b) return false;
  return JSON.stringify(a) === JSON.stringify(b);
}

/**
 * Makes a draft compatible with the saved definition: every saved field is
 * kept with its id and type, saved choices are kept (draft choices appended),
 * and draft labels and new fields win. Saved fields keep the saved order;
 * fields new to the draft follow.
 */
export function reconcileWithSaved(draft, saved) {
  if (!saved) return draft;
  const draftFields = new Map((draft?.fields || []).map((field) => [field.id, field]));
  const savedIds = new Set(saved.fields.map((field) => field.id));
  const fields = saved.fields.map((field) => {
    const mine = draftFields.get(field.id);
    const label = mine?.label ? mine.label : field.label;
    const out = { id: field.id, label, type: field.type };
    if (field.type === "choice") {
      const options = [...(field.options || [])];
      if (mine?.type === "choice") {
        for (const option of mine.options || []) {
          if (!options.includes(option) && options.length < LIMITS.choices) options.push(option);
        }
      }
      out.options = options;
    }
    return out;
  });
  for (const field of draft?.fields || []) {
    if (!savedIds.has(field.id) && fields.length < LIMITS.fields) fields.push(field);
  }
  const result = { title: draft?.title || saved.title, fields };
  const filter = draft && "filterField" in draft ? draft.filterField : saved.filterField;
  if (filter && fields.some((field) => field.id === filter)) result.filterField = filter;
  return result;
}

/** A blank definition for a manual start. */
export function blankDefinition() {
  return {
    title: "Untitled tracker",
    fields: [{ id: "name", label: "Name", type: "text" }],
  };
}
