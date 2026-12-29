// The desktop bridge's link guard, run from the real bridge.js in headless Chrome.
// The app page is answered by the test itself, so nothing binds or reaches port
// 4321. The "other program" is a second loopback listener on an ephemeral port.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { after, before, test } from "node:test";
import { chromium } from "playwright";

const APP = "http://localhost:4321";
const bridge = await readFile(new URL("../../desktop/src-tauri/src/bridge.js", import.meta.url), "utf8");

let browser, other, away;
const hits = [];

before(async () => {
  other = createServer((request, response) => {
    hits.push({ url: request.url, cookie: request.headers.cookie ?? "" });
    response.writeHead(200, { "content-type": "application/octet-stream" }).end("x");
  });
  await new Promise((resolve) => other.listen(0, "127.0.0.1", resolve));
  away = `http://localhost:${other.address().port}`;
  browser = await chromium.launch({
    channel: process.env.LINK_GUARD_CHANNEL ?? "chrome",
    args: [
      "--host-resolver-rules=MAP localhost:4321 ~NOTFOUND, MAP * ~NOTFOUND, EXCLUDE localhost",
      // The test answers the app page itself, so Chrome cannot tell that it is
      // local, and would refuse its requests to loopback for that reason alone.
      "--disable-features=LocalNetworkAccessChecks",
    ],
  });
});

after(async () => {
  await browser?.close();
  other?.close();
});

async function open(body) {
  const context = await browser.newContext();
  await context.addCookies([{ name: "sessionId", value: "synthetic", domain: "localhost", path: "/", sameSite: "Lax" }]);
  await context.route(`${APP}/**`, (route) =>
    route.fulfill({ contentType: "text/html", body: route.request().url() === `${APP}/` ? body : "<p>app" }),
  );
  // Stands in for the shell, which hands a new window to the system browser.
  await context.addInitScript(() => {
    window.opened = [];
    window.open = (url) => void window.opened.push(url);
    window.addEventListener("contextmenu", (event) => (window.menuCancelled = event.defaultPrevented));
  });
  await context.addInitScript(bridge);
  const page = await context.newPage();
  const seen = { popups: 0, downloads: 0 };
  context.on("page", () => (seen.popups += 1));
  page.on("download", () => (seen.downloads += 1));
  await page.goto(`${APP}/`);
  hits.length = 0;
  return { context, page, seen };
}

// Long enough for a download to arrive; one from a rewritten page is slow.
const settle = (page) => page.waitForTimeout(1500);

const GESTURES = {
  click: (link) => link.click(),
  "Alt+click": (link) => link.click({ modifiers: ["Alt"] }),
  "Ctrl+click": (link) => link.click({ modifiers: ["Control"] }),
  "Shift+click": (link) => link.click({ modifiers: ["Shift"] }),
  "middle click": (link) => link.click({ button: "middle" }),
  Enter: (link) => link.press("Enter"),
  "Alt+Enter": (link) => link.press("Alt+Enter"),
};

test("a link away from the app opens once and sends nothing from the webview", async () => {
  for (const [name, gesture] of Object.entries(GESTURES)) {
    for (const target of ["", ' target="_blank" rel="noreferrer"']) {
      const { context, page, seen } = await open(`<p><a id="l" href="${away}/r"${target}><b>report</b></a></p>`);
      await gesture(page.locator("#l"));
      await settle(page);
      const label = `${name}${target && " on a _blank link"}`;
      assert.deepEqual(hits, [], label);
      assert.deepEqual(await page.evaluate(() => window.opened), [`${away}/r`], label);
      assert.deepEqual(seen, { popups: 0, downloads: 0 }, label);
      assert.equal(page.url(), `${APP}/`, label);
      await context.close();
    }
  }
});

test("https, protocol-relative and SVG links are handled the same way", async () => {
  const { context, page } = await open(
    `<a id="a" href="https://elsewhere.invalid/r">a</a> <a id="b" href="//elsewhere.invalid/b">b</a>
     <svg width="80" height="40"><a id="c" xlink:href="${away}/svg"><text x="2" y="20">node</text></a></svg>`,
  );
  for (const id of ["a", "b", "c"]) await page.locator(`#${id}`).click({ modifiers: ["Alt"] });
  await settle(page);
  assert.deepEqual(hits, []);
  assert.deepEqual(await page.evaluate(() => window.opened), [
    "https://elsewhere.invalid/r",
    "http://elsewhere.invalid/b",
    `${away}/svg`,
  ]);
  await context.close();
});

test("there is no context menu, so no Save link as, on a link away from the app", async () => {
  const { context, page } = await open(
    `<a id="out" href="${away}/r"><b>out</b></a> <a id="in" href="/in">in</a> <p id="text">text</p>`,
  );
  for (const [id, cancelled] of [["out", true], ["in", false], ["text", false]]) {
    await page.locator(`#${id}`).click({ button: "right" });
    assert.equal(await page.evaluate(() => window.menuCancelled), cancelled, id);
  }
  assert.deepEqual(await page.evaluate(() => window.opened), []);
  await context.close();
});

