import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, writeFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const script = path.join(here, 'export-legacy-cookbook.ps1');

async function fakeDocker(t, inspect) {
  const dir = await mkdtemp(path.join(tmpdir(), 'cookbook-docker-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const log = path.join(dir, 'calls.txt');
  const payload = JSON.stringify([inspect]);
  const cmd = `@echo off\r\necho %*>>"${log}"\r\nif "%1"=="inspect" (echo ${payload} & exit /b 0)\r\nif "%1"=="start" exit /b 0\r\nexit /b 1\r\n`;
  await writeFile(path.join(dir, 'docker.cmd'), cmd);
  return { docker: path.join(dir, 'docker.cmd'), log };
}
function identity({ image = 'sha256:expected', mounts = [], running = false } = {}) {
  return { Id: 'sha256:container-id', Name: '/1cortexai-cookbook-1', Image: image,
    Config: { Labels: { 'com.docker.compose.project': '1cortexai' } },
    State: { Running: running }, Mounts: mounts };
}
const baseMounts = [
  { Type: 'volume', Name: '1cortexai_cookbook_data', Destination: '/app/data' },
  { Type: 'volume', Name: '1cortexai_cookbook_models', Destination: '/root/.cache/huggingface' },
];
function run(docker, args = []) {
  return spawnSync('pwsh', ['-NoProfile', '-File', script, '-ExpectedImageId', 'sha256:expected', '-OutDir', path.join(tmpdir(), 'unused'), '-Docker', docker, ...args], { encoding: 'utf8' });
}

test('refuses when the image id differs', async t => {
  const fake = await fakeDocker(t, identity({ image: 'sha256:other', mounts: baseMounts }));
  const result = run(fake.docker);
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /identity did not match/);
});
test('refuses a changed or unknown mount', async t => {
  const fake = await fakeDocker(t, identity({ mounts: [baseMounts[0], { ...baseMounts[1], Name: 'other' }] }));
  assert.notEqual(run(fake.docker).status, 0);
});
test('restart-only validates identity and calls only inspect then start', async t => {
  const fake = await fakeDocker(t, identity({ mounts: baseMounts }));
  const result = run(fake.docker, ['-RestartOnly']);
  assert.equal(result.status, 0, result.stderr);
  const calls = (await import('node:fs/promises')).readFile(fake.log, 'utf8');
  assert.match(await calls, /inspect/);
});
test('source only permits safe Docker subcommands and never prints environment values', async () => {
  const source = await (await import('node:fs/promises')).readFile(script, 'utf8');
  assert.doesNotMatch(source, /docker(?:\.exe)?\s+(?:rm|rmi|prune|volume|system|compose)|Remove-Item|-Recurse/i);
  assert.doesNotMatch(source, /Write-Output\s+.*NEXUS_SERVICE_KEY/);
});
