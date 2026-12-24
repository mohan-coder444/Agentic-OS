// Variables for the isolated recording stack (compose project nexus-record).
// Secrets are read at runtime from the original checkout and never written out.
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { readEnvValue } from "../../frontend/scripts/test-session.mjs";

export const TEST_DB = "nexus_rust_record";

export const PAID_KEYS = [
  "AWS_BEARER_TOKEN_BEDROCK",
  "OPENROUTER_API_KEY",
  "OPENCODE_ZEN_API_KEY",
  "MISTRAL_API_KEY",
  "GROQ_API_KEY",
  "TAVILY_API_KEY",
  "AWS_ACCESS_KEY_ID",
  "AWS_SECRET_ACCESS_KEY",
  "HF_TOKEN",
];

// Error messages never include the URI: it carries credentials.
// WHATWG URL rejects multi-host mongodb:// URIs (h1:27017,h2:27017), so the
// URI is split by position instead: scheme://authority[/database][?options].
function splitMongoUri(uri) {
  const match = /^(mongodb(?:\+srv)?):\/\//.exec(String(uri));
  if (!match) throw new Error(`Not a MongoDB URI; expected a mongodb:// or mongodb+srv:// URI with database ${TEST_DB}`);
  const prefix = match[0];
  const rest = uri.slice(prefix.length);
  const queryAt = rest.indexOf("?");
  const beforeQuery = queryAt === -1 ? rest : rest.slice(0, queryAt);
  const query = queryAt === -1 ? "" : rest.slice(queryAt + 1);
  const slashAt = beforeQuery.indexOf("/");
  const authority = slashAt === -1 ? beforeQuery : beforeQuery.slice(0, slashAt);
  const database = slashAt === -1 ? "" : beforeQuery.slice(slashAt + 1);
  if (!authority) throw new Error(`MongoDB URI has no host; expected database ${TEST_DB}`);
  return { prefix, authority, database, query };
}

export function testMongoUri(uri) {
  const { prefix, authority, query } = splitMongoUri(uri);
  return `${prefix}${authority}/${TEST_DB}${query ? `?${query}` : ""}`;
}

export function assertTestDb(uri) {
  let database;
  try {
    ({ database } = splitMongoUri(uri));
  } catch {
    throw new Error(`Refusing to continue: the MongoDB database must be exactly ${TEST_DB}`);
  }
  if (database !== TEST_DB) {
    throw new Error(`Refusing to continue: the MongoDB database must be exactly ${TEST_DB}`);
  }
}

export function recordEnv(root) {
  const mongoUri = readEnvValue(resolve(root, "backend", "services", "auth", ".env"), "MONGO_URI");
  const uri = testMongoUri(mongoUri);
  assertTestDb(uri);
  const rootEnvPath = resolve(root, ".env");
  let serviceKey = "";
  try {
    serviceKey = readEnvValue(rootEnvPath, "NEXUS_SERVICE_KEY");
  } catch {
    serviceKey = "";
  }
  if (!serviceKey) {
    throw new Error(
      `NEXUS_SERVICE_KEY not found in ${rootEnvPath}; run: node scripts/ensure-service-key.mjs "${rootEnvPath}"`,
    );
  }
  const env = {
    MONGO_URI_RECORD: uri,
    REDIS_PASSWORD: readEnvValue(rootEnvPath, "REDIS_PASSWORD"),
    NEXUS_SERVICE_KEY: serviceKey,
  };
  for (const key of PAID_KEYS) env[key] = "";
  return env;
}

// Env for a docker compose child of the nexus-record project. Compose needs
// these for interpolation on every command, `down` included. CORS origins and
// cookie attributes are pinned to the base compose defaults so the caller's
// shell cannot change recorded headers.
export const PINNED_ENV = {
  FRONTEND_URLS: "http://localhost:5173,http://localhost:4321",
  CROSS_SITE_COOKIES: "false",
};

// docker-compose.yml mounts ${NEXUS_COOKBOOK_CA_FILE:?...} into the agent, and
// Compose interpolates every file before it merges, `down` included. A record
// child therefore needs some value for it. This is an existing, non-secret file
// (this script) and is never mounted: docker-compose.record.yml clears the
// agent volumes, and the Stage 4 starter replaces the value with the generated
// certificate before it adds docker-compose.record-cookbook-tls.yml.
export const RECORD_CA_PLACEHOLDER = fileURLToPath(import.meta.url).replace(/\\/g, "/");

export function composeEnv(root, env = process.env) {
  return {
    ...env,
    NEXUS_ENV_ROOT: root.replace(/\\/g, "/"),
    ...recordEnv(root),
    ...PINNED_ENV,
    NEXUS_COOKBOOK_CA_FILE: RECORD_CA_PLACEHOLDER,
  };
}
