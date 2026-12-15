import { test } from "node:test";
import assert from "node:assert/strict";
import express from "express";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { isLocalOnly, localInference } from "./agents/workspace.js";
import { createGraph } from "./graph/graph.js";
import { decideRoute } from "./graph/router.js";
import { createMcpRouter } from "./mcp/router.js";
import { createProjectsRouter } from "./projects/router.js";

async function serve(t, mount) {
  const app = express();
  app.use(express.json());
  mount(app);
  const server = await new Promise((resolve) => { const s = app.listen(0, "127.0.0.1", () => resolve(s)); });
  t.after(() => server.close());
  return `http://127.0.0.1:${server.address().port}`;
}

test("generate-project rejects blank, oversized or repeated user ids before any work", async (t) => {
  const { default: agent } = await import("./routes/agent.js");
  const base = await serve(t, (app) => app.use(agent));
  const call = (headers) => fetch(`${base}/generate-project`, {
    method: "POST", headers: { "content-type": "application/json", ...headers }, body: JSON.stringify({ prompt: "x" }),
  });
  for (const id of [" ", "x".repeat(201)]) assert.equal((await call({ "x-user-id": id })).status, 401, JSON.stringify(id.slice(0, 5)));
  assert.equal((await call({})).status, 401);
});

test("LOCAL_ONLY_MODE is case-insensitive everywhere it is enforced", async (t) => {
  for (const value of ["true", "TRUE", "True", " true "]) {
    const env = { LOCAL_ONLY_MODE: value };
    assert.equal(isLocalOnly(env), true, value);
    assert.equal(localInference({}, env, { hostedChoice: true }), true, value);
    let hosted = false;
    const routed = await decideRoute({ prompt: "make a pdf" }, { env, getGroq: () => { hosted = true; return null; } });
    assert.equal(hosted, false, `${value}: no hosted routing`);
    assert.equal(routed.routing.reason, "local_only");
    const graph = createGraph({ decide: async () => ({ route: "pdf", routing: { source: "explicit" } }), env, agents: { pdf: assert.fail } });
    await assert.rejects(graph.invoke({ agent: "pdf" }), { code: "FORBIDDEN" });
    const base = await serve(t, (app) => app.use("/mcp", createMcpRouter({ env: { ...env, NEXUS_MCP_SERVERS: "[]" } })));
    const servers = await (await fetch(`${base}/mcp/servers`, { headers: { "x-user-id": "u" } })).json();
    assert.equal(servers.localOnly, true, value);
  }
  for (const value of ["", "false", "1", "yes"]) assert.equal(isLocalOnly({ LOCAL_ONLY_MODE: value }), false, value);
});

test("an explicit network agent with selected context is refused instead of silently dropping it", async () => {
  const workspaceContext = { skills: [{ name: "S", body: "Use amber" }] };
  for (const route of ["pdf", "ppt", "image"]) {
    const graph = createGraph({ decide: async () => ({ route, routing: { source: "explicit" } }), env: {}, agents: { [route]: assert.fail } });
    await assert.rejects(graph.invoke({ agent: route, prompt: "p", workspaceContext }), (error) => {
      assert.equal(error.code, "INVALID_INPUT");
      assert.match(error.message, /skills|tool result/i);
      return true;
    });
  }
  // Uploads and Auto still run without the context; only a deliberate pick is refused.
  for (const [route, source] of [["pdf-rag", "explicit"], ["image-analyzer", "explicit"], ["pdf", "laya"]]) {
    let seen;
    const graph = createGraph({ decide: async () => ({ route, routing: { source } }), env: {},
      agents: { [route]: async (state) => { seen = state; return { aiResponse: "ok" }; } } });
    await graph.invoke({ agent: source === "explicit" ? route : "auto", prompt: "p", workspaceContext });
    assert.equal(seen.workspaceContext, undefined, route);
  }
});

test("the refusal happens at validation, before the prompt is stored in the transcript", async () => {
  const { runBodySchema } = await import("./schemas.js");
  const workspaceContext = { skills: [{ name: "S", body: "Use amber" }] };
  for (const agent of ["pdf", "PPT", "image", "image_gen"]) {
    const parsed = runBodySchema.safeParse({ prompt: "p", agent, workspaceContext });
    assert.equal(parsed.success, false, agent);
    assert.match(parsed.error.issues[0].message, /skills|tool result/i);
  }
  for (const agent of ["auto", "chat", "local", "coding", "search", "pdf-rag"]) {
    assert.equal(runBodySchema.safeParse({ prompt: "p", agent, workspaceContext, fileName: "a.pdf" }).success, true, agent);
  }
  assert.equal(runBodySchema.safeParse({ prompt: "p", agent: "pdf" }).success, true);
});

test("deleting a record works across revisions because records belong to the project", async (t) => {
  const dataDir = await mkdtemp(path.join(tmpdir(), "nexus-delete-"));
  t.after(() => rm(dataDir, { recursive: true, force: true }));
  const base = await serve(t, (app) => app.use("/projects", createProjectsRouter({ dataDir })));
  const call = async (method, url, body) => {
    const res = await fetch(base + url, { method, headers: { "content-type": "application/json", "x-user-id": "owner" }, body: body && JSON.stringify(body) });
    return { status: res.status, body: await res.json() };
  };
  const definition = { title: "Books", fields: [{ id: "book", label: "Book", type: "text" }] };
  const { body: { project } } = await call("POST", "/projects", { definition });
  const { body: { record } } = await call("POST", `/projects/${project.id}/records`, { revision: 1, values: { book: "Dune" } });
  const next = { ...definition, fields: [...definition.fields, { id: "author", label: "Author", type: "text" }] };
  assert.equal((await call("PUT", `/projects/${project.id}`, { definition: next, revision: 1 })).status, 200);
  assert.equal((await call("DELETE", `/projects/${project.id}/records/${record.id}`)).status, 200);
  assert.deepEqual((await call("GET", `/projects/${project.id}/records`)).body.records, []);
  assert.equal((await call("DELETE", `/projects/${project.id}/records/${record.id}`)).status, 404);
});
