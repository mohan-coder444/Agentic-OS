// Tests for rust/stage4/capture-scoring.py, the development-only Python oracle
// for Stage 4 Cookbook scoring. The Python service in backend/services/cookbook
// stays unchanged; the capture script asks its own hwfit.fit.rank_models what
// it returns for the eight pinned hardware profiles, so later tasks can prove
// the Rust port matches value for value.
//
// This test reads the recordings under rust/app-cases as the independent source
// of truth for case 103. The capture script itself must never read them (see
// capture_script_does_not_read_recordings); only this test may.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const repo = resolve(here, "..", "..");
const script = join(here, "capture-scoring.py");
const profilesDir = join(here, "profiles");
const oracleDir = join(here, "oracle");
const python = process.env.PYTHON ?? "C:\\Program Files\\Python310\\python.exe";

const PROFILES = [
  "amd-igpu",
  "apple-mps",
  "case-103",
  "cpu-64g",
  "nvidia-24g",
  "nvidia-2x24g",
  "nvidia-6g",
  "rocm-rdna",
];

// The pinned profile is the recorded case-102 CPU shape with the masked free
// RAM filled in. Winter 2026 search: only 6.2 GiB of the 75 tenths reproduced
// the full case-103 body, so the value is a test input inferred from the
// recording, never injected into the scorer.
const PINNED_AVAILABLE_RAM = '"available_ram_gb":6.2';

function readRecording(name) {
  return readFileSync(join(repo, "rust/app-cases/http", `${name}.body`), "utf8").trim();
}

function runCapture(outDir) {
  const result = spawnSync(python, ["-B", script, "--out", outDir], {
    cwd: repo,
    encoding: "utf8",
  });
  assert.equal(
    result.status,
    0,
    `capture failed (status ${result.status}): ${result.stderr || result.stdout}`,
  );
  assert.ok(existsSync(join(outDir, "helpers.json")), "capture wrote no helpers.json");
}

function listFiles(root, prefix = "") {
  const files = [];
  for (const entry of readdirSync(root, { withFileTypes: true })) {
    const rel = prefix ? `${prefix}/${entry.name}` : entry.name;
    if (entry.isDirectory()) files.push(...listFiles(join(root, entry.name), rel));
    else files.push(rel);
  }
  return files.sort();
}

const sha256 = (text) => createHash("sha256").update(text).digest("hex");

// Slice the JSON container (array or object) that starts at `start`, skipping
// strings so brackets inside model names cannot unbalance the scan.
function containerAt(text, start) {
  const open = text[start];
  assert.ok(open === "[" || open === "{", `expected a JSON container at offset ${start}`);
  const close = open === "[" ? "]" : "}";
  let depth = 0;
  let inString = false;
  for (let i = start; i < text.length; i++) {
    const ch = text[i];
    if (inString) {
      if (ch === "\\") i += 1;
      else if (ch === '"') inString = false;
      continue;
    }
    if (ch === '"') inString = true;
    else if (ch === open) depth += 1;
    else if (ch === close) {
      depth -= 1;
      if (depth === 0) return text.slice(start, i + 1);
    }
  }
  throw new Error(`unbalanced ${open} starting at offset ${start}`);
}

function containerAfter(text, marker) {
  const at = text.indexOf(marker);
  assert.ok(at >= 0, `marker ${marker} not found`);
  assert.equal(text.lastIndexOf(marker), at, `marker ${marker} is not unique`);
  return containerAt(text, at + marker.length);
}

// JSON strings removed, so a catalog name such as stablelm-3b-4e1t cannot be
// mistaken for an exponent-form float.
const withoutStrings = (text) => text.replace(/"(?:[^"\\]|\\.)*"/g, '""');

