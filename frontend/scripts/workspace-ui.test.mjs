import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "esbuild";

const root = fileURLToPath(new URL("..", import.meta.url));
let dir;
let mod;
let outFile;

before(async () => {
  dir = mkdtempSync(join(tmpdir(), "nexus-workspace-ui-"));
  const entry = join(dir, "entry.jsx");
  writeFileSync(entry, `export * from ${JSON.stringify(join(root, "src/workspace/index.jsx").replace(/\\/g, "/"))};`);
  // Write the bundle inside frontend so external react imports resolve from its node_modules.
  const out = join(root, "node_modules", ".cache", `workspace-ui-${process.pid}.mjs`);
  await build({
    entryPoints: [entry],
    bundle: true,
    format: "esm",
    platform: "node",
    jsx: "automatic",
    outfile: out,
    external: ["react", "react/*", "react-dom", "react-dom/*", "react-icons", "react-icons/*"],
    logLevel: "silent",
  });
  outFile = out;
  const [ws, react, server] = await Promise.all([
    import(pathToFileURL(out).href),
    import("react"),
    import("react-dom/server"),
  ]);
  mod = { ...ws, createElement: react.createElement, renderToStaticMarkup: server.renderToStaticMarkup };
});

after(() => {
  if (dir) rmSync(dir, { recursive: true, force: true });
  if (outFile) rmSync(outFile, { force: true });
});

test("exports the named workspace API", () => {
  for (const name of ["WorkspaceProvider", "SkillsPanel", "ContextBar", "useWorkspace"]) {
    assert.equal(typeof mod[name], "function", name);
  }
});

function render(children, owner = "user-1") {
  const { createElement: h, renderToStaticMarkup, WorkspaceProvider } = mod;
  return renderToStaticMarkup(h(WorkspaceProvider, { owner }, children));
}

test("useWorkspace returns the documented shape with no context by default", () => {
  const { createElement: h, useWorkspace } = mod;
  let seen;
  function Probe() {
    seen = useWorkspace();
    return null;
  }
  render(h(Probe));
  assert.deepEqual(Object.keys(seen).sort(), ["attachResult", "clearResult", "workspaceContext"]);
  assert.equal(seen.workspaceContext, undefined);
  assert.equal(typeof seen.attachResult, "function");
  assert.equal(typeof seen.clearResult, "function");
});

test("useWorkspace outside a provider is inert", () => {
  const { createElement: h, renderToStaticMarkup, useWorkspace } = mod;
  let seen;
  function Probe() {
    seen = useWorkspace();
    return null;
  }
  renderToStaticMarkup(h(Probe));
  assert.equal(seen.workspaceContext, undefined);
  assert.equal(seen.attachResult("a", "b"), false);
});

test("SkillsPanel renders a labelled search, built-ins and the import control", () => {
  const { createElement: h, SkillsPanel } = mod;
  const html = render(h(SkillsPanel));
  // The Skills tab is its own screen, so its title is the page's level-1 heading.
  assert.match(html, /<h1[^>]*>Skills<\/h1>/);
  assert.match(html, /type="search"/);
  assert.match(html, /aria-label="Search skills"/);
  assert.match(html, /Concise answers/);
  assert.match(html, /Import SKILL\.md/);
  assert.match(html, /accept="\.md,text\/markdown,text\/plain"/);
  assert.match(html, /never run/i);
});

test("ContextBar renders a compact labelled control with nothing selected", () => {
  const { createElement: h, ContextBar } = mod;
  const html = render(h(ContextBar));
  assert.match(html, /aria-label="Workspace context"/);
  assert.match(html, /Skills/);
  assert.doesNotMatch(html, /Clear all/);
});
