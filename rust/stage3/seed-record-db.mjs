// db-reset command for recording the Stage 3 extra cases (rust-anything app
// record --db-reset). Runs the Stage 0 reset first (compose down + drop every
// collection in nexus_rust_record), then seeds four fixed-id conversations
// for the synthetic user record-b.
//
// Why seed at all: the recorder substitutes flow bindings only in path
// segments, never in request bodies (verified by experiment: a captured id
// bound into an /agent/run body arrives literally as "{{conv_alpha}}" and
// fails the agent's 24-hex check with a 400). The touch / retitle /
// fifty-unit cases must send a real conversationId in the agent-run body, so
// the conversations they name are seeded here with fixed ids and fixed
// timestamps (the same trick Stage 0 uses for Redis sessions in
// start-rc3.mjs). Everything recorded still travels through the gateway on
// port 18005; the seed only creates the rows a browser would have created.
//
// Importing this module does nothing: all work lives in main(), which runs
// only when the file is executed directly (the isMain guard at the bottom).
//
// Usage: node rust/stage3/seed-record-db.mjs   (NEXUS_TEST_ROOT as in Stage 0)
import { spawnSync } from "node:child_process";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { isMainScript } from "./is-main.mjs";
import { TEST_DB, assertTestDb, recordEnv } from "../stage0/record-env.mjs";
import { loadMongoose, testRoot } from "../stage0/sessions.mjs";

const here = dirname(fileURLToPath(import.meta.url));

function log(message) {
  process.stderr.write(`[seed-record-db] ${message}\n`);
}

// updatedAt offsets are 0s/1s/2s/3s so the seeded list order is
// fifty, retitle, beta, alpha before any case touches a conversation.
const BASE = Date.parse("2026-12-11T00:00:00.000Z");
export const SEEDED_CONVERSATIONS = [
  { id: "0000000000000000000000a1", title: "stage3 alpha", offsetSeconds: 0 },
  { id: "0000000000000000000000a2", title: "stage3 beta", offsetSeconds: 1 },
  { id: "0000000000000000000000a3", title: "New chat", offsetSeconds: 2 },
  { id: "0000000000000000000000a4", title: "New chat", offsetSeconds: 3 },
];

export async function main() {
  // Dry run: prove the direct-run path reaches main() without side effects.
  // Unset variable = real behavior, unchanged.
  if (process.env.NEXUS_SEED_DRY_RUN === "1") {
    console.log("seed: dry run");
    return;
  }
  // Stage 0 reset, unchanged: our compose stack down, test database emptied.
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
      const docs = SEEDED_CONVERSATIONS.map(({ id, title, offsetSeconds }) => {
        const at = new Date(BASE + offsetSeconds * 1000);
        return {
          _id: new mongoose.Types.ObjectId(id),
          userId: "record-b",
          title,
          createdAt: at,
          updatedAt: at,
          __v: 0,
        };
      });
      await conn.db.collection("conversations").insertMany(docs);
      log(`seeded ${docs.length} conversations in ${TEST_DB}`);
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
