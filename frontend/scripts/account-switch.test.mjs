import test from "node:test";
import assert from "node:assert/strict";
import * as session from "../src/store.js";
import { setUserData, clearUserData } from "../src/slices/userSlice.js";
import { addConversation, addMessages } from "../src/slices/chatSlice.js";
import { addBuild } from "../src/slices/builderSlice.js";
const { store } = session;

test("switching accounts or signing out clears cached replies and website files", () => {
  store.dispatch(setUserData({ _id: "first" }));
  for (const action of [setUserData({ _id: "second" }), clearUserData()]) {
    store.dispatch(addConversation({ _id: "thread" }));
    store.dispatch(addMessages({ conversationId: "thread", assistantMsg: { content: "private reply" } }));
    store.dispatch(addBuild({ _id: "build", files: [{ name: "index.html", content: "private site" }] }));
    store.dispatch(action);
    const { chat, builder } = store.getState();
    assert.equal(chat.activeId, null);
    assert.deepEqual(chat.messages, {});
    assert.deepEqual(builder.buildsById, {});
    assert.equal(builder.activeBuildId, null);
  }
});

test("late replies from a previous owner cannot repopulate the new account", () => {
  store.dispatch(setUserData({ _id: "first" }));
  const send = session.dispatchForOwner("first");
  send(addConversation({ _id: "valid" }));
  assert.equal(store.getState().chat.activeId, "valid");
  store.dispatch(setUserData({ _id: "second" }));
  send(addConversation({ _id: "stale" }));
  assert.equal(store.getState().chat.activeId, null);
});
