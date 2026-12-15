// --db-reset command for `rust-anything app record`. Runs before each server
// start with the stack down: removes any previous nexus-record stack, then
// drops every collection in the test database over Atlas.
// NEXUS_RECORD_MONGO_URI overrides the URI for testing the refusal only.
// Nothing here prints the URI or any secret.
import { spawn } from "node:child_process";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { TEST_DB, assertTestDb, composeEnv } from "./record-env.mjs";
import { loadMongoose, testRoot } from "./sessions.mjs";

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const PROJECT = "nexus-record";
const DOWN_BUDGET_MS = 260_000;

function log(message) {
  process.stderr.write(`[reset-test-db] ${message}\n`);
}

function composeDown(env) {
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawn(
      "docker",
      ["compose", "-p", PROJECT, "--profile", "legacy-gateway", "-f", "docker-compose.yml", "-f", "docker-compose.record.yml", "down", "-v", "--remove-orphans"],
      { cwd: REPO, env, stdio: ["ignore", 2, 2] },
    );
    const timer = setTimeout(() => {
      child.kill();
      rejectPromise(new Error(`docker compose down took over ${DOWN_BUDGET_MS / 1000} s`));
    }, DOWN_BUDGET_MS);
    child.on("error", (error) => {
      clearTimeout(timer);
      rejectPromise(error);
    });
    // `down` on a project with nothing running exits 0.
    child.on("exit", (code) => {
      clearTimeout(timer);
      code === 0 ? resolvePromise() : rejectPromise(new Error(`docker compose down exited with ${code}`));
    });
  });
}

async function dropCollections(uri, mongoose) {
  const conn = await mongoose.createConnection(uri, { serverSelectionTimeoutMS: 20_000, autoIndex: false }).asPromise();
  try {
    if (conn.db.databaseName !== TEST_DB) throw new Error(`Refusing to continue: connected database is not ${TEST_DB}`);
    const collections = await conn.db.listCollections({}, { nameOnly: true }).toArray();
    for (const { name } of collections) {
      if (name.startsWith("system.")) continue;
      await conn.db.dropCollection(name);
    }
    log(`dropped ${collections.length} collection(s) in ${TEST_DB}`);
  } finally {
    await conn.close();
  }
}

try {
  const root = testRoot();
  const override = process.env.NEXUS_RECORD_MONGO_URI;
  // Refuse before any side effect. recordEnv asserts the test database too.
  if (override !== undefined) assertTestDb(override);
  const env = composeEnv(root);
  const uri = override ?? env.MONGO_URI_RECORD;
  assertTestDb(uri);
  await composeDown(env);
  await dropCollections(uri, loadMongoose(root));
} catch (error) {
  log(`failed: ${error.message}`);
  process.exit(1);
}
