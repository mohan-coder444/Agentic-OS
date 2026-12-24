#!/usr/bin/env node
import { createHash } from 'node:crypto';
import { link, mkdir, mkdtemp, readFile, realpath, rm, unlink, writeFile } from 'node:fs/promises';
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

function alignedPage(batch) {
  if (!batch || !Array.isArray(batch.ids) || !Array.isArray(batch.documents)
    || !Array.isArray(batch.metadatas) || !Array.isArray(batch.embeddings)
    || (batch.uris !== undefined && batch.uris !== null && !Array.isArray(batch.uris))
    || (batch.data !== undefined && batch.data !== null && !Array.isArray(batch.data))) {
    throw new Error('invalid Chroma page');
  }
  const count = batch.ids.length;
  if ([batch.documents, batch.metadatas, batch.embeddings, batch.uris, batch.data]
    .filter(Array.isArray).some((values) => values.length !== count)) {
    throw new Error('invalid Chroma page');
  }
  if (count > PAGE_SIZE) throw new Error('invalid Chroma page');
  return count;
}

function validateNexusBatch(batch, expectedDimension) {
  alignedPage(batch);
  const ids = new Set();
  let dimension = expectedDimension;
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
      || (dimension !== undefined && embedding.length !== dimension)) {
      throw new Error('invalid Chroma record');
    }
    dimension ??= embedding.length;
    ids.add(id);
    return { id, document, metadata, embedding };
  });
  return { records, dimension: dimension ?? 0 };
}

function validateOdysseusBatch(batch, expectedDimension) {
  alignedPage(batch);
  const ids = new Set();
  let dimension = expectedDimension;
  for (const id of batch.ids) {
    if (typeof id !== 'string' || !id || ids.has(id)) throw new Error('invalid Odysseus record');
    ids.add(id);
  }
  for (const embedding of batch.embeddings) {
    if (!Array.isArray(embedding) || embedding.length === 0
      || embedding.some((value) => typeof value !== 'number' || !Number.isFinite(value))
      || (dimension !== undefined && embedding.length !== dimension)) {
      throw new Error('invalid Odysseus record');
    }
    dimension ??= embedding.length;
  }
  return dimension ?? 0;
}

function collectionDimension(collection) {
  const candidates = [collection.dimension, collection.configuration?.dimension]
    .filter((value) => value !== undefined && value !== null);
  if (candidates.some((value) => !Number.isInteger(value) || value < 1)) {
    throw new Error('invalid collection dimension');
  }
  if (new Set(candidates).size > 1) throw new Error('invalid collection dimension');
  return candidates[0];
}

async function listCollections(base) {
  const all = [];
  const ids = new Set();
  let offset = 0;
  for (;;) {
    const page = await request(
      `${base}/api/v2/tenants/default_tenant/databases/default_database/collections?limit=${PAGE_SIZE}&offset=${offset}`,
    );
    if (!Array.isArray(page) || page.length > PAGE_SIZE) throw new Error('invalid collection page');
    for (const collection of page) {
      if (!collection || typeof collection.id !== 'string' || !collection.id
        || typeof collection.name !== 'string' || ids.has(collection.id)) {
        throw new Error('invalid collection page');
      }
      ids.add(collection.id);
      all.push(collection);
    }
    if (page.length < PAGE_SIZE) break;
    offset += PAGE_SIZE;
  }
  return all;
}

async function countCollection(base, id) {
  const count = await request(
    `${base}/api/v2/tenants/default_tenant/databases/default_database/collections/${encodeURIComponent(id)}/count`,
  );
  if (!Number.isSafeInteger(count) || count < 0) throw new Error('invalid collection count');
  return count;
}

async function getNexusPages(base, id, expectedDimension, total) {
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
    const validated = validateNexusBatch(page, dimension);
    dimension ??= validated.dimension;
    if (validated.records.some((record) => seen.has(record.id))) {
      throw new Error('duplicate Chroma id');
    }
    for (const record of validated.records) seen.add(record.id);
    records.push(...validated.records);
    if (records.length > total) throw new Error('Chroma count changed');
    if (validated.records.length < PAGE_SIZE) {
      if (records.length !== total) throw new Error('truncated Chroma export');
      break;
    }
    offset += PAGE_SIZE;
  }
  return { records, dimension: dimension ?? 0 };
}

