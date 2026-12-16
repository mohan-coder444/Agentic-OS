// Pure-part tests for the in-app (Tauri) gateway proof helpers.
// No network, no app launch: fetch and the port check are injected.
import test from "node:test";
import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import net from "node:net";
import { join, resolve } from "node:path";
import {
  checkTauriGatewayPrerequisite,
  defaultPortFree,
  gatewayPrerequisiteMode,
  resolveProjectFolder,
  runGatewayPrerequisite,
  seedProfileSettings,
  waitForEmbeddedGateway,
} from "./tauri-proof-gateway.mjs";

async function withTempDir(fn) {
  const root = await mkdtemp(join(tmpdir(), "nexus-tauri-gateway-test-"));
  try {
    return await fn(root);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}

test("resolveProjectFolder prefers NEXUS_PROJECT_FOLDER, else the resolved test root", () => {
  const spaced = "D:\\My Projects\\Nexus AI";
  assert.equal(resolveProjectFolder({ NEXUS_PROJECT_FOLDER: spaced }, "C:\\somewhere\\else"), spaced);
  assert.equal(resolveProjectFolder({}, join("relative", "root")), resolve(join("relative", "root")));
  assert.equal(
    resolveProjectFolder({ NEXUS_PROJECT_FOLDER: "" }, join("relative", "root")),
    resolve(join("relative", "root")),
  );
});

test("seedProfileSettings writes exact JSON for a folder path containing spaces", async () => {
  await withTempDir(async (root) => {
    const profileDir = join(root, "profile with spaces");
    const folder = "D:\\My Projects\\Nexus AI";
    const result = await seedProfileSettings(profileDir, folder);
    assert.equal(result.written, true);
    const text = await readFile(join(profileDir, "settings.json"), "utf8");
    assert.equal(text, JSON.stringify({ projectFolder: folder }, null, 2));
    assert.deepEqual(JSON.parse(text), { projectFolder: folder });
  });
});

test("seedProfileSettings leaves an already-correct settings file untouched", async () => {
  await withTempDir(async (root) => {
    const profileDir = join(root, "profile");
    const folder = join(root, "project folder");
    const existing = JSON.stringify({ projectFolder: folder });
    await mkdir(profileDir, { recursive: true });
    await writeFile(join(profileDir, "settings.json"), existing, "utf8");
    const result = await seedProfileSettings(profileDir, folder);
    assert.equal(result.written, false);
    assert.equal(await readFile(join(profileDir, "settings.json"), "utf8"), existing);
  });
});

test("seedProfileSettings overwrites a wrong projectFolder", async () => {
  await withTempDir(async (root) => {
    const profileDir = join(root, "profile");
    await mkdir(profileDir, { recursive: true });
    await writeFile(
      join(profileDir, "settings.json"),
      JSON.stringify({ projectFolder: "C:\\old\\place" }),
      "utf8",
    );
    const folder = join(root, "project folder");
    const result = await seedProfileSettings(profileDir, folder);
    assert.equal(result.written, true);
    assert.deepEqual(JSON.parse(await readFile(join(profileDir, "settings.json"), "utf8")), {
      projectFolder: folder,
    });
  });
});

function fakeFetch(downByPort, calls) {
  return async (url) => {
    calls?.push(String(url));
    const port = Number(new URL(String(url)).port);
    const down = downByPort[port];
    if (down === "throw") throw new Error("connect refused");
    return { status: down ? 500 : 200 };
  };
}

test("Tauri probe passes when all four services answer /api and port 8005 is free", async () => {
  const calls = [];
  let checkedPort = null;
  const result = await checkTauriGatewayPrerequisite({
    fetchImpl: fakeFetch({}, calls),
    isPortFree: async (port) => {
      checkedPort = port;
      return true;
    },
  });
  assert.equal(result.ok, true);
  assert.equal(checkedPort, 8005);
  assert.deepEqual(
    calls.map((url) => new URL(url).port).sort(),
    ["8001", "8002", "8003", "8004"],
  );
  for (const url of calls) assert.equal(new URL(url).pathname, "/api");
});

test("Tauri probe names the first down service in auth, chat, agent, cookbook order", async () => {
  const portFree = async () => true;
  const chatAndCookbookDown = await checkTauriGatewayPrerequisite({
    fetchImpl: fakeFetch({ 8002: "throw", 8004: 500 }, []),
    isPortFree: portFree,
  });
  assert.equal(chatAndCookbookDown.ok, false);
  assert.equal(chatAndCookbookDown.reason, "service-down");
  assert.equal(chatAndCookbookDown.service.name, "chat");
  assert.equal(chatAndCookbookDown.service.port, 8002);
  assert.equal(chatAndCookbookDown.detail, "chat service is not answering on 127.0.0.1:8002");

  const authDown = await checkTauriGatewayPrerequisite({
    fetchImpl: fakeFetch({ 8001: 500, 8003: "throw" }, []),
    isPortFree: portFree,
  });
  assert.equal(authDown.ok, false);
  assert.equal(authDown.service.name, "auth");
  assert.equal(authDown.detail, "auth service is not answering on 127.0.0.1:8001");
});

test("Tauri probe blocks when port 8005 is already held", async () => {
  const result = await checkTauriGatewayPrerequisite({
    fetchImpl: fakeFetch({}, []),
    isPortFree: async () => false,
  });
  assert.equal(result.ok, false);
  assert.equal(result.reason, "port-held");
  assert.equal(result.port, 8005);
  assert.equal(
    result.detail,
    "port 8005 is already in use; close the running app or the old Docker gateway",
  );
});

test("defaultPortFree detects a real 127.0.0.1 holder and a free port", async () => {
  const server = net.createServer();
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  const heldPort = server.address().port;
  try {
    assert.equal(await defaultPortFree(heldPort), false);
  } finally {
    await new Promise((done) => server.close(done));
  }
  assert.equal(await defaultPortFree(heldPort), true);
});

test("Electron path is not affected: the Tauri probe is never invoked", async () => {
  assert.equal(gatewayPrerequisiteMode(false), "electron");
  assert.equal(gatewayPrerequisiteMode(true), "tauri");
  let fetchCalls = 0;
  let portChecks = 0;
  let electronChecks = 0;
  const result = await runGatewayPrerequisite({
    tauriMode: false,
    checkElectronGateway: async () => {
      electronChecks += 1;
      return true;
    },
    fetchImpl: async () => {
      fetchCalls += 1;
      throw new Error("must not be called in Electron mode");
    },
    isPortFree: async () => {
      portChecks += 1;
      return true;
    },
  });
  assert.deepEqual(result, { mode: "electron", ok: true });
  assert.equal(electronChecks, 1);
  assert.equal(fetchCalls, 0);
  assert.equal(portChecks, 0);
});

test("waitForEmbeddedGateway succeeds when /auth/me eventually answers 401", async () => {
  let attempts = 0;
  const ok = await waitForEmbeddedGateway({
    timeoutMs: 5000,
    intervalMs: 1,
    fetchImpl: async () => {
      attempts += 1;
      if (attempts === 1) throw new Error("not up yet");
      if (attempts === 2) return { status: 500 };
      return { status: 401 };
    },
  });
  assert.equal(ok, true);
  assert.equal(attempts, 3);
});

test("waitForEmbeddedGateway fails after the timeout when /auth/me never answers 401/200", async () => {
  const ok = await waitForEmbeddedGateway({
    timeoutMs: 40,
    intervalMs: 5,
    fetchImpl: async () => ({ status: 503 }),
  });
  assert.equal(ok, false);
});
