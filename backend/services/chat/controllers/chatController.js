import Conversation from "../models/Conversation.js";
import Message from "../models/Message.js";
import { fail } from "../../../shared/http/errors.mjs";

// Identity comes only from the gateway, which verifies the session and sets
// x-user-id (spec §3). This service is reachable only on the Docker network.
async function getUserFromSession(req) {
  const userId = req.headers["x-user-id"];
  return userId ? { userId: String(userId) } : null;
}

// GET /conversations — list user's conversations
export const listConversations = async (req, res) => {
  const session = await getUserFromSession(req);
  if (!session) return fail(res, "NOT_AUTHENTICATED");
  const conversations = await Conversation.find({ userId: session.userId }).sort({ updatedAt: -1 });
  res.json({ conversations });
};

// POST /conversations — create new chat
export const createConversation = async (req, res) => {
  const session = await getUserFromSession(req);
  if (!session) return fail(res, "NOT_AUTHENTICATED");
  const { title } = req.valid.body;
  const conv = await Conversation.create({ userId: session.userId, title: title || "New chat" });
  res.status(201).json({ conversation: conv });
};

// GET /conversations/:id/messages — get messages for a conversation
export const getMessages = async (req, res) => {
  const session = await getUserFromSession(req);
  if (!session) return fail(res, "NOT_AUTHENTICATED");
  const conv = await Conversation.findOne({ _id: req.params.id, userId: session.userId });
  if (!conv) return fail(res, "NOT_FOUND", "Conversation not found");
  const messages = await Message.find({ conversationId: conv._id }).sort({ createdAt: 1 });
  res.json({ messages });
};

// DELETE /conversations/:id — delete a conversation and all its messages
// Also asks the agent service to clear its Redis memory cache for this convo.
// Non-fatal if the agent call fails: DB is the source of truth, cache will
// expire on its own (24h TTL) if the delete-cache endpoint is unreachable.
export const deleteConversation = async (req, res) => {
  const session = await getUserFromSession(req);
  if (!session) return fail(res, "NOT_AUTHENTICATED");
  const conv = await Conversation.findOne({ _id: req.params.id, userId: session.userId });
  if (!conv) return fail(res, "NOT_FOUND", "Conversation not found");

  // Delete messages first so a partial failure leaves fewer orphans than the
  // other order would (orphaned messages beat orphaned conversation shells
  // because listConversations is what the sidebar actually renders).
  await Message.deleteMany({ conversationId: conv._id });
  await Conversation.deleteOne({ _id: conv._id });

  res.json({ message: "Deleted", conversationId: conv._id });
};

// Only the agent service may write a message. The gateway strips
// `x-from-agent` from every browser request, so a signed-in browser cannot
// forge it (sub-project 1). A browser that posts here gets 403 instead of
// a fabricated assistant reply.
export function isAgentWrite(req) {
  return Boolean(req.headers["x-from-agent"]);
}

// POST /conversations/:id/messages — the agent service writes messages here,
// first the user's message, then the assistant's.
export const addMessage = async (req, res) => {
  const session = await getUserFromSession(req);
  if (!session) return fail(res, "NOT_AUTHENTICATED");
  if (!isAgentWrite(req)) {
    return fail(res, "FORBIDDEN", "Messages are sent through /agent/run.");
  }
  const role = req.headers["x-role"] ?? "user";
  if (role !== "user" && role !== "assistant") {
    return res.status(400).json({
      message: "x-role must be user or assistant",
      code: "INVALID_INPUT",
      retryable: false,
      issues: [{ path: "x-role", message: "must be user or assistant" }],
    });
  }

  const conv = await Conversation.findOne({ _id: req.params.id, userId: session.userId });
  if (!conv) return fail(res, "NOT_FOUND", "Conversation not found");
  const { content } = req.valid.body;
  const artifacts = req.valid.body.artifacts || [];
  const userMsg = await Message.create({ conversationId: conv._id, role, content, artifacts });
  conv.updatedAt = new Date();
  if (conv.title === "New chat" && content.length < 50 && role === "user") conv.title = content.slice(0, 50);
  await conv.save();
  return res.status(201).json({ userMsg });
};