// profiles_have_case_102_cpu_fields
test("profiles_have_case_102_cpu_fields", () => {
  const recorded = readRecording("102-cookbook-system");
  const filled = recorded.replace("[..]", PINNED_AVAILABLE_RAM);
  const profileText = readFileSync(join(profilesDir, "case-103.json"), "utf8").trim();

  // Exactly the recorded object, key order included.
  assert.equal(profileText, filled);

  const system = JSON.parse(profileText);
  assert.equal(system.total_ram_gb, 7.4);
  assert.equal(system.available_ram_gb, 6.2);
  assert.equal(system.cpu_cores, 16);
  assert.equal(system.cpu_name, "AMD Ryzen 7 8845HS w/ Radeon 780M Graphics");
  assert.equal(system.has_gpu, false);
  assert.equal(system.gpu_name, null);
  assert.equal(system.gpu_count, 0);
  assert.equal(system.backend, "cpu_x86");
  assert.equal(system.gpu_error, null);
});

// capture_is_deterministic
test("capture_is_deterministic", (t) => {
  const dirs = [
    mkdtempSync(join(tmpdir(), "capture-scoring-a-")),
    mkdtempSync(join(tmpdir(), "capture-scoring-b-")),
  ];
  t.after(() => {
    for (const dir of dirs) rmSync(dir, { recursive: true, force: true });
  });

  for (const dir of dirs) runCapture(dir);

  const [a, b] = dirs.map((dir) => listFiles(dir));
  assert.deepEqual(a, [
    "helpers.json",
    ...PROFILES.map((name) => `scoring/${name}.json`),
  ]);
  assert.deepEqual(b, a);

  const differing = a.filter(
    (rel) =>
      sha256(readFileSync(join(dirs[0], rel), "utf8")) !==
      sha256(readFileSync(join(dirs[1], rel), "utf8")),
  );
  assert.deepEqual(differing, [], `files differ between two runs: ${differing.join(", ")}`);
});

// capture_script_does_not_read_recordings
test("capture_script_does_not_read_recordings", () => {
  assert.ok(existsSync(script), `${script} is missing`);
  const source = readFileSync(script, "utf8");
  assert.ok(!source.includes("app-cases"), "capture-scoring.py must not reference rust/app-cases");
  assert.ok(!source.includes("103-cookbook"), "capture-scoring.py must not reference the case-103 recording");
});

// oracle_has_no_exponent_floats
test("oracle_has_no_exponent_floats", () => {
  const files = listFiles(oracleDir).filter((rel) => rel.endsWith(".json"));
  assert.ok(files.length > 0, "no oracle JSON files found");
  for (const rel of files) {
    const text = withoutStrings(readFileSync(join(oracleDir, rel), "utf8"));
    const match = text.match(/[0-9][eE][+-]?[0-9]/);
    const context = match ? text.slice(Math.max(0, match.index - 40), match.index + 20) : "";
    assert.equal(match, null, `${rel}: exponent-form number near ${JSON.stringify(context)}`);
  }
});

// case_103_oracle_matches_recording
test("case_103_oracle_matches_recording", () => {
  const oracleText = readFileSync(join(oracleDir, "scoring/case-103.json"), "utf8");
  const args = { limit: 5, gpu_count: "0" };
  const rowsText = containerAfter(oracleText, `{"args":${JSON.stringify(args)},"rows":`);
  assert.equal(JSON.parse(rowsText).length, 5, "the limit=5 case must return five rows");

  const filled = readRecording("103-cookbook-models").replace("[..]", PINNED_AVAILABLE_RAM);
  assert.equal(rowsText, containerAfter(filled, '"models":'));

  // app.py:401-411 zeroing for `gpu_count=0`, applied to the pinned profile.
  const profile = JSON.parse(readFileSync(join(profilesDir, "case-103.json"), "utf8"));
  const system = { ...profile };
  system.has_gpu = false;
  system.gpu_vram_gb = 0;
  system.gpu_count = 0;
  system.gpu_only = false;
  delete system.active_group;
  assert.equal(JSON.stringify(system), containerAfter(filled, '{"system":'));

  const oracle = JSON.parse(oracleText);
  assert.deepEqual(oracle.system, profile);
  assert.ok(Array.isArray(oracle.all) && oracle.all.length > 0, "case-103 oracle has no `all` array");
});
