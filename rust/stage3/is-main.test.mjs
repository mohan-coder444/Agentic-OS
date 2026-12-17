// Unit tests for the shared isMainScript helper (Windows-robust main check).
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { isMainScript } from "./is-main.mjs";

function fixtureFile(t) {
  const dir = mkdtempSync(join(tmpdir(), "is-main-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const file = join(dir, "mod.mjs");
  writeFileSync(file, "export {};\n");
  return { dir, file, meta: pathToFileURL(file).href };
}

test("same path is main", (t) => {
  const { file, meta } = fixtureFile(t);
  assert.equal(isMainScript(meta, file), true);
});

test(
  "different drive-letter case is still main on win32",
  { skip: process.platform !== "win32" },
  (t) => {
    const { file, meta } = fixtureFile(t);
    const lowerDrive = file[0].toLowerCase() + file.slice(1);
    assert.notEqual(lowerDrive, file);
    assert.equal(isMainScript(meta, lowerDrive), true);
  },
);

test("path through a directory junction is main (both directions)", (t) => {
  const { dir } = fixtureFile(t);
  const targetDir = join(dir, "target");
  mkdirSync(targetDir);
  const targetFile = join(targetDir, "mod.mjs");
  writeFileSync(targetFile, "export {};\n");
  const linkDir = join(dir, "link");
  try {
    symlinkSync(targetDir, linkDir, "junction");
  } catch (error) {
    if (["EPERM", "EACCES", "ENOTSUP"].includes(error?.code)) {
      return t.skip(`junctions not permitted: ${error.code}`);
    }
    throw error;
  }
  const viaLink = join(linkDir, "mod.mjs");
  // meta through the junction, argv through the real path…
  assert.equal(isMainScript(pathToFileURL(viaLink).href, targetFile), true);
  // …and the reverse (this is the recorder's db-reset shape).
  assert.equal(isMainScript(pathToFileURL(targetFile).href, viaLink), true);
});

test("unrelated file is not main", (t) => {
  const { dir, file, meta } = fixtureFile(t);
  const other = join(dir, "other.mjs");
  writeFileSync(other, "export {};\n");
  assert.equal(isMainScript(meta, other), false);
  assert.equal(isMainScript(meta, undefined), false);
});
