import { test } from "node:test";
import assert from "node:assert/strict";
import { validate } from "./validate.mjs";

// A stand-in for a zod schema: the helper must only depend on safeParse,
// never on zod itself. `backend/shared` has no package.json, so importing
// zod here would break the Docker images.
function fakeSchema(check) {
  return {
    safeParse(value) {
      if (check(value)) return { success: true, data: value };
      return { success: false, error: { issues: [{ path: ["prompt"], message: "Required" }] } };
    },
  };
}

// A schema that transforms its input, like a zod `.transform()` or
// `z.coerce.number()` does.
function transformingSchema() {
  return {
    safeParse(value) {
      return { success: true, data: { ...value, coerced: true } };
    },
  };
}

function run(middleware, { body = {}, params = {}, query = {} } = {}) {
  return new Promise((resolvePromise) => {
    const req = { body, params, query };
    const res = {
      statusCode: 200,
      body: null,
      status(code) { this.statusCode = code; return this; },
      json(payload) { this.body = payload; resolvePromise({ res, req }); },
    };
    middleware(req, res, () => resolvePromise({ res, req, nexted: true }));
  });
}

test("a valid body passes through and lands on req.valid", async () => {
  const middleware = validate({ body: fakeSchema((v) => typeof v.prompt === "string") });
  const { res, req, nexted } = await run(middleware, { body: { prompt: "hello" } });
  assert.equal(nexted, true);
  assert.equal(res.statusCode, 200);
  assert.deepEqual(req.valid.body, { prompt: "hello" });
});

test("an invalid body is refused with 400 and the standard error shape", async () => {
  const middleware = validate({ body: fakeSchema(() => false) });
  const { res, nexted } = await run(middleware, { body: {} });
  assert.equal(nexted, undefined);
  assert.equal(res.statusCode, 400);
  assert.equal(res.body.code, "INVALID_INPUT");
  assert.equal(res.body.retryable, false);
  assert.equal(res.body.message, "Invalid input");
  assert.deepEqual(res.body.issues, [{ path: "prompt", message: "Required" }]);
});

test("params and query are validated too, each on its own part", async () => {
  const middleware = validate({
    params: fakeSchema((v) => typeof v.id === "string"),
    query: fakeSchema((v) => v.limit !== "abc"),
  });
  const { req, res, nexted } = await run(middleware, { params: { id: "x" }, query: { limit: "5" } });
  assert.equal(nexted, true);
  assert.deepEqual(req.valid.params, { id: "x" });
  assert.deepEqual(req.valid.query, { limit: "5" });
  assert.equal(res.statusCode, 200);
});

test("a failing query answers 400 without touching req.valid", async () => {
  const middleware = validate({ query: fakeSchema(() => false) });
  const { res, req, nexted } = await run(middleware, { query: { limit: "abc" } });
  assert.equal(nexted, undefined);
  assert.equal(res.statusCode, 400);
  assert.equal(req.valid, undefined);
});

test("only the validated parts appear on req.valid", async () => {
  const middleware = validate({ body: fakeSchema(() => true) });
  const { req } = await run(middleware, { body: { a: 1 } });
  assert.deepEqual(Object.keys(req.valid), ["body"]);
});

test("req.valid holds the parsed value, not the raw input", async () => {
  const middleware = validate({ body: transformingSchema() });
  const { res, req, nexted } = await run(middleware, { body: { prompt: "hello" } });
  assert.equal(nexted, true);
  assert.deepEqual(req.valid.body, { prompt: "hello", coerced: true });
  assert.notStrictEqual(req.valid.body, req.body);
});
