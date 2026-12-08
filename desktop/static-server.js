import { createServer } from "node:http";
import { createReadStream, existsSync, statSync } from "node:fs";
import { basename, extname, join, normalize, resolve, sep } from "node:path";
import { MAX_HANDOFF_BYTES, SIGN_IN_CALLBACK, SIGN_IN_PAGE } from "./browser-sign-in.js";

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".map": "application/json; charset=utf-8",
  ".webmanifest": "application/manifest+json",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".avif": "image/avif",
  ".ico": "image/x-icon",
  ".ttf": "font/ttf",
  ".otf": "font/otf",
  ".woff": "font/woff",
  ".woff2": "font/woff2",
  ".wasm": "application/wasm",
};

// Vite writes content-hashed file names (app-AbCdEfGh12.js). Only those can be
// cached forever. An unhashed file (favicon.svg) can change between builds,
// and the packaged app's disk cache survives an upgrade, so it has to be
// revalidated instead.
const HASHED_FILE = /-[A-Za-z0-9_-]{8,}\.[A-Za-z0-9]+$/;

// Both loopback addresses are bound because Chromium may resolve `localhost` to
// either. Binding only one of them makes the app fail on the other.
const LOOPBACK_HOSTS = ["127.0.0.1", "::1"];

// Decodes the URL path. A malformed percent-escape ("/%") is a bad request,
// not a reason to take the whole server down, so it is reported as null.
function decodePath(urlPath) {
  try {
    return decodeURIComponent(urlPath.split("?")[0]);
  } catch {
    return null;
  }
}

function resolveFile(root, decodedPath) {
  const candidate = resolve(root, "." + normalize(decodedPath));
  // Directory traversal guard: the resolved path must stay under root.
  if (candidate !== root && !candidate.startsWith(root + sep)) return null;
  if (existsSync(candidate) && statSync(candidate).isFile()) return candidate;
  return null;
}

const HANDOFF_REQUEST_MS = 5000;
const SIGN_IN_CSP = [
  "default-src 'none'", "script-src 'self' https://apis.google.com", "style-src 'self'",
  "connect-src 'self' https://identitytoolkit.googleapis.com https://securetoken.googleapis.com https://www.googleapis.com",
  "frame-src https:", "frame-ancestors 'none'", "base-uri 'none'", "form-action 'none'",
].join("; ");

function handoffResponse(res, status) {
  res.writeHead(status, { "Cache-Control": "no-store", Connection: "close" });
  res.end();
}

function receiveSignIn(req, res, host, completeSignIn) {
  const headers = req.headersDistinct;
  const length = Number(req.headers["content-length"]);
  if (!completeSignIn || req.method !== "POST" || req.url !== SIGN_IN_CALLBACK ||
      headers.host?.length !== 1 || headers.host[0] !== host ||
      headers.origin?.length !== 1 || headers.origin[0] !== `http://${host}` ||
      headers["content-type"]?.length !== 1 || headers["content-type"][0] !== "application/json" ||
      headers["content-encoding"] || headers["transfer-encoding"] ||
      !Number.isSafeInteger(length) || length <= 0 || length > MAX_HANDOFF_BYTES) {
    handoffResponse(res, 400);
    return;
  }

  let size = 0;
  const chunks = [];
  const deadline = Date.now() + HANDOFF_REQUEST_MS;
  const timer = setTimeout(() => handoffResponse(res, 408), HANDOFF_REQUEST_MS);
  res.once("close", () => clearTimeout(timer));
  req.on("error", () => {
    if (!res.writableEnded) handoffResponse(res, 400);
  });
  req.on("data", (chunk) => {
    if (res.writableEnded) return;
    size += chunk.length;
    if (size > length || Date.now() >= deadline) {
      handoffResponse(res, 400);
    } else {
      chunks.push(chunk);
    }
  });
  req.on("end", () => {
    if (res.writableEnded) return;
    clearTimeout(timer);
    if (size !== length || Date.now() >= deadline) return handoffResponse(res, 400);
    try {
      const payload = JSON.parse(Buffer.concat(chunks, size).toString("utf8"));
      handoffResponse(res, completeSignIn(payload) ? 204 : 400);
    } catch {
      handoffResponse(res, 400);
    }
  });
}

