import { test } from "node:test";
import assert from "node:assert/strict";
import { chatSchemas } from "./schemas.js";

const ok = (schema, value) => {
  const result = schema.safeParse(value);
  assert.equal(result.success, true, JSON.stringify(result.error?.issues));
  return result.data;
};
const bad = (schema, value) => {
  const result = schema.safeParse(value);
  assert.equal(result.success, false, `expected ${JSON.stringify(value)} to be rejected`);
  return result.error.issues;
};

test("a new conversation with a title is accepted", () => {
  assert.equal(ok(chatSchemas.createConversation.body, { title: "New chat" }).title, "New chat");
});

test("a conversation with no title is accepted", () => {
  assert.equal(ok(chatSchemas.createConversation.body, {}).title, undefined);
});

test("an over-long conversation title is rejected", () => {
  assert.ok(bad(chatSchemas.createConversation.body, { title: "x".repeat(201) }).length > 0);
});

test("a malformed conversation id is rejected", () => {
  assert.ok(bad(chatSchemas.conversationId.params, { id: "not-an-id" }).length > 0);
});

test("a valid conversation id is accepted", () => {
  assert.equal(ok(chatSchemas.conversationId.params, { id: "6a909b8f7438323b11ae7603" }).id, "6a909b8f7438323b11ae7603");
});

test("a build prompt is accepted and a long one is rejected", () => {
  ok(chatSchemas.createBuild.body, { prompt: "build me a landing page" });
  assert.ok(bad(chatSchemas.createBuild.body, { prompt: "x".repeat(20001) }).length > 0);
});

test("a build file list over 50 items is rejected", () => {
  const files = Array.from({ length: 51 }, (_, i) => ({ name: `f${i}.html`, content: "x" }));
  assert.ok(bad(chatSchemas.createBuild.body, { prompt: "p", files }).length > 0);
});

test("a build file over 1,000,000 characters is rejected", () => {
  assert.ok(bad(chatSchemas.createBuild.body, { prompt: "p", files: [{ name: "a.html", content: "x".repeat(1000001) }] }).length > 0);
});

test("unknown keys are dropped from a build body", () => {
  const body = ok(chatSchemas.createBuild.body, { prompt: "p", userId: "attacker" });
  assert.equal(body.userId, undefined);
});

// The message route is agent-only (§3.4), but the spec still bounds what the
// agent may store (§4.2 row 2): content 1-1,000,000 and artifact limits.
test("a message body with content is accepted", () => {
  assert.equal(ok(chatSchemas.addMessage.body, { content: "hello" }).content, "hello");
});

test("a message body with no content is rejected", () => {
  assert.ok(bad(chatSchemas.addMessage.body, {}).length > 0);
});

test("a message over 1,000,000 characters is rejected", () => {
  assert.ok(bad(chatSchemas.addMessage.body, { content: "x".repeat(1000001) }).length > 0);
});

test("more than 10 artifacts is rejected", () => {
  const artifacts = Array.from({ length: 11 }, () => ({ id: 1, type: "project", files: [] }));
  assert.ok(bad(chatSchemas.addMessage.body, { content: "c", artifacts }).length > 0);
});

test("a message artifact over 1,000,000 characters is rejected", () => {
  const artifacts = [{ id: 1, type: "project", files: [{ name: "a.html", content: "x".repeat(1000001) }] }];
  assert.ok(bad(chatSchemas.addMessage.body, { content: "c", artifacts }).length > 0);
});
