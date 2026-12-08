import assert from "node:assert/strict";
import { request } from "node:http";
import { win32 } from "node:path";
import test from "node:test";
import { createStaticServer } from "./static-server.js";
import { fileURLToPath } from "node:url";

const idToken = "testheader.testclaims.testsignature";
const owner = {};

async function handoff(options = {}) {
  const { createBrowserSignIn } = await import("./browser-sign-in.js");
  let launched;
  const controller = createBrowserSignIn({
    port: 4321,
    openBrowser: async (url) => { launched = new URL(url); },
    ...options,
  });
  return { controller, state: () => launched.hash.slice(1), url: () => launched };
}

test("an unguessable fragment is consumed once, only for the pending sign-in", async () => {
  const { controller, state, url } = await handoff();
  const response = controller.start(owner);
  assert.equal(url().origin, "http://localhost:4321");
  assert.equal(url().pathname, "/desktop-sign-in.html");
  assert.equal(url().search, "");
  assert.match(state(), /^[A-Za-z0-9_-]{43}$/);
  const wrong = `${state()[0] === "A" ? "B" : "A"}${state().slice(1)}`;
  assert.equal(controller.complete({ state: wrong, idToken }), false);
  assert.equal(controller.complete({ state: state(), idToken: "" }), false);
  assert.equal(controller.complete({ state: state(), idToken }), true);
  assert.equal(controller.complete({ state: state(), idToken }), false);
  assert.deepEqual(await response, { ok: true, idToken });
});

test("a replacement invalidates old state and a cancel only affects its owner", async () => {
  const { controller, state } = await handoff();
  const first = controller.start(owner);
  const stale = state();
  const nextOwner = {};
  const second = controller.start(nextOwner);
  assert.notEqual(stale, state());
  assert.deepEqual(await first, { ok: false, code: "cancelled" });
  assert.equal(controller.complete({ state: stale, idToken }), false);
  assert.equal(controller.cancel(owner), false);
  assert.equal(controller.cancel(nextOwner), true);
  assert.equal(controller.complete({ state: state(), idToken }), false);
  assert.deepEqual(await second, { ok: false, code: "cancelled" });
});

test("a callback is refused once the initiating document is gone", async () => {
  const { controller, state } = await handoff();
  let documentAlive = true;
  const pending = controller.start(owner, () => documentAlive);
  documentAlive = false;
  assert.equal(controller.complete({ state: state(), idToken }), false);
  assert.deepEqual(await pending, { ok: false, code: "cancelled" });
});

test("expiry resolves pending IPC even if browser launch never resolves", async () => {
  const { controller, state } = await handoff({ ttlMs: 20 });
  const pending = controller.start(owner);
  const stale = state();
  assert.deepEqual(await pending, { ok: false, code: "expired" });
  assert.equal(controller.complete({ state: stale, idToken }), false);
  const hanging = await handoff({ ttlMs: 20, openBrowser: () => new Promise(() => {}) });
  assert.deepEqual(await hanging.controller.start(owner), { ok: false, code: "expired" });
});

test("browser launch failures are generic and can't cancel a newer attempt", async () => {
  let rejectFirst;
  let launched = 0;
  const { controller } = await handoff({
    openBrowser: () => {
      if (++launched === 1) return new Promise((_, reject) => { rejectFirst = reject; });
      return Promise.reject(new Error("internal detail"));
    },
  });
  const first = controller.start(owner);
  const second = controller.start(owner);
  rejectFirst(new Error("stale launch"));
  assert.deepEqual(await first, { ok: false, code: "cancelled" });
  assert.deepEqual(await second, { ok: false, code: "browser-unavailable" });
});

