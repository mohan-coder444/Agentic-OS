import { test } from "node:test";
import assert from "node:assert/strict";
import { installSessionInterceptor } from "../src/sessionInterceptor.js";

function fakeApi() {
  const api = { interceptors: { response: { use(onOk, onError) { api.onError = onError; return 7; } } } };
  return api;
}
const errorFor = (status, url) => ({ response: { status }, config: { url } });

test("a 401 from a normal request signs the app out and still rejects", async () => {
  const api = fakeApi();
  let signedOut = 0;
  installSessionInterceptor(api, () => { signedOut += 1; });
  await assert.rejects(api.onError(errorFor(401, "/chat/conversations")));
  assert.equal(signedOut, 1);
});

test("the boot probe /auth/me does not trigger sign-out", async () => {
  const api = fakeApi();
  let signedOut = 0;
  installSessionInterceptor(api, () => { signedOut += 1; });
  await assert.rejects(api.onError(errorFor(401, "/auth/me")));
  assert.equal(signedOut, 0);
});

test("other errors, and network errors with no response, do not sign out", async () => {
  const api = fakeApi();
  let signedOut = 0;
  installSessionInterceptor(api, () => { signedOut += 1; });
  await assert.rejects(api.onError(errorFor(503, "/agent/run")));
  await assert.rejects(api.onError({ message: "Network Error", config: { url: "/chat/builds" } }));
  assert.equal(signedOut, 0);
});
