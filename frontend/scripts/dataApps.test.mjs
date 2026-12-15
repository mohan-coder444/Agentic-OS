import { test } from "node:test";
import assert from "node:assert/strict";
import {
  LIMITS,
  buildZip,
  checkAdditiveEdit,
  crc32,
  definitionFromDraft,
  describeProjectError,
  reconcileWithSaved,
  rowsFromDefinition,
  runMutation,
  sameDefinition,
  selectionAfterOpen,
  upsertRecord,
  fieldIdFromLabel,
  filterRecords,
  formatValue,
  parseChoices,
  safeFileName,
  toRecordValues,
} from "../src/dataApps/model.js";

const FIELDS = [
  { id: "name", label: "Name", type: "text" },
  { id: "hours", label: "Hours", type: "number" },
  { id: "status", label: "Status", type: "choice", options: ["Open", "Done"] },
];

test("form input converts to API values: trimmed text, finite numbers, known choices", () => {
  const { values, errors } = toRecordValues(FIELDS, { name: "  Ada ", hours: " 2.5 ", status: "Done" });
  assert.deepEqual(errors, {});
  assert.deepEqual(values, { name: "Ada", hours: 2.5, status: "Done" });
});

test("empty optional inputs are omitted instead of sent as blanks", () => {
  const { values, errors } = toRecordValues(FIELDS, { name: "", hours: "  ", status: "" });
  assert.deepEqual(errors, {});
  assert.deepEqual(values, {});
});

test("non-finite numbers and unknown choices are reported per field", () => {
  for (const hours of ["abc", "Infinity", "1e999", "NaN", "0x10"]) {
    const { values, errors } = toRecordValues(FIELDS, { hours, status: "Maybe" });
    assert.equal(typeof errors.hours, "string", `hours=${hours}`);
    assert.equal(typeof errors.status, "string");
    assert.deepEqual(values, {});
  }
  assert.deepEqual(toRecordValues(FIELDS, { hours: "-3" }).values, { hours: -3 });
});

test("inputs for fields outside the definition are dropped", () => {
  const { values } = toRecordValues(FIELDS, { name: "x", __proto__polluted: "y", extra: "z" });
  assert.deepEqual(Object.keys(values), ["name"]);
});

test("record values render as plain text", () => {
  assert.equal(formatValue(undefined), "");
  assert.equal(formatValue(null), "");
  assert.equal(formatValue(3), "3");
  assert.equal(formatValue("<b>x</b>"), "<b>x</b>");
  assert.equal(formatValue({ toString: () => "nope" }), "");
});

const RECORDS = [
  { id: "a", values: { name: "Ada Lovelace", hours: 2, status: "Open" } },
  { id: "b", values: { name: "Grace", hours: 12, status: "Done" } },
  { id: "c", values: { name: "ada king" } },
];

test("filtering: empty query keeps all; text matches case-insensitively", () => {
  assert.equal(filterRecords(RECORDS, FIELDS[0], "").length, 3);
  assert.equal(filterRecords(RECORDS, null, "ada").length, 3);
  assert.deepEqual(filterRecords(RECORDS, FIELDS[0], " ADA ").map((r) => r.id), ["a", "c"]);
});

test("filtering: choices match exactly, numbers match by value, missing values excluded", () => {
  assert.deepEqual(filterRecords(RECORDS, FIELDS[2], "Open").map((r) => r.id), ["a"]);
  assert.deepEqual(filterRecords(RECORDS, FIELDS[2], "Ope").map((r) => r.id), []);
  assert.deepEqual(filterRecords(RECORDS, FIELDS[1], "12").map((r) => r.id), ["b"]);
  assert.deepEqual(filterRecords(RECORDS, FIELDS[1], "12.0").map((r) => r.id), ["b"]);
  assert.deepEqual(filterRecords(RECORDS, FIELDS[1], "1").map((r) => r.id), []);
});

