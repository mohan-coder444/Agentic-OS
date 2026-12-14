// Pure skill-library logic: parsing, caps, storage and context assembly.
// Skill files are treated as plain text only. Scripts, permissions and linked
// files are listed for the user but never fetched, installed or executed.

export const LIMITS = Object.freeze({ name: 100, body: 6000, text: 8000, selected: 3, description: 300, file: 64 * 1024 });

const STORAGE_PREFIX = "nexus.workspace.skills.v1:";
const BUILTIN_PREFIX = "builtin:";
const USER_PREFIX = "user:";

export const BUILTIN_SKILLS = Object.freeze([
  {
    id: "builtin:concise-answers",
    name: "Concise answers",
    description: "Lead with the answer, keep it short, skip filler.",
    body: "Answer the question directly in the first sentence. Keep the reply short and concrete. Use a list only when there are several parallel items. Do not add a summary at the end.",
  },
  {
    id: "builtin:code-review",
    name: "Code review",
    description: "Review code for bugs, security and clarity, most serious first.",
    body: "Review the code the user provides. List findings from most to least serious. For each, give the location, the problem and a concrete fix. Call out security issues such as injection, unsafe input handling and leaked secrets. Skip style nits unless asked.",
  },
  {
    id: "builtin:accessible-ui",
    name: "Accessible UI",
    description: "Build interfaces that work with keyboard, screen readers and reduced motion.",
    body: "When producing user interface code, use semantic HTML elements, label every form control, keep visible focus styles, make every action reachable by keyboard, meet WCAG AA contrast, and respect prefers-reduced-motion.",
  },
  {
    id: "builtin:test-first",
    name: "Test first",
    description: "Write a failing test before the implementation.",
    body: "Before writing implementation code, write a small failing test that describes the expected behavior. Then write the minimum code to make it pass. Show the test alongside the code.",
  },
  {
    id: "builtin:plain-language",
    name: "Plain language",
    description: "Explain things in everyday words for a non-specialist.",
    body: "Explain using everyday words. Define any technical term the first time it appears. Prefer short sentences and one idea per sentence. Use a small example when it helps.",
  },
]);

const BUILTIN_IDS = new Set(BUILTIN_SKILLS.map((s) => s.id));

export function emptyLibrary() {
  return { v: 1, imported: [], enabled: {} };
}

export function storageKey(owner) {
  return STORAGE_PREFIX + String(owner);
}

function isText(value) {
  return typeof value === "string";
}

function unquote(value) {
  const v = value.trim();
  if (v.length >= 2 && ((v[0] === '"' && v.at(-1) === '"') || (v[0] === "'" && v.at(-1) === "'"))) {
    return v.slice(1, -1);
  }
  return v;
}

function collectReferences(body) {
  const linkedFiles = new Set();
  const links = new Set();
  for (const match of body.matchAll(/\[[^\]]*\]\(([^)\s]+)[^)]*\)/g)) {
    const target = match[1];
    if (/^[a-z][a-z0-9+.-]*:/i.test(target)) links.add(target);
    else if (!target.startsWith("#")) linkedFiles.add(target);
  }
  for (const match of body.matchAll(/\bhttps?:\/\/[^\s)<>"'\]]+/gi)) {
    links.add(match[0].replace(/[.,;:!?]+$/, ""));
  }
  return { linkedFiles: [...linkedFiles], links: [...links] };
}

export function parseSkillFile(text) {
  if (!isText(text) || !text.trim()) return { ok: false, error: "The file is empty." };
  if (text.length > LIMITS.file) return { ok: false, error: "The file is larger than 64 KB." };
  if (/[\u0000-\u0008\u000E-\u001F]/.test(text)) {
    return { ok: false, error: "The file is not plain text. It looks like binary data." };
  }
  const source = text.replace(/^\uFEFF/, "").replace(/\r\n?/g, "\n");
  const match = /^---\n([\s\S]*?)\n---(?:\n|$)([\s\S]*)$/.exec(source);
  if (!match) {
    return { ok: false, error: "Missing frontmatter. A SKILL.md starts with a --- block containing name and description." };
  }
  const meta = {};
  for (const line of match[1].split("\n")) {
    if (!line.trim() || line.trimStart().startsWith("#") || /^\s/.test(line)) continue;
    const pair = /^([A-Za-z0-9_-]+)\s*:\s*(.*)$/.exec(line);
    if (pair && !(pair[1] in meta)) meta[pair[1]] = unquote(pair[2]);
  }
  const name = (meta.name || "").trim();
  if (!name) return { ok: false, error: "The frontmatter has no name." };
  if (name.length > LIMITS.name) return { ok: false, error: `The name is longer than ${LIMITS.name} characters.` };
  const body = match[2].trim();
  if (!body) return { ok: false, error: "The file has no instructions after the frontmatter." };
  if (body.length > LIMITS.body) {
    return { ok: false, error: `The instructions are longer than ${LIMITS.body} characters (${body.length}).` };
  }
  const description = (meta.description || "").trim().slice(0, LIMITS.description);
  const ignoredKeys = Object.keys(meta).filter((k) => k !== "name" && k !== "description");
  return { ok: true, skill: { name, description, body, ignoredKeys, ...collectReferences(body) } };
}

export function classifyImportFiles(paths) {
  const list = (paths || []).filter(isText);
  const skillFiles = list.filter((p) => /(^|[\\/])SKILL\.md$/i.test(p));
  if (skillFiles.length > 1) return { skillFile: null, unsupported: [], error: "Choose one SKILL.md at a time." };
  const markdown = list.filter((p) => /\.md$/i.test(p));
  const skillFile = skillFiles[0] || (list.length === 1 && markdown.length === 1 ? markdown[0] : null);
  return { skillFile, unsupported: list.filter((p) => p !== skillFile) };
}

