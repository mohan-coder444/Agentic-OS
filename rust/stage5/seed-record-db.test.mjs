// The Stage 5 database seed, without a database: importing it does nothing,
// a direct run reaches main() (dry run), and the conversation it seeds is the
// one the memory case names.
import { test } from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { SEEDED_CONVERSATIONS } from "./seed-record-db.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const script = resolve(here, "seed-record-db.mjs");

test("the seeded conversation is the one the memory cases send, owned by user A", () => {
  assert.equal(SEEDED_CONVERSATIONS.length, 1);
  const [seeded] = SEEDED_CONVERSATIONS;
  assert.match(seeded.id, /^[0-9a-f]{24}$/);
  assert.equal(seeded.userId, "record-a");
  const memory = readFileSync(resolve(here, "inputs-extra.jsonl"), "utf8")
    .split(/\r?\n/)
    .filter((line) => line.trim())
    .map((line) => JSON.parse(line))
    .filter((entry) => entry.name.includes("memory_reused_within_conversation"));
  assert.equal(memory.length, 2);
  for (const entry of memory) assert.equal(JSON.parse(entry.body).conversationId, seeded.id);
});

test("importing the seed prints nothing and connects nowhere", () => {
  const result = spawnSync(
    process.execPath,
    ["--input-type=module", "-e", `await import(${JSON.stringify(pathToFileURL(script).href)})`],
    {
      encoding: "utf8",
      timeout: 60_000,
      env: { ...process.env, NEXUS_RECORD_MONGO_URI: "mongodb://invalid.invalid/wrong_database" },
    },
  );
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, "");
  assert.equal(result.stderr, "");
});

test("a direct run reaches main() (dry run, no side effects), also with a lowercase drive letter", () => {
  const variants = [script];
  if (process.platform === "win32") variants.push(script[0].toLowerCase() + script.slice(1));
  for (const entry of variants) {
    const result = spawnSync(process.execPath, [entry], {
      encoding: "utf8",
      timeout: 60_000,
      env: {
        ...process.env,
        NEXUS_SEED_DRY_RUN: "1",
        NEXUS_RECORD_MONGO_URI: "mongodb://invalid.invalid/wrong_database",
      },
    });
    assert.equal(result.status, 0, `${entry}: ${result.stdout} ${result.stderr}`);
    assert.ok(result.stdout.includes("seed: dry run"), `${entry}: ${result.stdout}`);
  }
});
