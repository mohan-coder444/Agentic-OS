// One JSON error shape for every failure (spec §4.4).
//
// Express 5 forwards a rejected async handler to the error middleware, so a
// thrown error anywhere in a route reaches this function. Body-parser and
// multer failures arrive here too, and they would otherwise produce an HTML
// error page that no frontend can parse.
//
// The handler never leaks an internal message: a 500 answers a fixed string,
// and the original error is only written to the server log.

import { ERROR_CODES } from "./errors.mjs";

const PASSTHROUGH_CODES = new Set(ERROR_CODES);

// body-parser and multer identify their failures with `type` or `code`.
// Each keeps the `issues` shape a schema refusal uses, because a caller that
// reads `issues[0].message` should not have to special-case a broken body.
const KNOWN_ERRORS = {
  "entity.parse.failed": {
    status: 400,
    code: "INVALID_INPUT",
    message: "Invalid input",
    issues: [{ path: "", message: "Body is not valid JSON" }],
  },
  "entity.too.large": { status: 413, code: "PAYLOAD_TOO_LARGE", message: "Request body is too large" },
  "LIMIT_FILE_SIZE": { status: 413, code: "PAYLOAD_TOO_LARGE", message: "Uploaded file is too large" },
  "LIMIT_UNEXPECTED_FILE": {
    status: 400,
    code: "INVALID_INPUT",
    message: "Invalid input",
    issues: [{ path: "file", message: "Unsupported file type" }],
  },
};

// Looks a failure up in KNOWN_ERRORS. Only own properties count: a plain
// lookup would find "constructor" or "__proto__" on Object.prototype and
// answer a failure with an empty body instead of the standard error shape.
function lookupKnown(err) {
  for (const key of [err?.type, err?.code]) {
    if (key !== undefined && Object.hasOwn(KNOWN_ERRORS, key)) return KNOWN_ERRORS[key];
  }
  return undefined;
}

export function errorHandler(err, req, res, next) {
  const isInternal = err?.code === "INTERNAL";
  // An error that already knows its own status and code (thrown by a route
  // or by an agent) is passed through unless it contains internal details.
  if (!isInternal && err?.status && err?.code && PASSTHROUGH_CODES.has(err.code)) {
    const body = {
      message: err.message,
      code: err.code,
      retryable: err.retryable === true,
    };
    if (err.resetIn !== undefined) body.resetIn = err.resetIn;
    if (err.agent !== undefined) body.agent = err.agent;
    if (err.limit !== undefined) body.limit = err.limit;
    if (err.code === "INVALID_INPUT") body.issues = err.issues || [{ path: "file", message: err.message }];
    return res.status(err.status).json(body);
  }

  const known = !isInternal && lookupKnown(err);
  if (known) {
    const body = {
      message: known.message,
      code: known.code,
      retryable: false,
    };
    if (known.issues) body.issues = known.issues;
    return res.status(known.status).json(body);
  }

  console.error("[error]", err);
  return res.status(500).json({
    message: "Something went wrong on the server.",
    code: "INTERNAL",
    retryable: false,
  });
}
