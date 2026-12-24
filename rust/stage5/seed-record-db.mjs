// db-reset command for recording the Stage 5 extras (rust-anything app record
// --db-reset). Runs the Stage 0 reset first (compose down + drop every
// collection in nexus_rust_record), then seeds one fixed-id conversation for
// the synthetic user record-a.
//
// Why seed: the recorder substitutes flow bindings only in path segments, so
// a conversation id captured from /chat/conversations cannot be sent in the
// /agent/run body. The memory_reused_within_conversation case names this
// conversation instead (the same approach as rust/stage3/seed-record-db.mjs).
// Everything recorded still travels through the gateway on port 18005.
//
// Importing this module does nothing: all work lives in main(), which runs
// only when the file is executed directly.
//
// Usage: node rust/stage5/seed-record-db.mjs   (NEXUS_TEST_ROOT as in Stage 0)
import { spawnSync } from "node:child_process";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { isMainScript } from "../stage3/is-main.mjs";
import { TEST_DB, assertTestDb, recordEnv } from "../stage0/record-env.mjs";
import { loadMongoose, testRoot } from "../stage0/sessions.mjs";

const here = dirname(fileURLToPath(import.meta.url));

function log(message) {
  process.stderr.write(`[seed-record-db] ${message}\n`);
}

const AT = new Date("2026-12-11T00:00:00.000Z");
export const SEEDED_CONVERSATIONS = [
  { id: "0000000000000000000000b1", userId: "record-a", title: "stage5 memory" },
];

export async function main() {
  if (process.env.NEXUS_SEED_DRY_RUN === "1") {
    console.log("seed: dry run");
    return;
  }
  const reset = spawnSync(process.execPath, [resolve(here, "..", "stage0", "reset-test-db.mjs")], {
    stdio: "inherit",
    env: process.env,
  });
  if (reset.status !== 0) {
    log(`stage0 reset failed with exit code ${reset.status}`);
    process.exit(reset.status ?? 1);
  }

  try {
    const root = testRoot();
    const uri = recordEnv(root).MONGO_URI_RECORD;
    assertTestDb(uri);
    const mongoose = loadMongoose(root);
    const conn = await mongoose.createConnection(uri, { serverSelectionTimeoutMS: 20_000, autoIndex: false }).asPromise();
    try {
      if (conn.db.databaseName !== TEST_DB) throw new Error(`Refusing to continue: connected database is not ${TEST_DB}`);
      const docs = SEEDED_CONVERSATIONS.map(({ id, userId, title }) => ({
        _id: new mongoose.Types.ObjectId(id),
        userId,
        title,
        createdAt: AT,
        updatedAt: AT,
        __v: 0,
      }));
      await conn.db.collection("conversations").insertMany(docs);
      log(`seeded ${docs.length} conversation in ${TEST_DB}`);
    } finally {
      await conn.close();
    }
  } catch (error) {
    log(`failed: ${error.message}`);
    process.exit(1);
  }
}

if (isMainScript(import.meta.url)) {
  await main();
}
