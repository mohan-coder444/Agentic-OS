import { request } from "node:http";

const DEFAULT_PORT = 8005;
const DEFAULT_TIMEOUT_MS = 3000;
const CACHE_MS = 5000;

// The cache is keyed by port AND timeout: a probe with a short timeout is a
// different question from a probe with the default one, so the answer to one
// must never be served for the other.
const cache = new Map();

// Probes the gateway's /api endpoint. The result is cached briefly so a
// renderer that asks for status on every navigation does not hammer the
// gateway; `resetHealthCache` clears it when the caller knows the answer has
// changed (the stack was just started).
export async function getStatus({ port = DEFAULT_PORT, timeoutMs = DEFAULT_TIMEOUT_MS } = {}) {
  const now = Date.now();
  const key = `${port}:${timeoutMs}`;
  const cached = cache.get(key);
  if (cached && now - cached.at < CACHE_MS) return cached.result;

  const result = await new Promise((resolvePromise) => {
    const req = request(
      { host: "127.0.0.1", port, path: "/api", method: "GET", timeout: timeoutMs },
      (res) => {
        let body = "";
        res.on("data", (chunk) => (body += chunk));
        res.on("end", () => {
          if (res.statusCode === 200) {
            resolvePromise({ reachable: true, detail: "Gateway is running." });
          } else {
            resolvePromise({
              reachable: false,
              detail: `The gateway answered with HTTP ${res.statusCode}.`,
            });
          }
        });
      }
    );
    req.on("timeout", () => {
      req.destroy();
      resolvePromise({ reachable: false, detail: "The gateway did not respond in time." });
    });
    req.on("error", (error) => {
      resolvePromise({
        reachable: false,
        detail: `The gateway is not reachable (${error.code || error.message}).`,
      });
    });
    req.end();
  });

  cache.set(key, { at: Date.now(), result });
  return result;
}

export function resetHealthCache() {
  cache.clear();
}
