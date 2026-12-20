// The one way the agent reaches the Cookbook.
//
// In Stage 4 the Cookbook runs inside the Windows desktop app. The agent talks
// to its read-only TLS listener (`https://host.docker.internal:8006`) for the
// model list, the active selection and per-model configuration, and to nothing
// else: there is no plaintext fallback and no code path that turns certificate
// checking off. Trust comes from `NODE_EXTRA_CA_CERTS`, which the Compose setup
// points at the desktop's `cert.pem`, so Node verifies the listener before the
// service key is sent. Redirects are refused for the same reason: following one
// would hand the key to a URL the app did not choose.
//
// `COOKBOOK_SERVICE_URL` is read at call time (trailing slash stripped), so
// changing it does not need a re-import.

const DEFAULT_SERVICE_URL = "http://cookbook:8004";

/** The Cookbook base URL this process should use right now. */
export function cookbookServiceUrl() {
  return (process.env.COOKBOOK_SERVICE_URL || DEFAULT_SERVICE_URL).replace(/\/$/, "");
}

/**
 * One request to the Cookbook: the service key header, a timeout and no
 * redirects. Certificate verification is Node's default and is never relaxed.
 *
 * @param {string} path a service-root path such as "/serve/active"
 * @param {{ timeoutMs: number }} options
 * @returns {Promise<Response>}
 */
export function cookbookFetch(path, { timeoutMs }) {
  return fetch(cookbookServiceUrl() + path, {
    headers: { "x-nexus-service-key": process.env.NEXUS_SERVICE_KEY },
    signal: AbortSignal.timeout(timeoutMs),
    redirect: "error",
  });
}
