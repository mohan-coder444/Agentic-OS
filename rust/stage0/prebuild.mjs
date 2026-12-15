// One-off: pre-build nexus-record images. Secrets go only to the compose child env.
import { spawnSync } from "node:child_process";
import { composeEnv } from "./record-env.mjs";
import { testRoot } from "./sessions.mjs";

const repo = new URL("../../", import.meta.url);
const r = spawnSync(
  "docker",
  ["compose", "-p", "nexus-record", "--profile", "legacy-gateway", "-f", "docker-compose.yml", "-f", "docker-compose.record.yml", "build"],
  { cwd: repo, env: composeEnv(testRoot()), stdio: ["ignore", "inherit", "inherit"] },
);
process.exit(r.status ?? 1);
