import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { spawn } from 'node:child_process';
import { createServer } from 'node:http';
import { fileURLToPath } from 'node:url';

const script = fileURLToPath(new URL('./export-chroma.mjs', import.meta.url));
const compareScript = fileURLToPath(new URL('./compare-vectors.mjs', import.meta.url));

async function fixture(t, handler) {
  const dir = await mkdtemp(path.join(tmpdir(), 'nexus-chroma-export-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const methods = [];
  const server = createServer(async (req, res) => {
    methods.push(`${req.method} ${req.url}`);
    let body = '';
    for await (const chunk of req) body += chunk;
    await handler(req, res, body);
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => server.close());
  const address = server.address();
  return { dir, methods, url: `http://127.0.0.1:${address.port}` };
}

function json(res, value) {
  res.writeHead(200, { 'content-type': 'application/json' });
  res.end(JSON.stringify(value));
}

function run(url, out) {
  return new Promise((resolve) => {
    const child = spawn(process.execPath, [script, '--chroma', url, '--out', out], {
      windowsHide: true,
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    let stdout = '';
    let stderr = '';
    child.stdout.setEncoding('utf8').on('data', (chunk) => { stdout += chunk; });
    child.stderr.setEncoding('utf8').on('data', (chunk) => { stderr += chunk; });
    child.on('close', (code) => resolve({ code, stdout, stderr }));
  });
}

function runCompare(chroma, core, out) {
  return new Promise((resolve) => {
    const child = spawn(process.execPath, [
      compareScript, '--chroma', chroma, '--core', core, '--export', out,
    ], {
      windowsHide: true,
      stdio: ['ignore', 'pipe', 'pipe'],
      env: { ...process.env, NEXUS_SERVICE_KEY: 'synthetic-test-key' },
    });
    let stdout = '';
    let stderr = '';
    child.stdout.setEncoding('utf8').on('data', (chunk) => { stdout += chunk; });
    child.stderr.setEncoding('utf8').on('data', (chunk) => { stderr += chunk; });
    child.on('close', (code) => resolve({ code, stdout, stderr }));
  });
}

function listen(t, handler) {
  const server = createServer(handler);
  return new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => {
      t.after(() => server.close());
      resolve(`http://127.0.0.1:${server.address().port}`);
    });
  });
}

async function requestBody(req) {
  let body = '';
  for await (const chunk of req) body += chunk;
  return JSON.parse(body || '{}');
}

test('export_pages_until_done and writes ImportFile records without changing values', async (t) => {
  const calls = [];
  const f = await fixture(t, (req, res, body) => {
    if (req.method === 'GET' && req.url.endsWith('/collections')) {
      return json(res, [
        { id: 'cortex-id', name: 'cortex_docs' },
        { id: 'mem-id', name: 'odysseus_memories' },
        { id: 'rag-id', name: 'odysseus_rag' },
        { id: 'tool-id', name: 'odysseus_tool_index' },
      ]);
    }
    if (req.method === 'POST') {
      const payload = JSON.parse(body);
      calls.push({ url: req.url, payload });
      if (req.url.endsWith('/cortex-id/get')) {
        const offset = payload.offset;
        return json(res, offset === 0
          ? {
            ids: Array.from({ length: 100 }, (_, i) => `id-${i}`),
            documents: Array.from({ length: 100 }, (_, i) => `doc-${i}`),
            metadatas: Array.from({ length: 100 }, () => ({ userId: 'u' })),
            embeddings: Array.from({ length: 100 }, (_, i) => [i / 100, 1]),
          }
          : { ids: [], documents: [], metadatas: [], embeddings: [] });
      }
      return json(res, { ids: [], documents: [], metadatas: [], embeddings: [] });
    }
    res.writeHead(405).end();
  });
  const result = await run(f.url, f.dir);
  assert.equal(result.code, 0, result.stderr);
  const exported = JSON.parse(await readFile(path.join(f.dir, 'cortex_docs.export.json'), 'utf8'));
  assert.deepEqual(exported, {
    collection: 'cortex_docs',
    embedder: 'mistral',
    dimension: 2,
    records: Array.from({ length: 100 }, (_, i) => ({
      id: `id-${i}`, document: `doc-${i}`, metadata: { userId: 'u' }, embedding: [i / 100, 1],
    })),
  });
  assert.equal(calls[0].payload.offset, 0);
  assert.equal(calls[1].payload.offset, 100);
});

test('export_is_read_only: only Chroma GET collection-list and POST get requests are sent', async (t) => {
  const f = await fixture(t, (req, res) => req.method === 'GET'
    ? json(res, [
      { id: 'c', name: 'cortex_docs' },
      { id: 'm', name: 'odysseus_memories' },
      { id: 'r', name: 'odysseus_rag' },
      { id: 't', name: 'odysseus_tool_index' },
    ])
    : json(res, { ids: [], documents: [], metadatas: [], embeddings: [] }));
  assert.equal((await run(f.url, f.dir)).code, 0);
  assert.ok(f.methods.every((entry) => entry.startsWith('GET ') || entry.startsWith('POST ')));
  assert.equal(f.methods.filter((entry) => entry.startsWith('POST ')).length, 4);
  assert.equal(f.methods.filter((entry) => entry.startsWith('GET ')).length, 1);
});

test('manifest_hash_matches exact export bytes and odysseus_backup_written for empty collections', async (t) => {
  const f = await fixture(t, (req, res) => req.method === 'GET'
    ? json(res, [
      { id: 'c', name: 'cortex_docs' },
      { id: 'm', name: 'odysseus_memories' },
      { id: 'r', name: 'odysseus_rag' },
      { id: 't', name: 'odysseus_tool_index' },
    ])
    : json(res, { ids: [], documents: [], metadatas: [], embeddings: [] }));
  assert.equal((await run(f.url, f.dir)).code, 0);
  const bytes = await readFile(path.join(f.dir, 'cortex_docs.export.json'));
  const manifest = JSON.parse(await readFile(path.join(f.dir, 'manifest.json'), 'utf8'));
  assert.equal(manifest.sha256, createHash('sha256').update(bytes).digest('hex'));
  assert.deepEqual(manifest, {
    count: 0, dimension: 0, embedder: 'mistral', sha256: manifest.sha256,
  });
  const backup = JSON.parse(await readFile(path.join(f.dir, 'odysseus-backup.json'), 'utf8'));
  assert.deepEqual(backup.map((collection) => collection.name), [
    'odysseus_memories', 'odysseus_rag', 'odysseus_tool_index',
  ]);
  assert.ok(backup.every((collection) => collection.records.length === 0));
});

test('rejects non-loopback URLs and does not clobber existing output', async (t) => {
  const f = await fixture(t, (req, res) => json(res, []));
  const invalid = await run('http://example.com', f.dir);
  assert.notEqual(invalid.code, 0);
  const clobber = await run(f.url, f.dir);
  assert.notEqual(clobber.code, 0);
});

test('compare reports ordered-ID differences without printing IDs or text', async (t) => {
  const dir = await mkdtemp(path.join(tmpdir(), 'nexus-vector-compare-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  await writeFile(path.join(dir, 'cortex_docs.export.json'), JSON.stringify({
    collection: 'cortex_docs',
    dimension: 2,
    records: [{ id: 'synthetic-record', document: 'synthetic text', metadata: { userId: 'synthetic-user' }, embedding: [0, 1] }],
  }));
  const chroma = await listen(t, async (req, res) => {
    if (req.method === 'GET') return json(res, [{ id: 'synthetic-collection', name: 'cortex_docs' }]);
    await requestBody(req);
    return json(res, { ids: [['chroma-id']] });
  });
  let sawKey = false;
  const core = await listen(t, async (req, res) => {
    sawKey = req.headers['x-nexus-service-key'] === 'synthetic-test-key';
    await requestBody(req);
    return json(res, { ids: ['core-id'] });
  });
  const result = await runCompare(chroma, core, dir);
  assert.equal(result.code, 1);
  assert.match(result.stdout, /^1 queries, 0 identical\n$/);
  assert.equal(sawKey, true);
  assert.doesNotMatch(`${result.stdout}${result.stderr}`, /synthetic-record|synthetic text|chroma-id|core-id/);
});
