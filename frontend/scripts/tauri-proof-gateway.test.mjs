// Pure-part tests for the in-app (Tauri) gateway proof helpers.
// No network, no app launch: fetch and the port check are injected.
import test from "node:test";
import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import net from "node:net";
import { join, resolve } from "node:path";
import {
  TAURI_SERVICES,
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

test("Tauri preflight needs only the agent online before the app starts", async () => {
  assert.deepEqual(TAURI_SERVICES, [{ name: "agent", port: 8003 }]);
  const calls = [];
  const checked = [];
  const result = await checkTauriGatewayPrerequisite({
    // Embedded auth/chat/cookbook ports are down before launch by design;
    // only their freedom (checked below) matters, never their answering.
    fetchImpl: fakeFetch({ 8001: "throw", 8002: "throw", 8004: "throw", 8006: "throw" }, calls),
    isPortFree: async (port, host) => {
      checked.push([port, host]);
      return true;
    },
  });
  assert.equal(result.ok, true);
  assert.equal(result.detail, "agent answers; both loopbacks are free for auth, chat, cookbook and the gateway");
  for (const port of [8001, 8002, 8004, 8006, 8005]) {
    for (const host of ["127.0.0.1", "::1"]) {
      assert.ok(checked.some(([p, h]) => p === port && h === host), `${port} on ${host}`);
    }
  }
  assert.deepEqual(
    calls.map((url) => new URL(url).port).sort(),
    ["8003"],
  );
  for (const url of calls) assert.equal(new URL(url).pathname, "/api");
});

test("unavailable agent is reported alone as the only external service", async () => {
  for (const down of [{ 8003: "throw" }, { 8003: 500 }]) {
    const calls = [];
    const result = await checkTauriGatewayPrerequisite({
      fetchImpl: fakeFetch(down, calls),
      isPortFree: async () => true,
    });
    assert.equal(result.ok, false);
    assert.equal(result.reason, "service-down");
    assert.equal(result.service.name, "agent");
    assert.deepEqual(result.service, { name: "agent", port: 8003 });
    assert.deepEqual(
      calls.map((url) => new URL(url).port),
      ["8003"],
    );
  }
});

test("a listener on either loopback blocks each embedded service port including cookbook 8004 and 8006", async () => {
  for (const heldPort of [8001, 8002, 8004, 8006, 8005]) {
    for (const heldHost of ["127.0.0.1", "::1"]) {
      const result = await checkTauriGatewayPrerequisite({
        fetchImpl: fakeFetch({}, []),
        isPortFree: async (port, host) => port !== heldPort || host !== heldHost,
      });
      assert.equal(result.ok, false);
      assert.equal(result.reason, "port-held");
      assert.equal(result.port, heldPort);
    }
  }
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

test("a responding gateway cannot mask unavailable embedded auth, chat or cookbook", async () => {
  for (const down of ["/auth/api", "/chat/api", "/cookbook/api"]) {
    const ok = await waitForEmbeddedGateway({
      timeoutMs: 0,
      fetchImpl: async (url) => {
        const path = new URL(url).pathname;
        return { status: path === down ? 503 : path === "/auth/me" ? 401 : 200 };
      },
    });
    assert.equal(ok, false, down);
  }
});

test("post-launch check calls proxied cookbook /api through the gateway", async () => {
  const paths = [];
  const ok = await waitForEmbeddedGateway({
    timeoutMs: 0,
    fetchImpl: async (url) => {
      const parsed = new URL(url);
      paths.push(parsed.pathname);
      assert.equal(parsed.port, "8005");
      return { status: parsed.pathname === "/auth/me" ? 401 : 200 };
    },
  });
  assert.equal(ok, true);
  assert.ok(paths.includes("/cookbook/api"), paths.join(","));
  assert.deepEqual(new Set(paths), new Set(["/auth/me", "/auth/api", "/chat/api", "/cookbook/api"]));
});

test("waitForEmbeddedGateway succeeds when all three services are up and /auth/me eventually answers 401", async () => {
  let attempts = 0;
  const ok = await waitForEmbeddedGateway({
    timeoutMs: 5000,
    intervalMs: 1,
    fetchImpl: async (url) => {
      if (new URL(url).pathname !== "/auth/me") return { status: 200 };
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
    fetchImpl: async (url) => ({ status: new URL(url).pathname === "/auth/me" ? 503 : 200 }),
  });
  assert.equal(ok, false);
});
