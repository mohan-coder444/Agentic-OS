// Website-build integration smoke: generate -> edit -> edit -> refresh ->
// older version -> restore -> failed edit -> New build -> delete -> account
// isolation -> preview restart on the same data directory.
//
// Self-contained and loopback-only. It starts a deterministic mock local
// model (OpenAI-compatible /v1/chat/completions for generation, native
// /api/chat for edits) and its own workspace preview on random ports, so no
// real provider, Ollama, Laya or MongoDB is contacted and no running user
// preview (5174/5177/5178/5179) is touched. Only the preview child and the
// mock server started here are killed/closed; on success the per-port data
// directory created for this run is removed.
import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { createServer as createHttpServer } from "node:http";
import { createServer as createNetServer } from "node:net";
import { rm } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { HOSTED_KEY_ENV_VARS, PREVIEW_NO_HOSTED_KEYS_ENV } from "./workspace-preview-env.mjs";

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

const GENERATED_HTML = [
  "<!doctype html>",
  '<html lang="en"><head><meta charset="utf-8"><title>Smoke Site</title></head>',
  "<body><main>",
  "<h1>Original</h1>",
  "<p>SecondaryOriginal</p>",
  "<p>UnrelatedAnchorText</p>",
  "<p>Deterministic smoke fixture paragraph with enough real content to form a complete page for the generator and editor paths.</p>",
  "</main></body></html>",
].join("\n");

const TITLE_A = "SmokeAlpha deterministic site";
const TITLE_B = "SmokeBeta deletable site";
const FORBIDDEN_PORTS = new Set([5174, 5177, 5178, 5179]);

// ---- deterministic mock local model ---------------------------------------
// Generation (localChat, /v1/chat/completions) returns one complete page in
// an ```html fence. Edits (localEditChat, native /api/chat) return a strict
// JSON edit list driven by the edit prompt and the current file block in the
// request, so the two-edit flow is honest: it replaces only text that is
// actually present in the saved page it was given.
const mockState = { generations: 0, edits: 0, lastEditNumCtx: null, lastEditTruncate: null };

function mockEditsFor(body) {
  const messages = Array.isArray(body?.messages) ? body.messages : [];
  const contents = messages.map((m) => (typeof m?.content === "string" ? m.content : ""));
  const all = contents.join("\n");
  const promptMessage = contents.find((c) => c.startsWith("Edit request:"));
  const prompt = promptMessage ? promptMessage.slice("Edit request:".length).trim() : "";
  const missing = () => [{ file: "index.html", find: "<h1>MissingAnchorXYZ</h1>", replace: "<h1>Broken</h1>" }];
  if (prompt.includes("FAIL_EDIT")) return missing();
  if (/secondary/i.test(prompt)) {
    return all.includes("<p>SecondaryOriginal</p>")
      ? [{ file: "index.html", find: "<p>SecondaryOriginal</p>", replace: "<p>UpdatedSecondary</p>" }]
      : missing();
  }
  if (/heading/i.test(prompt)) {
    return all.includes("<h1>Original</h1>")
      ? [{ file: "index.html", find: "<h1>Original</h1>", replace: "<h1>Changed</h1>" }]
      : missing();
  }
  if (all.includes("<h1>Original</h1>")) {
    return [{ file: "index.html", find: "<h1>Original</h1>", replace: "<h1>Changed</h1>" }];
  }
  if (all.includes("<p>SecondaryOriginal</p>")) {
    return [{ file: "index.html", find: "<p>SecondaryOriginal</p>", replace: "<p>UpdatedSecondary</p>" }];
  }
  return missing();
}

function readBody(req) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    req.on("data", (chunk) => chunks.push(chunk));
    req.on("end", () => {
      try {
        resolve(JSON.parse(Buffer.concat(chunks).toString("utf8") || "{}"));
      } catch (error) {
        reject(error);
      }
    });
    req.on("error", reject);
  });
}

