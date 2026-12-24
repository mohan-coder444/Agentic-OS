import { test } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import net from "node:net";
import os from "node:os";
import http from "node:http";
import { fileURLToPath } from "node:url";
import { addMessage, getMemory } from "./config/memory.js";
import { checkAgentLimit } from "./config/agentLimits.js";
import { closeOnInputEnd, getAgentHosts, listenOnHosts } from "./config/host-listen.js";

const servicePath = fileURLToPath(new URL("./index.js", import.meta.url));
const bindFixturePath = fileURLToPath(new URL("./fixtures/listen-agent.fixture.js", import.meta.url));

async function freePort() {
  const server = net.createServer();
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  const { port } = server.address();
  await new Promise((resolve, reject) => server.close((error) => error ? reject(error) : resolve()));
  return port;
}

function childEnv(overrides = {}) {
  const env = {};
  for (const key of ["PATH", "SystemRoot", "WINDIR", "TEMP", "TMP"]) {
    if (process.env[key] !== undefined) env[key] = process.env[key];
  }
  return { ...env, ...overrides };
}

function startAgent(t, port) {
  const args = [servicePath];
  const child = spawn(process.execPath, args, {
    env: childEnv({
      PORT: String(port),
      HOST: "",
      NEXUS_SERVICE_KEY: "test-service-key",
      REDIS_URL: "",
    }),
    stdio: "ignore",
  });
  t.after(async () => {
    if (child.exitCode === null && child.signalCode === null) {
      const closed = once(child, "close");
      child.kill();
      await closed;
    }
  });
  return child;
}

function startBindFixture(t, port, hosts) {
  const child = spawn(process.execPath, [bindFixturePath, String(port), hosts], {
    env: childEnv(),
    stdio: "ignore",
  });
  t.after(async () => {
    if (child.exitCode === null && child.signalCode === null) {
      const closed = once(child, "close");
      child.kill();
      await closed;
    }
  });
  return child;
}

async function waitForConnect(child, port, host, timeoutMs = 45000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (child.exitCode !== null) throw new Error("child exited before listening");
    try {
      await new Promise((resolve, reject) => {
        const socket = net.createConnection({ host, port });
        socket.once("connect", () => { socket.destroy(); resolve(); });
        socket.once("error", reject);
      });
      return;
    } catch {
      await new Promise((resolve) => setTimeout(resolve, 25));
    }
  }
  throw new Error(`child did not listen on ${host}:${port} within ${timeoutMs}ms`);
}

async function waitForExit(child, label, timeoutMs = 10000) {
  let timeout;
  try {
    const [code, signal] = await Promise.race([
      once(child, "close"),
      new Promise((_, reject) => {
        timeout = setTimeout(() => reject(new Error(`agent did not exit after ${label}`)), timeoutMs);
      }),
    ]);
    assert.equal(signal, null, `agent should exit normally after ${label}`);
    return code;
  } finally {
    clearTimeout(timeout);
  }
}

test("host_configuration_defaults_to_loopback_for_empty_lists", () => {
  assert.deepEqual(getAgentHosts(""), ["127.0.0.1", "::1"]);
  assert.deepEqual(getAgentHosts(" , , "), ["127.0.0.1", "::1"]);
});

test("host_configuration_trims_and_deduplicates_entries", () => {
  assert.deepEqual(getAgentHosts("127.0.0.1, 127.0.0.1, ::1"), ["127.0.0.1", "::1"]);
});

test("real_agent_starts_on_default_loopback_hosts", async (t) => {
  const port = await freePort();
  const agent = startAgent(t, port);

  await waitForConnect(agent, port, "127.0.0.1");
  await waitForConnect(agent, port, "::1");
});

test("listens_on_each_configured_host", async (t) => {
  const port = await freePort();
  const app = { listen: (listenPort, host) => http.createServer().listen(listenPort, host) };
  const servers = await listenOnHosts(app, port, getAgentHosts("127.0.0.1,::1"));
  t.after(() => Promise.all(servers.map((server) => new Promise((resolve) => server.close(resolve)))));

  await waitForConnect({ exitCode: null }, port, "127.0.0.1");
  await waitForConnect({ exitCode: null }, port, "::1");
});

test("binds_only_to_configured_loopback_address", async (t) => {
  const port = await freePort();
  const app = { listen: (listenPort, host) => http.createServer().listen(listenPort, host) };
  const servers = await listenOnHosts(app, port, getAgentHosts("127.0.0.1"));
  t.after(() => Promise.all(servers.map((server) => new Promise((resolve) => server.close(resolve)))));
  await waitForConnect({ exitCode: null }, port, "127.0.0.1");

  const lanAddresses = Object.values(os.networkInterfaces())
    .flatMap((interfaces) => interfaces ?? [])
    .filter((entry) => entry.family === "IPv4" && !entry.internal)
    .map((entry) => entry.address);
  for (const host of lanAddresses) {
    await assert.rejects(new Promise((resolve, reject) => {
      const socket = net.createConnection({ host, port });
      socket.setTimeout(300);
      socket.once("connect", () => { socket.destroy(); resolve(); });
      socket.once("error", reject);
      socket.once("timeout", () => { socket.destroy(); reject(new Error("connection timed out")); });
    }));
  }
});

