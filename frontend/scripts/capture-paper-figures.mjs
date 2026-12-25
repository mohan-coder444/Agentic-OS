// Captures reproducible implementation-evidence figures from the live Docker
// stack. It signs in as the local smoke user, drives real chat/build/Cookbook
// requests, writes only paper/figures/*.png, then removes the test records.
import { chromium } from "playwright";
import { mkdirSync } from "node:fs";
import { resolve } from "node:path";

const root = resolve(process.cwd(), "..");
const paperFigures = resolve(root, "paper", "figures");
mkdirSync(paperFigures, { recursive: true });

const { createTestSession } = await import("./test-session.mjs");
const session = await createTestSession({
  root,
  legacyRedis: true,
  userId: "paper-figure-user",
  name: "Nexus AI Demo",
  email: "demo@nexus.local",
});
const token = session.token;

const API = "http://localhost:8005";
const auth = { Cookie: `sessionId=${token}` };
const browser = await chromium.launch();
const context = await browser.newContext({
  viewport: { width: 1440, height: 900 },
  deviceScaleFactor: 2,
});
await context.addCookies([{ name: "sessionId", value: token, domain: "localhost", path: "/", httpOnly: true, sameSite: "Lax" }]);
const page = await context.newPage();

async function capture(name) {
  await page.screenshot({ path: resolve(paperFigures, `${name}.png`) });
  console.log(`captured ${name}`);
}

async function removeRecords() {
  try {
    const conversations = (await (await fetch(`${API}/chat/conversations`, { headers: auth })).json()).conversations || [];
    for (const conversation of conversations) {
      await fetch(`${API}/chat/conversations/${conversation._id}`, { method: "DELETE", headers: auth });
    }
    const builds = (await (await fetch(`${API}/chat/builds`, { headers: auth })).json()).builds || [];
    for (const build of builds) {
      await fetch(`${API}/chat/builds/${build._id}`, { method: "DELETE", headers: auth });
    }
  } catch (error) {
    console.warn(`cleanup failed: ${error.message}`);
  }
}

try {
  await page.goto("http://localhost:5173", { waitUntil: "domcontentloaded" });
  await page.waitForTimeout(2400);

  // Chat figure: a real request routes through the live provider chain.
  await page.getByRole("button", { name: /New chat/i }).first().click();
  await page.waitForTimeout(900);
  const composer = page.locator("textarea").first();
  await composer.fill("In two short bullet points, explain why a provider fallback chain helps a multi-agent system.");
  await composer.press("Enter");
  await page.waitForFunction(
    () => document.body.innerText.includes("provider") && document.querySelectorAll("textarea").length > 0,
    null,
    { timeout: 120000 }
  );
  await page.waitForTimeout(800);
  await capture("nexus-chat-live");

  // Build figure: a real coding-agent response and preview inside its sandbox.
  await page.getByRole("button", { name: "Build", exact: true }).first().click();
  await page.waitForTimeout(900);
  const buildPrompt = page.locator("textarea").first();
  await buildPrompt.fill(
    "Build a concise single-page landing page for a student coding club called Northstar. Use a dark editorial style, a strong heading, three benefits, and a join button."
  );
  await page.getByRole("button", { name: /Generate/i }).first().click();
  await page.waitForFunction(
    () => /preview|code/i.test(document.body.innerText) && !/Describe the website you want to build/i.test(document.body.innerText),
    null,
    { timeout: 240000 }
  );
  for (let attempt = 0; attempt < 40; attempt++) {
    const frames = page.frames().filter((frame) => frame !== page.mainFrame());
    const textLength = await Promise.all(
      frames.map((frame) => frame.evaluate(() => document.body?.innerText.trim().length || 0).catch(() => 0))
    );
    if (textLength.some(Boolean)) break;
    await page.waitForTimeout(250);
  }
  await capture("nexus-build-live");

  // Cookbook figure: actual device profile and ranked catalogue from the service.
  await page.getByRole("tab", { name: /Cookbook/i }).click();
  await page.waitForTimeout(1800);
  await page.getByRole("button", { name: /^Search$/ }).click();
  await page.waitForTimeout(5000);
  await capture("nexus-cookbook-live");
} finally {
  await browser.close();
  await removeRecords();
  await session.close();
}