test("new field ids are safe lower snake case and unique", () => {
  assert.equal(fieldIdFromLabel("Due Date!", []), "due_date");
  assert.equal(fieldIdFromLabel("Due date", ["due_date"]), "due_date_2");
  assert.equal(fieldIdFromLabel("2nd try", []), "f_2nd_try");
  assert.equal(fieldIdFromLabel("€€€", []), "field");
  assert.equal(fieldIdFromLabel("constructor", []), "constructor_field");
  assert.ok(fieldIdFromLabel("x".repeat(200), []).length <= 40);
});

test("choices parse from a comma list, trimmed, deduplicated and bounded", () => {
  assert.deepEqual(parseChoices(" Open, Done ,,Open "), ["Open", "Done"]);
  const many = Array.from({ length: 30 }, (_, i) => `c${i}`).join(",");
  assert.equal(parseChoices(many).length, LIMITS.choices);
  assert.equal(parseChoices("y".repeat(200))[0].length, LIMITS.text);
});

test("additive edits pass; removals, type changes and dropped choices are named", () => {
  const saved = { title: "T", fields: FIELDS };
  const added = {
    title: "T2",
    fields: [
      { ...FIELDS[0], label: "Full name" },
      FIELDS[1],
      { ...FIELDS[2], options: ["Open", "Done", "Blocked"] },
      { id: "note", label: "Note", type: "text" },
    ],
  };
  assert.deepEqual(checkAdditiveEdit(saved, added), []);
  assert.deepEqual(checkAdditiveEdit(null, added), []);

  const broken = {
    title: "T",
    fields: [{ ...FIELDS[0], type: "number" }, { ...FIELDS[2], options: ["Open"] }],
  };
  const problems = checkAdditiveEdit(saved, broken);
  assert.equal(problems.length, 3);
  assert.match(problems.join("\n"), /Name.*type/);
  assert.match(problems.join("\n"), /Hours.*removed/);
  assert.match(problems.join("\n"), /Status.*Done/);
});

test("a stale save is identified and keeps the server's checks", () => {
  const error = {
    response: { status: 409, data: { message: "Revision 3 is out of date", checks: [{ name: "revision", ok: false }] } },
  };
  const result = describeProjectError(error);
  assert.equal(result.stale, true);
  assert.equal(result.cancelled, false);
  assert.equal(result.message, "Revision 3 is out of date");
  assert.deepEqual(result.checks, [{ name: "revision", ok: false }]);
});

test("failed checks are shown as reported; malformed check entries are dropped", () => {
  const error = {
    response: {
      status: 422,
      data: { message: "Checks failed", checks: [{ name: "api.records", ok: false }, { ok: true }, "x", { name: "files", ok: "yes" }] },
    },
  };
  const result = describeProjectError(error);
  assert.equal(result.stale, false);
  assert.deepEqual(result.checks, [
    { name: "api.records", ok: false },
    { name: "files", ok: false },
  ]);
});

test("network failures, cancellation and empty bodies get plain messages", () => {
  assert.match(describeProjectError({ request: {} }).message, /could not be reached/i);
  assert.equal(describeProjectError({ code: "ERR_CANCELED", name: "CanceledError" }).cancelled, true);
  const blank = describeProjectError({ response: { status: 500, data: "<html>" } });
  assert.equal(typeof blank.message, "string");
  assert.ok(!blank.message.includes("<html>"));
  assert.deepEqual(blank.checks, []);
});

test("downloaded file names cannot escape the project folder", () => {
  assert.equal(safeFileName("server.js"), "server.js");
  assert.equal(safeFileName("public/app.js"), "public/app.js");
  assert.equal(safeFileName("public\\app.js"), "public/app.js");
  for (const bad of ["../x", "/etc/passwd", "C:/x", "a/../../b", "", "a//b", 5]) {
    assert.equal(safeFileName(bad), null, String(bad));
  }
});