const mockServer = createHttpServer(async (req, res) => {
  const send = (status, payload) => {
    res.writeHead(status, { "Content-Type": "application/json" }).end(JSON.stringify(payload));
  };
  try {
    const url = new URL(req.url || "/", "http://127.0.0.1");
    if (req.method === "POST" && url.pathname === "/v1/chat/completions") {
      const body = await readBody(req);
      mockState.generations += 1;
      return send(200, {
        id: "mock-generation",
        object: "chat.completion",
        created: 0,
        model: body.model || "qwen2.5-coder:3b",
        choices: [{
          index: 0,
          message: { role: "assistant", content: "```html\n" + GENERATED_HTML + "\n```" },
          finish_reason: "stop",
        }],
        usage: { prompt_tokens: 10, completion_tokens: 20, total_tokens: 30 },
      });
    }
    if (req.method === "POST" && url.pathname === "/api/chat") {
      const body = await readBody(req);
      mockState.edits += 1;
      mockState.lastEditNumCtx = body?.options?.num_ctx ?? null;
      mockState.lastEditTruncate = body?.truncate ?? null;
      return send(200, {
        model: body.model || "qwen2.5-coder:3b",
        message: { role: "assistant", content: JSON.stringify(mockEditsFor(body)) },
        done: true,
        done_reason: "stop",
        prompt_eval_count: 123,
        eval_count: 45,
      });
    }
    if (req.method === "GET" && url.pathname === "/api/tags") {
      return send(200, { models: [{ name: "qwen2.5-coder:3b", model: "qwen2.5-coder:3b" }] });
    }
    if (req.method === "GET" && url.pathname === "/v1/models") {
      return send(200, { data: [{ id: "qwen2.5-coder:3b", object: "model" }] });
    }
    return send(404, { error: "mock route not found" });
  } catch {
    return send(400, { error: "mock could not read request" });
  }
});
await new Promise((resolve) => mockServer.listen(0, "127.0.0.1", resolve));
const mockPort = mockServer.address().port;

// ---- isolated preview process ---------------------------------------------
async function freePort() {
  for (;;) {
    const probe = createNetServer();
    await new Promise((resolve) => probe.listen(0, "127.0.0.1", resolve));
    const port = probe.address().port;
    await new Promise((resolve) => probe.close(resolve));
    if (!FORBIDDEN_PORTS.has(port)) return port;
  }
}
const previewPort = await freePort();
const origin = `http://127.0.0.1:${previewPort}`;
const frontendRoot = fileURLToPath(new URL("../", import.meta.url));
const previewScript = fileURLToPath(new URL("./workspace-preview.mjs", import.meta.url));
// Same derivation as workspace-preview.mjs: a non-default port gets its own
// suffixed data directory, and restarting on the same port reuses it.
const dataDir = fileURLToPath(new URL(`../../.superpowers/sdd/workspace-preview-data-${previewPort}/`, import.meta.url));

let previewHandle = null;
function startPreview() {
  // Random ports are set BEFORE launch, in the child's environment only.
  // No-egress is enforced, not assumed: every hosted key is blanked before
  // spawn (values are never read or printed) and the preview is told not to
  // load keys from the agent .env, so the child cannot reach — or spend —
  // any hosted provider even if this parent process carries keys.
  const childEnv = {
    ...process.env,
    PREVIEW_PORT: String(previewPort),
    PREVIEW_OLLAMA_PORT: String(mockPort),
    [PREVIEW_NO_HOSTED_KEYS_ENV]: "1",
  };
  for (const name of HOSTED_KEY_ENV_VARS) childEnv[name] = "";
  const child = spawn(process.execPath, [previewScript], {
    cwd: frontendRoot,
    env: childEnv,
    windowsHide: true,
    stdio: ["ignore", "pipe", "pipe"],
  });
  const handle = { child, output: "" };
  const keep = (chunk) => { handle.output = (handle.output + chunk.toString()).slice(-8000); };
  child.stdout.on("data", keep);
  child.stderr.on("data", keep);
  previewHandle = handle;
  return handle;
}

async function waitForPreview(handle) {
  const deadline = Date.now() + 60000;
  while (Date.now() < deadline) {
    if (handle.child.exitCode !== null) {
      throw new Error(`preview exited early (code ${handle.child.exitCode}):\n${handle.output.slice(-2000)}`);
    }
    try {
      const res = await fetch(origin, { redirect: "manual", signal: AbortSignal.timeout(2000) });
      await res.body?.cancel().catch(() => {});
      if (res.status < 500) return;
    } catch { /* not up yet */ }
    await sleep(250);
  }
  throw new Error(`preview did not become ready:\n${handle.output.slice(-2000)}`);
}

