#!/usr/bin/env node
import { readFile } from 'node:fs/promises';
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
    || result.ids[0].some((id) => typeof id !== 'string')) throw new Error('invalid Chroma query');
  return result.ids[0];
}

function idsFromCore(result) {
  if (!Array.isArray(result?.ids) || result.ids.some((id) => typeof id !== 'string')) {
    throw new Error('invalid core query');
  }
  return result.ids;
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const chroma = loopback(args['--chroma']);
  const core = loopback(args['--core']);
  const key = process.env.NEXUS_SERVICE_KEY;
  if (!key) throw new Error('service key unavailable');
  const exported = JSON.parse(await readFile(path.join(path.resolve(args['--export']), 'cortex_docs.export.json'), 'utf8'));
  if (exported?.collection !== 'cortex_docs' || !Array.isArray(exported.records)) {
    throw new Error('invalid export');
  }
  const id = await collectionId(chroma);
  let identical = 0;
  for (const record of exported.records) {
    if (!record || typeof record.id !== 'string' || typeof record.metadata?.userId !== 'string'
      || !Array.isArray(record.embedding) || record.embedding.length !== exported.dimension
      || record.embedding.some((value) => typeof value !== 'number' || !Number.isFinite(value))) {
      throw new Error('invalid export record');
    }
    const chromaResult = await post(
      `${chroma}/api/v2/tenants/default_tenant/databases/default_database/collections/${encodeURIComponent(id)}/query`,
      { query_embeddings: [record.embedding], n_results: 3, where: { userId: record.metadata.userId } },
    );
    const coreResult = await post(
      `${core}/vectors/cortex_docs/query`,
      { embedding: record.embedding, userId: record.metadata.userId, k: 3, idsOnly: true },
      { 'x-nexus-service-key': key },
    );
    const left = idsFromChroma(chromaResult);
    const right = idsFromCore(coreResult);
    if (left.length === right.length && left.every((id, index) => id === right[index])) identical += 1;
  }
  process.stdout.write(`${exported.records.length} queries, ${identical} identical\n`);
  if (identical !== exported.records.length) process.exitCode = 1;
}

async function collectionId(base) {
  const response = await fetch(
    `${base}/api/v2/tenants/default_tenant/databases/default_database/collections`,
    { redirect: 'error', signal: AbortSignal.timeout(15_000) },
  );
  if (!response.ok) throw new Error('Chroma query failed');
  const collections = await response.json();
  if (!Array.isArray(collections)) throw new Error('invalid collection list');
  const matches = collections.filter((entry) => entry?.name === 'cortex_docs');
  if (matches.length !== 1 || typeof matches[0].id !== 'string') throw new Error('collection lookup failed');
  return matches[0].id;
}

main().catch(() => {
  process.stderr.write('Vector comparison failed safely\n');
  process.exitCode = 2;
});
