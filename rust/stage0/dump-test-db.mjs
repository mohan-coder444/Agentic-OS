// --db-dump command for `rust-anything app record`. Runs after every request,
// so it must be fast and its output deterministic. Prints one line per
// document: "<collection>\t<json>", collections in a fixed order, documents
// by _id ascending (creation order), keys sorted. ObjectIds become id1, id2, …
// in order of first appearance across the whole dump; createdAt/updatedAt
// become "<date>". Only the dump goes to stdout; no URI or secret is printed.
import dns from "node:dns/promises";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { TEST_DB, assertTestDb, recordEnv } from "./record-env.mjs";
import { loadMongoose, testRoot } from "./sessions.mjs";

export const COLLECTIONS = ["users", "conversations", "messages", "buildsessions"];
const OBJECT_ID = /^[0-9a-f]{24}$/i;
const DATE_KEYS = new Set(["createdAt", "updatedAt"]);

export function normalizer() {
  const ids = new Map();
  const idFor = (hex) => {
    const key = hex.toLowerCase();
    if (!ids.has(key)) ids.set(key, `id${ids.size + 1}`);
    return ids.get(key);
  };
  const normalize = (value, key) => {
    if (key !== undefined && DATE_KEYS.has(key)) return "<date>";
    if (value === null || value === undefined) return value ?? null;
    if (value._bsontype === "ObjectId" || value._bsontype === "ObjectID") return idFor(value.toHexString());
    if (typeof value === "string") return OBJECT_ID.test(value) ? idFor(value) : value;
    if (value instanceof Date) return value.toISOString();
    if (Array.isArray(value)) return value.map((item) => normalize(item));
    if (typeof value === "object") {
      if (value._bsontype) return String(value);
      const out = {};
      for (const k of Object.keys(value).sort()) out[k] = normalize(value[k], k);
      return out;
    }
    return value;
  };
  return (doc) => normalize(doc);
}

// The coding agent sets messages.artifacts[].id to Date.now().
function maskArtifactIds(doc) {
  if (!Array.isArray(doc?.artifacts)) return doc;
  const artifacts = doc.artifacts.map((artifact) =>
    artifact && typeof artifact === "object" && typeof artifact.id === "number"
      ? { ...artifact, id: "<artifact-id>" }
      : artifact,
  );
  return { ...doc, artifacts };
}

export function dumpLines(docsByCollection) {
  const normalize = normalizer();
  const lines = [];
  for (const name of COLLECTIONS) {
    for (const doc of docsByCollection[name] ?? []) {
      const input = name === "messages" ? maskArtifactIds(doc) : doc;
      lines.push(`${name}\t${JSON.stringify(normalize(input))}`);
    }
  }
  return lines;
}

// Like the driver: TXT may set only these, and never tls.
const TXT_KEYS = new Set(["authsource", "replicaset", "loadbalanced"]);

function queryKey(pair) {
  return pair.split("=")[0].toLowerCase();
}

// The driver sends the SRV and TXT lookups for mongodb+srv:// at the same
// time, and on this network one of the pair often stalls ~2 s. Resolving
// them one after the other takes ~0.2 s, so do that and hand the driver a
// plain seed list, applying the driver's mongodb+srv rules: SRV targets must
// sit under the host's parent domain, TXT may set only authSource,
// replicaSet and loadBalanced, the URI's own options win, and tls=true
// unless the URI sets tls/ssl. The URI's query text is kept byte-identical.
export async function seedListUri(uri, resolver = dns) {
  const match = /^mongodb\+srv:\/\/([^@/]*@)?([^/?]+)\/([^?]*)(?:\?(.*))?$/.exec(uri);
  if (!match) return uri;
  const [, auth = "", host, database, query = ""] = match;
  const records = await resolver.resolveSrv(`_mongodb._tcp.${host}`);
  if (!records.length) throw new Error("SRV lookup for the MongoDB host returned no servers");
  const parent = host.toLowerCase().split(".").slice(1).join(".");
  for (const { name } of records) {
    if (!parent || !name.toLowerCase().replace(/\.$/, "").endsWith(`.${parent}`)) {
      throw new Error("SRV lookup returned a server outside the MongoDB host's parent domain");
    }
  }
  const txt = await resolver.resolveTxt(host).catch(() => []);
  const userPairs = query ? query.split("&").filter(Boolean) : [];
  const userKeys = new Set(userPairs.map(queryKey));
  const pairs = [...userPairs];
  for (const pair of txt.map((parts) => parts.join("")).join("&").split("&")) {
    const key = queryKey(pair);
    if (pair && TXT_KEYS.has(key) && !userKeys.has(key)) {
      pairs.push(pair);
      userKeys.add(key);
    }
  }
  if (!userKeys.has("tls") && !userKeys.has("ssl")) pairs.push("tls=true");
  const hosts = records.map(({ name, port }) => `${name.replace(/\.$/, "")}:${port}`).join(",");
  return `mongodb://${auth}${hosts}/${database}?${pairs.join("&")}`;
}

async function main() {
  const root = testRoot();
  const uri = recordEnv(root).MONGO_URI_RECORD;
  assertTestDb(uri);
  // The bare driver client with one pooled connection; reads go to the
  // primary, so a dump always sees the request's writes.
  const { MongoClient } = loadMongoose(root).mongo;
  const seed = await seedListUri(uri);
  assertTestDb(seed);
  const client = new MongoClient(seed, { maxPoolSize: 1, serverSelectionTimeoutMS: 20_000 });
  try {
    await client.connect();
    const db = client.db();
    if (db.databaseName !== TEST_DB) throw new Error(`Refusing to continue: connected database is not ${TEST_DB}`);
    const docs = {};
    for (const name of COLLECTIONS) docs[name] = await db.collection(name).find({}).sort({ _id: 1 }).toArray();
    const lines = dumpLines(docs);
    if (lines.length) process.stdout.write(`${lines.join("\n")}\n`);
  } finally {
    await client.close();
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().catch((error) => {
    process.stderr.write(`[dump-test-db] failed: ${error.message}\n`);
    process.exit(1);
  });
}
