import express from "express";
import dotenv from "dotenv";
import morgan from "morgan";
import cookieParser from "cookie-parser";
import agentRoutes from "./routes/agent.js";
import { errorHandler } from "../../shared/http/errorHandler.mjs";
import { requireServiceKey } from "../../shared/http/requireServiceKey.mjs";
import { fileURLToPath } from "url";

dotenv.config({ path: fileURLToPath(new URL(".env", import.meta.url)) });

const port = process.env.PORT || 8003;
const configuredHosts = (process.env.HOST || "")
  .split(",")
  .map((host) => host.trim())
  .filter(Boolean);
const hosts = [...new Set(configuredHosts.length ? configuredHosts : ["127.0.0.1", "::1"])];

const app = express();
app.use(requireServiceKey());
// A request body over 5 MB is refused by the service with a JSON 413, not
// buffered. The gateway forwards the body unparsed (Step 8), so this is the
// only limit that answers on a large body.
app.use(express.json({ limit: '5mb' }));
app.use(express.urlencoded({ limit: '5mb', extended: true }));
app.use(morgan("dev"));
app.use(cookieParser());

app.use("/", agentRoutes);

// One JSON error shape for every failure (spec §4.4). Registered last, so
// it sees everything the routes and the body parser threw.
app.use(errorHandler);

async function listenOnHosts() {
  const servers = hosts.map((host) => {
    const server = app.listen(port, host);
    return { server, ready: new Promise((resolve, reject) => {
      server.once("listening", resolve);
      server.once("error", reject);
    }) };
  });
  const results = await Promise.allSettled(servers.map(({ ready }) => ready));
  const failure = results.find((result) => result.status === "rejected");
  if (failure) {
    await Promise.all(servers.map(({ server }) => new Promise((resolve) => {
      if (!server.listening) return resolve();
      server.close(() => resolve());
    })));
    throw failure.reason;
  }
  console.log(`agent started at ${port}`);
}

listenOnHosts().catch(() => {
  console.error("agent failed to listen on configured hosts");
  process.exit(1);
});