async function stopPreview(handle) {
  if (!handle || handle.child.exitCode !== null) return;
  const exited = new Promise((resolve) => handle.child.once("exit", resolve));
  try { handle.child.kill("SIGTERM"); } catch { /* already gone */ }
  const graceful = await Promise.race([exited.then(() => true), sleep(8000).then(() => false)]);
  if (!graceful && handle.child.exitCode === null && handle.child.pid) {
    // Windows: terminate only this child's own tree, never an unrelated pid.
    try { execFileSync("taskkill", ["/pid", String(handle.child.pid), "/T", "/F"], { stdio: "ignore" }); } catch { /* already gone */ }
    await Promise.race([exited, sleep(5000)]);
  }
}

async function waitPortFree() {
  const deadline = Date.now() + 15000;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(origin, { redirect: "manual", signal: AbortSignal.timeout(1000) });
      await res.body?.cancel().catch(() => {});
    } catch {
      return;
    }
    await sleep(250);
  }
  throw new Error("preview port did not free after stop");
}

// ---- browser helpers --------------------------------------------------------
const browser = await chromium.launch();
const pageErrors = [];
let page = null;
function attachPage(p) {
  p.setDefaultTimeout(15000);
  p.on("pageerror", (error) => pageErrors.push(error.message));
  return p;
}
const promptBox = () => page.locator('textarea[aria-label="Build prompt"]');
const button = (name) => page.getByRole("button", { name, exact: true });
const versionSelect = () => page.locator('select[aria-label="Website version"]');
const siteFrame = () => page.frameLocator('iframe[title="Site preview"]');
const siteFrameCount = () => page.locator('iframe[title="Site preview"]').count();

async function openBuild() {
  await button("Build").click();
  await promptBox().waitFor();
}

async function assertHeadingVisible(text) {
  const heading = siteFrame().getByRole("heading", { name: text, exact: true });
  await heading.waitFor();
  assert.equal(await heading.isVisible(), true, `heading "${text}" should be visible`);
}

async function assertSiteTextVisible(text) {
  const loc = siteFrame().getByText(text, { exact: true });
  await loc.waitFor();
  assert.equal(await loc.isVisible(), true, `site text "${text}" should be visible`);
}

async function submitViaAgentRun(buttonName) {
  const pending = page.waitForResponse(
    (r) => r.url().includes("/__rc3/agent/run") && r.request().method() === "POST",
    { timeout: 30000 },
  );
  await button(buttonName).click();
  return pending;
}

async function apiGet(path) {
  const res = await page.request.get(`${origin}/__rc3${path}`);
  return res;
}

async function waitForBuildListLength(expected) {
  const deadline = Date.now() + 10000;
  let last = -1;
  while (Date.now() < deadline) {
    const res = await apiGet("/chat/builds");
    assert.equal(res.status(), 200);
    last = (await res.json()).builds?.length ?? -1;
    if (last === expected) return;
    await sleep(250);
  }
  assert.equal(last, expected, `build list length should settle at ${expected}`);
}

