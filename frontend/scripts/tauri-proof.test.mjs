// Pure-part tests for the Tauri proof adapter (frontend/scripts/tauri-proof.mjs).
import test from "node:test";
import assert from "node:assert/strict";
import { join } from "node:path";
import {
  buildChildEnv,
  pickFreePort,
  realProfileVerdict,
  selectProfileProcessIds,
} from "./tauri-proof.mjs";

const profile = join("C:\\Temp", "nexus-attendance-a-test");

test("child env keeps data inside the profile and CDP only in the child env", () => {
  const beforeCdp = process.env.WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS;
  const env = buildChildEnv(profile, 12345, {
    PATH: "C:\\Windows\\system32;C:\\tools",
    APPDATA: "C:\\Users\\real\\AppData\\Roaming",
    LOCALAPPDATA: "C:\\Users\\real\\AppData\\Local",
    SystemRoot: "C:\\Windows",
  });
  assert.equal(env.NEXUS_USER_DATA, profile);
  assert.equal(env.APPDATA, join(profile, "appdata"));
  assert.equal(env.LOCALAPPDATA, join(profile, "localappdata"));
  assert.equal(env.PATH, "C:\\Windows\\system32;C:\\tools");
  assert.equal(env.SystemRoot, "C:\\Windows");
  assert.match(env.WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS, /--remote-debugging-port=12345/);
  // The parent process environment must not gain the debugging flag.
  assert.equal(process.env.WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS, beforeCdp);
  // The real APPDATA value must not survive under any casing.
  const appdataKeys = Object.keys(env).filter((k) => k.toLowerCase() === "appdata");
  assert.deepEqual(appdataKeys, ["APPDATA"]);
});

test("profile-scoped filtering selects only lines naming this profile", () => {
  const lines = [
    `500\t"C:\\Program Files\\msedgewebview2.exe" --user-data-dir=${profile}\\webview2 --flag`,
    `501\t"C:\\Program Files (x86)\\Microsoft\\Edge\\msedgewebview2.exe" --user-data-dir=C:\\Other\\Edge`,
    `502\t"C:\\Program Files\\Google\\Chrome\\chrome.exe"`,
    `503\tmsedgewebview2.exe --user-data-dir=${profile.toUpperCase()}\\webview2`,
    ``,
  ];
  assert.deepEqual(selectProfileProcessIds(lines, profile), [500, 503]);
});

test("profile-scoped filtering accepts fixture objects and never picks unrelated webview2", () => {
  const entries = [
    { pid: 600, commandLine: `msedgewebview2.exe --user-data-dir=${profile}\\webview2` },
    { pid: 601, commandLine: "msedgewebview2.exe --user-data-dir=C:\\Teams\\webview2" },
    { pid: 602, name: "msedgewebview2.exe", commandLine: "" },
  ];
  assert.deepEqual(selectProfileProcessIds(entries, profile), [600]);
});

test("realProfileVerdict fails a changed real profile in Tauri mode only", () => {
  assert.equal(realProfileVerdict({ tauri: true, before: 100, after: 200 }), "fail");
  assert.equal(realProfileVerdict({ tauri: true, before: 100, after: 100 }), "ok");
  assert.equal(realProfileVerdict({ tauri: true, before: 0, after: 123 }), "fail");
  assert.equal(realProfileVerdict({ tauri: true, before: 0, after: 0 }), "ok");
  assert.equal(realProfileVerdict({ tauri: false, before: 100, after: 200 }), "note");
  assert.equal(realProfileVerdict({ tauri: false, before: 100, after: 100 }), "ok");
});

test("CDP port picking returns different free ports", async () => {
  const a = await pickFreePort();
  const b = await pickFreePort();
  assert.ok(a > 0 && b > 0);
  assert.notEqual(a, b);
});