test("blob, data and app links keep working", async () => {
  const { context, page } = await open(
    `<button id="blob">blob</button> <a id="data" download="d.txt" href="data:text/plain,d">data</a>
     <a id="in" href="/in">in</a>
     <script>
       document.getElementById("blob").onclick = () => {
         const a = document.createElement("a");
         a.href = URL.createObjectURL(new Blob(["b"]));
         a.download = "b.txt";
         document.body.appendChild(a);
         a.click();
         a.remove();
       };
     </script>`,
  );
  for (const id of ["blob", "data"]) {
    const download = page.waitForEvent("download");
    await page.locator(`#${id}`).click();
    await download;
  }
  // Edge opens its own downloads page, so count what the guard opened instead.
  assert.deepEqual(await page.evaluate(() => window.opened), []);
  await page.locator("#in").click();
  await page.waitForURL(`${APP}/in`);
  await context.close();
});

test("an Alt+click in a sandboxed preview sends no cookie", async () => {
  // The same sandbox the artifact and build previews use.
  const preview = `<a id=link href="${away}/link">link</a>
    <form action="${away}/form" method=post><input id=field name=q><button id=submit>go</button></form>
    <div id=shadow></div><a id=plain href="${away}/plain">plain</a>
    <script>shadow.attachShadow({mode:"closed"}).innerHTML = '<a href="${away}/shadow">shadow</a>'</script>`;
  const { context, page, seen } = await open(
    `<iframe sandbox="allow-scripts allow-forms" style="width:500px;height:200px" srcdoc='${preview.replaceAll("'", "&#39;")}'></iframe>`,
  );
  const frame = page.frameLocator("iframe");
  for (const id of ["link", "submit", "shadow"]) {
    await frame.locator(`#${id}`).click({ modifiers: ["Alt"] });
    await settle(page);
    assert.deepEqual(hits, [], id);
  }
  await frame.locator("#field").press("Alt+Enter");
  await settle(page);
  assert.deepEqual(hits, [], "Alt+Enter in a form");
  assert.equal(seen.downloads, 0);
  // The preview's own links still work, and reach another port without the cookie.
  await frame.locator("#plain").click();
  await settle(page);
  assert.deepEqual(hits, [{ url: "/plain", cookie: "" }]);
  await context.close();
});

// The preview sandbox, with the given page in it.
const framed = (html) =>
  `<iframe sandbox="allow-scripts allow-forms" style="width:500px;height:200px" srcdoc='${html.replaceAll("&", "&amp;").replaceAll("'", "&#39;")}'></iframe>`;

async function menuCancelled(page, locator) {
  const frame = page.frames()[1];
  await frame.evaluate(() => {
    window.menuCancelled = undefined;
    window.addEventListener("contextmenu", (event) => (window.menuCancelled = event.defaultPrevented));
  });
  await locator.click({ button: "right" });
  return frame.evaluate(() => window.menuCancelled);
}

test("a preview that rewrites itself keeps the guard", async () => {
  const link = `<a id=l href="${away}/rewritten">report</a>`;
  const rewrites = {
    open: "document.open(); document.write(a); document.write(b); document.close()",
    write: "document.write(a); document.write(b); document.close()",
    writeln: "document.writeln(a); document.writeln(b); document.close()",
  };
  for (const [name, rewrite] of Object.entries(rewrites)) {
    const { context, page, seen } = await open(
      framed(`<body><script>setTimeout(() => {
        const a = ${JSON.stringify(link)}, b = "<p id=second>second</p>";
        ${rewrite};
      }, 50)</script>`),
    );
    const frame = page.frameLocator("iframe");
    // Both writes are still there, so the page behaves as it did.
    await frame.locator("#second").waitFor();
    await frame.locator("#l").click({ modifiers: ["Alt"] });
    await settle(page);
    assert.deepEqual(hits, [], name);
    assert.equal(seen.downloads, 0, name);
    assert.equal(await menuCancelled(page, frame.locator("#l")), true, name);
    await context.close();
  }
});

test("a preview has no context menu at all", async () => {
  // Neither link can be read from the click: one is in a closed shadow root,
  // the other gets its address from an SVG animation.
  const { context, page } = await open(
    framed(`<div id=shadow></div>
      <svg width="80" height="40"><a id=animated href="/in"><set attributeName="href" to="${away}/set"/><text x="2" y="20">node</text></a></svg>
      <p id=text>text</p>
      <script>shadow.attachShadow({mode:"closed"}).innerHTML = '<a href="${away}/shadow">shadow</a>'</script>`),
  );
  for (const id of ["shadow", "animated", "text"]) {
    assert.equal(await menuCancelled(page, page.frameLocator("iframe").locator(`#${id}`)), true, id);
  }
  await context.close();
});