import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";

test("authentication and session-store refusals do not mark the prompt stored", () => {
  for (const [status, code] of [[401, "NOT_AUTHENTICATED"], [503, "SERVICE_UNAVAILABLE"]]) {
    assert.equal(describeAgentError({ response: { status, data: { code } } }).stored, false);
  }
});
import { describeAgentError } from "../src/agentError.js";

const fromServer = (status, data) => ({ response: { status, data } });

test("Chat retries keep skipping the write once a failed attempt stored the prompt", async () => {
  const rateLimit = fromServer(429, { code: "RATE_LIMITED", retryable: true, resetIn: 42 });
  const modelFailure = fromServer(503, { code: "MODEL_UNAVAILABLE", retryable: true });
  const serviceFailure = fromServer(503, { code: "SERVICE_UNAVAILABLE", retryable: true });
  const attemptContext = { skills: [{ name: "Format", body: "Keep it short." }] };
  const errors = { c1: { ...describeAgentError(rateLimit), prompt: "Hello", agent: "chat", workspaceContext: attemptContext } };
  const retries = [];
  const contexts = [];
  const workspaceContext = { skills: [{ name: "Changed", body: "Use another format." }] };
  let nextFailure;

  // Run the component's handler with a fake API and store, without rendering JSX.
  const source = readFileSync(new URL("../src/components/Chat.jsx", import.meta.url), "utf8");
  const handler = source.match(/^  const handleRetry = .*?^  };/ms)[0];
  const handleRetry = runInNewContext(`${handler}\nhandleRetry`, {
    activeId: "c1",
    errors,
    workspaceContext,
    api: { post: async (_, body) => { retries.push(body.retry); contexts.push(body.workspaceContext); throw nextFailure; } },
    dispatch: ({ conversationId, error }) => { errors[conversationId] = error; },
    setError: (payload) => payload,
    setSending: () => {},
    toast: { error: () => {} },
    describeAgentError,
  });
  for (const failure of [rateLimit, modelFailure, rateLimit, serviceFailure, { message: "Network Error" }, rateLimit]) {
    nextFailure = failure;
    await handleRetry();
  }
  assert.deepEqual(retries, [undefined, undefined, true, true, true, true]);
  assert.deepEqual(contexts, Array(6).fill(attemptContext));
});

test("a typed 503 is retryable and keeps the server's message", () => {
  const out = describeAgentError(fromServer(503, {
    message: "No coding model is available right now.",
    code: "MODEL_UNAVAILABLE",
    retryable: true,
  }));
  assert.equal(out.text, "No coding model is available right now.");
  assert.equal(out.retryable, true);
  assert.equal(out.code, "MODEL_UNAVAILABLE");
  assert.equal(out.status, 503);
  // A 503 means the agent had already stored the prompt before it ran.
  assert.equal(out.stored, true);
});

test("a validation refusal shows the specific issue instead of 'Invalid input'", () => {
  const out = describeAgentError(fromServer(400, {
    message: "Invalid input", code: "INVALID_INPUT", retryable: false,
    issues: [{ path: "workspaceContext", message: "PDF, slide and image agents can't use selected skills or a tool result." }],
  }));
  assert.equal(out.text, "PDF, slide and image agents can't use selected skills or a tool result.");
  assert.equal(out.stored, false);
});

test("a 400 is not retryable and stored nothing", () => {
  const out = describeAgentError(fromServer(400, {
    message: "Invalid input",
    code: "INVALID_INPUT",
    retryable: false,
  }));
  assert.equal(out.retryable, false);
  assert.equal(out.code, "INVALID_INPUT");
  assert.equal(out.stored, false);
});

test("a rate limit keeps its wait time and stored nothing", () => {
  const out = describeAgentError(fromServer(429, {
    message: "Too many requests.",
    code: "RATE_LIMITED",
    retryable: true,
    resetIn: 42,
  }));
  assert.equal(out.retryable, true);
  assert.equal(out.resetIn, 42);
  assert.equal(out.text, "Too many requests. (wait 42s)");
  // The limiter runs before the store, so a retry must save the prompt.
  assert.equal(out.stored, false);
});

test("a rate limit whose message already names the wait does not repeat it", () => {
  const out = describeAgentError(fromServer(429, {
    message: "Rate limit exceeded for chat: 20 requests per minute. Try again in 42s.",
    code: "RATE_LIMITED",
    retryable: true,
    resetIn: 42,
  }));
  assert.equal(out.text, "Rate limit exceeded for chat: 20 requests per minute. Try again in 42s.");
  assert.equal(out.text.match(/42s/g).length, 1);
});

test("a 413 with no body names the size problem", () => {
  const out = describeAgentError(fromServer(413, undefined));
  assert.equal(out.text, "That request was too large.");
  assert.equal(out.retryable, false);
  // The body parser refuses before the route runs, so nothing was stored.
  assert.equal(out.stored, false);
});

test("a gateway fault with no body is retryable and stored the prompt", () => {
  const out = describeAgentError(fromServer(502, undefined));
  assert.equal(out.text, "The service answered badly. Try again.");
  assert.equal(out.retryable, true);
  // A gateway fault is what a broken answer to a stored prompt looks like.
  assert.equal(out.stored, true);
});

test("a gateway timeout is retryable and does not store twice", () => {
  const out = describeAgentError(fromServer(504, undefined));
  assert.equal(out.retryable, true);
  assert.equal(out.stored, true);
});

test("a 403 stores nothing but a 404 was thrown after the store", () => {
  const forbidden = describeAgentError(fromServer(403, { code: "FORBIDDEN", retryable: false }));
  assert.equal(forbidden.retryable, false);
  // The direct-message guard answers before any write.
  assert.equal(forbidden.stored, false);

  const missing = describeAgentError(fromServer(404, { code: "FILE_NOT_FOUND", retryable: false }));
  assert.equal(missing.retryable, false);
  // FILE_NOT_FOUND is thrown inside the agent run, after the prompt was saved.
  assert.equal(missing.stored, true);
});

test("a network failure with no response is retryable and stored nothing", () => {
  const out = describeAgentError({ message: "Network Error" });
  assert.equal(out.text, "Network Error");
  assert.equal(out.retryable, true);
  // The request may never have reached the agent, so the retry must store.
  assert.equal(out.stored, false);
});

test("a response with no body still produces a usable message", () => {
  const out = describeAgentError(fromServer(500, undefined));
  assert.equal(out.text, "Something went wrong.");
  assert.equal(out.retryable, false);
  assert.equal(out.stored, true);
});