test("closes_partial_bind_and_exits_nonzero_when_a_later_host_cannot_bind", async (t) => {
  const port = await freePort();
  const blocker = net.createServer();
  await new Promise((resolve, reject) => {
    blocker.once("error", reject);
    blocker.listen(port, "::1", resolve);
  });
  t.after(() => new Promise((resolve) => blocker.close(() => resolve())));

  const agent = startBindFixture(t, port, "127.0.0.1,::1");
  const code = await waitForExit(agent, "bind failure despite a keepalive handle", 5000);
  assert.equal(code, 1, "agent should exit nonzero when one configured host is unavailable");
  await assert.rejects(new Promise((resolve, reject) => {
    const socket = net.createConnection({ host: "127.0.0.1", port });
    socket.once("connect", () => { socket.destroy(); resolve(); });
    socket.once("error", reject);
  }));
});

test("malformed_hosts_fail_nonzero_without_leaving_a_listener", async (t) => {
  const port = await freePort();
  const agent = startBindFixture(t, port, "127.0.0.1,127.0.0.999");
  const code = await waitForExit(agent, "malformed host");
  assert.equal(code, 1, "agent should exit nonzero for a malformed host");
  await assert.rejects(new Promise((resolve, reject) => {
    const socket = net.createConnection({ host: "127.0.0.1", port });
    socket.once("connect", () => { socket.destroy(); resolve(); });
    socket.once("error", reject);
  }));
});

test("memory_and_limits_work_without_redis_url", async () => {
  delete process.env.REDIS_URL;
  const warnings = [];
  const originalWarn = console.warn;
  console.warn = (message) => warnings.push(message);
  try {
    await addMessage("desktop-conversation", "desktop-user", "user", "offline memory", []);
    assert.deepEqual(await getMemory("desktop-conversation", "desktop-user"), [
      { role: "user", content: "offline memory" },
    ]);

    for (let hit = 1; hit <= 5; hit += 1) {
      assert.equal((await checkAgentLimit("search", "desktop-user")).count, hit);
    }
    await assert.rejects(
      () => checkAgentLimit("search", "desktop-user"),
      (error) => error.code === "RATE_LIMITED" && error.status === 429 && error.limit === 5
    );
    assert.deepEqual(warnings, [
      "[session] REDIS_URL not set — using in-process store (desktop mode)",
    ]);
  } finally {
    console.warn = originalWarn;
  }
});

function startDesktopAgent(t, port, desktop) {
  const child = spawn(process.execPath, [servicePath], {
    env: childEnv({
      PORT: String(port),
      HOST: "",
      NEXUS_SERVICE_KEY: "test-service-key",
      REDIS_URL: "",
      ...(desktop ? { NEXUS_AGENT_DESKTOP: "1" } : {}),
    }),
    stdio: ["pipe", "ignore", "ignore"],
  });
  t.after(async () => {
    if (child.exitCode === null && child.signalCode === null) {
      const closed = once(child, "close");
      child.kill();
      await closed;
    }
  });
  return child;
}

test("the desktop sidecar exits 0 and closes its port when stdin ends", async (t) => {
  const port = await freePort();
  const child = startDesktopAgent(t, port, true);
  await waitForConnect(child, port, "127.0.0.1");
  const closed = once(child, "close");
  child.stdin.end();
  const [code] = await closed;
  assert.equal(code, 0);
  await assert.rejects(new Promise((resolve, reject) => {
    const socket = net.createConnection({ host: "127.0.0.1", port });
    socket.once("connect", () => { socket.destroy(); resolve(); });
    socket.once("error", reject);
  }));
});

test("without the desktop flag the agent ignores the end of stdin", async (t) => {
  const port = await freePort();
  const child = startDesktopAgent(t, port, false);
  await waitForConnect(child, port, "127.0.0.1");
  child.stdin.end();
  await new Promise((resolve) => setTimeout(resolve, 1000));
  assert.equal(child.exitCode, null);
  await waitForConnect(child, port, "127.0.0.1", 2000);
});

test("closeOnInputEnd waits for an open request before exiting", async () => {
  const { PassThrough } = await import("node:stream");
  let release;
  const server = http.createServer((req, res) => { release = () => res.end("done"); });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  const response = new Promise((resolve, reject) => {
    http.get({ host: "127.0.0.1", port, agent: false }, (res) => {
      let body = "";
      res.on("data", (chunk) => { body += chunk; });
      res.on("end", () => resolve(body));
    }).once("error", reject);
  });
  while (!release) await new Promise((resolve) => setTimeout(resolve, 10));
  const input = new PassThrough();
  const exits = [];
  closeOnInputEnd([server], { input, exit: (code) => exits.push(code), graceMs: 5000 });
  input.end();
  await new Promise((resolve) => setTimeout(resolve, 100));
  assert.deepEqual(exits, [], "the open request holds the exit");
  release();
  assert.equal(await response, "done");
  while (!exits.length) await new Promise((resolve) => setTimeout(resolve, 10));
  assert.deepEqual(exits, [0]);
});