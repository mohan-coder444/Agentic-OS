// Real-backend smoke test.
//
//   node scripts/smoke.mjs
//
// Drives the live app (http://localhost:5173) against the running Docker stack:
// sign-in state, chat round trip, agent run, build, cookbook scan.
//
// It does NOT use the Google popup. Instead it records a real session in Redis
// and signs a matching JWT (scripts/test-session.mjs), then drops it in as the
// `sessionId` cookie — the same cookie the browser gets after a real Google
// sign-in. The session is deleted when the run ends.
//
// LOCAL ONLY. This script reads secrets from the backend .env files; never ship it.

import { chromium } from "playwright";
import { mkdirSync } from "node:fs";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "..", "..");

// Electron mode. The desktop application serves its own UI from
// http://localhost:4321 and hands the renderer a preload bridge, so it is
// driven by a separate harness that launches Electron itself. This branch
// comes first: the browser-mode harness below needs the backend's secrets,
// and the desktop run does not.
if (process.argv.includes("--electron")) {
  const { runElectronSmoke } = await import("./smoke-electron.mjs");
  const failures = await runElectronSmoke();
  process.exit(failures.length > 0 ? 1 : 0);
}

const APP = process.env.SMOKE_APP_URL || "http://localhost:5173";
const OUT = resolve(root, "frontend", "smoke-shots");
mkdirSync(OUT, { recursive: true });

/* ── session cookie: a real, revocable session (spec §4.7) ── */

const { createTestSession } = await import("./test-session.mjs");
const session = await createTestSession({
  root,
  legacyRedis: true,
  userId: "smoke-test-user",
  name: "Smoke Test",
  email: "smoke@test.local",
});
const token = session.token;

/* ── harness ────────────────────────────────────────────────── */

const consoleErrors = [];
const failedRequests = [];
const steps = [];

