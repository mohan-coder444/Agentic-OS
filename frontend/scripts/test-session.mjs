// Real, revocable sessions for test scripts (spec §4.7). Writes session:<sid>
// into an isolated SessionStore file. LOCAL ONLY: the optional token signer
// reads the JWT secret from the backend .env files when the script is run.
import {
  existsSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { isAbsolute, parse, relative, resolve, sep } from "node:path";
import { createRequire } from "node:module";
import { randomUUID } from "node:crypto";
import { fileURLToPath } from "node:url";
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

const isWithin = (parent, child) => {
  const rel = relative(parent, child);
  return rel === "" || (rel !== ".." && !rel.startsWith(`..${sep}`) && !isAbsolute(rel));
};

function refuseProfile() {
  throw new Error("Refusing to use this profile: it is not an isolated profile folder");
}

export function assertIsolatedProfile(localAppData, realLocalAppData = process.env.LOCALAPPDATA) {
  if (typeof localAppData !== "string" || !localAppData || !isAbsolute(localAppData)) refuseProfile();
  if (typeof realLocalAppData !== "string" || !realLocalAppData || !isAbsolute(realLocalAppData)) refuseProfile();

  const target = resolve(localAppData);
  if (parse(target).root.toLowerCase() === target.toLowerCase()) refuseProfile();

  let realTarget;
  let realProfile;
  try {
    if (!lstatSync(target).isDirectory() || lstatSync(target).isSymbolicLink()) refuseProfile();
    realTarget = realpathSync.native(target);
    realProfile = realpathSync.native(realLocalAppData);
  } catch {
    refuseProfile();
  }

  const lowerTarget = resolve(realTarget).toLowerCase();
  const lowerProfile = resolve(realProfile).toLowerCase();
  const lowerNexus = resolve(realProfile, "Nexus AI").toLowerCase();
  if (
    lowerTarget === lowerProfile ||
    isWithin(lowerProfile, lowerTarget) ||
    isWithin(lowerTarget, lowerProfile) ||
    isWithin(lowerNexus, lowerTarget) ||
    isWithin(lowerTarget, lowerNexus)
  ) {
    refuseProfile();
  }

  return realTarget;
}

function sessionFileFor(localAppData, realLocalAppData) {
  const profile = assertIsolatedProfile(localAppData, realLocalAppData);
  const nexusDir = resolve(profile, "Nexus AI");
  const sessionsDir = resolve(nexusDir, "Sessions");
  if (!isWithin(profile, sessionsDir)) refuseProfile();

  for (const dir of [nexusDir, sessionsDir]) {
    try {
      const stat = lstatSync(dir);
      if (!stat.isDirectory() || stat.isSymbolicLink()) refuseProfile();
      if (!isWithin(profile, realpathSync.native(dir))) refuseProfile();
    } catch (error) {
      if (error.code !== "ENOENT") throw error;
    }
  }

  const file = resolve(sessionsDir, "sessions.json");
  try {
    const stat = lstatSync(file);
    if (!stat.isFile() || stat.isSymbolicLink() || !isWithin(profile, realpathSync.native(file))) {
      refuseProfile();
    }
  } catch (error) {
    if (error.code !== "ENOENT") throw error;
  }
  return file;
}

function readSessionEntries(file) {
  if (!existsSync(file)) return { version: 1, entries: {} };
  const parsed = JSON.parse(readFileSync(file, "utf8"));
  if (
    !parsed ||
    parsed.version !== 1 ||
    !parsed.entries ||
    typeof parsed.entries !== "object" ||
    Array.isArray(parsed.entries)
  ) {
    throw new Error("Refusing to update an invalid session file");
  }
  return parsed;
}

function writeSessionFile(file, contents) {
  mkdirSync(resolve(file, ".."), { recursive: true });
  const temporary = `${file}.${randomUUID()}.tmp`;
  writeFileSync(temporary, JSON.stringify(contents), { flag: "wx" });
  try {
    renameSync(temporary, file);
  } catch (error) {
    // Do not leave a partially-written credential file behind.
    try { unlinkSync(temporary); } catch { /* best effort */ }
    throw error;
  }
}

export function writeTestSessionEntry({
  localAppData,
  realLocalAppData = process.env.LOCALAPPDATA,
  sid,
  userId,
  ttlSeconds = 3600,
}) {
  if (!/^[0-9a-f-]{36}$/i.test(sid) || typeof userId !== "string" || !userId || !Number.isInteger(ttlSeconds) || ttlSeconds <= 0) {
    throw new Error("Refusing to write an invalid test session");
  }
  const file = sessionFileFor(localAppData, realLocalAppData);
  const contents = readSessionEntries(file);
  const key = `session:${sid}`;
  if (Object.hasOwn(contents.entries, key)) throw new Error("Refusing to replace an existing test session");
  const value = JSON.stringify({ userId, createdAt: new Date().toISOString() });
  contents.entries[key] = {
    value,
    expires_at: Math.floor(Date.now() / 1000) + ttlSeconds,
  };
  writeSessionFile(file, contents);
  return { file, key, value };
}

function removeTestSessionEntry({ file, key, value }) {
  const contents = readSessionEntries(file);
  if (contents.entries[key]?.value !== value) return;
  delete contents.entries[key];
  writeSessionFile(file, contents);
}

export async function createTestSession({
  root = resolve(fileURLToPath(new URL("../..", import.meta.url))),
  localAppData,
  realLocalAppData = process.env.LOCALAPPDATA,
  userId,
  name,
  email,
  ttlSeconds = 3600,
  signToken,
  legacyRedis = false,
  redisCommandsImpl = redisCommands,
}) {
  if (localAppData === undefined) {
    if (legacyRedis !== true) {
      throw new Error("A test session needs localAppData, or legacyRedis: true for the legacy Redis path");
    }
    let sign = signToken;
    if (!sign) {
      const secret = readEnvValue(resolve(root, "backend", "services", "auth", ".env"), "JWT_SECRET");
      const require = createRequire(import.meta.url);
      const jwt = require(resolve(root, "backend", "services", "auth", "node_modules", "jsonwebtoken"));
      sign = (claims, ttl) => jwt.sign(claims, secret, { expiresIn: ttl });
    }
    const password = readEnvValue(resolve(root, ".env"), "REDIS_PASSWORD");

    const sid = randomUUID();
    const key = `session:${sid}`;
    const record = JSON.stringify({ userId, createdAt: new Date().toISOString() });
    const replies = await redisCommandsImpl(password, [["SET", key, record, "EX", String(ttlSeconds)]]);
    const refused = replies.find((r) => r.startsWith("-"));
    if (refused) throw new Error(`Redis refused the test session: ${refused.slice(1)}`);

    const token = sign({ userId, name, email, avatar: "", sid }, ttlSeconds);
    return {
      token,
      sid,
      async close() {
        await redisCommandsImpl(password, [["DEL", key]]).catch(() => {});
      },
    };
  }

  const sid = randomUUID();
  const entry = writeTestSessionEntry({ localAppData, realLocalAppData, sid, userId, ttlSeconds });
  let token;
  try {
    if (signToken) {
      token = signToken({ userId, name, email, avatar: "", sid }, ttlSeconds);
    } else {
      const secret = readEnvValue(resolve(root, "backend", "services", "auth", ".env"), "JWT_SECRET");
      const require = createRequire(import.meta.url);
      const jwt = require(resolve(root, "backend", "services", "auth", "node_modules", "jsonwebtoken"));
      token = jwt.sign({ userId, name, email, avatar: "", sid }, secret, { expiresIn: ttlSeconds });
    }
  } catch (error) {
    removeTestSessionEntry(entry);
    throw error;
  }

  return {
    token,
    sid,
    close() {
      removeTestSessionEntry(entry);
    },
  };
}
