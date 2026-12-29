// Pure-part tests for the bundled-agent helpers of smoke-tauri.mjs.
import test from "node:test";
import assert from "node:assert/strict";
import { join } from "node:path";
import {
  START_WAIT_MS,
  checkNoDockerCalls,
  checkStart,
  checkStop,
  dockerCalls,
  isAgentHealthy,
  missingSidecarFiles,
  smokeTarget,
  syntheticAgentEnv,
  withDeadline,
} from "./smoke-tauri-agent.mjs";

test("the synthetic agent env is closed loopback only and holds no real secret", () => {
  const text = syntheticAgentEnv();
  const lines = text.trim().split("\n");
  assert.ok(lines.every((line) => /^[A-Z_]+=.+$/.test(line)));
  assert.ok(lines.some((line) => line.startsWith("REDIS_URL=redis://127.0.0.1:1")));
  assert.ok(lines.some((line) => line.startsWith("CHROMA_URL=http://127.0.0.1:1")));
  assert.doesNotMatch(text, /NEXUS_SERVICE_KEY|API_KEY|password|@/i);
});

test("missingSidecarFiles names what locate_in would not find", () => {
  const exeDir = join("C:", "app");
  const node = join(exeDir, "sidecar", "node", "node.exe");
  const index = join(exeDir, "sidecar", "agent", "index.js");
  assert.deepEqual(missingSidecarFiles(exeDir, undefined, () => true), []);
  assert.deepEqual(missingSidecarFiles(exeDir, undefined, (p) => p === node), [index]);
  assert.deepEqual(missingSidecarFiles(exeDir, "", () => false), [node, index]);
  const dev = join("D:", "dev-sidecar");
  assert.deepEqual(missingSidecarFiles(exeDir, dev, (p) => p.startsWith(dev)), []);
});

test("smokeTarget: an explicit executable uses its own sidecar, never the dev override", () => {
  const built = join("D:", "target", "release", "app.exe");
  const installed = join("C:", "installed", "app.exe");
  const override = join("D:", "dev-sidecar");
  assert.deepEqual(smokeTarget({}, built), { exe: built, sidecarOverride: undefined, installed: false });
  assert.deepEqual(smokeTarget({ NEXUS_SMOKE_EXE: "", NEXUS_SIDECAR_DIR: override }, built), {
    exe: built,
    sidecarOverride: override,
    installed: false,
  });
  assert.deepEqual(smokeTarget({ NEXUS_SMOKE_EXE: installed, NEXUS_SIDECAR_DIR: override }, built), {
    exe: installed,
    sidecarOverride: undefined,
    installed: true,
  });
});

test("dockerCalls keeps every call, from any working folder", () => {
  const log = ["C:\\project\tcompose|stop", "C:\\elsewhere\tps|-a", ""].join("\r\n");
  assert.deepEqual(dockerCalls(log), ["C:\\project\tcompose|stop", "C:\\elsewhere\tps|-a"]);
  assert.deepEqual(dockerCalls(""), []);
  assert.deepEqual(dockerCalls(undefined), []);
});

test("checkNoDockerCalls fails on any call and names it", () => {
  assert.equal(checkNoDockerCalls([]).ok, true);
  const failed = checkNoDockerCalls(["C:\\elsewhere\tps|-a"]);
  assert.equal(failed.ok, false);
  assert.match(failed.detail, /ps\|-a/);
});

test("checkStart wants the outcome code and no Docker call", () => {
  assert.equal(checkStart({ code: "started" }, []).ok, true);
  assert.equal(checkStart({ code: "started" }, ["C:\\x\tcompose|up|-d"]).ok, false);
  assert.equal(checkStart({ code: "agent-missing" }, []).ok, false);
  assert.equal(checkStart({ code: "agent-port-in-use" }, [], "agent-port-in-use").ok, true);
  assert.equal(checkStart(undefined, []).ok, false);
});

test("checkStop wants stopped and no Docker call", () => {
  assert.equal(checkStop({ code: "stopped" }, []).ok, true);
  assert.equal(checkStop({ code: "stopped" }, ["C:\\x\tcompose|stop"]).ok, false);
  assert.equal(checkStop({ code: "failed" }, []).ok, false);
  assert.equal(checkStop(undefined, []).ok, false);
});

test("isAgentHealthy needs 200 and the agent's greeting", () => {
  assert.equal(isAgentHealthy({ status: 200, body: '{"message":"Hello from Agent"}' }), true);
  assert.equal(isAgentHealthy({ status: 200, body: '{"message":"Hello from Chat"}' }), false);
  assert.equal(isAgentHealthy({ status: 403, body: "Hello from Agent" }), false);
  assert.equal(isAgentHealthy(null), false);
});

test("the start wait outlasts the app's 120 s health wait", () => {
  assert.ok(START_WAIT_MS > 120_000);
});

test("withDeadline passes a value through and fails a call that never answers", async () => {
  assert.equal(await withDeadline(Promise.resolve("ok"), 1000, "start"), "ok");
  await assert.rejects(withDeadline(new Promise(() => {}), 30, "start"), /start did not answer within 30ms/);
  await assert.rejects(withDeadline(Promise.reject(new Error("boom")), 1000, "start"), /boom/);
});
