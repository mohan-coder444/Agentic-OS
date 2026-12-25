// Pure-part tests for the bundled-agent helpers of smoke-tauri.mjs.
import test from "node:test";
import assert from "node:assert/strict";
import { join } from "node:path";
import {
  RETIRE_CALL,
  START_WAIT_MS,
  checkStart,
  checkStop,
  isAgentHealthy,
  missingSidecarFiles,
  projectCallsFrom,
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

test("projectCallsFrom keeps only the project's calls, in order", () => {
  const project = "C:\\tmp\\Nexus AI project";
  const log = [
    `C:\\elsewhere\tps|-a`,
    `${project}\t${RETIRE_CALL}`,
    `${project}\tcompose|stop`,
    "",
  ].join("\r\n");
  assert.deepEqual(projectCallsFrom(log, project), [RETIRE_CALL, "compose|stop"]);
  assert.deepEqual(projectCallsFrom(undefined, project), []);
});

test("checkStart wants started, the retire call first and no compose up", () => {
  assert.equal(checkStart({ code: "started" }, [RETIRE_CALL, "compose|stop"]).ok, true);
  assert.equal(checkStart({ code: "started" }, [RETIRE_CALL, "compose|up|-d"]).ok, false);
  assert.equal(checkStart({ code: "started" }, ["compose|up|-d", RETIRE_CALL]).ok, false);
  assert.equal(checkStart({ code: "agent-missing" }, [RETIRE_CALL]).ok, false);
  assert.equal(checkStart({ code: "agent-port-in-use" }, [RETIRE_CALL], "agent-port-in-use").ok, true);
  assert.equal(checkStart(undefined, []).ok, false);
});

test("checkStop wants stopped and compose stop as the next call", () => {
  assert.equal(checkStop({ code: "stopped" }, [RETIRE_CALL, "compose|stop"]).ok, true);
  assert.equal(checkStop({ code: "stopped" }, [RETIRE_CALL]).ok, false);
  assert.equal(checkStop({ code: "stopped" }, [RETIRE_CALL, "compose|down"]).ok, false);
  assert.equal(checkStop({ code: "failed" }, [RETIRE_CALL, "compose|stop"]).ok, false);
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
