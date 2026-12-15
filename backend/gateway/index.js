import express from "express";
import dotenv from "dotenv";
import morgan from "morgan";
import proxy from "express-http-proxy";
import cors from "cors";
import cookieParser from "cookie-parser";
import { fileURLToPath } from "url";
import { createRequireSession } from "./middleware/requireSession.js";
import { getSessionStore } from "../shared/redis/sessions.js";
import { sanitizeProxyHeaders } from "./utils/proxySanitize.js";
dotenv.config({ path: fileURLToPath(new URL(".env", import.meta.url)) });

const port = process.env.PORT || 8000;
const authServiceUrl = process.env.AUTH_SERVICE_URL || "http://localhost:8001";
const chatServiceUrl = process.env.CHAT_SERVICE_URL || "http://localhost:8002";
const agentServiceUrl = process.env.AGENT_SERVICE_URL || "http://localhost:8003";
const cookbookServiceUrl = process.env.COOKBOOK_SERVICE_URL || "http://localhost:8004";

const app = express();
app.use(morgan("dev"));

// Behind Cloudflare Tunnel / any reverse proxy, trust the forwarded headers so
// req.protocol and req.ip reflect the original client instead of the proxy hop.
app.set("trust proxy", 1);

// CORS allowlist. credentials:true means we can NOT use origin:"*" — browsers
// reject a wildcard when cookies are involved, so each allowed origin must be
// echoed back explicitly.
//
// FRONTEND_URLS takes a comma-separated list so local dev and the deployed
// frontend can both be live at once:
//   FRONTEND_URLS=http://localhost:5173,https://your-app.vercel.app
// Falls back to the older single-value FRONTEND_URL when URLS is unset.
const allowedOrigins = (process.env.FRONTEND_URLS || process.env.FRONTEND_URL || "http://localhost:5173")
  .split(",")
  .map((o) => o.trim().replace(/\/$/, ""))
  .filter(Boolean);

console.log("[gateway] CORS allowlist:", allowedOrigins.join(", "));

app.use(
  cors({
    origin: (origin, callback) => {
      // No Origin header: curl, health checks, server-to-server. Not a browser
      // cross-origin request, so there is nothing to guard against here.
      if (!origin) return callback(null, true);
      const normalized = origin.replace(/\/$/, "");
      if (allowedOrigins.includes(normalized)) return callback(null, true);
      // Deny by omission, not by throwing. Passing an Error here surfaces as a
      // confusing 500 and pollutes logs; returning false just omits the
      // Access-Control-Allow-Origin header, which is what actually makes the
      // browser block the response.
      console.warn(`[gateway] CORS blocked origin: ${origin}`);
      return callback(null, false);
    },
    credentials: true,
  })
);
app.use(cookieParser());

// Order is load-bearing: CORS ran above, so a 401 still carries
// Access-Control-Allow-Origin and the browser can read it.
app.use(createRequireSession({ getStore: getSessionStore, secret: process.env.JWT_SECRET }));

app.get("/api", (req,res)=>res.json({msg:"gateway"}));

// NOTE: proxyReqOptDecorator strips `expect` (and internal headers) on every proxy route.
// .NET HttpWebRequest (PowerShell, HttpClient) sends `Expect: 100-continue`
// on POSTs with a body; express-http-proxy chokes on it with
// ERR_HTTP_HEADERS_SENT and returns a 500. Browsers (axios/fetch) don't
// send Expect, but any HttpClient caller would trip this.
//
// It also strips the internal identity headers. Services trust `x-user-id`
// (and `x-from-agent` / `x-role`) from each other, so a browser must never be
// able to set them: a forged `x-user-id` would read or write another user's
// data without a session cookie (defect S1). Service-to-service calls use the
// Docker network directly and never pass through here.
const INTERNAL_HEADERS = ["expect", "x-user-id", "x-from-agent", "x-role", "x-nexus-service-key"];
const sanitize = (proxyReqOpts, srcReq) =>
  sanitizeProxyHeaders(proxyReqOpts, srcReq, INTERNAL_HEADERS, process.env.NEXUS_SERVICE_KEY);
const px = (target, prefix) => proxy(target, {
  proxyReqPathResolver: (req) => req.originalUrl.replace(prefix, "") || "/",
  proxyReqOptDecorator: sanitize,
  // The proxy must not buffer the body: it would apply its own 1 MB limit
  // and answer with an HTML error page. Each service caps its own body and
  // answers with JSON (spec §4.3).
  parseReqBody: false,
});
app.use("/auth", px(authServiceUrl, /^\/auth/));
app.use("/chat", px(chatServiceUrl, /^\/chat/));
app.use("/agent", px(agentServiceUrl, /^\/agent/));
app.use("/cookbook", px(cookbookServiceUrl, /^\/cookbook/));

app.use(express.json({ limit: '50mb' }));
app.use(express.urlencoded({ limit: '50mb', extended: true }));

app.listen(port, ()=>console.log(`gateway working copy at ${port} -> auth ${authServiceUrl}`));
