import { randomUUID } from "node:crypto";

// Revocable sign-in sessions (spec §4.1). One record per sign-in, keyed
// session:<sid>; the JWT carries the sid. There is deliberately NO in-memory
// fallback: the gateway and the auth service are separate processes, so a
// per-process map would make sign-in and the session check disagree.
export const SESSION_TTL_SECONDS = 7 * 24 * 60 * 60;

const keyFor = (sid) => `session:${sid}`;

export function createSessionStore(client) {
  return {
    async create(userId) {
      if (!userId) throw new Error("A session needs a userId");
      const sid = randomUUID();
      const record = JSON.stringify({ userId: String(userId), createdAt: new Date().toISOString() });
      await client.set(keyFor(sid), record, "EX", SESSION_TTL_SECONDS);
      return sid;
    },
    async get(sid) {
      if (!sid) return null;
      const raw = await client.get(keyFor(sid));
      return raw ? JSON.parse(raw) : null;
    },
    async remove(sid) {
      if (!sid) return 0;
      return client.del(keyFor(sid));
    },
  };
}

let defaultStore = null;

// Lazy so REDIS_URL is read after the service's dotenv.config() has run.
export async function getSessionStore() {
  if (defaultStore) return defaultStore;
  const url = process.env.REDIS_URL;
  if (!url) throw new Error("REDIS_URL is not set: sessions need Redis");
  const { Redis } = await import("ioredis");
  const client = new Redis(url, { maxRetriesPerRequest: 2, connectTimeout: 3000 });
  client.on("error", (error) => console.warn("[sessions] Redis error:", error.message));
  defaultStore = createSessionStore(client);
  return defaultStore;
}
