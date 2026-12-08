import { test } from "node:test";
import assert from "node:assert/strict";
import { authSchemas } from "./schemas.js";

test("a google id token is accepted", () => {
  // The brief's line reads `authSchemas.googleLogin.body.idToken`; `body` is a
  // schema, not a parsed value, so the token is only reachable through a parse.
  const result = authSchemas.googleLogin.body.safeParse({ idToken: "abc.def.ghi" });
  assert.equal(result.success, true, JSON.stringify(result.error?.issues));
  assert.equal(result.data.idToken, "abc.def.ghi");
});

test("a missing id token is rejected", () => {
  const result = authSchemas.googleLogin.body.safeParse({});
  assert.equal(result.success, false);
});

test("an over-long id token is rejected", () => {
  const result = authSchemas.googleLogin.body.safeParse({ idToken: "x".repeat(8193) });
  assert.equal(result.success, false);
});