function validStoredSkill(s) {
  return (
    s && typeof s === "object" &&
    isText(s.id) && s.id.startsWith(USER_PREFIX) && s.id.length <= 120 &&
    isText(s.name) && s.name.trim().length >= 1 && s.name.length <= LIMITS.name &&
    isText(s.body) && s.body.trim().length >= 1 && s.body.length <= LIMITS.body
  );
}

function sanitizeLibrary(raw) {
  const lib = emptyLibrary();
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return lib;
  const seen = new Set();
  for (const s of Array.isArray(raw.imported) ? raw.imported : []) {
    if (!validStoredSkill(s) || seen.has(s.id)) continue;
    seen.add(s.id);
    lib.imported.push({
      id: s.id,
      name: s.name.trim(),
      description: isText(s.description) ? s.description.slice(0, LIMITS.description) : "",
      body: s.body,
      unsupported: Array.isArray(s.unsupported) ? s.unsupported.filter(isText).slice(0, 50) : [],
    });
  }
  if (raw.enabled && typeof raw.enabled === "object") {
    for (const [id, value] of Object.entries(raw.enabled)) {
      if (typeof value === "boolean" && (BUILTIN_IDS.has(id) || seen.has(id))) lib.enabled[id] = value;
    }
  }
  return lib;
}

export function loadLibrary(storage, owner) {
  if (!owner || !storage) return emptyLibrary();
  try {
    const raw = storage.getItem(storageKey(owner));
    return raw ? sanitizeLibrary(JSON.parse(raw)) : emptyLibrary();
  } catch {
    return emptyLibrary();
  }
}

export function saveLibrary(storage, owner, library) {
  if (!owner || !storage) return false;
  try {
    storage.setItem(storageKey(owner), JSON.stringify(sanitizeLibrary(library)));
    return true;
  } catch {
    return false;
  }
}

function newId() {
  const random = globalThis.crypto?.randomUUID?.() || `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
  return USER_PREFIX + random;
}

export function allSkills(library) {
  const enabled = library.enabled || {};
  return [
    ...BUILTIN_SKILLS.map((s) => ({ ...s, builtin: true, unsupported: [], enabled: enabled[s.id] !== false })),
    ...library.imported.map((s) => ({ ...s, builtin: false, enabled: enabled[s.id] !== false })),
  ];
}

export function addImportedSkill(library, parsed, unsupported = []) {
  const name = (parsed?.name || "").trim();
  if (!name || name.length > LIMITS.name) return { ok: false, error: "The name must be 1 to 100 characters." };
  if (!isText(parsed.body) || !parsed.body.trim() || parsed.body.length > LIMITS.body) {
    return { ok: false, error: "The instructions must be 1 to 6000 characters." };
  }
  const lower = name.toLowerCase();
  if (allSkills(library).some((s) => s.name.toLowerCase() === lower)) {
    return { ok: false, error: `A skill named "${name}" is already in your library.` };
  }
  const skill = {
    id: newId(),
    name,
    description: (parsed.description || "").slice(0, LIMITS.description),
    body: parsed.body,
    unsupported: unsupported.filter(isText).slice(0, 50),
  };
  return { ok: true, id: skill.id, library: { ...library, imported: [...library.imported, skill] } };
}

export function removeImportedSkill(library, id) {
  if (!library.imported.some((s) => s.id === id)) return library;
  const enabled = { ...library.enabled };
  delete enabled[id];
  return { ...library, imported: library.imported.filter((s) => s.id !== id), enabled };
}

export function setSkillEnabled(library, id, value) {
  if (!BUILTIN_IDS.has(id) && !library.imported.some((s) => s.id === id)) return library;
  return { ...library, enabled: { ...library.enabled, [id]: !!value } };
}

function enabledMap(library) {
  return new Map(allSkills(library).filter((s) => s.enabled).map((s) => [s.id, s]));
}

export function pruneSelection(library, selected) {
  const available = enabledMap(library);
  return [...new Set(selected)].filter((id) => available.has(id)).slice(0, LIMITS.selected);
}

export function toggleSelection(library, selected, id) {
  if (selected.includes(id)) return { selected: selected.filter((x) => x !== id) };
  const skill = allSkills(library).find((s) => s.id === id);
  if (!skill) return { selected };
  if (!skill.enabled) return { selected, error: "Enable this skill before using it." };
  if (selected.length >= LIMITS.selected) {
    return { selected, error: `You can use up to ${LIMITS.selected} skills at once.` };
  }
  return { selected: [...selected, id] };
}

export function normalizeToolResult(label, text) {
  if (!isText(label) || !isText(text)) return null;
  const cleanLabel = label.trim();
  if (!cleanLabel || cleanLabel.length > LIMITS.name || !text.trim()) return null;
  return { label: cleanLabel, text: text.slice(0, LIMITS.text) };
}

export function buildWorkspaceContext(library, selected, toolResult) {
  const available = enabledMap(library);
  const skills = pruneSelection(library, selected).map((id) => {
    const s = available.get(id);
    return { name: s.name, body: s.body };
  });
  if (!skills.length && !toolResult) return undefined;
  const context = { skills };
  if (toolResult) context.toolResult = { label: toolResult.label, text: toolResult.text };
  return context;
}

export function searchSkills(skills, query) {
  const q = (query || "").trim().toLowerCase();
  if (!q) return skills;
  return skills.filter((s) => s.name.toLowerCase().includes(q) || (s.description || "").toLowerCase().includes(q));
}
