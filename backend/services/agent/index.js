import express from "express";
import dotenv from "dotenv";
import morgan from "morgan";
import cookieParser from "cookie-parser";
import agentRoutes from "./routes/agent.js";
import { errorHandler } from "../../shared/http/errorHandler.mjs";
import { requireServiceKey } from "../../shared/http/requireServiceKey.mjs";
import { fileURLToPath } from "url";
import { closeOnInputEnd, getAgentHosts, listenOnHosts } from "./config/host-listen.js";

dotenv.config({ path: fileURLToPath(new URL(".env", import.meta.url)) });

const port = process.env.PORT || 8003;
const hosts = getAgentHosts(process.env.HOST);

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

listenOnHosts(app, port, hosts).then((servers) => {
  console.log(`agent started at ${port}`);
  // Set only by the desktop app for its sidecar; Docker and CLI runs keep
  // ignoring stdin.
  if (process.env.NEXUS_AGENT_DESKTOP === "1") closeOnInputEnd(servers);
}).catch(() => {
  console.error("agent failed to listen on configured hosts");
  process.exit(1);
});