export function createStaticServer({ rootDir, port, completeSignIn }) {
  // The root is normalized once, up front. The traversal guard below compares
  // a resolved path against the root, and the two have to be spelled the same
  // way: an unnormalized root (say "dist/" with forward slashes) rejects
  // every file, and the server then quietly answers scripts with index.html.
  const root = resolve(rootDir);
  const signInFile = join(root, SIGN_IN_PAGE).toLowerCase();
  const servers = [];

  const handler = (req, res) => {
    const decoded = decodePath(req.url || "/");
    const host = `localhost:${boundPort}`;
    if (decoded === SIGN_IN_CALLBACK) {
      receiveSignIn(req, res, host, completeSignIn);
      return;
    }
    if (req.method !== "GET" && req.method !== "HEAD") {
      handoffResponse(res, 405);
      return;
    }
    if (decoded === null) {
      res.writeHead(400, { "Content-Type": "text/plain; charset=utf-8" });
      res.end("Bad request");
      return;
    }

    const file = resolveFile(root, decoded);
    const extension = file ? extname(file).toLowerCase() : "";
    const isDocument = !file || extension === ".html";
    const isSignIn = file?.toLowerCase() === signInFile;
    if ((isSignIn || decoded === SIGN_IN_PAGE) &&
        (!isSignIn || !completeSignIn || req.url !== SIGN_IN_PAGE || req.headers.host !== host)) {
      handoffResponse(res, 404);
      return;
    }

    if (file) {
      const headers = {
        "Content-Type": MIME[extension] || "application/octet-stream",
        // An unknown type is served as a download and never sniffed, so a
        // stray file under dist/ cannot be run as HTML by the renderer.
        "X-Content-Type-Options": "nosniff",
      };
      // Hashed assets are immutable; the document never is, and an unhashed
      // file may change with the next build.
      headers["Cache-Control"] = isDocument
        ? "no-store"
        : HASHED_FILE.test(basename(file))
          ? "public, max-age=31536000, immutable"
          : "no-cache";
      if (isDocument) {
        // Firebase's popup flow needs a live window.opener.
        headers["Cross-Origin-Opener-Policy"] = "same-origin-allow-popups";
      }
      if (isSignIn) {
        headers["Content-Security-Policy"] = SIGN_IN_CSP;
        headers["Referrer-Policy"] = "no-referrer";
      }
      res.writeHead(200, headers);
      createReadStream(file).pipe(res);
      return;
    }

    // SPA fallback.
    const index = join(root, "index.html");
    if (!existsSync(index)) {
      res.writeHead(404, { "Content-Type": "text/plain; charset=utf-8" });
      res.end("frontend/dist not found — run the frontend build first");
      return;
    }
    res.writeHead(200, {
      "Content-Type": MIME[".html"],
      "Cache-Control": "no-store",
      "X-Content-Type-Options": "nosniff",
      "Cross-Origin-Opener-Policy": "same-origin-allow-popups",
    });
    createReadStream(index).pipe(res);
  };

  let boundPort = port;

  const listen = (host, requestedPort) =>
    new Promise((resolvePromise, rejectPromise) => {
      const server = createServer(handler);
      server.on("error", (error) => {
        // The message names the host that failed: "the port is taken" and
        // "the IPv6 address could not be bound" are different faults.
        const failure = new Error(
          `Could not bind ${host} on port ${requestedPort}: ${error.message}`,
          { cause: error }
        );
        failure.code = error.code;
        rejectPromise(failure);
      });
      server.listen(requestedPort, host, () => {
        const address = server.address();
        if (address && typeof address === "object") boundPort = address.port;
        servers.push(server);
        resolvePromise();
      });
    });

  const close = async () => {
    await Promise.all(
      servers.map((server) => new Promise((resolvePromise) => server.close(resolvePromise)))
    );
    servers.length = 0;
  };

  return {
    get port() {
      return boundPort;
    },
    // The literal hostname matters: `localhost` keeps the UI same-site with
    // the gateway, so the SameSite=lax session cookie is still sent.
    get url() {
      return `http://localhost:${boundPort}`;
    },
    async ready() {
      try {
        for (const [index, host] of LOOPBACK_HOSTS.entries()) {
          // The first listener may take an ephemeral port (0), which the
          // kernel hands out separately per address. The second one has to
          // reuse the port the first one got, or the two addresses end up on
          // different ports and the advertised port serves only one of them.
          await listen(host, index === 0 ? port : boundPort);
        }
      } catch (error) {
        // A half-finished bind must not leave a listener behind.
        await close();
        throw error;
      }
      return this;
    },
    async close() {
      await close();
    },
  };
}
