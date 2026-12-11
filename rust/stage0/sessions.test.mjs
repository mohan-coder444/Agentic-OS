import { test } from "node:test";
import assert from "node:assert/strict";
import { fixedToken, fixedSessions, loadJwt, noSidToken } from "./sessions.mjs";

const jwt = loadJwt();
const a = { ...fixedSessions().a, secret: "s" };

test("the same inputs give the same token", () => {
  assert.equal(fixedToken(a), fixedToken(a));
});

test("the token carries the session id and fixed times", () => {
  const p = jwt.verify(fixedToken(a), "s");
  assert.deepEqual([p.sid, p.iat, p.exp], ["rec-session-a", 1796947200, 1893456000]);
});

test("the no-sid token is A's token without a sid", () => {
  const p = jwt.verify(noSidToken("s"), "s");
  assert.equal("sid" in p, false);
  assert.deepEqual([p.userId, p.iat, p.exp], ["record-a", 1796947200, 1893456000]);
  assert.equal(noSidToken("s"), noSidToken("s"));
});