let succeeded = false;
try {
  await waitForPreview(startPreview());
  page = attachPage(await browser.newPage({ viewport: { width: 1440, height: 900 } }));

  // Generate v1.
  await page.goto(origin);
  await openBuild();
  await promptBox().fill(TITLE_A);
  const created = await submitViaAgentRun("Generate");
  assert.equal(created.ok(), true, `generation failed: ${created.status()}`);
  const createdBody = await created.json();
  const buildIdA = createdBody.buildId;
  assert.ok(buildIdA, "generation should return the saved build id");
  assert.equal(createdBody.build?.version, 1);
  await assertHeadingVisible("Original");
  await assertSiteTextVisible("UnrelatedAnchorText");
  assert.equal(await versionSelect().inputValue(), "1");
  assert.equal(await page.getByRole("button", { name: TITLE_A, exact: true }).count(), 1, "one sidebar entry after generate");

  // Edit 1: heading Original -> Changed (v2). Unrelated text must survive.
  await promptBox().fill("Change the main heading text to Changed");
  const edit1 = await submitViaAgentRun("Update site");
  assert.equal(edit1.ok(), true, `first edit failed: ${edit1.status()}`);
  assert.equal((await edit1.json()).build?.version, 2);
  await assertHeadingVisible("Changed");
  await assertSiteTextVisible("UnrelatedAnchorText");
  await assertSiteTextVisible("SecondaryOriginal");

  // Edit 2: secondary paragraph only (v3). Heading stays Changed.
  await promptBox().fill("Change the secondary paragraph to UpdatedSecondary");
  const edit2 = await submitViaAgentRun("Update site");
  assert.equal(edit2.ok(), true, `second edit failed: ${edit2.status()}`);
  assert.equal((await edit2.json()).build?.version, 3);
  await assertHeadingVisible("Changed");
  assert.equal(await siteFrame().getByRole("heading", { name: "Changed", exact: true }).isVisible(), true);
  await assertSiteTextVisible("UpdatedSecondary");
  await assertSiteTextVisible("UnrelatedAnchorText");
  assert.equal(await siteFrame().getByText("SecondaryOriginal", { exact: true }).count(), 0);

  // Still one grouped sidebar entry, and the server agrees.
  assert.equal(await page.getByRole("button", { name: TITLE_A, exact: true }).count(), 1, "one sidebar entry after two edits");
  await waitForBuildListLength(1);
  const detailV3 = await (await apiGet(`/chat/builds/${buildIdA}`)).json();
  assert.equal(detailV3.build.version, 3);
  assert.equal(detailV3.build.versions.length, 3);
  assert.equal(mockState.lastEditTruncate, false, "native edits must send truncate:false");
  assert.ok(
    mockState.lastEditNumCtx >= 16384 && mockState.lastEditNumCtx <= 32768,
    `native edit num_ctx out of bounds: ${mockState.lastEditNumCtx}`,
  );

  // Refresh restore: same tab was on Build, so it reopens there on this site.
  await page.reload();
  await promptBox().waitFor();
  await assertHeadingVisible("Changed");
  assert.equal(await versionSelect().inputValue(), "3");

  // View older versions, then restore v2 as the new latest (v4).
  await versionSelect().selectOption("1");
  await assertHeadingVisible("Original");
  await assertSiteTextVisible("SecondaryOriginal");
  await versionSelect().selectOption("2");
  await assertHeadingVisible("Changed");
  const restored = page.waitForResponse(
    (r) => r.url().includes(`/chat/builds/${buildIdA}/restore`) && r.request().method() === "POST",
    { timeout: 30000 },
  );
  await button("Restore version 2").click();
  const restoreRes = await restored;
  assert.equal(restoreRes.ok(), true, `restore failed: ${restoreRes.status()}`);
  assert.equal((await restoreRes.json()).build?.version, 4);
  await assertHeadingVisible("Changed");
  assert.equal(await versionSelect().inputValue(), "4");

  // Failed edit: the saved preview stays put and a retry is offered.
  // (The retry itself is unit-tested; clicking it here would spend the
  // preview's 5-per-minute coding budget needed for the New build below.)
  await promptBox().fill("FAIL_EDIT try to break the heading");
  const failed = await submitViaAgentRun("Update site");
  assert.equal(failed.ok(), false, "FAIL_EDIT must fail");
  assert.equal((await failed.json()).code, "MODEL_UNAVAILABLE");
  await button("Retry update").waitFor();
  await assertHeadingVisible("Changed");
  await assertSiteTextVisible("UnrelatedAnchorText");
  assert.equal(await siteFrame().getByRole("heading", { name: "Broken", exact: true }).count(), 0);
  const detailAfterFail = await (await apiGet(`/chat/builds/${buildIdA}`)).json();
  assert.equal(detailAfterFail.build.version, 4, "failed edit must not save a version");

  // New build: blank composer, saved site untouched in the sidebar.
  await button("New build").first().click();
  await button("Generate").waitFor();
  assert.equal(await siteFrameCount(), 0, "New build must show no site");
  assert.equal(await page.getByRole("button", { name: TITLE_A, exact: true }).count(), 1);

  // Generate a second, deletable site through the same blank composer.
  await promptBox().fill(TITLE_B);
  const createdB = await submitViaAgentRun("Generate");
  assert.equal(createdB.ok(), true, `second generation failed: ${createdB.status()}`);
  const buildIdB = (await createdB.json()).buildId;
  assert.ok(buildIdB && buildIdB !== buildIdA);
  await assertHeadingVisible("Original");
  await waitForBuildListLength(2);

  // Deletion: confirm dialog removes the whole second website only.
  await page.getByRole("button", { name: `Delete website: ${TITLE_B}`, exact: true }).click({ force: true });
  await button("Delete website").click();
  await page.getByRole("button", { name: TITLE_B, exact: true }).waitFor({ state: "detached" });
  await waitForBuildListLength(1);
  assert.equal((await apiGet(`/chat/builds/${buildIdB}`)).status(), 404);
  assert.equal(await page.getByRole("button", { name: TITLE_A, exact: true }).count(), 1, "deleting site B must keep site A");

  // Account isolation: a second synthetic account sees none of this.
  const otherContext = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  try {
    const other = await otherContext.newPage();
    await other.goto(`${origin}/?as=second`);
    const otherList = await other.request.get(`${origin}/__rc3/chat/builds`);
    assert.equal(otherList.status(), 200);
    assert.deepEqual((await otherList.json()).builds, []);
    assert.equal((await other.request.get(`${origin}/__rc3/chat/builds/${buildIdA}`)).status(), 404);
    await other.getByRole("button", { name: "Build", exact: true }).click();
    await other.getByText("No saved builds", { exact: false }).waitFor();
    assert.equal(await other.locator('iframe[title="Site preview"]').count(), 0);
  } finally {
    await otherContext.close();
  }

  // Restart the preview on the same port (= same data directory), then
  // reopen the saved site in a fresh page of the same browser context.
  await page.close();
  page = null;
  await stopPreview(previewHandle);
  previewHandle = null;
  await waitPortFree();
  await waitForPreview(startPreview());
  page = attachPage(await browser.newPage({ viewport: { width: 1440, height: 900 } }));
  await page.goto(origin);
  await openBuild();
  await page.getByRole("button", { name: TITLE_A, exact: true }).click();
  await assertHeadingVisible("Changed");
  await assertSiteTextVisible("UnrelatedAnchorText");
  assert.equal(await versionSelect().inputValue(), "4", "restarted preview must reopen the latest saved version");
  const reopened = await apiGet(`/chat/builds/${buildIdA}`);
  assert.equal(reopened.status(), 200);
  assert.equal((await reopened.json()).build.version, 4);

  assert.ok(mockState.generations >= 2, `expected >=2 mock generations, got ${mockState.generations}`);
  assert.ok(mockState.edits >= 3, `expected >=3 mock edits, got ${mockState.edits}`);
  assert.deepEqual(pageErrors, []);
  console.log(
    `Verified generate, two edits (Changed + unrelated unchanged), one sidebar entry, refresh restore, ` +
    `older versions, restore, failed edit preserves preview, New build, deletion, account isolation, ` +
    `and restart reopen (build ${buildIdA} v4; mock generations=${mockState.generations}, edits=${mockState.edits}, ` +
    `num_ctx=${mockState.lastEditNumCtx}).`,
  );
  succeeded = true;
} catch (error) {
  if (page && !page.isClosed()) {
    try {
      console.error("Page text (tail):", (await page.locator("body").innerText()).slice(-1200));
    } catch { /* page already gone */ }
  }
  if (previewHandle) console.error("Preview output (tail):", previewHandle.output.slice(-2000));
  console.error("Kept smoke data directory for inspection:", dataDir);
  throw error;
} finally {
  try { await browser.close(); } catch { /* already closed */ }
  await stopPreview(previewHandle);
  mockServer.closeAllConnections?.();
  await new Promise((resolve) => mockServer.close(() => resolve()));
  if (succeeded) {
    // Only ever remove the directory this run created: exact per-port name.
    const expectedName = `workspace-preview-data-${previewPort}`;
    if (dataDir.endsWith(expectedName + "\\") || dataDir.endsWith(expectedName + "/")) {
      await rm(dataDir, { recursive: true, force: true });
    }
  }
}
