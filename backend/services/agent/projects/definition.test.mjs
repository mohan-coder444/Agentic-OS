import { test } from "node:test";
import assert from "node:assert/strict";
import { validateDefinition, compatibilityProblems } from "./definition.js";
import { validateValues, filterRecords } from "./records.js";

const base = () => ({
  title: "Reading list",
  fields: [
    { id: "book", label: "Book", type: "text" },
    { id: "pages", label: "Pages", type: "number" },
    { id: "status", label: "Status", type: "choice", options: ["To read", "Done"] },
  ],
  filterField: "status",
});

const rejects = (value, pattern) =>
  assert.throws(() => validateDefinition(value), (err) => {
    assert.equal(err.status, 400);
    assert.equal(err.code, "INVALID_INPUT");
    if (pattern) assert.match(err.message, pattern);
    return true;
  });

test("a valid definition is normalized and returned as a fresh object", () => {
  const input = base();
  input.title = "  Reading list  ";
  input.fields[0].label = " Book ";
  const out = validateDefinition(input);
  assert.equal(out.title, "Reading list");
  assert.equal(out.fields[0].label, "Book");
  assert.deepEqual(out.fields[2].options, ["To read", "Done"]);
  assert.notEqual(out, input);
  assert.deepEqual(validateDefinition(out), out);
});

test("filterField is optional", () => {
  const def = base();
  delete def.filterField;
  assert.equal("filterField" in validateDefinition(def), false);
});

test("non-objects and arrays are rejected", () => {
  for (const value of [null, undefined, "x", 3, [], [base()]]) rejects(value);
});

test("unknown, prototype and script keys are rejected", () => {
  rejects({ ...base(), extra: 1 }, /extra/);
  rejects(JSON.parse(`{"title":"t","fields":[{"id":"a","label":"A","type":"text"}],"__proto__":{"x":1}}`), /__proto__/);
  rejects(JSON.parse(`{"title":"t","fields":[{"id":"a","label":"A","type":"text","__proto__":{}}]}`), /__proto__/);
  rejects({ ...base(), constructor: "x" }, /constructor/);
  const def = base();
  def.fields[0].onload = "alert(1)";
  rejects(def, /onload/);
});

test("field ids must be safe lower snake case and not reserved", () => {
  for (const id of ["Book", "../x", "a-b", "a b", "1a", "_a", "a__b", "a_", "", "x".repeat(41), "id", "constructor", "prototype", "__proto__"]) {
    const def = base();
    def.fields[0].id = id;
    rejects(def);
  }
  const ok = base();
  ok.fields[0].id = "book_title_2";
  assert.equal(validateDefinition(ok).fields[0].id, "book_title_2");
});

test("text limits and unsafe characters are enforced", () => {
  rejects({ ...base(), title: "" });
  rejects({ ...base(), title: "x".repeat(81) });
  rejects({ ...base(), title: 5 });
  rejects({ ...base(), title: "<script>alert(1)</script>" });
  rejects({ ...base(), title: "line\nbreak" });
  const def = base();
  def.fields[0].label = "x".repeat(81);
  rejects(def);
  const opt = base();
  opt.fields[2].options = ["x".repeat(81)];
  rejects(opt);
  assert.equal(validateDefinition({ ...base(), title: "x".repeat(80) }).title.length, 80);
});

test("field counts, types and options are enforced", () => {
  rejects({ ...base(), fields: [] });
  rejects({ ...base(), fields: Array.from({ length: 13 }, (_, i) => ({ id: `f${i}`, label: `F${i}`, type: "text" })) });
  assert.equal(
    validateDefinition({ title: "t", fields: Array.from({ length: 12 }, (_, i) => ({ id: `f${i}`, label: `F${i}`, type: "text" })) }).fields.length,
    12,
  );
  const dup = base();
  dup.fields[1].id = "book";
  rejects(dup, /duplicate/i);
  const type = base();
  type.fields[0].type = "date";
  rejects(type);
  const textOpts = base();
  textOpts.fields[0].options = ["a"];
  rejects(textOpts);
  const noOpts = base();
  delete noOpts.fields[2].options;
  rejects(noOpts);
  const many = base();
  many.fields[2].options = Array.from({ length: 17 }, (_, i) => `o${i}`);
  rejects(many);
  const dupOpt = base();
  dupOpt.fields[2].options = ["a", "a"];
  rejects(dupOpt, /duplicate/i);
  rejects({ ...base(), filterField: "missing" });
});

test("additive changes are compatible", () => {
  const prev = validateDefinition(base());
  const next = base();
  next.title = "Books";
  next.fields[0].label = "Book title";
  next.fields[2].options.push("Abandoned");
  next.fields.push({ id: "notes", label: "Notes", type: "text" });
  assert.deepEqual(compatibilityProblems(prev, validateDefinition(next)), []);
});

test("removing fields, changing types and dropping choices are incompatible", () => {
  const prev = validateDefinition(base());
  const removed = base();
  removed.fields.splice(1, 1);
  assert.match(compatibilityProblems(prev, validateDefinition(removed)).join(), /pages/);
  const retyped = base();
  retyped.fields[1].type = "text";
  assert.match(compatibilityProblems(prev, validateDefinition(retyped)).join(), /pages/);
  const dropped = base();
  dropped.fields[2].options = ["Done"];
  assert.match(compatibilityProblems(prev, validateDefinition(dropped)).join(), /To read/);
});

test("values accept strings and finite numbers for declared fields only", () => {
  const def = validateDefinition(base());
  assert.deepEqual(validateValues(def, { book: "Dune", pages: 412, status: "Done" }), { book: "Dune", pages: 412, status: "Done" });
  assert.deepEqual(validateValues(def, { book: "Dune", pages: null, status: "" }), { book: "Dune" });
  for (const bad of [
    {},
    { book: "", pages: null },
    null,
    [],
    "x",
    { pages: "412" },
    { pages: Infinity },
    { pages: NaN },
    { book: 5 },
    { book: "x".repeat(2001) },
    { status: "Maybe" },
    { other: "x" },
    JSON.parse('{"__proto__":"x"}'),
    { constructor: "x" },
  ]) {
    assert.throws(() => validateValues(def, bad), Error, JSON.stringify(bad));
  }
});

test("filterRecords matches choices exactly and text case-insensitively", () => {
  const def = validateDefinition(base());
  const records = [
    { id: "1", values: { book: "Dune", status: "Done" } },
    { id: "2", values: { book: "Emma", status: "To read" } },
    { id: "3", values: {} },
  ];
  assert.deepEqual(filterRecords(def, records, "Done").map((r) => r.id), ["1"]);
  assert.equal(filterRecords(def, records, "").length, 3);
  const textDef = { ...def, filterField: "book" };
  assert.deepEqual(filterRecords(textDef, records, "dU").map((r) => r.id), ["1"]);
  const noFilter = { ...def };
  delete noFilter.filterField;
  assert.equal(filterRecords(noFilter, records, "Done").length, 3);
});
