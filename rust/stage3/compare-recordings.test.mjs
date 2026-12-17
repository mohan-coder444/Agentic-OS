import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { compareRecordings } from "./compare-recordings.mjs";

function recording(t, cases, jsonText) {
  const dir = mkdtempSync(join(tmpdir(), "compare-recordings-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  mkdirSync(join(dir, "http"));
  for (const [name, files] of Object.entries(cases)) {
    for (const [ext, text] of Object.entries(files)) {
      writeFileSync(join(dir, "http", `${name}${ext}`), text);
    }
  }
  if (jsonText !== undefined) writeFileSync(join(dir, "rust-anything.json"), jsonText);
  return dir;
}

const base = {
  "200-case": { ".toml": "status = 200\n", ".body": "hello", ".effects": "db\n" },
};

test("identical toml/body pass even when effects and json formatting differ", (t) => {
  const oldDir = recording(t, base, '{"a":1,"b":[1,2]}');
  const changedEffects = { "200-case": { ...base["200-case"], ".effects": "db\nconversations\t{}\n" } };
  const newDir = recording(t, changedEffects, '{\n  "a": 1,\n  "b": [1, 2]\n}\n');
  const { differences } = compareRecordings(oldDir, newDir);
  assert.deepEqual(differences, []);
});

test("a differing body, a missing case and a json value change are all reported", (t) => {
  const oldDir = recording(
    t,
    { ...base, "201-gone": { ".toml": "x", ".body": "y" } },
    '{"timeout_secs":120}',
  );
  const newDir = recording(
    t,
    { "200-case": { ".toml": "status = 200\n", ".body": "HELLO", ".effects": "db\n" } },
    '{"timeout_secs":60}',
  );
  const { differences } = compareRecordings(oldDir, newDir);
  assert.equal(differences.length, 3);
  assert.match(differences[0], /^200-case\.body:/);
  assert.match(differences[1], /^201-gone only in old$/);
  assert.match(differences[2], /^rust-anything\.json: parsed value differs in timeout_secs$/);
  // Contents (which could carry cookies) are never echoed back.
  assert.ok(!differences.join("\n").includes("HELLO"));
});
