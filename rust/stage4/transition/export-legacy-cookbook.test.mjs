import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, writeFile, readFile, rm, mkdir, truncate, readdir } from 'node:fs/promises';
import { existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { createHash } from 'node:crypto';

const here = path.dirname(fileURLToPath(import.meta.url));
const script = path.join(here, 'export-legacy-cookbook.ps1');
const ID_A = 'a'.repeat(64);
const IMAGE = 'sha256:' + 'b'.repeat(64);
const SENTINEL = 'SENTINEL_SECRET_123';
const PINNED_LENGTH = 428730208;
const PINNED_SHA = '7671c0c304e6ce5a7fc577bcb12aba01e2c155cc2efd29b2213c95b18edaf6ed';

function baseMounts() {
  return [
    { Type: 'volume', Name: '1cortexai_cookbook_data', Source: '/var/lib/docker/volumes/1cortexai_cookbook_data/_data', Destination: '/app/data', Driver: 'local', Mode: '', RW: true, Propagation: '' },
    { Type: 'volume', Name: '1cortexai_cookbook_models', Source: '/var/lib/docker/volumes/1cortexai_cookbook_models/_data', Destination: '/root/.cache/huggingface', Driver: 'local', Mode: '', RW: true, Propagation: '' },
  ];
}
function ollamaBind() {
  return { Type: 'bind', Source: '/host/dialog/dialog-cortex-data/ollama_data/models', Destination: '/ollama-models', Mode: 'rw', RW: true, Propagation: 'rprivate' };
}
function identity(overrides = {}) {
  const base = {
    Id: ID_A,
    Name: '/1cortexai-cookbook-1',
    Image: IMAGE,
    Config: { Labels: { 'com.docker.compose.project': '1cortexai' }, Env: ['NEXUS_SERVICE_KEY=' + SENTINEL] },
    State: { Running: true, Status: 'running' },
    Mounts: baseMounts(),
  };
  return Object.assign(base, overrides);
}
const FAKE_DOCKER_CMD = [
  '@echo off',
  'echo %*>>"%FAKE_LOG%"',
  'if "%1"=="inspect" goto inspect',
  'if "%1"=="exec" goto exec',
  'if "%1"=="stop" goto stop',
  'if "%1"=="start" goto start',
  'if "%1"=="cp" goto cp',
  'exit /b 3',
  ':inspect',
  'type "%FAKE_INSPECT%"',
  'exit /b 0',
  ':exec',
  'if defined FAKE_EXEC_EXIT goto execfail',
  'echo %FAKE_EXEC_OUT%',
  'if defined FAKE_EXEC_OUT2 echo %FAKE_EXEC_OUT2%',
  'exit /b 0',
  ':execfail',
  'echo FAKESTDERRSENTINEL 1>&2',
  'exit /b %FAKE_EXEC_EXIT%',
  ':stop',
  'if defined FAKE_STOP_EXIT exit /b %FAKE_STOP_EXIT%',
  'exit /b 0',
  ':start',
  'exit /b 0',
  ':cp',
  'set "dest=%~3"',
  'if "%dest:~-5%"==".json" goto cpjson',
  'if defined FAKE_BLOB_FILE copy /b "%FAKE_BLOB_FILE%" "%~3" >nul',
  'exit /b 0',
  ':cpjson',
  'echo {"jobs":[]}> "%~3"',
  'exit /b 0',
  '',
].join('\r\n');

async function makeFake(t, inspectObj) {
  const dir = await mkdtemp(path.join(tmpdir(), 'cookbook-fake-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const inspectFile = path.join(dir, 'inspect.json');
  await writeFile(inspectFile, JSON.stringify([inspectObj]));
  const docker = path.join(dir, 'docker.cmd');
  await writeFile(docker, FAKE_DOCKER_CMD);
  return {
    dir,
    docker,
    inspectFile,
    log: path.join(dir, 'calls.txt'),
    outDir: path.join(dir, 'export-out'),
  };
}
function runPwsh(fake, args = [], env = {}, scriptPath = script) {
  const fullEnv = { ...process.env, FAKE_LOG: fake.log, FAKE_INSPECT: fake.inspectFile };
  for (const k of Object.keys(env)) {
    if (env[k] === undefined) delete fullEnv[k]; else fullEnv[k] = env[k];
  }
  return spawnSync('pwsh', ['-NoProfile', '-File', scriptPath, '-ExpectedImageId', IMAGE, '-OutDir', fake.outDir, '-Docker', fake.docker, ...args],
    { encoding: 'utf8', env: fullEnv, timeout: 180000 });
}
async function readLog(fake) {
  if (!existsSync(fake.log)) return '';
  return readFile(fake.log, 'utf8');
}
function subcommands(logText) {
  return logText.split(/\r?\n/).map(s => s.trim()).filter(Boolean).map(s => s.split(/\s+/)[0]);
}
function assertClean(result) {
  const combined = String(result.stdout || '') + String(result.stderr || '');
  assert.ok(!combined.includes(SENTINEL), 'output leaked inspect sentinel');
  assert.ok(!combined.includes('FAKESTDERRSENTINEL'), 'output leaked docker stderr');
}

test('refuses when the image id differs', async t => {
  const fake = await makeFake(t, identity({ Image: 'sha256:' + 'c'.repeat(64) }));
  const r = runPwsh(fake);
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /container identity did not match/);
  assert.deepEqual(subcommands(await readLog(fake)), ['inspect']);
  assertClean(r);
});
test('refuses a non-hex or wrongly typed container id', async t => {
  for (const bad of ['sha256:container-id', 12345, 'A'.repeat(64), 'abc']) {
    const fake = await makeFake(t, identity({ Id: bad }));
    const r = runPwsh(fake);
    assert.notEqual(r.status, 0, 'id: ' + bad);
    assert.match(r.stderr, /container identity did not match/);
    assertClean(r);
  }
});
test('refuses when the container name differs', async t => {
  const fake = await makeFake(t, identity({ Name: '/somebody-else-1' }));
  const r = runPwsh(fake);
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /container identity did not match/);
});
test('refuses when the compose project label differs', async t => {
  const fake = await makeFake(t, identity({ Config: { Labels: { 'com.docker.compose.project': 'otherproj' } } }));
  const r = runPwsh(fake);
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /container identity did not match/);
});
test('refuses when State.Running is not a boolean', async t => {
  for (const bad of ['true', 1, null]) {
    const fake = await makeFake(t, identity({ State: { Running: bad } }));
    const r = runPwsh(fake);
    assert.notEqual(r.status, 0, 'Running: ' + bad);
    assert.match(r.stderr, /container identity did not match/);
    assertClean(r);
  }
});
test('refuses a changed volume mount', async t => {
  const mounts = baseMounts();
  mounts[1] = { ...mounts[1], Name: 'other_models' };
  const fake = await makeFake(t, identity({ Mounts: mounts }));
  const r = runPwsh(fake);
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /volume identity did not match/);
  assert.deepEqual(subcommands(await readLog(fake)), ['inspect']);
});
test('refuses an unknown extra mount', async t => {
  const mounts = [...baseMounts(), { Type: 'bind', Source: '/host/x', Destination: '/x' }];
  const fake = await makeFake(t, identity({ Mounts: mounts }));
  const r = runPwsh(fake);
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /volume identity did not match/);
});
test('refuses a duplicated data mount', async t => {
  const mounts = [baseMounts()[0], baseMounts()[0], baseMounts()[1]];
  const fake = await makeFake(t, identity({ Mounts: mounts }));
  const r = runPwsh(fake);
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /volume identity did not match/);
});
test('refuses a bind mount at the data destination', async t => {
  const mounts = baseMounts();
  mounts[0] = { Type: 'bind', Source: '/host/data', Destination: '/app/data' };
  const fake = await makeFake(t, identity({ Mounts: mounts }));
  const r = runPwsh(fake);
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /volume identity did not match/);
});
test('accepts the ollama-models bind mount', async t => {
  const fake = await makeFake(t, identity({ Mounts: [...baseMounts(), ollamaBind()] }));
  const r = runPwsh(fake, ['-RestartOnly']);
  assert.equal(r.status, 0, r.stderr);
  assert.deepEqual(subcommands(await readLog(fake)), ['inspect', 'start']);
  assertClean(r);
});
test('refuses the ollama-models bind without a source', async t => {
  const bind = ollamaBind();
  delete bind.Source;
  const fake = await makeFake(t, identity({ Mounts: [...baseMounts(), bind] }));
  const r = runPwsh(fake, ['-RestartOnly']);
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /volume identity did not match/);
});

