import { test } from "node:test";
import assert from "node:assert/strict";
import crypto from "node:crypto";
import { requireServiceKey, SERVICE_KEY_HEADER } from "./requireServiceKey.mjs";

const KEY = "k".repeat(43);

function fakeRes() {
  const res = {
    statusCode: 200,
    body: undefined,
    status(code) {
      res.statusCode = code;
      return res;
    },
    json(payload) {
      res.body = payload;
      return res;
    },
  };
  return res;
}

function run(mw, { method = "GET", path = "/conversations", headers = {} } = {}) {
  const res = fakeRes();
  let nextCalled = false;
  mw({ method, path, headers }, res, () => {
    nextCalled = true;
  });
  return { res, nextCalled };
}

function assertForbidden(out) {
  assert.equal(out.nextCalled, false, "next() must not be called");
  assert.equal(out.res.statusCode, 403);
  assert.deepEqual(out.res.body, {
    message: "You are not allowed to do that.",
    code: "FORBIDDEN",
    retryable: false,
  });
}

test("the header name is x-nexus-service-key", () => {
  assert.equal(SERVICE_KEY_HEADER, "x-nexus-service-key");
});

test("no header -> 403 FORBIDDEN", () => {
  assertForbidden(run(requireServiceKey({ key: KEY })));
});

test("wrong key of the same length -> 403", () => {
  assertForbidden(run(requireServiceKey({ key: KEY }), {
    headers: { [SERVICE_KEY_HEADER]: "x".repeat(43) },
  }));
});

test("wrong key of a different length -> 403 (and does not throw)", () => {
  assertForbidden(run(requireServiceKey({ key: KEY }), {
    headers: { [SERVICE_KEY_HEADER]: "short" },
  }));
});

test("a header that is not a single string -> 403", () => {
  const mw = requireServiceKey({ key: KEY });
  assertForbidden(run(mw, { headers: { [SERVICE_KEY_HEADER]: [KEY, KEY] } }));
  assertForbidden(run(mw, { headers: { [SERVICE_KEY_HEADER]: 123 } }));
});

test("the right key -> next()", () => {
  const out = run(requireServiceKey({ key: KEY }), {
    headers: { [SERVICE_KEY_HEADER]: KEY },
  });
  assert.equal(out.nextCalled, true);
  assert.equal(out.res.body, undefined);
});

test("GET /api without a key -> next()", () => {
  const out = run(requireServiceKey({ key: KEY }), { path: "/api" });
  assert.equal(out.nextCalled, true);
});

test("only GET /api is open: POST /api without a key -> 403", () => {
  assertForbidden(run(requireServiceKey({ key: KEY }), { method: "POST", path: "/api" }));
});

test("key unset in env -> every non-/api request 403 (fail closed)", () => {
  const saved = process.env.NEXUS_SERVICE_KEY;
  delete process.env.NEXUS_SERVICE_KEY;
  try {
    const mw = requireServiceKey();
    assertForbidden(run(mw, { headers: { [SERVICE_KEY_HEADER]: KEY } }));
    assertForbidden(run(mw));
    assert.equal(run(mw, { path: "/api" }).nextCalled, true);
  } finally {
    if (saved === undefined) delete process.env.NEXUS_SERVICE_KEY;
    else process.env.NEXUS_SERVICE_KEY = saved;
  }
});

test("an explicitly empty key fails closed", () => {
  assertForbidden(run(requireServiceKey({ key: "" }), {
    headers: { [SERVICE_KEY_HEADER]: KEY },
  }));
});

test("comparison uses timingSafeEqual on equal-length buffers only", () => {
  const original = crypto.timingSafeEqual;
  const calls = [];
  crypto.timingSafeEqual = (a, b) => {
    calls.push([a, b]);
    return original(a, b);
  };
  try {
    const mw = requireServiceKey({ key: KEY });
    // Same length, wrong value: timingSafeEqual(a, b) with equal-length Buffers.
    assertForbidden(run(mw, { headers: { [SERVICE_KEY_HEADER]: "x".repeat(43) } }));
    assert.equal(calls.length, 1);
    assert.ok(Buffer.isBuffer(calls[0][0]) && Buffer.isBuffer(calls[0][1]));
    assert.equal(calls[0][0].length, calls[0][1].length);

    // Different length: refused without ever calling timingSafeEqual
    // (it would throw on unequal lengths).
    assertForbidden(run(mw, { headers: { [SERVICE_KEY_HEADER]: "short" } }));
    assert.equal(calls.length, 1);

    // Right key: compared, equal, next().
    const out = run(mw, { headers: { [SERVICE_KEY_HEADER]: KEY } });
    assert.equal(out.nextCalled, true);
    assert.equal(calls.length, 2);
  } finally {
    crypto.timingSafeEqual = original;
  }
});
