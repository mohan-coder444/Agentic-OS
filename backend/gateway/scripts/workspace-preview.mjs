// Only the loopback Vite preview imports this fixture. Real gateway session
// validation runs against a temporary signing key and synthetic session store.
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import express from "express";
import cookieParser from "cookie-parser";
import jwt from "jsonwebtoken";
import { createRequireSession } from "../middleware/requireSession.js";
import { errorHandler } from "../../shared/http/errorHandler.mjs";
import { createPreviewBuildsRouter } from "./preview-builds.mjs";

const id = () => randomBytes(12).toString("hex");
export async function previewGateway() {
  const app = express();
  const secret = randomBytes(32);
  const sessions = new Map();
  const conversations = new Map();
  const models = [{ name: "qwen2.5-coder:3b" }];
  const chat = express();
  const chatPath = "/" + id();
  // Saved builds are durable (per-port NEXUS_DATA_DIR) and shared by both
  // mounts below. The builds router carries the production 5 MB JSON bound,
  // so it must be mounted before each path's smaller generic JSON parser.
  const builds = createPreviewBuildsRouter();
  chat.use(`${chatPath}/builds`, builds);
  chat.use(express.json());
  chat.get(`${chatPath}/serve/models`, (_, res) => res.json({ models }));
  chat.get(`${chatPath}/serve/active`, (_, res) => res.json(models[0]));
  chat.get(`${chatPath}/serve/:name/config`, (_, res) => res.json({ options: {} }));
  chat.all(`${chatPath}/conversations/:id/messages`, (req, res) => {
    const messages = conversations.get(req.get("x-user-id"))?.get(req.params.id);
    if (!messages) return res.sendStatus(404);
    if (req.method === "POST") messages.push({
      _id: id(), role: req.get("x-role") || "user", content: req.body.content,
      artifacts: req.body.artifacts, createdAt: new Date(),
    });
    res.json({ messages });
  });
  const internal = chat.listen(0, "127.0.0.1");
  await once(internal, "listening");
  process.env.CHAT_SERVICE_URL = `http://127.0.0.1:${internal.address().port}${chatPath}`;
  process.env.COOKBOOK_SERVICE_URL = process.env.CHAT_SERVICE_URL;
  const { default: agent } = await import("../../services/agent/routes/agent.js");
  app.get("/", (req, res, next) => {
    const userId = req.query.as === "second" ? "preview-second" : "preview-first";
    const sid = id();
    sessions.set(sid, { userId });
    if (sessions.size > 100) sessions.delete(sessions.keys().next().value);
    res.cookie("rc3Fixture", jwt.sign({ userId, sid }, secret, { expiresIn: "8h" }), {
      httpOnly: true, sameSite: "strict", path: "/__rc3",
    });
    next();
  });
  const gateway = express.Router();
  app.use("/__rc3", gateway);
  gateway.use(cookieParser(), (req, _res, next) => {
    req.cookies.sessionId = req.cookies.rc3Fixture;
    next();
  }, createRequireSession({ secret, getStore: () => sessions }));
  // Identity first (the browser can never set x-user-id / x-from-agent),
  // then the builds router with its 5 MB parser, then the generic 256kb
  // parser for every other browser route.
  gateway.use((req, _res, next) => {
    req.headers["x-user-id"] = req.user.userId;
    delete req.headers["x-from-agent"];
    delete req.headers["x-role"];
    if (!conversations.has(req.user.userId)) conversations.set(req.user.userId, new Map());
    req.threads = conversations.get(req.user.userId);
    next();
  });
  gateway.use("/chat/builds", builds);
  gateway.use(express.json({ limit: "256kb" }));
  gateway.get("/auth/me", (req, res) => res.json({ user: { _id: req.user.userId, name: "Preview user" } }));
  gateway.post("/auth/logout", (_req, res) => res.clearCookie("rc3Fixture", { path: "/__rc3" }).json({ ok: true }));
  gateway.get("/cookbook/serve/models", (_, res) => res.json({ models }));
  gateway.get("/chat/conversations", (req, res) => res.json({
    conversations: [...req.threads.keys()].map((_id) => ({ _id, title: "New chat" })),
  }));
  gateway.post("/chat/conversations", (req, res) => {
    const _id = id();
    req.threads.set(_id, []);
    res.json({ conversation: { _id, title: "New chat" } });
  });
  gateway.get("/chat/conversations/:id/messages", (req, res) => res.json({ messages: req.threads.get(req.params.id) || [] }));
  gateway.delete("/chat/conversations/:id", (req, res) => res.json({ ok: req.threads.delete(req.params.id) }));
  gateway.use("/agent", (req, res, next) => {
    if (!/^\/(run|models|ledger|generate-project|projects|mcp)(\/|$)/.test(req.path)) return res.sendStatus(404);
    if (req.path === "/run" && req.body?.agent && !["auto", "chat", "local", "coding"].includes(req.body.agent)) {
      return res.status(400).json({ message: "This preview supports local chat and coding only." });
    }
    next();
  }, agent);
  gateway.use(errorHandler);
  // The internal chat listener above is owned by this fixture; expose a
  // close so tests (and a future Vite teardown) can release it. Existing
  // callers use `app` as plain middleware and ignore this.
  app.closePreview = () =>
    new Promise((resolve) => {
      internal.closeAllConnections?.();
      internal.close(() => resolve());
    });
  return app;
}
