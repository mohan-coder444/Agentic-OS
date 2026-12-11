import { test } from "node:test";
import assert from "node:assert/strict";
import { fixedToken, fixedSessions, loadJwt } from "./sessions.mjs";

const jwt = loadJwt();
const a = { ...fixedSessions().a, secret: "s" };

test("the same inputs give the same token", () => {
  assert.equal(fixedToken(a), fixedToken(a));
});

test("the token carries the session id and fixed times", () => {
  const p = jwt.verify(fixedToken(a), "s");
  assert.deepEqual([p.sid, p.iat, p.exp], ["rec-session-a", 1796947200, 1893456000]);
});
