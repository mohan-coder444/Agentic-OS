// The one way the agent reaches the Cookbook.
//
// In Stage 4 the Cookbook runs inside the Windows desktop app. The agent talks
// to its read-only TLS listener (`https://host.docker.internal:8006`) for the
// model list, the active selection and per-model configuration, and to nothing
// else: there is no implicit plaintext fallback and no code path that turns
// certificate checking off. Trust comes from `NODE_EXTRA_CA_CERTS`, which the
// Compose setup points at the desktop's `cert.pem`, so Node verifies the
// listener before the service key is sent. Redirects are refused for the same
// reason: following one
// would hand the key to a URL the app did not choose.
//
// `COOKBOOK_SERVICE_URL` is read at call time (trimmed, trailing slash
// stripped), so changing it does not need a re-import. It is the only source
// of the base URL: there is no implicit default. An explicitly configured
// HTTP URL (the legacy record/rollback Compose target) is honored as set,
// but a missing or blank value fails closed before any fetch — Stage 4
// forbids silently falling back to plaintext.

/** The Cookbook base URL this process should use right now. */
export function cookbookServiceUrl() {
  const configured = process.env.COOKBOOK_SERVICE_URL?.trim();
  if (!configured) {
    // Static message: nothing from the environment (or config) is echoed.
    throw new Error("COOKBOOK_SERVICE_URL is not configured");
  }
  return configured.replace(/\/$/, "");
}

/**
 * One request to the Cookbook: the service key header, a timeout and no
 * redirects. Certificate verification is Node's default and is never relaxed.
 *
 * @param {string} path a service-root path such as "/serve/active"
 * @param {{ timeoutMs: number }} options
 * @returns {Promise<Response>}
 */
export async function cookbookFetch(path, { timeoutMs }) {
  return fetch(cookbookServiceUrl() + path, {
    headers: { "x-nexus-service-key": process.env.NEXUS_SERVICE_KEY },
    signal: AbortSignal.timeout(timeoutMs),
    redirect: "error",
  });
}