test("IPC authorizes only the exact app document in its own main frame", async () => {
  const { isSignInSender } = await import("./browser-sign-in.js");
  const appUrl = "http://localhost:4321/";
  const mainFrame = { url: appUrl };
  const sender = { mainFrame, isDestroyed: () => false, isCrashed: () => false };
  assert.equal(isSignInSender({ sender, senderFrame: mainFrame }, sender, appUrl), true);
  assert.equal(isSignInSender({ sender, senderFrame: { url: appUrl } }, sender, appUrl), false);
  assert.equal(isSignInSender({ sender: {}, senderFrame: mainFrame }, sender, appUrl), false);
  sender.isCrashed = () => true;
  assert.equal(isSignInSender({ sender, senderFrame: mainFrame }, sender, appUrl), false);
  sender.isCrashed = () => false;
  mainFrame.url = new URL("/desktop-sign-in.html", appUrl).href;
  assert.equal(isSignInSender({ sender, senderFrame: mainFrame }, sender, appUrl), false);
});

test("Windows Chrome receives one fixed loopback URL argument, without a shell", async () => {
  const { openSignInBrowser } = await import("./browser-sign-in.js");
  const chrome = win32.join("C:\\Program Files", "Google", "Chrome", "Application", "chrome.exe");
  const state = "X".repeat(43);
  const url = `http://localhost:4321/desktop-sign-in.html#${state}`;
  const calls = [];
  const options = {
    platform: "win32",
    env: { ProgramFiles: "C:\\Program Files", LOCALAPPDATA: ".\\relative" },
    isFile: (exe) => exe === chrome,
    startChrome: async (...args) => { calls.push(args); },
    openDefault: async (...args) => { calls.push(args); },
  };
  await openSignInBrowser(url, { port: 4321, ...options });
  assert.deepEqual(calls, [[chrome, [url]]]);
  calls.length = 0;
  await openSignInBrowser(url, {
    port: 4321, ...options, startChrome: async () => { throw new Error("not launchable"); },
  });
  assert.deepEqual(calls, [[url]]);
  calls.length = 0;
  await openSignInBrowser(url, { port: 4321, ...options, isFile: () => false });
  assert.deepEqual(calls, [[url]]);
  await assert.rejects(openSignInBrowser(`${url}?invalid`, { port: 4321, ...options }));
  assert.deepEqual(calls, [[url]]);
});

test("loopback callback enforces exact method, origin, host, path, type and size", async () => {
  const { createBrowserSignIn } = await import("./browser-sign-in.js");
  let complete;
  const rootDir = fileURLToPath(new URL("../frontend/dist", import.meta.url));
  const server = createStaticServer({ rootDir, port: 0, completeSignIn: (body) => complete(body) });
  await server.ready();
  let state;
  const controller = createBrowserSignIn({
    port: server.port,
    openBrowser: (url) => { state = new URL(url).hash.slice(1); },
  });
  complete = controller.complete;
  const pending = controller.start(owner);
  const callback = "/desktop-sign-in/complete";
  const send = ({ path = callback, method = "POST", headers = {}, body = JSON.stringify({ state, idToken }) } = {}) =>
    new Promise((resolve, reject) => {
      const req = request({
        host: "127.0.0.1",
        port: server.port,
        method,
        path,
        headers: {
          Host: `localhost:${server.port}`,
          Origin: server.url,
          "Content-Type": "application/json",
          "Content-Length": Buffer.byteLength(body),
          ...headers,
        },
      }, (res) => {
        res.resume();
        res.on("end", () => resolve(res));
      });
      req.on("error", reject);
      req.end(body);
    });
  try {
    for (const invalid of [
      { method: "GET", body: "" },
      { method: "OPTIONS", body: "" },
      { path: `${callback}?extra=1` },
      { headers: { Host: `127.0.0.1:${server.port}` } },
      { headers: { Origin: "http://localhost" } },
      { headers: { "Content-Type": "text/plain" } },
      { body: "x".repeat(8193) },
    ]) {
      const res = await send(invalid);
      assert.ok(res.statusCode >= 400);
      assert.equal(res.headers["access-control-allow-origin"], undefined);
      assert.equal(res.headers["cache-control"], "no-store");
    }
    assert.equal((await send()).statusCode, 204);
    assert.equal((await send()).statusCode, 400);
    assert.deepEqual(await pending, { ok: true, idToken });
  } finally {
    controller.cancel(owner);
    await server.close();
  }
});
