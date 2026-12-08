// Real, revocable sessions for test scripts (spec §4.7). Writes session:<sid>
// straight to Redis over the wire protocol, so the frontend gains no Redis
// dependency. LOCAL ONLY: reads secrets from the backend .env files.
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { createRequire } from "node:module";
import { randomUUID } from "node:crypto";
import net from "node:net";

export function readEnvValue(file, name) {
  const line = readFileSync(file, "utf8").split(/\r?\n/).find((l) => l.startsWith(`${name}=`));
  if (!line) throw new Error(`${name} not found in ${file}`);
  return line.slice(name.length + 1).trim();
}

function encode(args) {
  return `*${args.length}\r\n` + args.map((a) => {
    const s = String(a);
    return `$${Buffer.byteLength(s)}\r\n${s}\r\n`;
  }).join("");
}

// Sends AUTH plus the given commands and resolves with one reply line per
// command. Every command used here answers with a single line (+OK, :1, -ERR).
export function redisCommands(password, commands, { host = "127.0.0.1", port = 6379 } = {}) {
  const all = password ? [["AUTH", password], ...commands] : commands;
  return new Promise((resolvePromise, rejectPromise) => {
    const socket = net.createConnection({ host, port });
    let buffer = "";
    const replies = [];
    const timer = setTimeout(() => { socket.destroy(); rejectPromise(new Error("Redis did not answer within 5 s")); }, 5000);
    socket.on("connect", () => socket.write(all.map(encode).join("")));
    socket.on("data", (chunk) => {
      buffer += chunk.toString("utf8");
      let index;
      while ((index = buffer.indexOf("\r\n")) !== -1) {
        replies.push(buffer.slice(0, index));
        buffer = buffer.slice(index + 2);
      }
      if (replies.length >= all.length) {
        clearTimeout(timer);
        socket.end();
        resolvePromise(replies);
      }
    });
    socket.on("error", (error) => { clearTimeout(timer); rejectPromise(error); });
  });
}

export async function createTestSession({ root, userId, name, email, ttlSeconds = 3600 }) {
  const secret = readEnvValue(resolve(root, "backend", "services", "auth", ".env"), "JWT_SECRET");
  const password = readEnvValue(resolve(root, ".env"), "REDIS_PASSWORD");
  const require = createRequire(import.meta.url);
  const jwt = require(resolve(root, "backend", "services", "auth", "node_modules", "jsonwebtoken"));

  const sid = randomUUID();
  const key = `session:${sid}`;
  const record = JSON.stringify({ userId, createdAt: new Date().toISOString() });
  const replies = await redisCommands(password, [["SET", key, record, "EX", String(ttlSeconds)]]);
  const refused = replies.find((r) => r.startsWith("-"));
  if (refused) throw new Error(`Redis refused the test session: ${refused.slice(1)}`);

  const token = jwt.sign({ userId, name, email, avatar: "", sid }, secret, { expiresIn: ttlSeconds });
  return {
    token,
    sid,
    async close() {
      await redisCommands(password, [["DEL", key]]).catch(() => {});
    },
  };
}
