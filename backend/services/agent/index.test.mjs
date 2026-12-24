import { test } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { addMessage, getMemory } from "./config/memory.js";
import { checkAgentLimit } from "./config/agentLimits.js";

const servicePath = fileURLToPath(new URL("./index.js", import.meta.url));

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

function startAgent(t, host, port, keepAlive = false) {
  const args = keepAlive
    ? ["--import", "data:text/javascript,setInterval(()=%3E%7B%7D,1000)", servicePath]
    : [servicePath];
  const child = spawn(process.execPath, args, {
    env: {
      ...process.env,
      ...(host === undefined ? {} : { HOST: host }),
      PORT: String(port),
      NEXUS_SERVICE_KEY: "test-service-key",
      REDIS_URL: "",
    },
    stdio: ["ignore", "ignore", "pipe"],
  });
  let stderr = "";
  child.stderr.setEncoding("utf8");
  child.stderr.on("data", (chunk) => { stderr += chunk; });
  t.after(async () => {
    if (child.exitCode === null && child.signalCode === null) {
      const closed = once(child, "close");
      child.kill();
      await closed;
    }
  });
  return { child, get stderr() { return stderr; } };
}

async function waitForConnect(child, port, host) {
  const deadline = Date.now() + 10000;
  while (Date.now() < deadline) {
    if (child.child.exitCode !== null) throw new Error(`agent exited before listening: ${child.stderr}`);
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
  throw new Error(`agent did not listen on ${host}:${port}: ${child.stderr}`);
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

test("listens_on_each_host_in_HOST", async (t) => {
  const port = await freePort();
  const agent = startAgent(t, "127.0.0.1,::1", port);

  await waitForConnect(agent, port, "127.0.0.1");
  await waitForConnect(agent, port, "::1");
});

test("defaults_to_loopback_hosts_when_HOST_is_empty", async (t) => {
  const port = await freePort();
  const agent = startAgent(t, "", port);

  await waitForConnect(agent, port, "127.0.0.1");
  await waitForConnect(agent, port, "::1");
});

test("defaults_to_loopback_hosts_when_HOST_contains_only_empty_entries", async (t) => {
  const port = await freePort();
  const agent = startAgent(t, ",,,", port);

  await waitForConnect(agent, port, "127.0.0.1");
  await waitForConnect(agent, port, "::1");
});

test("deduplicates_hosts_before_binding", async (t) => {
  const port = await freePort();
  const agent = startAgent(t, "127.0.0.1, 127.0.0.1", port);

  await waitForConnect(agent, port, "127.0.0.1");
});

test("does_not_listen_on_lan_address", async (t) => {
  const port = await freePort();
  const agent = startAgent(t, "127.0.0.1", port);
  await waitForConnect(agent, port, "127.0.0.1");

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

test("closes_the_first_listener_if_a_later_host_cannot_bind", async (t) => {
  const port = await freePort();
  const blocker = net.createServer();
  await new Promise((resolve, reject) => {
    blocker.once("error", reject);
    blocker.listen(port, "::1", resolve);
  });
  t.after(() => new Promise((resolve) => blocker.close(() => resolve())));

  const agent = startAgent(t, "127.0.0.1,::1", port, true);
  const code = await waitForExit(agent.child, "bind failure despite a keepalive handle", 5000);
  assert.equal(code, 1, "agent should exit nonzero when one configured host is unavailable");
  await assert.rejects(new Promise((resolve, reject) => {
    const socket = net.createConnection({ host: "127.0.0.1", port });
    socket.once("connect", () => { socket.destroy(); resolve(); });
    socket.once("error", reject);
  }));
});

test("malformed_hosts_fail_nonzero_without_leaving_a_listener", async (t) => {
  const port = await freePort();
  const agent = startAgent(t, `127.0.0.1,not-an-ip-${process.pid}`, port);
  const code = await waitForExit(agent.child, "malformed host");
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
