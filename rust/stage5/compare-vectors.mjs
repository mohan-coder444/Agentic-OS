#!/usr/bin/env node
import { readFile } from 'node:fs/promises';
import { createHash } from 'node:crypto';
import path from 'node:path';

function parseArgs(argv) {
  const parsed = {};
  for (let index = 0; index < argv.length; index += 2) {
    const key = argv[index];
    if (!['--chroma', '--core', '--export'].includes(key)
      || !argv[index + 1] || parsed[key]) throw new Error('invalid arguments');
    parsed[key] = argv[index + 1];
  }
  if (Object.keys(parsed).length !== 3) throw new Error('invalid arguments');
  return parsed;
}

function loopback(raw) {
  const url = new URL(raw);
  if (!['http:', 'https:'].includes(url.protocol)
    || !['127.0.0.1', '[::1]', 'localhost'].includes(url.hostname)
    || url.username || url.password || url.search || url.hash) {
    throw new Error('service URL must use loopback');
  }
  return url.toString().replace(/\/$/, '');
}

async function post(url, body, headers = {}) {
  const response = await fetch(url, {
    method: 'POST',
    redirect: 'error',
    signal: AbortSignal.timeout(15_000),
    headers: { 'content-type': 'application/json', ...headers },
    body: JSON.stringify(body),
  });
  if (!response.ok) throw new Error('vector query failed');
  return response.json();
}

function idsFromChroma(result) {
  if (!Array.isArray(result?.ids) || !Array.isArray(result.ids[0])
    || result.ids.length !== 1 || result.ids[0].some((id) => typeof id !== 'string' || !id)) {
    throw new Error('invalid Chroma query');
  }
  return result.ids[0];
}

function idsFromCore(result) {
  if (!Array.isArray(result?.ids) || result.ids.some((id) => typeof id !== 'string' || !id)) {
    throw new Error('invalid core query');
  }
  return result.ids;
}

function validateIds(ids, expected, owners) {
  if (ids.length !== expected || new Set(ids).size !== ids.length
    || ids.some((id) => !owners.has(id))) throw new Error('invalid query results');
  return ids;
}

async function readExport(directory) {
  const exportBytes = await readFile(path.join(path.resolve(directory), 'cortex_docs.export.json'));
  const manifest = JSON.parse(await readFile(path.join(path.resolve(directory), 'manifest.json'), 'utf8'));
  const actualHash = createHash('sha256').update(exportBytes).digest('hex');
  if (!manifest || manifest.sha256 !== actualHash) throw new Error('export manifest mismatch');
  const exported = JSON.parse(exportBytes.toString('utf8'));
  if (exported?.collection !== 'cortex_docs' || exported.embedder !== 'mistral'
    || !Number.isInteger(exported.dimension) || exported.dimension < 0
    || !Array.isArray(exported.records) || exported.records.length === 0
    || (manifest.collection !== undefined && manifest.collection !== 'cortex_docs')
    || manifest.embedder !== 'mistral' || manifest.dimension !== exported.dimension
    || manifest.count !== exported.records.length) throw new Error('invalid export');
  if (exported.records.length > 0 && exported.dimension < 1) throw new Error('invalid export');
  const records = [];
  const byOwner = new Map();
  const allIds = new Set();
  for (const record of exported.records) {
    const owner = record?.metadata?.userId;
    if (!record || typeof record.id !== 'string' || !record.id || allIds.has(record.id)
      || typeof record.document !== 'string' || !record.metadata || typeof record.metadata !== 'object'
      || Array.isArray(record.metadata) || typeof owner !== 'string' || !owner
      || !Array.isArray(record.embedding) || record.embedding.length !== exported.dimension
      || record.embedding.some((value) => typeof value !== 'number' || !Number.isFinite(value))) {
      throw new Error('invalid export record');
    }
    allIds.add(record.id);
    if (!byOwner.has(owner)) byOwner.set(owner, new Set());
    byOwner.get(owner).add(record.id);
    records.push(record);
  }
  if (manifest.sha256 !== actualHash) throw new Error('export manifest mismatch');
  return { ...exported, records, byOwner };
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const chroma = loopback(args['--chroma']);
  const core = loopback(args['--core']);
  const key = process.env.NEXUS_SERVICE_KEY;
  if (!key) throw new Error('service key unavailable');
  const exported = await readExport(args['--export']);
  const id = await collectionId(chroma);
  let identical = 0;
  for (const record of exported.records) {
    const ownerIds = exported.byOwner.get(record.metadata.userId);
    const expected = Math.min(3, ownerIds.size);
    const chromaResult = await post(
      `${chroma}/api/v2/tenants/default_tenant/databases/default_database/collections/${encodeURIComponent(id)}/query`,
      { query_embeddings: [record.embedding], n_results: 3, where: { userId: record.metadata.userId } },
    );
    const coreResult = await post(
      `${core}/vectors/cortex_docs/query`,
      { embedding: record.embedding, userId: record.metadata.userId, k: 3, idsOnly: true },
      { 'x-nexus-service-key': key },
    );
    const left = validateIds(idsFromChroma(chromaResult), expected, ownerIds);
    const right = validateIds(idsFromCore(coreResult), expected, ownerIds);
    if (left.length === right.length && left.every((id, index) => id === right[index])) identical += 1;
  }
  process.stdout.write(`${exported.records.length} queries, ${identical} identical\n`);
  if (identical !== exported.records.length) process.exitCode = 1;
}

async function collectionId(base) {
  const collections = [];
  for (let offset = 0; ; offset += 100) {
    const response = await fetch(
      `${base}/api/v2/tenants/default_tenant/databases/default_database/collections?limit=100&offset=${offset}`,
      { redirect: 'error', signal: AbortSignal.timeout(15_000) },
    );
    if (!response.ok) throw new Error('Chroma query failed');
    const page = await response.json();
    if (!Array.isArray(page) || page.length > 100) throw new Error('invalid collection list');
    collections.push(...page);
    if (page.length < 100) break;
  }
  const matches = collections.filter((entry) => entry?.name === 'cortex_docs');
  if (matches.length !== 1 || typeof matches[0].id !== 'string') throw new Error('collection lookup failed');
  return matches[0].id;
}

main().catch(() => {
  process.stderr.write('Vector comparison failed safely\n');
  process.exitCode = 2;
});
