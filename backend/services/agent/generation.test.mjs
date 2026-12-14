import { test } from "node:test";
import assert from "node:assert/strict";
import { createServer } from "node:http";
import * as schemas from "./schemas.js";

const definition = { title: "Stock", fields: [{ id: "item", label: "Item", type: "text" }] };
const workspaceContext = { skills: [{ name: "S", body: "Keep titles short" }] };

test("generation input rejects model overrides, blank prompts and invalid base definitions", () => {
  const schema = schemas.generateBodySchema;
  assert.ok(schema);
  assert.equal(schema.safeParse({ prompt: "Add price", definition, workspaceContext }).success, true);
  for (const changes of [{ prompt: " " }, { model: "cloud" }, { definition: {} }, { workspaceContext: { skills: "bad" } }]) {
    assert.equal(schema.safeParse({ prompt: "Add price", ...changes }).success, false);
  }
});

async function fixture(t, outputs) {
  const calls = [];
  const server = createServer(async (req, res) => {
    let body = "";
    for await (const chunk of req) body += chunk;
    calls.push({ url: req.url, ...JSON.parse(body) });
    const output = outputs.shift();
    res.end(JSON.stringify({ message: { content: JSON.stringify(output) } }));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(() => server.close());
  const { generateProject } = await import("./generation.js");
  const url = `http://127.0.0.1:${server.address().port}/v1`;
  return { calls, run: () => generateProject({ prompt: "Add price", definition, workspaceContext }, { url }) };
}

test("structured local generation retries a destructive change once, preserving existing keys", async (t) => {
  const price = { id: "price", type: "number", label: "Price" };
  const next = { ...definition, fields: [...definition.fields, price] };
  const { calls, run } = await fixture(t, [{ ...definition, fields: [price] }, next]);
  assert.deepEqual(await run(), { definition: next, modelUsed: "local:qwen2.5-coder:3b" });
  assert.equal(calls.length, 2);
  for (const call of calls) {
    assert.equal(call.url, "/api/chat");
    assert.equal(call.model, "qwen2.5-coder:3b");
    assert.equal(call.format.type, "object");
    assert.match(JSON.stringify(call.messages), /Keep titles short/);
    assert.match(JSON.stringify(call.messages), /Stock/);
  }
});

test("invalid proposals cannot supply their own verification or trigger a third attempt", async (t) => {
  const { calls, run } = await fixture(t, [{ ...definition, checks: [] }, { files: [] }, definition]);
  await assert.rejects(run(), { status: 422 });
  assert.equal(calls.length, 2);
});