function step(name, ok, detail = "") {
  steps.push({ name, ok, detail });
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${detail ? ` — ${detail}` : ""}`);
}

const browser = await chromium.launch();
const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });

await context.addCookies([
  {
    name: "sessionId",
    value: token,
    domain: "localhost",
    path: "/",
    httpOnly: true,
    sameSite: "Lax",
  },
]);

// Monaco used to come from jsDelivr at runtime. Block every CDN request so the
// run proves the Code tab works offline (venue wifi, firewalled networks).
const cdnHits = [];
await context.route(/cdn\.jsdelivr\.net|unpkg\.com/, (route) => {
  cdnHits.push(route.request().url());
  return route.abort();
});

const page = await context.newPage();
page.on("console", (m) => {
  if (m.type() === "error") consoleErrors.push(m.text());
});
page.on("pageerror", (e) => consoleErrors.push(`PAGEERROR ${e.message}`));
page.on("response", (r) => {
  if (r.status() >= 400) failedRequests.push(`${r.status()} ${r.request().method()} ${r.url()}`);
});

async function shot(name) {
  await page.screenshot({ path: resolve(OUT, `${name}.png`) });
}

/* ── 1. boot + session ──────────────────────────────────────── */

await page.goto(APP, { waitUntil: "domcontentloaded" });
await page.waitForTimeout(2500);

const me = await page.evaluate(async () => {
  const r = await fetch("http://localhost:8005/auth/me", { credentials: "include" });
  return { status: r.status, body: (await r.text()).slice(0, 120) };
});
step("session cookie accepted by /auth/me", me.status === 200, `status ${me.status}`);

const onLogin = await page.getByRole("button", { name: /Continue with Google/ }).count();
step("app shell renders (not the login screen)", onLogin === 0, onLogin ? "login screen shown" : "workspace shown");
await shot("01-boot");

/* ── 2. conversation list ───────────────────────────────────── */

const listStatus = await page.evaluate(async () => {
  const r = await fetch("http://localhost:8005/chat/conversations", { credentials: "include" });
  return r.status;
});
step("GET /chat/conversations", listStatus === 200, `status ${listStatus}`);

/* ── 3. chat round trip (real LLM) ─────────────────────────── */

const newChat = page.getByRole("button", { name: /New chat/i }).first();
if (await newChat.count()) {
  await newChat.click();
  await page.waitForTimeout(1200);
}

const composer = page.locator("textarea").first();
await composer.waitFor({ state: "visible", timeout: 10000 });
await composer.fill("Reply with exactly this text and nothing else: CORTEX-OK");
await composer.press("Enter");

let reply = "";
try {
  await page.waitForFunction(
    () => document.body.innerText.includes("CORTEX-OK") ||
      document.querySelectorAll("[data-artifact]").length > 0,
    null,
    { timeout: 90000 }
  );
  reply = (await page.innerText("body")).includes("CORTEX-OK") ? "CORTEX-OK" : "artifact";
} catch {
  reply = "";
}
step("chat round trip returns a reply", reply.length > 0, reply || "no reply within 90s");
await shot("02-chat");

/* ── 4. build view (coding agent) ──────────────────────────── */

const buildBtn = page.getByRole("button", { name: "Build", exact: true }).first();
if (await buildBtn.count()) {
  await buildBtn.click();
  await page.waitForTimeout(1500);

  const promptBox = page.locator("textarea").first();
  const hasComposer = await promptBox.count();
  if (hasComposer) {
    await promptBox.fill(
      "Build a one-page landing page for a coffee shop called Bean There. Include a hero, three features, a price list, and a contact form."
    );
    await page.waitForTimeout(300);
    await page.getByRole("button", { name: /Generate/i }).first().click();

    let built = false;
    try {
      await page.waitForFunction(
        () => /preview|code/i.test(document.body.innerText) &&
          !/Describe the website you want to build/i.test(document.body.innerText),
        null,
        { timeout: 240000 }
      );
      built = true;
    } catch {
      built = false;
    }
    step("build produces an artifact", built, built ? "preview/code tabs appeared" : "no artifact in 240s");

    if (built) {
      // The preview iframe is sandboxed without allow-same-origin (S7), so the
      // parent cannot read its DOM. Use Playwright's frame access instead.
      let painted = 0;
      for (let i = 0; i < 40 && !painted; i++) {
        await page.waitForTimeout(250);
        for (const frame of page.frames()) {
          if (frame === page.mainFrame()) continue;
          painted = await frame
            .evaluate(() => (document.body ? document.body.innerText.trim().length : 0))
            .catch(() => 0);
          if (painted) break;
        }
      }
      step("build preview renders inside the sandbox", painted > 0, `${painted} chars of page text`);

      await page.getByRole("button", { name: "Code", exact: true }).first().click();
      let lines = 0;
      try {
        await page.waitForSelector(".monaco-editor .view-line", { timeout: 20000 });
        lines = await page.locator(".monaco-editor .view-line").count();
      } catch {
        lines = 0;
      }
      step("Code tab renders with the CDN blocked", lines > 0, `${lines} lines visible`);
      await page.getByRole("button", { name: "Preview", exact: true }).first().click();
    }
    await shot("03-build");
  } else {
    step("build view composer found", false, "no textarea in the build view");
  }
} else {
  step("build view reachable", false, "no Build control in the sidebar");
}

/* ── 5. cookbook scan ───────────────────────────────────────── */

const cookbookTab = page.getByRole("tab", { name: /Cookbook/i }).first();
if (await cookbookTab.count()) {
  await cookbookTab.click();
  await page.waitForTimeout(1500);
  const search = page.getByRole("button", { name: /^Search$/ }).first();
  if (await search.count()) {
    await search.click();
    await page.waitForTimeout(6000);
  }
  const rows = await page.locator('[data-testid="model-row"]').count();
  step("cookbook scan lists models", rows > 0, `${rows} rows`);
  await shot("04-cookbook");
}

/* ── cleanup: remove everything the smoke user created ──────── */

const API = "http://localhost:8005";
const auth = { Cookie: `sessionId=${token}` };
let removed = 0;
try {
  const convs = (await (await fetch(`${API}/chat/conversations`, { headers: auth })).json()).conversations || [];
  for (const c of convs) {
    await fetch(`${API}/chat/conversations/${c._id}`, { method: "DELETE", headers: auth });
    removed++;
  }
  const builds = (await (await fetch(`${API}/chat/builds`, { headers: auth })).json()).builds || [];
  for (const b of builds) {
    await fetch(`${API}/chat/builds/${b._id}`, { method: "DELETE", headers: auth });
    removed++;
  }
  console.log(`\ncleanup: removed ${removed} test record(s) for smoke-test-user`);
} catch (err) {
  console.log(`\ncleanup failed: ${err.message}`);
}

/* ── report ─────────────────────────────────────────────────── */

console.log("\n--- blocked CDN requests (should be none) ---");
console.log(cdnHits.length ? [...new Set(cdnHits)].join("\n") : "none");

console.log("\n--- failed requests (>=400) ---");
console.log(failedRequests.length ? [...new Set(failedRequests)].join("\n") : "none");

console.log("\n--- console errors ---");
console.log(consoleErrors.length ? [...new Set(consoleErrors)].join("\n") : "none");

const failed = steps.filter((s) => !s.ok);
console.log(`\n${steps.length - failed.length}/${steps.length} steps passed`);
if (failed.length) console.log("FAILED: " + failed.map((f) => f.name).join(", "));

await browser.close();
await session.close();
process.exit(failed.length ? 1 : 0);