test("editor rows round-trip a definition and give new fields stable unique ids", () => {
  const def = { title: "Jobs", fields: FIELDS, filterField: "status" };
  const rows = rowsFromDefinition(def, def);
  assert.equal(rows.length, 3);
  assert.ok(rows.every((row) => row.saved));
  assert.equal(rows[2].optionsText, "Open, Done");
  assert.deepEqual(definitionFromDraft({ title: "Jobs", rows, filterField: "status" }), def);

  const more = [
    ...rows,
    { key: "n1", id: null, label: "Name", type: "text", optionsText: "", saved: false },
    { key: "n2", id: null, label: "Tags", type: "choice", optionsText: "a, b", saved: false },
  ];
  const next = definitionFromDraft({ title: "  Jobs 2 ", rows: more, filterField: "" });
  assert.equal(next.title, "Jobs 2");
  assert.deepEqual(next.fields.slice(3), [
    { id: "name_2", label: "Name", type: "text" },
    { id: "tags", label: "Tags", type: "choice", options: ["a", "b"] },
  ]);
  assert.equal("filterField" in next, false);
});

test("a generated definition marks only fields already saved as locked", () => {
  const saved = { title: "T", fields: [FIELDS[0]] };
  const rows = rowsFromDefinition({ title: "T", fields: FIELDS }, saved);
  assert.deepEqual(rows.map((row) => row.saved), [true, false, false]);
});

test("text values follow the API limit of 2000 characters", () => {
  assert.equal(LIMITS.value, 2000);
  assert.deepEqual(toRecordValues(FIELDS, { name: "a".repeat(2000) }).errors, {});
  assert.match(toRecordValues(FIELDS, { name: "a".repeat(2001) }).errors.name, /2000/);
});

const deferred = () => {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
};

test("a mutation always settles while mounted, even if a reload started meanwhile", async () => {
  // Models LiveApp: a reload bumps the load sequence but must not strand Add/Delete.
  let loadSeq = 0;
  const startSeq = loadSeq;
  const events = [];
  const pending = deferred();
  const run = runMutation({
    request: () => pending.promise,
    alive: () => true,
    onSuccess: (value) => events.push(["ok", value]),
    onError: () => events.push(["error"]),
    onSettled: () => events.push(["settled"]),
  });
  loadSeq += 1; // Reload clicked during the request.
  assert.notEqual(loadSeq, startSeq);
  pending.resolve("r1");
  await run;
  assert.deepEqual(events, [["ok", "r1"], ["settled"]]);

  const failing = deferred();
  const failed = [];
  const run2 = runMutation({
    request: () => failing.promise,
    alive: () => true,
    onSuccess: () => failed.push("ok"),
    onError: (error) => failed.push(error.message),
    onSettled: () => failed.push("settled"),
  });
  failing.reject(new Error("boom"));
  await run2;
  assert.deepEqual(failed, ["boom", "settled"]);
});

test("a mutation that finishes after unmount touches no state", async () => {
  let alive = true;
  const events = [];
  const pending = deferred();
  const run = runMutation({
    request: () => pending.promise,
    alive: () => alive,
    onSuccess: () => events.push("ok"),
    onError: () => events.push("error"),
    onSettled: () => events.push("settled"),
  });
  alive = false;
  pending.resolve("x");
  await run;
  assert.deepEqual(events, []);
});

test("an added record is not duplicated when a reload already returned it", () => {
  const list = [{ id: "a", values: {} }];
  assert.deepEqual(upsertRecord(list, { id: "a", values: { name: "new" } }), [{ id: "a", values: { name: "new" } }]);
  assert.deepEqual(upsertRecord(list, { id: "b", values: {} }).map((r) => r.id), ["a", "b"]);
  assert.equal(upsertRecord(list, null), list);
});

test("a failed open puts the selector back on the project still being edited", () => {
  assert.equal(selectionAfterOpen({ requestedId: "p2", ok: false, current: { id: "p1" } }), "p1");
  assert.equal(selectionAfterOpen({ requestedId: "p2", ok: false, current: null }), "");
  assert.equal(selectionAfterOpen({ requestedId: "p2", ok: true, current: { id: "p1" } }), "p2");
});

