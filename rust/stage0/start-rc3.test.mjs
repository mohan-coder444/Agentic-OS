import { test } from "node:test";
import assert from "node:assert/strict";
import { exitedServices } from "./compose-status.mjs";

test("a healthy stack has no exited services", () => {
  assert.deepEqual(exitedServices("gateway|running\r\nauth|running\nredis|running\n"), []);
  assert.deepEqual(exitedServices(""), []);
});

test("exited, dead and restarting services are reported by name", () => {
  const out = "gateway|running\nchat|exited\nagent|restarting\ncookbook|dead\nredis|created\n";
  assert.deepEqual(exitedServices(out), ["chat", "agent", "cookbook"]);
});
