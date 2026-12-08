// The error vocabulary from the spec (§3.1) in one place.
//
// A route that fails asks for a code. The code owns the status and the retry
// flag, and supplies the text when the route has nothing more specific to say.
// That is what makes `retryable` mean the same thing in every service: the
// call site cannot invent its own answer, and it cannot answer with a status
// the frontend has no code for.
//
// Before this module, the 401s, the 404s and the session-store 503s each built
// their own body, so they answered `{ message }` with no `code` at all. The
// frontend survived through its status fallbacks, but the documented contract
// ("every failure answers the same JSON shape") was false for the most common
// failure of all: an expired session.

export const CODES = {
  NOT_AUTHENTICATED: { status: 401, retryable: false, message: "Not authenticated" },
  FORBIDDEN: { status: 403, retryable: false, message: "You are not allowed to do that." },
  NOT_FOUND: { status: 404, retryable: false, message: "That item no longer exists." },
  FILE_NOT_FOUND: { status: 404, retryable: false, message: "The uploaded file no longer exists." },
  INVALID_INPUT: { status: 400, retryable: false, message: "Invalid input" },
  PAYLOAD_TOO_LARGE: { status: 413, retryable: false, message: "That request was too large." },
  RATE_LIMITED: { status: 429, retryable: true, message: "Too many requests. Wait a moment and try again." },
  MODEL_UNAVAILABLE: { status: 503, retryable: true, message: "No model is available right now." },
  LOCAL_MODEL_NOT_RUNNING: { status: 503, retryable: false, message: "The local model is not running." },
  VECTOR_UNAVAILABLE: { status: 503, retryable: true, message: "The vector store is unavailable." },
  SERVICE_UNAVAILABLE: { status: 503, retryable: true, message: "The service is unavailable right now." },
  INTERNAL: { status: 500, retryable: false, message: "Something went wrong on the server." },
};

export const ERROR_CODES = Object.keys(CODES);

// Builds the body a caller sees. `extra` carries the fields a specific code
// documents (resetIn/agent/limit on a 429, issues on a 400).
export function errorBody(code, message, extra) {
  const spec = Object.hasOwn(CODES, code) ? CODES[code] : null;
  if (!spec) throw new Error(`unknown error code: ${code}`);
  const body = { message: message || spec.message, code, retryable: spec.retryable };
  return extra ? { ...extra, ...body } : body;
}

// The one call a route makes to fail. Returns the response so handlers can
// `return fail(res, "NOT_FOUND")` and stop.
export function fail(res, code, message, extra) {
  const body = errorBody(code, message, extra);
  return res.status(CODES[code].status).json(body);
}
