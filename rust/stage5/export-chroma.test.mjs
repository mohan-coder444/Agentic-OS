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

function runCompare(chroma, core, out, extraArgs = []) {
  return new Promise((resolve) => {
    const child = spawn(process.execPath, [
      compareScript, '--chroma', chroma, '--core', core, '--export', out, ...extraArgs,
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
    if (req.method === 'GET' && req.url.includes('/collections?')) {
      return json(res, [
        { id: 'cortex-id', name: 'cortex_docs' },
        { id: 'mem-id', name: 'odysseus_memories' },
        { id: 'rag-id', name: 'odysseus_rag' },
        { id: 'tool-id', name: 'odysseus_tool_index' },
      ]);
    }
    if (req.method === 'GET' && req.url.includes('/count')) {
      return json(res, req.url.includes('/cortex-id/') ? 100 : 0);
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
      return json(res, { ids: [], documents: [], metadatas: [], embeddings: [], uris: [] });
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

test('export_is_read_only: only GET collection/count and POST get requests are sent', async (t) => {
  const f = await fixture(t, (req, res) => {
    if (req.method === 'GET' && req.url.includes('/collections?')) {
      return json(res, [
        { id: 'c', name: 'cortex_docs' },
        { id: 'm', name: 'odysseus_memories' },
        { id: 'r', name: 'odysseus_rag' },
        { id: 't', name: 'odysseus_tool_index' },
      ]);
    }
    if (req.method === 'GET' && req.url.includes('/count')) return json(res, req.url.includes('/c/count') ? 1 : 0);
    if (req.url.endsWith('/c/get')) {
      return json(res, {
        ids: ['cortex'], documents: ['cortex'], metadatas: [{ userId: 'owner' }], embeddings: [[0, 1]],
      });
    }
    return json(res, { ids: [], documents: [], metadatas: [], embeddings: [], uris: [] });
  });
  assert.equal((await run(f.url, f.dir)).code, 0);
  assert.ok(f.methods.every((entry) => entry.startsWith('GET ') || entry.startsWith('POST ')));
  assert.equal(f.methods.filter((entry) => entry.startsWith('POST ')).length, 4);
  assert.equal(f.methods.filter((entry) => entry.startsWith('GET ')).length, 9);
});

test('manifest hashes exact export bytes and backup preserves collection metadata and null page fields', async (t) => {
  const f = await fixture(t, (req, res, body) => req.method === 'GET' && req.url.includes('/collections?')
    ? json(res, [
      { id: 'c', name: 'cortex_docs', dimension: 2 },
      { id: 'm', name: 'odysseus_memories', metadata: { purpose: 'backup' }, dimension: 2 },
      { id: 'r', name: 'odysseus_rag' },
      { id: 't', name: 'odysseus_tool_index' },
    ])
    : req.method === 'GET' ? json(res, req.url.includes('/m/count') || req.url.includes('/c/count') ? 1 : 0)
      : req.url.endsWith('/c/get')
        ? json(res, { ids: ['cortex-id'], documents: ['cortex'], metadatas: [{ userId: 'synthetic-owner' }], embeddings: [[0, 1]] })
      : req.url.endsWith('/m/get')
        ? json(res, { ids: ['memory-id'], documents: [null], metadatas: [null], embeddings: [[0, 1]], uris: null, data: null })
        : json(res, { ids: [], documents: [], metadatas: [], embeddings: [], uris: [] }));
  assert.equal((await run(f.url, f.dir)).code, 0);
  const bytes = await readFile(path.join(f.dir, 'cortex_docs.export.json'));
  const manifest = JSON.parse(await readFile(path.join(f.dir, 'manifest.json'), 'utf8'));
  assert.equal(manifest.sha256, createHash('sha256').update(bytes).digest('hex'));
  assert.deepEqual(manifest, {
    count: 1, dimension: 2, embedder: 'mistral', sha256: manifest.sha256,
  });
  const backup = JSON.parse(await readFile(path.join(f.dir, 'odysseus-backup.json'), 'utf8'));
  assert.deepEqual(backup.map((collection) => collection.collection.name), [
    'odysseus_memories', 'odysseus_rag', 'odysseus_tool_index',
  ]);
  assert.deepEqual(backup[0].collection, {
    id: 'm', name: 'odysseus_memories', metadata: { purpose: 'backup' }, dimension: 2,
  });
  assert.equal(backup[0].observedDimension, 2);
  assert.equal(backup[0].pages[0].data, null);
  assert.equal(backup[0].pages[0].uris, null);
  assert.equal(backup[0].pages[0].documents[0], null);
  assert.equal(backup[0].pages[0].metadatas[0], null);
  assert.deepEqual(backup[1].pages[0].ids, []);
});

test('rejects non-loopback URLs and does not clobber existing output', async (t) => {
  const f = await fixture(t, (req, res) => json(res, []));
  const invalid = await run('http://example.com', f.dir);
  assert.notEqual(invalid.code, 0);
  const clobber = await run(f.url, f.dir);
  assert.notEqual(clobber.code, 0);
});

test('count changes during export fail before publishing files', async (t) => {
  const counts = new Map();
  const f = await fixture(t, (req, res) => {
    if (req.method === 'GET' && req.url.includes('/collections?')) {
      return json(res, [
        { id: 'c', name: 'cortex_docs', dimension: 2 },
        { id: 'm', name: 'odysseus_memories' },
        { id: 'r', name: 'odysseus_rag' },
        { id: 't', name: 'odysseus_tool_index' },
      ]);
    }
    if (req.method === 'GET' && req.url.includes('/count')) {
      const id = req.url.split('/collections/')[1].split('/count')[0];
      const call = (counts.get(id) ?? 0) + 1;
      counts.set(id, call);
      return json(res, id === 'c' && call > 1 ? 1 : 0);
    }
    return json(res, { ids: [], documents: [], metadatas: [], embeddings: [], uris: [] });
  });
  const result = await run(f.url, f.dir);
  assert.notEqual(result.code, 0);
  assert.equal(f.methods.filter((entry) => entry.startsWith('POST ')).length, 0);
  assert.deepEqual(await readFileNames(f.dir), []);
});

test('paginates collection lookup and rejects an invalid embedding dimension', async (t) => {
  const offsets = [];
  const f = await fixture(t, (req, res) => {
    if (req.method === 'GET' && req.url.includes('/collections?')) {
      const offset = new URL(req.url, 'http://127.0.0.1').searchParams.get('offset');
      offsets.push(offset);
      return json(res, offset === '0'
        ? Array.from({ length: 100 }, (_, index) => ({ id: `unused-${index}`, name: `unused-${index}` }))
        : [
          { id: 'c', name: 'cortex_docs', dimension: 3 },
          { id: 'm', name: 'odysseus_memories' },
          { id: 'r', name: 'odysseus_rag' },
          { id: 't', name: 'odysseus_tool_index' },
        ]);
    }
    if (req.method === 'GET') return json(res, req.url.includes('/c/count') ? 1 : 0);
    return json(res, {
      ids: ['synthetic-id'], documents: ['synthetic'], metadatas: [{ userId: 'synthetic-owner' }],
      embeddings: [[0, 1]],
    });
  });
  const result = await run(f.url, f.dir);
  assert.notEqual(result.code, 0);
  assert.deepEqual(offsets, ['0', '100']);
  assert.deepEqual(await readFileNames(f.dir), []);
});

test('empty Cortex fails before publishing while empty Odysseus collections remain allowed', async (t) => {
  const f = await fixture(t, (req, res) => {
    if (req.method === 'GET' && req.url.includes('/collections?')) {
      return json(res, [
        { id: 'c', name: 'cortex_docs', dimension: 768 },
        { id: 'm', name: 'odysseus_memories' },
        { id: 'r', name: 'odysseus_rag' },
        { id: 't', name: 'odysseus_tool_index' },
      ]);
    }
    if (req.method === 'GET') return json(res, 0);
    return json(res, { ids: [], documents: [], metadatas: [], embeddings: [], uris: null, data: null });
  });
  const result = await run(f.url, f.dir);
  assert.notEqual(result.code, 0);
  assert.equal(f.methods.filter((entry) => entry.startsWith('POST ')).length, 0);
  assert.deepEqual(await readFileNames(f.dir), []);
});

test('mixed embedding dimensions on the first Nexus page fail before publishing', async (t) => {
  const f = await fixture(t, (req, res) => {
    if (req.method === 'GET' && req.url.includes('/collections?')) {
      return json(res, [
        { id: 'c', name: 'cortex_docs' },
        { id: 'm', name: 'odysseus_memories' },
        { id: 'r', name: 'odysseus_rag' },
        { id: 't', name: 'odysseus_tool_index' },
      ]);
    }
    if (req.method === 'GET') return json(res, req.url.includes('/c/count') ? 2 : 0);
    if (req.url.endsWith('/c/get')) {
      return json(res, {
        ids: ['one', 'two'], documents: ['one', 'two'],
        metadatas: [{ userId: 'owner' }, { userId: 'owner' }], embeddings: [[0, 1], [0, 1, 2]],
      });
    }
    return json(res, { ids: [], documents: [], metadatas: [], embeddings: [], uris: null, data: null });
  });
  const result = await run(f.url, f.dir);
  assert.notEqual(result.code, 0);
  assert.equal(f.methods.filter((entry) => entry.startsWith('POST ')).length, 1);
  assert.match(f.methods.find((entry) => entry.startsWith('POST ')), /\/c\/get$/);
  assert.deepEqual(await readFileNames(f.dir), []);
});

test('compare reports ordered-ID differences without printing IDs or text', async (t) => {
  const dir = await mkdtemp(path.join(tmpdir(), 'nexus-vector-compare-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const exportBytes = Buffer.from(JSON.stringify({
    collection: 'cortex_docs',
    embedder: 'mistral',
    dimension: 2,
    records: ['a', 'b', 'c'].map((id) => ({
      id, document: 'synthetic text', metadata: { userId: 'synthetic-user' }, embedding: [0, 1],
    })),
  }));
  await writeFile(path.join(dir, 'cortex_docs.export.json'), exportBytes);
  await writeFile(path.join(dir, 'manifest.json'), JSON.stringify({
    count: 3, dimension: 2, embedder: 'mistral',
    sha256: createHash('sha256').update(exportBytes).digest('hex'),
  }));
  let chromaK = 0;
  const chroma = await listen(t, async (req, res) => {
    if (req.method === 'GET') return json(res, [{ id: 'synthetic-collection', name: 'cortex_docs' }]);
    const body = await requestBody(req);
    chromaK = body.n_results;
    return json(res, { ids: [['a', 'b', 'c']] });
  });
  let sawKey = false;
  const core = await listen(t, async (req, res) => {
    sawKey = req.headers['x-nexus-service-key'] === 'synthetic-test-key';
    const body = await requestBody(req);
    assert.equal(body.idsOnly, true);
    assert.equal(body.k, 3);
    return json(res, { ids: ['b', 'a', 'c'] });
  });
  const result = await runCompare(chroma, core, dir);
  assert.equal(result.code, 1);
  assert.match(result.stdout, /^3 queries, 0 identical\n$/);
  assert.equal(chromaK, 3);
  assert.equal(sawKey, true);
  assert.doesNotMatch(`${result.stdout}${result.stderr}`, /synthetic text|synthetic-collection/);
});

test('compare rejects a bad manifest hash and an empty Cortex export', async (t) => {
  const dir = await mkdtemp(path.join(tmpdir(), 'nexus-vector-compare-invalid-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  let requests = 0;
  const service = await listen(t, (_req, res) => {
    requests += 1;
    return json(res, []);
  });
  const cases = [
    { records: [{ id: 'one', document: 'text', metadata: { userId: 'owner' }, embedding: [0, 1] }], hash: '0'.repeat(64) },
    { records: [], hash: null },
  ];
  for (const item of cases) {
    const bytes = Buffer.from(JSON.stringify({
      collection: 'cortex_docs', embedder: 'mistral', dimension: 2, records: item.records,
    }));
    await writeFile(path.join(dir, 'cortex_docs.export.json'), bytes);
    await writeFile(path.join(dir, 'manifest.json'), JSON.stringify({
      count: item.records.length, dimension: 2, embedder: 'mistral',
      sha256: item.hash ?? createHash('sha256').update(bytes).digest('hex'),
    }));
    const result = await runCompare(service, service, dir);
    assert.equal(result.code, 2);
    assert.match(result.stderr, /Vector comparison failed safely/);
  }
  assert.equal(requests, 0);
});

test('equivalence mode compares ordered documents and accepts only near-equal f32 distances', async (t) => {
  const dir = await mkdtemp(path.join(tmpdir(), 'nexus-vector-equivalent-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const records = [
    { id: 'a', document: 'alpha', metadata: { userId: 'synthetic-user' }, embedding: [0, 0] },
    { id: 'b', document: 'shared', metadata: { userId: 'synthetic-user' }, embedding: [0.001, 0] },
    { id: 'c', document: 'shared', metadata: { userId: 'synthetic-user' }, embedding: [0.0009, 0] },
  ];
  const bytes = Buffer.from(JSON.stringify({
    collection: 'cortex_docs', embedder: 'mistral', dimension: 2, records,
  }));
  await writeFile(path.join(dir, 'cortex_docs.export.json'), bytes);
  await writeFile(path.join(dir, 'manifest.json'), JSON.stringify({
    count: records.length, dimension: 2, embedder: 'mistral',
    sha256: createHash('sha256').update(bytes).digest('hex'),
  }));
  const coreCalls = [];
  let chromaAskedForDocuments = false;
  const chroma = await listen(t, async (req, res) => {
    if (req.method === 'GET') return json(res, [{ id: 'synthetic-collection', name: 'cortex_docs' }]);
    const body = await requestBody(req);
    chromaAskedForDocuments = !body.include || body.include.includes('documents');
    return json(res, { ids: [['a', 'c', 'b']], documents: [['alpha', 'shared', 'shared']] });
  });
  const core = await listen(t, async (req, res) => {
    const body = await requestBody(req);
    coreCalls.push(body);
    return body.idsOnly
      ? json(res, { ids: ['a', 'b', 'c'] })
      : json(res, { documents: ['alpha', 'shared', 'shared'] });
  });
  const result = await runCompare(chroma, core, dir, ['--verify-equivalence']);
  assert.equal(result.code, 0, `${result.stdout}${result.stderr}`);
  assert.match(result.stdout, /^3 queries, 0 strict matches, 3 equivalent, 0 failures\n$/);
  assert.equal(chromaAskedForDocuments, true);
  assert.equal(coreCalls.length, 6);
  assert.equal(coreCalls.filter((body) => body.idsOnly === undefined).length, 3);
  assert.doesNotMatch(`${result.stdout}${result.stderr}`, /alpha|shared|synthetic/);
});

test('equivalence mode counts exact ordered IDs as strict matches', async (t) => {
  const dir = await mkdtemp(path.join(tmpdir(), 'nexus-vector-equivalence-strict-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const records = [{
    id: 'a', document: 'synthetic document', metadata: { userId: 'owner' }, embedding: [0, 1],
  }];
  const bytes = Buffer.from(JSON.stringify({
    collection: 'cortex_docs', embedder: 'mistral', dimension: 2, records,
  }));
  await writeFile(path.join(dir, 'cortex_docs.export.json'), bytes);
  await writeFile(path.join(dir, 'manifest.json'), JSON.stringify({
    count: 1, dimension: 2, embedder: 'mistral',
    sha256: createHash('sha256').update(bytes).digest('hex'),
  }));
  const chroma = await listen(t, async (req, res) => req.method === 'GET'
    ? json(res, [{ id: 'synthetic-collection', name: 'cortex_docs' }])
    : json(res, { ids: [['a']], documents: [['synthetic document']] }));
  const core = await listen(t, async (req, res) => {
    const body = await requestBody(req);
    return body.idsOnly ? json(res, { ids: ['a'] })
      : json(res, { documents: ['synthetic document'] });
  });
  const result = await runCompare(chroma, core, dir, ['--verify-equivalence']);
  assert.equal(result.code, 0);
  assert.match(result.stdout, /^1 queries, 1 strict matches, 0 equivalent, 0 failures\n$/);
  assert.doesNotMatch(`${result.stdout}${result.stderr}`, /synthetic document|synthetic-collection/);
});

test('equivalence mode counts document mismatches and rejects out-of-owner IDs', async (t) => {
  const dir = await mkdtemp(path.join(tmpdir(), 'nexus-vector-equivalence-invalid-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const records = ['a', 'b', 'c'].map((id) => ({
    id, document: `doc-${id}`, metadata: { userId: 'synthetic-owner' }, embedding: [0, 0],
  }));
  const bytes = Buffer.from(JSON.stringify({
    collection: 'cortex_docs', embedder: 'mistral', dimension: 2, records,
  }));
  await writeFile(path.join(dir, 'cortex_docs.export.json'), bytes);
  await writeFile(path.join(dir, 'manifest.json'), JSON.stringify({
    count: records.length, dimension: 2, embedder: 'mistral',
    sha256: createHash('sha256').update(bytes).digest('hex'),
  }));
  let coreIds = ['a', 'b', 'c'];
  const chroma = await listen(t, async (req, res) => {
    if (req.method === 'GET') return json(res, [{ id: 'synthetic-collection', name: 'cortex_docs' }]);
    return json(res, { ids: [['a', 'b', 'c']], documents: [['doc-a', 'wrong text', 'doc-c']] });
  });
  const core = await listen(t, async (req, res) => {
    const body = await requestBody(req);
    return body.idsOnly ? json(res, { ids: coreIds })
      : json(res, { documents: ['doc-a', 'doc-b', 'doc-c'] });
  });
  const mismatch = await runCompare(chroma, core, dir, ['--verify-equivalence']);
  assert.equal(mismatch.code, 1);
  assert.match(mismatch.stdout, /^3 queries, 0 strict matches, 0 equivalent, 3 failures\n$/);
  assert.doesNotMatch(`${mismatch.stdout}${mismatch.stderr}`, /wrong text|doc-[abc]|synthetic/);

  coreIds = ['a', 'foreign-id', 'c'];
  const ownerMismatch = await runCompare(chroma, core, dir, ['--verify-equivalence']);
  assert.equal(ownerMismatch.code, 2);
  assert.match(ownerMismatch.stderr, /Vector comparison failed safely/);
  assert.doesNotMatch(`${ownerMismatch.stdout}${ownerMismatch.stderr}`, /foreign-id|doc-[abc]|synthetic/);
});

test('equivalence mode rejects a distance gap at or above the threshold', async (t) => {
  const dir = await mkdtemp(path.join(tmpdir(), 'nexus-vector-equivalence-threshold-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const records = [
    { id: 'a', document: 'alpha', metadata: { userId: 'owner' }, embedding: [0, 0] },
    { id: 'b', document: 'shared', metadata: { userId: 'owner' }, embedding: [0.01, 0] },
    { id: 'c', document: 'shared', metadata: { userId: 'owner' }, embedding: [0.02, 0] },
  ];
  const bytes = Buffer.from(JSON.stringify({
    collection: 'cortex_docs', embedder: 'mistral', dimension: 2, records,
  }));
  await writeFile(path.join(dir, 'cortex_docs.export.json'), bytes);
  await writeFile(path.join(dir, 'manifest.json'), JSON.stringify({
    count: records.length, dimension: 2, embedder: 'mistral',
    sha256: createHash('sha256').update(bytes).digest('hex'),
  }));
  const chroma = await listen(t, async (req, res) => {
    if (req.method === 'GET') return json(res, [{ id: 'synthetic-collection', name: 'cortex_docs' }]);
    return json(res, { ids: [['a', 'c', 'b']], documents: [['alpha', 'shared', 'shared']] });
  });
  const core = await listen(t, async (req, res) => {
    const body = await requestBody(req);
    return body.idsOnly ? json(res, { ids: ['a', 'b', 'c'] })
      : json(res, { documents: ['alpha', 'shared', 'shared'] });
  });
  const result = await runCompare(chroma, core, dir, ['--verify-equivalence']);
  assert.equal(result.code, 1);
  assert.match(result.stdout, /^3 queries, 0 strict matches, 0 equivalent, 3 failures\n$/);
});

async function writeSyntheticExport(t, records) {
  const dir = await mkdtemp(path.join(tmpdir(), 'nexus-vector-equivalence-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const bytes = Buffer.from(JSON.stringify({
    collection: 'cortex_docs', embedder: 'mistral', dimension: 2, records,
  }));
  await writeFile(path.join(dir, 'cortex_docs.export.json'), bytes);
  await writeFile(path.join(dir, 'manifest.json'), JSON.stringify({
    count: records.length, dimension: 2, embedder: 'mistral',
    sha256: createHash('sha256').update(bytes).digest('hex'),
  }));
  return dir;
}

test('equivalence mode fails when Rust and Chroma return different texts for different IDs', async (t) => {
  const dir = await writeSyntheticExport(t, [
    { id: 'a', document: 'alpha', metadata: { userId: 'owner' }, embedding: [0, 0] },
    { id: 'b', document: 'bravo', metadata: { userId: 'owner' }, embedding: [0.001, 0] },
    { id: 'c', document: 'charlie', metadata: { userId: 'owner' }, embedding: [0.0009, 0] },
  ]);
  const chroma = await listen(t, async (req, res) => req.method === 'GET'
    ? json(res, [{ id: 'synthetic-collection', name: 'cortex_docs' }])
    : json(res, { ids: [['a', 'c', 'b']], documents: [['alpha', 'charlie', 'bravo']] }));
  const core = await listen(t, async (req, res) => {
    const body = await requestBody(req);
    return body.idsOnly ? json(res, { ids: ['a', 'b', 'c'] })
      : json(res, { documents: ['alpha', 'bravo', 'charlie'] });
  });
  const result = await runCompare(chroma, core, dir, ['--verify-equivalence']);
  assert.equal(result.code, 1);
  assert.match(result.stdout, /^3 queries, 0 strict matches, 0 equivalent, 3 failures\n$/);
  assert.doesNotMatch(`${result.stdout}${result.stderr}`, /alpha|bravo|charlie/);
});

test('default strict mode still fails on a result that equivalence mode accepts', async (t) => {
  const dir = await writeSyntheticExport(t, [
    { id: 'a', document: 'alpha', metadata: { userId: 'owner' }, embedding: [0, 0] },
    { id: 'b', document: 'shared', metadata: { userId: 'owner' }, embedding: [0.001, 0] },
    { id: 'c', document: 'shared', metadata: { userId: 'owner' }, embedding: [0.0009, 0] },
  ]);
  const chroma = await listen(t, async (req, res) => req.method === 'GET'
    ? json(res, [{ id: 'synthetic-collection', name: 'cortex_docs' }])
    : json(res, { ids: [['a', 'c', 'b']], documents: [['alpha', 'shared', 'shared']] }));
  const core = await listen(t, async (req, res) => {
    const body = await requestBody(req);
    return body.idsOnly ? json(res, { ids: ['a', 'b', 'c'] })
      : json(res, { documents: ['alpha', 'shared', 'shared'] });
  });
  const strict = await runCompare(chroma, core, dir);
  assert.equal(strict.code, 1);
  assert.match(strict.stdout, /^3 queries, 0 identical\n$/);
  const equivalence = await runCompare(chroma, core, dir, ['--verify-equivalence']);
  assert.equal(equivalence.code, 0);
  assert.match(equivalence.stdout, /^3 queries, 0 strict matches, 3 equivalent, 0 failures\n$/);
});

async function readFileNames(directory) {
  const { readdir } = await import('node:fs/promises');
  return readdir(directory);
}
