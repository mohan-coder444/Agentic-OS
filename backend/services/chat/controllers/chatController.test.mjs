import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { isAgentWrite, addMessage } from "./chatController.js";
import Conversation from "../models/Conversation.js";
import Message from "../models/Message.js";

test("a request without the agent header is not an agent write", () => {
  assert.equal(isAgentWrite({ headers: {} }), false);
});

test("a request with the agent header is an agent write", () => {
  assert.equal(isAgentWrite({ headers: { "x-from-agent": "true" } }), true);
});

test("the chat service no longer echoes the user", () => {
  // The service used to save "Echo: ... (wire LangChain here)" as an
  // assistant reply. This catches a reintroduction.
  const source = readFileSync(
    fileURLToPath(new URL("./chatController.js", import.meta.url)),
    "utf8"
  );
  assert.equal(source.includes("Echo:"), false, "the chat service echoes the user again");
  assert.equal(source.includes("wire LangChain"), false);
});

test("a browser request is refused before the conversation is read or a message is written", async () => {
  // The 403 is only worth anything if it lands first. Replace the two model
  // calls with tripwires: if either runs, the browser got far enough to write.
  const realFindOne = Conversation.findOne;
  const realCreate = Message.create;
  let lookedUp = false;
  let wrote = false;
  Conversation.findOne = async () => {
    lookedUp = true;
    return null;
  };
  Message.create = async () => {
    wrote = true;
    return {};
  };
  try {
    const req = {
      headers: { "x-user-id": "u1", "x-role": "" },
      params: { id: "6a909b8f7438323b11ae7603" },
      body: { content: "hello" },
    };
    const res = {
      statusCode: 0,
      body: null,
      status(code) {
        this.statusCode = code;
        return this;
      },
      json(body) {
        this.body = body;
        return this;
      },
    };

    await addMessage(req, res);

    assert.equal(res.statusCode, 403);
    assert.equal(res.body.code, "FORBIDDEN");
    assert.equal(lookedUp, false, "the conversation was read before the 403");
    assert.equal(wrote, false, "a message was written before the 403");
  } finally {
    Conversation.findOne = realFindOne;
    Message.create = realCreate;
  }
});

for (const role of ["admin", ""]) {
  test(`invalid x-role ${JSON.stringify(role)} is refused before any database call`, async (t) => {
    let lookedUp = false;
    let wrote = false;
    t.mock.method(Conversation, "findOne", async () => {
      lookedUp = true;
      return { _id: "c1", title: "New chat", save: async () => {} };
    });
    t.mock.method(Message, "create", async () => {
      wrote = true;
      return {};
    });
    const req = {
      headers: { "x-user-id": "u1", "x-from-agent": "true", "x-role": role },
      params: { id: "6a909b8f7438323b11ae7603" },
      body: { content: "hello" },
      valid: { body: { content: "hello" }, params: { id: "6a909b8f7438323b11ae7603" } },
    };
    const res = {
      statusCode: 0,
      body: null,
      status(code) {
        this.statusCode = code;
        return this;
      },
      json(body) {
        this.body = body;
        return this;
      },
    };

    await addMessage(req, res);

    assert.equal(res.statusCode, 400);
    assert.equal(res.body.code, "INVALID_INPUT");
    assert.equal(res.body.issues?.[0]?.path, "x-role");
    assert.equal(lookedUp, false, "the conversation was read with an invalid role");
    assert.equal(wrote, false, "a message was written with an invalid role");
  });
}
