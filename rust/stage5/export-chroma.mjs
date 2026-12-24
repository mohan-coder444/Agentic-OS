#!/usr/bin/env node
import { createHash } from 'node:crypto';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const PAGE_SIZE = 100;
const ODYSSEUS = ['odysseus_memories', 'odysseus_rag', 'odysseus_tool_index'];
const INCLUDED = ['documents', 'embeddings', 'metadatas'];
const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');

function args(argv) {
  const parsed = {};
  for (let i = 0; i < argv.length; i += 2) {
    const key = argv[i];
    if (!['--chroma', '--out'].includes(key) || !argv[i + 1] || parsed[key]) {
      throw new Error('invalid arguments');
    }
    parsed[key] = argv[i + 1];
  }
  if (!parsed['--chroma'] || !parsed['--out']) throw new Error('invalid arguments');
  return parsed;
}

function loopbackUrl(raw) {
  const url = new URL(raw);
  if (!['http:', 'https:'].includes(url.protocol)
    || !['127.0.0.1', '[::1]', 'localhost'].includes(url.hostname)
    || url.username || url.password || url.search || url.hash) {
    throw new Error('Chroma URL must use loopback');
  }
  return url.toString().replace(/\/$/, '');
}

async function request(url, init = {}) {
  const response = await fetch(url, { ...init, redirect: 'error', signal: AbortSignal.timeout(15_000) });
  if (!response.ok) throw new Error('Chroma request failed');
  return response.json();
}

function collectionId(collections, name) {
  const matches = collections.filter((entry) => entry?.name === name);
  if (matches.length !== 1 || typeof matches[0].id !== 'string') {
    throw new Error('collection lookup failed');
  }
  return matches[0].id;
}

function validateBatch(batch, expectedDimension) {
  if (!batch || !Array.isArray(batch.ids) || !Array.isArray(batch.documents)
    || !Array.isArray(batch.metadatas) || !Array.isArray(batch.embeddings)) {
    throw new Error('invalid Chroma page');
  }
  const count = batch.ids.length;
  if ([batch.documents, batch.metadatas, batch.embeddings].some((values) => values.length !== count)) {
    throw new Error('invalid Chroma page');
  }
  const ids = new Set();
  const records = batch.ids.map((id, index) => {
    const document = batch.documents[index];
    const metadata = batch.metadatas[index];
    const embedding = batch.embeddings[index];
    if (typeof id !== 'string' || !id || ids.has(id)
      || typeof document !== 'string'
      || !metadata || typeof metadata !== 'object' || Array.isArray(metadata)
      || typeof metadata.userId !== 'string' || !metadata.userId
      || !Array.isArray(embedding) || embedding.length === 0
      || embedding.some((value) => typeof value !== 'number' || !Number.isFinite(value))
      || (expectedDimension !== undefined && embedding.length !== expectedDimension)) {
      throw new Error('invalid Chroma record');
    }
    ids.add(id);
    return { id, document, metadata, embedding };
  });
  const dimension = records[0]?.embedding.length ?? expectedDimension ?? 0;
  return { records, dimension };
}

async function getPages(base, id, expectedDimension) {
  const records = [];
  const seen = new Set();
  let offset = 0;
  let dimension = expectedDimension;
  for (;;) {
    const page = await request(`${base}/api/v2/tenants/default_tenant/databases/default_database/collections/${encodeURIComponent(id)}/get`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ limit: PAGE_SIZE, offset, include: INCLUDED }),
    });
    const validated = validateBatch(page, dimension);
    dimension ??= validated.dimension;
    if (validated.records.some((record) => seen.has(record.id))) {
      throw new Error('duplicate Chroma id');
    }
    for (const record of validated.records) seen.add(record.id);
    records.push(...validated.records);
    if (validated.records.length < PAGE_SIZE) break;
    offset += PAGE_SIZE;
  }
  return { records, dimension: dimension ?? 0 };
}

function serialized(value) {
  return `${JSON.stringify(value, null, 2)}\n`;
}

async function writeNew(file, contents) {
  await writeFile(file, contents, { flag: 'wx' });
}

async function main() {
  const options = args(process.argv.slice(2));
  const base = loopbackUrl(options['--chroma']);
  const out = path.resolve(options['--out']);
  const relative = path.relative(REPO_ROOT, out);
  if (!relative || (!relative.startsWith(`..${path.sep}`) && relative !== '..' && !path.isAbsolute(relative))) {
    throw new Error('output directory must be outside the repository');
  }
  await mkdir(out, { recursive: true });
  const targets = ['cortex_docs.export.json', 'manifest.json', 'odysseus-backup.json'];
  for (const target of targets) {
    try {
      await readFile(path.join(out, target));
      throw new Error('output already exists');
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
    }
  }
  const collections = await request(`${base}/api/v2/tenants/default_tenant/databases/default_database/collections`);
  if (!Array.isArray(collections)) throw new Error('invalid collection list');
  const cortex = await getPages(base, collectionId(collections, 'cortex_docs'));
  const exported = {
    collection: 'cortex_docs',
    embedder: 'mistral',
    dimension: cortex.dimension,
    records: cortex.records,
  };
  const exportBytes = serialized(exported);
  const manifest = {
    count: cortex.records.length,
    dimension: cortex.dimension,
    embedder: 'mistral',
    sha256: createHash('sha256').update(exportBytes).digest('hex'),
  };
  const odysseus = [];
  for (const name of ODYSSEUS) {
    const records = await getPages(base, collectionId(collections, name));
    const collection = collections.find((entry) => entry.name === name);
    odysseus.push({ ...collection, dimension: records.dimension, records: records.records });
  }
  await writeNew(path.join(out, targets[0]), exportBytes);
  await writeNew(path.join(out, targets[1]), serialized(manifest));
  await writeNew(path.join(out, targets[2]), serialized(odysseus));
  process.stdout.write(`cortex_docs: ${cortex.records.length}; odysseus collections: ${odysseus.length}\n`);
}

main().catch(() => {
  process.stderr.write('Chroma export failed safely\n');
  process.exitCode = 1;
});
