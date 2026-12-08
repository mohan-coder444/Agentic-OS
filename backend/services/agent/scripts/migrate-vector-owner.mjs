// One-time migration (spec §4.3): give every document without an owner to
// the account named by --owner. Dry run by default; --apply writes.
// Always writes a full backup first, and refuses --apply without it.
import { ChromaClient } from "chromadb";
import { mkdirSync, writeFileSync, statSync } from "node:fs";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const PAGE = 500;
const BATCH = 100;

const args = process.argv.slice(2);
const valueOf = (flag, fallback) => {
  const i = args.indexOf(flag);
  return i >= 0 && args[i + 1] ? args[i + 1] : fallback;
};
const owner = valueOf("--owner", "");
const apply = args.includes("--apply");
const chromaUrl = valueOf("--chroma", "http://127.0.0.1:8100");
if (!/^[0-9a-f]{24}$/.test(owner)) {
  console.error("Usage: --owner <24-character MongoDB user id> [--apply]");
  process.exit(2);
}

const here = dirname(fileURLToPath(import.meta.url));
const backupDir = resolve(here, "..", "backups");
const client = new ChromaClient({ path: chromaUrl });
const collection = await client.getCollection({
  name: "cortex_docs",
  embeddingFunction: { generate: async () => { throw new Error("embeddings are not needed for this migration"); } },
});

// Read everything, in pages, with documents, metadata and embeddings.
const records = [];
for (let offset = 0; ; offset += PAGE) {
  const page = await collection.get({ limit: PAGE, offset, include: ["documents", "metadatas", "embeddings"] });
  page.ids.forEach((id, i) => {
    records.push({
      id,
      document: page.documents?.[i] ?? null,
      metadata: page.metadatas?.[i] ?? {},
      embedding: page.embeddings?.[i] ? Array.from(page.embeddings[i]) : null,
    });
  });
  if (page.ids.length < PAGE) break;
}

// A short page is not proof of the end: never back up (or migrate) a read we
// cannot reconcile with the collection's own count.
const total = await collection.count();
if (records.length !== total) {
  console.error(`read ${records.length} of ${total} records — refusing to back up or migrate a partial read`);
  process.exit(1);
}

mkdirSync(backupDir, { recursive: true });
const backupFile = resolve(backupDir, `cortex_docs-${new Date().toISOString().replace(/[:.]/g, "-")}.json`);
writeFileSync(backupFile, JSON.stringify(records));
const backupBytes = statSync(backupFile).size;

const unowned = records.filter((r) => !r.metadata?.userId);
console.log(`records: ${records.length}  already owned: ${records.length - unowned.length}  unowned: ${unowned.length}`);
console.log(`owner: ${owner}`);
console.log(`backup: ${backupFile} (${backupBytes} bytes)`);

if (records.length === 0) {
  console.error("collection is empty — nothing to migrate; refusing to report success");
  process.exit(1);
}
if (!apply) {
  console.log("dry run — nothing changed. Re-run with --apply to assign the unowned records.");
  process.exit(0);
}
if (backupBytes === 0) {
  console.error("backup is empty — refusing to apply");
  process.exit(1);
}

// Send the documents and embeddings back with the metadata: we do not rely on
// Chroma reading an omitted field as "unchanged", so the write cannot drop the
// text or the vector. `uris` is deliberately not sent — these records have
// none, and a null could clear them.
const payloadFor = (batch) => {
  const payload = {
    ids: batch.map((r) => r.id),
    metadatas: batch.map((r) => ({ ...(r.metadata || {}), userId: owner })),
  };
  if (batch.every((r) => typeof r.document === "string")) payload.documents = batch.map((r) => r.document);
  if (batch.every((r) => Array.isArray(r.embedding))) payload.embeddings = batch.map((r) => r.embedding);
  return payload;
};

// Records with both payloads travel in full batches. Anything the read came
// back missing goes alone, carrying only what it actually has, so a null can
// never be written over real text.
const complete = unowned.filter((r) => typeof r.document === "string" && Array.isArray(r.embedding));
const incomplete = unowned.filter((r) => !(typeof r.document === "string" && Array.isArray(r.embedding)));
const batches = [];
for (let i = 0; i < complete.length; i += BATCH) batches.push(complete.slice(i, i + BATCH));
for (const r of incomplete) batches.push([r]);

for (const batch of batches) {
  await collection.update(payloadFor(batch));
}

// The client reports success whether or not the write changed anything, so
// verify against the server's own state before claiming the migration worked.
const seen = new Map();
for (let offset = 0; ; offset += PAGE) {
  const page = await collection.get({ where: { userId: owner }, limit: PAGE, offset, include: ["documents"] });
  page.ids.forEach((id, i) => seen.set(id, page.documents?.[i] ?? null));
  if (page.ids.length < PAGE) break;
}
const migrated = unowned.filter((r) => seen.has(r.id));
const expectedDocuments = unowned.filter((r) => typeof r.document === "string").length;
const keptDocuments = migrated.filter((r) => typeof seen.get(r.id) === "string").length;

console.log(`assigned ${unowned.length} records to ${owner}`);
console.log(`read back: ${seen.size} records carry userId ${owner}; migrated ${migrated.length}/${unowned.length}`);
console.log(`read back: document text present on ${keptDocuments}/${expectedDocuments} records that had text`);
if (migrated.length !== unowned.length || keptDocuments !== expectedDocuments) {
  console.error("VERIFY FAILED — the store does not match the intended migration; restore the backup before retrying");
  process.exit(1);
}