test("definitions compare by content, so edits during generation are detected", () => {
  const a = { title: "T", fields: [FIELDS[0]] };
  assert.equal(sameDefinition(a, { title: "T", fields: [{ ...FIELDS[0] }] }), true);
  assert.equal(sameDefinition(a, { title: "T2", fields: [FIELDS[0]] }), false);
  assert.equal(sameDefinition(a, null), false);
});

test("a generated draft that drops or retypes saved fields is repaired, not left unsaveable", () => {
  const saved = { title: "Jobs", fields: FIELDS, filterField: "status" };
  const generated = {
    title: "Jobs v2",
    fields: [
      { id: "status", label: "Stage", type: "choice", options: ["Blocked"] },
      { id: "name", label: "Company", type: "number" },
      { id: "due", label: "Due", type: "text" },
    ],
    filterField: "status",
  };
  const merged = reconcileWithSaved(generated, saved);
  assert.deepEqual(checkAdditiveEdit(saved, merged), []);
  assert.deepEqual(merged, {
    title: "Jobs v2",
    fields: [
      { id: "name", label: "Company", type: "text" },
      { id: "hours", label: "Hours", type: "number" },
      { id: "status", label: "Stage", type: "choice", options: ["Open", "Done", "Blocked"] },
      { id: "due", label: "Due", type: "text" },
    ],
    filterField: "status",
  });
  const rows = rowsFromDefinition(merged, saved);
  assert.deepEqual(rows.map((row) => row.saved), [true, true, true, false]);
  assert.equal(reconcileWithSaved(generated, null), generated);
});

test("keeping edits after a stale save merges the newly saved fields and choices", () => {
  const opened = { title: "Jobs", fields: [FIELDS[0], FIELDS[2]] };
  // The user renamed a field and added one while another tab saved a new revision.
  const rows = [
    ...rowsFromDefinition(opened, opened).map((row) => (row.id === "name" ? { ...row, label: "Company" } : row)),
    { key: "n", id: null, label: "Notes", type: "text", optionsText: "", saved: false },
  ];
  const mine = definitionFromDraft({ title: "Jobs", rows, filterField: "" });
  const latest = {
    title: "Jobs",
    fields: [FIELDS[0], { ...FIELDS[2], options: ["Open", "Done", "Archived"] }, FIELDS[1]],
  };
  const merged = reconcileWithSaved(mine, latest);
  assert.deepEqual(checkAdditiveEdit(latest, merged), []);
  assert.deepEqual(
    merged.fields.map((field) => [field.id, field.label]),
    [["name", "Company"], ["status", "Status"], ["hours", "Hours"], ["notes", "Notes"]]
  );
  assert.deepEqual(merged.fields[1].options, ["Open", "Done", "Archived"]);
});

test("zip archive is a valid stored archive with correct CRCs", () => {
  assert.equal(crc32(new TextEncoder().encode("hello")), 0x3610a686);
  const zip = buildZip([
    { name: "server.js", content: "console.log(1)\n" },
    { name: "public/index.html", content: "<p>é</p>" },
    { name: "../evil", content: "x" },
  ]);
  const view = new DataView(zip.buffer, zip.byteOffset, zip.byteLength);
  assert.equal(view.getUint32(0, true), 0x04034b50);
  const eocd = zip.byteLength - 22;
  assert.equal(view.getUint32(eocd, true), 0x06054b50);
  assert.equal(view.getUint16(eocd + 10, true), 2);
  const cdOffset = view.getUint32(eocd + 16, true);
  assert.equal(view.getUint32(cdOffset, true), 0x02014b50);
  const text = new TextDecoder().decode(zip);
  assert.ok(text.includes("public/index.html"));
  assert.ok(!text.includes("evil"));
  // First entry: header crc matches content crc, data follows the name.
  const nameLen = view.getUint16(26, true);
  const size = view.getUint32(18, true);
  const data = zip.slice(30 + nameLen, 30 + nameLen + size);
  assert.equal(new TextDecoder().decode(data), "console.log(1)\n");
  assert.equal(view.getUint32(14, true), crc32(data));
});
