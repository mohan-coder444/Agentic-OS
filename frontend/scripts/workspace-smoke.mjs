// Run only against the synthetic loopback preview, never a user's session.
import assert from "node:assert/strict";
import { chromium } from "playwright";
import { previewPort } from "./workspace-preview-env.mjs";

// Same PREVIEW_PORT as the preview under test (default 5174), so the smoke
// targets that instance — and its per-port data directory — not another one.
const origin = `http://127.0.0.1:${previewPort()}`;
const browser = await chromium.launch();
const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
page.setDefaultTimeout(8000);
const errors = [];
page.on("pageerror", (error) => errors.push(error.message));
const tab = (name) => page.getByRole("tab", { name, exact: true });
const button = (name) => page.getByRole("button", { name, exact: true });
const api = (path) => `${origin}/__rc3/agent/${path}`;
const live = page.getByTestId("data-app-live");
async function openBuilder() {
  await button("Build").click();
  await button("Data app").click();
}

try {
  // The first Laya call after idle can exceed the 1.5 s routing deadline.
  await fetch("http://127.0.0.1:8768/classify", {
    method: "POST", headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ prompt: "warm up" }),
  });
  await page.goto(origin);
  await tab("Chat").waitFor();
  assert.equal(await tab("Skills").count(), 1);
  assert.equal(await tab("MCP").count(), 1);
  await tab("Skills").click();
  await page.locator('input[type="file"]').last().setInputFiles({
    name: "SKILL.md", mimeType: "text/markdown",
    buffer: Buffer.from("---\nname: test-skill\ndescription: A synthetic example\n---\nKeep labels short."),
  });
  await button("Save to library").click();
  await tab("MCP").click();
  const mcp = page.getByRole("region", { name: "MCP tools" });
  await mcp.getByText("Local example", { exact: true }).first().waitFor();
  if (await button("Disconnect").count()) await button("Disconnect").click();
  await button("Connect").click();
  await page.locator("#mcp-tool").selectOption("echo");
  await page.locator("#mcp-arg-echo-text").fill("Synthetic example 42");
  let calls = 0;
  page.on("request", (request) => { if (request.url().endsWith("/example/call")) calls++; });
  await button("Review arguments").click();
  await button("Approve and run").click();
  assert.equal(calls, 0);
  await button("Run tool").click();
  await button("Attach to prompt").click();
  assert.equal(calls, 1);
  await tab("Chat").click();
  await button("New chat").first().click();
  await button("Skills").click();
  await page.getByRole("checkbox", { name: /test-skill/ }).check();
  await page.keyboard.press("Escape");
  assert.equal(await page.getByRole("group", { name: "Workspace context" }).locator("button[aria-expanded]").getAttribute("aria-expanded"), "false");
  await page.locator("textarea").fill("Say hello in one sentence.");
  const reply = page.waitForResponse(api("run"), { timeout: 300000 });
  await button("Send message").click();
  const response = await reply;
  assert.equal(response.request().postDataJSON().workspaceContext.skills[0].body, "Keep labels short.");
  assert.match(response.request().postDataJSON().workspaceContext.toolResult.text, /Synthetic example 42/);
  const answer = await response.json();
  assert.equal(answer.prompt, "Say hello in one sentence.");
  assert.equal(answer.routing.source, "laya");
  const conversation = response.request().postDataJSON().conversationId;
  const transcript = await page.request.get(`${origin}/__rc3/chat/conversations/${conversation}/messages`);
  const messages = (await transcript.json()).messages;
  assert.deepEqual(messages.filter((msg) => msg.role === "user").map((msg) => msg.content), [answer.prompt]);
  assert.equal(messages.at(-1).role, "assistant");
  await page.getByText(/· laya ·/i).first().waitFor();
  await openBuilder();
  await button("Clear all").click();
  const prompt = page.locator("#data-app-prompt");
  await prompt.fill("Build a reading tracker with book title, page count and status (New, Read), filter by status.");
  const generated = page.waitForResponse(api("generate-project"), { timeout: 125000 });
  await button("Generate draft").click();
  assert.equal((await (await generated).json()).modelUsed, "local:qwen2.5-coder:3b");
  const created = page.waitForResponse((r) => r.url() === api("projects") && r.request().method() === "POST");
  await button("Create app").click();
  const { project } = await (await created).json();
  assert.ok(project.checks.length && project.checks.every((check) => check.ok));
  await live.locator("form input").first().fill("Synthetic Atlas");
  await live.locator("form select").first().selectOption("New");
  await button("Add record").click();
  const row = live.getByText("Synthetic Atlas", { exact: true });
  await row.waitFor();
  await live.getByLabel(/Filter value/).selectOption("Read");
  assert.equal(await row.count(), 0);
  await live.getByLabel(/Filter value/).selectOption("New");
  await row.waitFor();
  await page.reload();
  await openBuilder();
  assert.equal(await button("Clear all").count(), 0);
  await button("Skills").click();
  const skill = page.getByRole("checkbox", { name: /test-skill/ });
  assert.equal(await skill.isChecked(), false);
  await skill.focus();
  await page.keyboard.press("Escape");
  await page.locator("#data-app-project").selectOption(project.id);
  await row.waitFor();
  await prompt.fill("Add an author text field and preserve the rest.");
  const revision = page.waitForResponse(api("generate-project"), { timeout: 125000 });
  await button("Generate draft").click();
  assert.ok((await revision).ok());
  const book = project.definition.fields.find((field) => field.type === "text");
  await page.locator("#data-app-filter").selectOption(book.id);
  await button("Save as r2").click();
  await live.getByLabel(/Author/i).first().waitFor();
  await row.waitFor();
  const downloading = page.waitForEvent("download");
  await button("Download").click();
  const download = await downloading;
  assert.match(download.suggestedFilename(), /-r2\.zip$/);
  assert.equal(await download.failure(), null);
  const url = api(`projects/${project.id}`);
  const stale = await page.request.put(url, { data: { revision: 1, definition: project.definition } });
  assert.equal(stale.status(), 409);
  const unsafe = await page.request.put(url, { data: { revision: 2, definition: project.definition } });
  assert.equal(unsafe.status(), 422);
  const saved = (await (await page.request.get(url)).json()).project;
  assert.equal(saved.revision, 2);
  assert.equal(saved.definition.filterField, book.id);
  await page.reload();
  await openBuilder();
  await page.locator("#data-app-project").selectOption(project.id);
  await row.waitFor();
  assert.equal(await live.getByLabel("Filter by field").inputValue(), book.id);
  await live.getByLabel(/Filter value/).fill("zzzz");
  await row.waitFor({ state: "hidden" });
  await live.getByLabel(/Filter value/).fill("atlas");
  await row.waitFor();
  const other = await browser.newPage();
  assert.equal((await other.request.get(url)).status(), 401);
  await other.goto(origin + "/?as=second");
  assert.equal((await other.request.get(url, { headers: { "x-user-id": "preview-first" } })).status(), 404);
  assert.equal((await other.request.get(`${url}/records`)).status(), 404);
  const server = async (p) => (await (await p.request.get(api("mcp/servers"))).json()).servers[0];
  assert.equal((await server(other)).connected, false);
  assert.equal((await server(page)).connected, true);
  await other.close();
  await page.setViewportSize({ width: 375, height: 812 });
  assert.ok(await page.evaluate(() => document.querySelector("header").scrollWidth <= innerWidth));
  await tab("MCP").click();
  await button("Disconnect").click();
  await button("Connect").waitFor();
  assert.equal((await server(page)).connected, false);
  assert.deepEqual(errors, []);
  console.log("Verified Skills, MCP approval and disconnect, Laya, local Ollama, transcript, record, filter change, reopen, r2 ZIP, isolation and mobile header.", project.id);
} catch (error) {
  console.error(errors, (await page.locator("body").innerText()).slice(-1200));
  throw error;
} finally {
  await browser.close();
}
