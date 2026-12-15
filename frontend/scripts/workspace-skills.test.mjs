import { test } from "node:test";
import assert from "node:assert/strict";
import {
  BUILTIN_SKILLS,
  LIMITS,
  addImportedSkill,
  allSkills,
  buildWorkspaceContext,
  classifyImportFiles,
  emptyLibrary,
  loadLibrary,
  normalizeToolResult,
  parseSkillFile,
  pruneSelection,
  removeImportedSkill,
  saveLibrary,
  searchSkills,
  setSkillEnabled,
  storageKey,
  toggleSelection,
} from "../src/workspace/skills.js";

function memoryStorage(initial = {}) {
  const data = { ...initial };
  return {
    data,
    getItem: (k) => (k in data ? data[k] : null),
    setItem: (k, v) => { data[k] = String(v); },
    removeItem: (k) => { delete data[k]; },
  };
}

const SKILL = `---
name: Release notes
description: "Write short release notes"
license: MIT
allowed-tools: Bash
---
# Release notes

Group changes by type. See [helper](scripts/run.py) and https://example.com/docs.
`;

test("parses frontmatter and body from SKILL.md", () => {
  const r = parseSkillFile(SKILL, "SKILL.md");
  assert.equal(r.ok, true);
  assert.equal(r.skill.name, "Release notes");
  assert.equal(r.skill.description, "Write short release notes");
  assert.match(r.skill.body, /^# Release notes/);
  assert.ok(!r.skill.body.includes("allowed-tools"));
  assert.deepEqual(r.skill.ignoredKeys.sort(), ["allowed-tools", "license"]);
  assert.deepEqual(r.skill.linkedFiles, ["scripts/run.py"]);
  assert.deepEqual(r.skill.links, ["https://example.com/docs"]);
});

test("handles CRLF line endings and a BOM", () => {
  const r = parseSkillFile("\uFEFF" + SKILL.replace(/\n/g, "\r\n"), "SKILL.md");
  assert.equal(r.ok, true);
  assert.equal(r.skill.name, "Release notes");
  assert.ok(!r.skill.body.includes("\r"));
});

test("rejects malformed inputs with plain messages", () => {
  const cases = [
    [null, /empty/i],
    ["", /empty/i],
    ["just a body", /frontmatter/i],
    ["---\nname: x\nno closing", /frontmatter/i],
    ["---\ndescription: d\n---\nbody", /name/i],
    ["---\nname: x\n---\n   \n", /instructions/i],
    [`---\nname: ${"n".repeat(LIMITS.name + 1)}\n---\nbody`, /100/],
    [`---\nname: x\n---\n${"b".repeat(LIMITS.body + 1)}`, /6000|6,000/],
    ["---\nname: x\n---\nbo\u0000dy", /binary|text/i],
  ];
  for (const [input, pattern] of cases) {
    const r = parseSkillFile(input, "SKILL.md");
    assert.equal(r.ok, false, `expected failure for ${JSON.stringify(input)?.slice(0, 40)}`);
    assert.match(r.error, pattern);
  }
});

test("accepts exactly the caps", () => {
  const r = parseSkillFile(`---\nname: ${"n".repeat(LIMITS.name)}\n---\n${"b".repeat(LIMITS.body)}`, "SKILL.md");
  assert.equal(r.ok, true);
  assert.equal(LIMITS.name, 100);
  assert.equal(LIMITS.body, 6000);
  assert.equal(LIMITS.text, 8000);
  assert.equal(LIMITS.selected, 3);
});

test("classifies companion files as unsupported", () => {
  const r = classifyImportFiles(["SKILL.md", "scripts/run.py", "reference.md"]);
  assert.equal(r.skillFile, "SKILL.md");
  assert.deepEqual(r.unsupported, ["scripts/run.py", "reference.md"]);
  assert.equal(classifyImportFiles(["notes.txt"]).skillFile, null);
  assert.equal(classifyImportFiles(["my-skill.md"]).skillFile, "my-skill.md");
  assert.equal(classifyImportFiles(["a.md", "b.md"]).skillFile, null);
  assert.equal(classifyImportFiles(["a/SKILL.md", "b/SKILL.md"]).error !== undefined, true);
});

test("library is per owner in storage and survives reload", () => {
  const storage = memoryStorage();
  let lib = loadLibrary(storage, "user-a");
  assert.deepEqual(lib, emptyLibrary());
  const parsed = parseSkillFile(SKILL, "SKILL.md").skill;
  const added = addImportedSkill(lib, parsed);
  assert.equal(added.ok, true);
  saveLibrary(storage, "user-a", added.library);
  assert.equal(loadLibrary(storage, "user-a").imported.length, 1);
  assert.equal(loadLibrary(storage, "user-b").imported.length, 0);
  assert.notEqual(storageKey("user-a"), storageKey("user-b"));
  // stored data never contains linked file contents or ignored keys
  const raw = storage.data[storageKey("user-a")];
  assert.ok(!raw.includes("allowed-tools"));
});

test("no owner means nothing is written", () => {
  const storage = memoryStorage();
  saveLibrary(storage, "", emptyLibrary());
  saveLibrary(storage, undefined, emptyLibrary());
  assert.deepEqual(storage.data, {});
});

test("corrupt or tampered storage falls back safely", () => {
  const key = storageKey("u");
  for (const raw of ["{not json", "[]", "null", JSON.stringify({ imported: "x" })]) {
    const lib = loadLibrary(memoryStorage({ [key]: raw }), "u");
    assert.deepEqual(lib.imported, []);
  }
  const tampered = JSON.stringify({
    v: 1,
    imported: [
      { id: "user:1", name: "ok", description: "", body: "fine" },
      { id: "user:2", name: "", body: "no name" },
      { id: "user:3", name: "big", body: "x".repeat(LIMITS.body + 1) },
      { id: "builtin:fake", name: "spoof", body: "x" },
      { id: "user:1", name: "dupe id", body: "x" },
    ],
    enabled: { "user:1": false, "user:9": "yes" },
  });
  const lib = loadLibrary(memoryStorage({ [key]: tampered }), "u");
  assert.deepEqual(lib.imported.map((s) => s.id), ["user:1"]);
  assert.deepEqual(lib.enabled, { "user:1": false });
});

test("a throwing storage does not break loading or saving", () => {
  const broken = { getItem() { throw new Error("denied"); }, setItem() { throw new Error("full"); } };
  assert.deepEqual(loadLibrary(broken, "u"), emptyLibrary());
  assert.doesNotThrow(() => saveLibrary(broken, "u", emptyLibrary()));
});

test("duplicate names are rejected, removal only touches imported skills", () => {
  const parsed = parseSkillFile(SKILL, "SKILL.md").skill;
  let lib = addImportedSkill(emptyLibrary(), parsed).library;
  const dup = addImportedSkill(lib, { ...parsed, name: "release NOTES" });
  assert.equal(dup.ok, false);
  assert.match(dup.error, /already/i);
  const builtinDup = addImportedSkill(lib, { ...parsed, name: BUILTIN_SKILLS[0].name });
  assert.equal(builtinDup.ok, false);
  const id = lib.imported[0].id;
  lib = setSkillEnabled(lib, id, false);
  lib = removeImportedSkill(lib, id);
  assert.equal(lib.imported.length, 0);
  assert.equal(id in lib.enabled, false);
  const same = removeImportedSkill(lib, BUILTIN_SKILLS[0].id);
  assert.equal(allSkills(same).some((s) => s.id === BUILTIN_SKILLS[0].id), true);
});

test("built-ins are enabled by default and can be disabled", () => {
  let lib = emptyLibrary();
  const first = BUILTIN_SKILLS[0].id;
  assert.equal(allSkills(lib).find((s) => s.id === first).enabled, true);
  lib = setSkillEnabled(lib, first, false);
  assert.equal(allSkills(lib).find((s) => s.id === first).enabled, false);
  assert.equal(setSkillEnabled(lib, "user:missing", true), lib);
});

test("selection caps at three and only allows enabled skills", () => {
  let lib = emptyLibrary();
  const ids = BUILTIN_SKILLS.map((s) => s.id);
  assert.ok(ids.length >= 4);
  let sel = [];
  for (const id of ids.slice(0, 3)) sel = toggleSelection(lib, sel, id).selected;
  assert.equal(sel.length, 3);
  const over = toggleSelection(lib, sel, ids[3]);
  assert.equal(over.selected.length, 3);
  assert.match(over.error, /3/);
  sel = toggleSelection(lib, sel, ids[0]).selected;
  assert.deepEqual(sel, ids.slice(1, 3));
  lib = setSkillEnabled(lib, ids[3], false);
  const disabled = toggleSelection(lib, sel, ids[3]);
  assert.equal(disabled.selected.includes(ids[3]), false);
  assert.match(disabled.error, /enable/i);
  assert.equal(toggleSelection(lib, sel, "user:nope").selected, sel);
});

test("disabled and deleted skills drop out of selection and context", () => {
  const parsed = parseSkillFile(SKILL, "SKILL.md").skill;
  let lib = addImportedSkill(emptyLibrary(), parsed).library;
  const imported = lib.imported[0].id;
  const builtin = BUILTIN_SKILLS[0].id;
  let sel = [imported, builtin];
  assert.equal(buildWorkspaceContext(lib, sel, null).skills.length, 2);
  lib = setSkillEnabled(lib, builtin, false);
  assert.deepEqual(buildWorkspaceContext(lib, sel, null).skills.map((s) => s.name), ["Release notes"]);
  assert.deepEqual(pruneSelection(lib, sel), [imported]);
  lib = removeImportedSkill(lib, imported);
  assert.equal(buildWorkspaceContext(lib, sel, null), undefined);
  assert.deepEqual(pruneSelection(lib, sel), []);
});

test("context has only name and body, never descriptions, links lists or ids", () => {
  const parsed = parseSkillFile(SKILL, "SKILL.md").skill;
  const lib = addImportedSkill(emptyLibrary(), parsed).library;
  const ctx = buildWorkspaceContext(lib, [lib.imported[0].id], { label: "search", text: "result" });
  assert.deepEqual(Object.keys(ctx).sort(), ["skills", "toolResult"]);
  assert.deepEqual(Object.keys(ctx.skills[0]).sort(), ["body", "name"]);
  assert.deepEqual(ctx.toolResult, { label: "search", text: "result" });
  assert.equal(buildWorkspaceContext(lib, [], null), undefined);
  assert.deepEqual(buildWorkspaceContext(lib, [], { label: "a", text: "b" }), { skills: [], toolResult: { label: "a", text: "b" } });
  // even a tampered selection longer than the cap is bounded
  const many = BUILTIN_SKILLS.map((s) => s.id);
  assert.equal(buildWorkspaceContext(emptyLibrary(), many, null).skills.length, 3);
});

test("tool results are validated and bounded", () => {
  assert.deepEqual(normalizeToolResult(" Search ", "hits"), { label: "Search", text: "hits" });
  assert.equal(normalizeToolResult("", "x"), null);
  assert.equal(normalizeToolResult("x".repeat(101), "x"), null);
  assert.equal(normalizeToolResult("ok", ""), null);
  assert.equal(normalizeToolResult("ok", "   "), null);
  assert.equal(normalizeToolResult(5, "x"), null);
  assert.equal(normalizeToolResult("ok", { a: 1 }), null);
  const long = normalizeToolResult("ok", "y".repeat(LIMITS.text + 50));
  assert.equal(long.text.length, LIMITS.text);
});

test("search matches name and description case-insensitively", () => {
  const skills = allSkills(emptyLibrary());
  assert.equal(searchSkills(skills, "").length, skills.length);
  const hit = searchSkills(skills, BUILTIN_SKILLS[1].name.toUpperCase().slice(0, 5));
  assert.ok(hit.some((s) => s.id === BUILTIN_SKILLS[1].id));
  assert.equal(searchSkills(skills, "zzzz-no-match").length, 0);
});

test("built-ins themselves respect the caps", () => {
  for (const s of BUILTIN_SKILLS) {
    assert.ok(s.id.startsWith("builtin:"));
    assert.ok(s.name.length >= 1 && s.name.length <= LIMITS.name);
    assert.ok(s.body.length >= 1 && s.body.length <= LIMITS.body);
  }
});