async function getOdysseusPages(base, id, expectedDimension, total) {
  const pages = [];
  const seen = new Set();
  let offset = 0;
  let dimension = expectedDimension;
  let count = 0;
  for (;;) {
    const page = await request(`${base}/api/v2/tenants/default_tenant/databases/default_database/collections/${encodeURIComponent(id)}/get`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ limit: PAGE_SIZE, offset, include: [...INCLUDED, 'uris'] }),
    });
    const pageCount = alignedPage(page);
    const currentDimension = validateOdysseusBatch(page, dimension);
    dimension ??= currentDimension;
    if (page.ids.some((recordId) => seen.has(recordId))) throw new Error('duplicate Chroma id');
    for (const recordId of page.ids) seen.add(recordId);
    count += pageCount;
    if (count > total) throw new Error('Chroma count changed');
    pages.push(page);
    if (pageCount < PAGE_SIZE) {
      if (count !== total) throw new Error('truncated Chroma export');
      break;
    }
    offset += PAGE_SIZE;
  }
  return { pages, dimension: dimension ?? 0, count };
}

function serialized(value) {
  return `${JSON.stringify(value, null, 2)}\n`;
}

async function physicalPath(raw) {
  const absolute = path.resolve(raw);
  let current = absolute;
  const tail = [];
  for (;;) {
    try {
      return tail.reduceRight((base, part) => path.join(base, part), await realpath(current));
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
      const name = path.basename(current);
      const parent = path.dirname(current);
      if (parent === current) throw new Error('invalid output path');
      tail.push(name);
      current = parent;
    }
  }
}

function isInside(parent, candidate) {
  const relative = path.relative(parent, candidate);
  return relative === '' || (relative !== '..' && !relative.startsWith(`..${path.sep}`) && !path.isAbsolute(relative));
}

async function main() {
  const options = args(process.argv.slice(2));
  const base = loopbackUrl(options['--chroma']);
  const out = await physicalPath(options['--out']);
  const repo = await realpath(REPO_ROOT);
  if (isInside(repo, out)) {
    throw new Error('output directory must be outside the repository');
  }
  const parent = path.dirname(out);
  await mkdir(parent, { recursive: true });
  const targets = ['cortex_docs.export.json', 'manifest.json', 'odysseus-backup.json'];
  for (const target of targets) {
    try {
      await readFile(path.join(out, target));
      throw new Error('output already exists');
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
    }
  }
  const collections = await listCollections(base);
  const findCollection = (name) => collectionId(collections, name);
  const selected = ['cortex_docs', ...ODYSSEUS].map((name) => {
    const id = findCollection(name);
    const collection = collections.find((entry) => entry.id === id);
    return { name, id, collection, dimension: collectionDimension(collection) };
  });
  const before = new Map(await Promise.all(selected.map(async (item) => [item.name, await countCollection(base, item.id)])));
  if (before.get('cortex_docs') === 0) throw new Error('empty cortex_docs collection');
  const cortexInfo = selected[0];
  const cortex = await getNexusPages(base, cortexInfo.id, cortexInfo.dimension, before.get('cortex_docs'));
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
  for (const item of selected.slice(1)) {
    const backup = await getOdysseusPages(base, item.id, item.dimension, before.get(item.name));
    odysseus.push({
      collection: item.collection, observedDimension: backup.dimension, count: backup.count, pages: backup.pages,
    });
  }
  const after = new Map(await Promise.all(selected.map(async (item) => [item.name, await countCollection(base, item.id)])));
  if (selected.some((item) => before.get(item.name) !== after.get(item.name))) {
    throw new Error('collection changed during export');
  }

  const stage = await mkdtemp(path.join(parent, `.${path.basename(out)}.stage-`));
  const published = [];
  try {
    await writeFile(path.join(stage, targets[0]), exportBytes, { flag: 'wx' });
    await writeFile(path.join(stage, targets[2]), serialized(odysseus), { flag: 'wx' });
    await writeFile(path.join(stage, targets[1]), serialized(manifest), { flag: 'wx' });
    await mkdir(out, { recursive: true });
    for (const target of [targets[0], targets[2], targets[1]]) {
      const destination = path.join(out, target);
      await link(path.join(stage, target), destination);
      published.push(destination);
    }
  } catch (error) {
    await Promise.all(published.map((file) => unlink(file).catch(() => {})));
    throw error;
  } finally {
    await rm(stage, { recursive: true, force: true });
  }
  process.stdout.write(`cortex_docs: ${cortex.records.length}; odysseus collections: ${odysseus.length}\n`);
}

main().catch(() => {
  process.stderr.write('Chroma export failed safely\n');
  process.exitCode = 1;
});
