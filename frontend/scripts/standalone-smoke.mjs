// Exercise the reviewed standalone templates outside the Nexus process.
// Write only the fixed file names and sources emitted by the trusted renderer.
import { chromium } from "playwright";
import assert from "node:assert/strict";
import { once } from "node:events";
import { spawn } from "node:child_process";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { validateDefinition } from "../../backend/services/agent/projects/definition.js";
import { renderFiles } from "../../backend/services/agent/projects/files.js";

const definition = validateDefinition({
  title: "Stock", fields: [
    { id: "item", label: "Item", type: "text" },
    { id: "quantity", label: "Quantity", type: "number" },
    { id: "status", label: "Status", type: "choice", options: ["Ready", "Sold"] },
  ], filterField: "status",
});
const directory = await mkdtemp(join(tmpdir(), "nexus-export-"));
const browser = await chromium.launch();
const page = await browser.newPage();
page.setDefaultTimeout(5000);
let child;
async function start() {
  child = spawn(process.execPath, ["server.js"], {
    cwd: directory, env: { PORT: "0" }, stdio: ["ignore", "pipe", "inherit"],
  });
  const [line] = await once(child.stdout, "data", { signal: AbortSignal.timeout(5000) });
  const url = String(line).match(/http:\/\/127\.0\.0\.1:\d+/)?.[0];
  assert.ok(url);
  await page.goto(url);
}
async function stop() {
  if (!child || child.exitCode !== null || child.signalCode) return;
  const closed = once(child, "exit");
  child.kill();
  await closed;
}
try {
  await mkdir(join(directory, "public"));
  for (const { name, content } of renderFiles(definition)) await writeFile(join(directory, name), content);
  await start();
  const row = page.getByText("Item: Synthetic <b>Atlas</b>", { exact: true });
  await page.getByLabel("Item", { exact: true }).fill("Synthetic <b>Atlas</b>");
  await page.getByLabel("Quantity", { exact: true }).fill("8");
  await page.locator('form select[name="status"]').selectOption("Ready");
  await page.getByRole("button", { name: "Add record" }).click();
  await row.waitFor();
  await page.locator("#filter").selectOption("Sold");
  await row.waitFor({ state: "hidden" });
  await stop();
  await start();
  await row.waitFor();
  await page.getByText("Quantity: 8", { exact: true }).waitFor();
  await page.getByRole("button", { name: "Delete" }).click();
  await row.waitFor({ state: "hidden" });
  console.log("Standalone browser form, literal text, filtering, restart, deletion passed.");
} finally {
  await stop();
  await browser.close();
  await rm(directory, { recursive: true, force: true });
}