test('permitted export sequence operates only on the inspected id', async t => {
  const fake = await makeFake(t, identity({ Mounts: [...baseMounts(), ollamaBind()] }));
  const blob = path.join(fake.dir, 'blob-template.bin');
  await writeFile(blob, '');
  await truncate(blob, PINNED_LENGTH);
  const r = runPwsh(fake, [], { FAKE_EXEC_OUT: '0', FAKE_BLOB_FILE: blob });
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /pinned cache blob verification failed/);
  const log = await readLog(fake);
  const subs = subcommands(log);
  assert.deepEqual(subs, ['inspect', 'exec', 'stop', 'cp', 'cp', 'cp', 'cp']);
  for (const allowed of ['inspect', 'exec', 'stop', 'start', 'cp']) {
    assert.ok(subs.includes(allowed) || allowed === 'start');
  }
  assert.ok(!log.includes('1cortexai-cookbook-1 stop') && !log.includes('exec 1cortexai-cookbook-1'), 'must not operate on the name');
  assert.ok(log.includes('exec ' + ID_A), 'exec uses inspected id');
  assert.ok(log.includes('stop ' + ID_A), 'stop uses inspected id');
  assert.ok(log.includes(ID_A + ':/app/data/serve_registry.json'), 'cp json source uses id');
  assert.ok(log.includes(ID_A + ':/root/.cache/huggingface/hub/blobs/ce/ceb66461488e24efd61e2e7975aa71743457ac6a7b27a100694cbf90550dbe1f'), 'cp blob source uses id and pinned path');
  assertClean(r);
});
test('successful export copies approved files and verifies the pinned blob', async t => {
  const fake = await makeFake(t, identity({ Mounts: [...baseMounts(), ollamaBind()] }));
  const blobBytes = Buffer.from('synthetic-qwen-blob-proof-for-success-test\n');
  const blob = path.join(fake.dir, 'blob-template.bin');
  await writeFile(blob, blobBytes);
  const sha = createHash('sha256').update(blobBytes).digest('hex');
  const sourcePs1 = await readFile(script, 'utf8');
  const lenLiteral = `$pinnedLength = ${PINNED_LENGTH}`;
  const shaLiteral = `$pinnedSha = '${PINNED_SHA}'`;
  assert.equal(sourcePs1.split(lenLiteral).length - 1, 1, 'pinned length literal occurs exactly once');
  assert.equal(sourcePs1.split(shaLiteral).length - 1, 1, 'pinned sha literal occurs exactly once');
  const substituted = sourcePs1
    .replace(lenLiteral, `$pinnedLength = ${blobBytes.length}`)
    .replace(shaLiteral, `$pinnedSha = '${sha}'`);
  assert.ok(!substituted.includes(String(PINNED_LENGTH)), 'original pinned length absent from substituted copy');
  assert.ok(!substituted.includes(PINNED_SHA), 'original pinned sha absent from substituted copy');
  const copyPath = path.join(fake.dir, 'export-legacy-cookbook.ps1');
  await writeFile(copyPath, substituted, 'utf8');
  const r = runPwsh(fake, [], { FAKE_EXEC_OUT: '0', FAKE_BLOB_FILE: blob }, copyPath);
  assert.equal(r.status, 0, 'export failed: ' + r.stderr);
  assert.equal(r.stderr, '', 'error stream must be clean on success');
  assert.deepEqual(subcommands(await readLog(fake)), ['inspect', 'exec', 'stop', 'cp', 'cp', 'cp', 'cp']);
  assert.deepEqual((await readdir(fake.outDir)).sort(), ['active_model.json', 'blobs', 'download_jobs.json', 'serve_registry.json']);
  assert.deepEqual(await readdir(path.join(fake.outDir, 'blobs')), ['qwen.gguf']);
  const copiedBlob = await readFile(path.join(fake.outDir, 'blobs', 'qwen.gguf'));
  assert.ok(copiedBlob.equals(blobBytes), 'copied blob bytes match fixture');
  for (const n of ['serve_registry.json', 'active_model.json', 'download_jobs.json']) {
    const txt = await readFile(path.join(fake.outDir, n), 'utf8');
    assert.equal(txt.trim(), '{"jobs":[]}');
    assert.ok(r.stdout.includes(n + ' copied: ' + Buffer.byteLength(txt) + ' bytes'), 'stdout reports size for ' + n);
  }
  assert.ok(r.stdout.includes('qwen.gguf verified: ' + blobBytes.length + ' bytes'), 'stdout reports verified blob size');
  assertClean(r);
});
test('a blob with the wrong length is refused after copying', async t => {
  const fake = await makeFake(t, identity());
  const blob = path.join(fake.dir, 'short-blob.bin');
  await writeFile(blob, 'short');
  const r = runPwsh(fake, [], { FAKE_EXEC_OUT: '0', FAKE_BLOB_FILE: blob });
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /pinned cache blob verification failed/);
  assert.deepEqual(subcommands(await readLog(fake)), ['inspect', 'exec', 'stop', 'cp', 'cp', 'cp', 'cp']);
  assertClean(r);
});
test('malformed inspect output is refused without leaking it', async t => {
  const fake = await makeFake(t, identity());
  await writeFile(fake.inspectFile, 'not-json-' + SENTINEL);
  const r = runPwsh(fake);
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /container identity could not be verified/);
  assertClean(r);
  assert.deepEqual(subcommands(await readLog(fake)), ['inspect']);
});
test('production pins are fixed in the script with no override', async () => {
  const source = await readFile(script, 'utf8');
  assert.ok(source.includes(String(PINNED_LENGTH)), 'pinned length present');
  assert.ok(source.includes(PINNED_SHA), 'pinned sha present');
  assert.doesNotMatch(source, /FAKE_BLOB|PinnedSha256\s*=\s*\$|PinnedLength\s*=\s*\$|Override/i);
});
test('source only permits safe docker subcommands and never prints environment values', async () => {
  const source = await readFile(script, 'utf8');
  assert.doesNotMatch(source, /docker(?:\.exe)?\s+(?:rm|rmi|prune|volume|system|compose)|Remove-Item|-Recurse/i);
  assert.doesNotMatch(source, /Write-Output\s+.*NEXUS_SERVICE_KEY/);
  assert.doesNotMatch(source, /Write-Host\s+.*NEXUS_SERVICE_KEY/);
});
const SHIM_REQUEST = [
  'import os',
  'class HTTPRedirectHandler:',
  '    def redirect_request(self, *a):',
  '        return None',
  'class ProxyHandler:',
  '    def __init__(self, *a, **k):',
  '        pass',
  'class Request:',
  '    def __init__(self, url, headers=None, method=None):',
  '        self.url = url',
  '        self.headers = headers or {}',
  '        self.method = method',
  "        log = os.environ.get('PROBE_REQLOG')",
  '        if log:',
  "            with open(log, 'a') as f:",
  "                f.write(url + '\\n' + repr(self.headers) + '\\n' + str(method) + '\\n')",
  'class _Resp:',
  '    status = 200',
  '    def read(self):',
  "        return os.environ.get('PROBE_PAYLOAD', '').encode('utf-8')",
  '    def close(self):',
  '        pass',
  'class _Opener:',
  '    def open(self, req, timeout=None):',
  '        r = _Resp()',
  "        r.status = int(os.environ.get('PROBE_STATUS', '200'))",
  '        return r',
  'def build_opener(*a):',
  '    return _Opener()',
  '',
].join('\n');
async function extractActivityCode() {
  const source = await readFile(script, 'utf8');
  const m = source.match(/\$activityCode = "([^"]*)"/);
  assert.ok(m, 'activity code found in script');
  return m[1];
}
async function runProbe(t, env) {
  const dir = await mkdtemp(path.join(tmpdir(), 'cookbook-probe-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const shimPkg = path.join(dir, 'urllib');
  await mkdir(shimPkg, { recursive: true });
  await writeFile(path.join(shimPkg, '__init__.py'), '');
  await writeFile(path.join(shimPkg, 'request.py'), SHIM_REQUEST);
  const reqlog = path.join(dir, 'reqlog.txt');
  const code = await extractActivityCode();
  const fullEnv = { ...process.env, PYTHONPATH: dir, PROBE_REQLOG: reqlog, PYTHONDONTWRITEBYTECODE: '1' };
  delete fullEnv.NEXUS_SERVICE_KEY;
  Object.assign(fullEnv, env);
  const r = spawnSync(process.env.PYTHON || 'python', ['-B', '-c', code], { encoding: 'utf8', env: fullEnv });
  const logged = existsSync(reqlog) ? await readFile(reqlog, 'utf8') : '';
  return { r, logged };
}
test('activity probe counts only non-terminal jobs and sends the key as a header', async t => {
  const { r, logged } = await runProbe(t, {
    NEXUS_SERVICE_KEY: 'probe-key-1',
    PROBE_PAYLOAD: JSON.stringify({ jobs: [{ status: 'done' }, { status: 'error' }, { status: 'cancelled' }] }),
  });
  assert.equal(r.status, 0, r.stderr);
  assert.equal(r.stdout.trim(), '0');
  assert.ok(!r.stdout.includes('probe-key-1'), 'key never printed');
  assert.match(logged, /http:\/\/127\.0\.0\.1:8004\/downloads/);
  assert.match(logged, /x-nexus-service-key/);
  assert.ok(logged.includes('probe-key-1'), 'key sent in header inside container');
});
test('activity probe counts queued and downloading jobs', async t => {
  const { r } = await runProbe(t, {
    NEXUS_SERVICE_KEY: 'probe-key-2',
    PROBE_PAYLOAD: JSON.stringify({ jobs: [{ status: 'queued' }, { status: 'downloading' }, { status: 'cancelling' }, { status: 'done' }] }),
  });
  assert.equal(r.status, 0, r.stderr);
  assert.equal(r.stdout.trim(), '3');
});
test('activity probe refuses malformed payloads and missing key', async t => {
  const cases = [
    { NEXUS_SERVICE_KEY: 'k', PROBE_PAYLOAD: 'not json' },
    { NEXUS_SERVICE_KEY: 'k', PROBE_PAYLOAD: JSON.stringify({ result: [] }) },
    { NEXUS_SERVICE_KEY: 'k', PROBE_PAYLOAD: JSON.stringify([{ status: 'done' }]) },
    { NEXUS_SERVICE_KEY: 'k', PROBE_PAYLOAD: JSON.stringify({ jobs: [{ status: 'mystery' }] }) },
    { NEXUS_SERVICE_KEY: 'k', PROBE_PAYLOAD: JSON.stringify({ jobs: [{}] }) },
    { NEXUS_SERVICE_KEY: 'k', PROBE_PAYLOAD: JSON.stringify({ jobs: {} }) },
    { NEXUS_SERVICE_KEY: 'k', PROBE_PAYLOAD: JSON.stringify({ jobs: [] }), PROBE_STATUS: '500' },
    { PROBE_PAYLOAD: JSON.stringify({ jobs: [] }) },
  ];
  for (const env of cases) {
    const { r } = await runProbe(t, env);
    assert.notEqual(r.status, 0, JSON.stringify(env));
  }
});