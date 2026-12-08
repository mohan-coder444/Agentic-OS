import redis from "../../../shared/redis/redis.js";

export const MAX_HISTORY_MESSAGES = 20;

// Old conversation-only keys have no proven owner. Leave them to expire.
const memoryKey = (conversationId, userId) =>
  `agent:conversation:v2:${JSON.stringify([userId, conversationId.toLowerCase()])}`;

// Cache operations only. The caller must establish ownership with chat first.
export const getMemory = async (conversationId, userId) => {
  if (!conversationId || !userId) return null;
  try {
    const cached = await redis.getSession(memoryKey(conversationId, userId));
    const messages = typeof cached === "string" ? JSON.parse(cached) : cached;
    if (Array.isArray(messages)) return messages.slice(-MAX_HISTORY_MESSAGES);
  } catch {
    // Treat an unavailable cache as a miss; chat is authoritative.
  }
  return null;
};

export const setMemory = async (conversationId, userId, messages) => {
  if (!conversationId || !userId) return;
  try {
    await redis.setSession(
      memoryKey(conversationId, userId),
      messages.slice(-MAX_HISTORY_MESSAGES),
      86400
    );
  } catch {
    console.warn("[agent] failed to update conversation cache");
  }
};

export const invalidateMemory = async (conversationId, userId) => {
  if (!conversationId || !userId) return;
  try {
    await redis.deleteSession(memoryKey(conversationId, userId));
  } catch {
    console.warn("[agent] failed to invalidate conversation cache");
  }
};

export const addMessage = async (conversationId, userId, role, content, fallback) => {
  if (!conversationId || !userId) return;
  const messages = (await getMemory(conversationId, userId)) ?? fallback;
  await setMemory(conversationId, userId, [...messages, { role, content }]);
};
