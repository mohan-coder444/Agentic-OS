import http from "node:http";
import { getAgentHosts, listenOnHosts } from "../config/host-listen.js";

const port = Number(process.argv[2]);
const hosts = getAgentHosts(process.argv[3]);
const app = {
  listen: (listenPort, host) => http.createServer().listen(listenPort, host),
};

listenOnHosts(app, port, hosts).catch(() => {
  console.error("agent failed to listen on configured hosts");
  process.exit(1);
});

setInterval(() => {}, 1000);
