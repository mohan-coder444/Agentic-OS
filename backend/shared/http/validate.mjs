// Request validation for the Node services (spec §4.1).
//
// This module deliberately has no dependency. It calls `safeParse` on a
// schema the caller supplies, so the schema library stays in the service
// that owns it and `backend/shared` needs no package.json.
//
// Usage in a route:
//
//   router.post("/run", validate({ body: runBodySchema }), runAgent);
//
// On failure it answers 400 with the shared error body. On success the
// parsed values are placed on `req.valid`; handlers must read
// `req.valid.body`, never `req.body`, which still holds the raw input.

const ERROR_BODY = {
  message: "Invalid input",
  code: "INVALID_INPUT",
  retryable: false,
};

// One issue per field. Zod reports a `path` array per issue; the whole
// array is dot-joined into a single field path.
function toIssues(error) {
  const issues = Array.isArray(error?.issues) ? error.issues : [];
  if (!issues.length) return [{ path: "", message: "Invalid value" }];
  return issues.map((issue) => ({
    path: Array.isArray(issue.path) ? issue.path.join(".") : String(issue.path ?? ""),
    message: issue.message || "Invalid value",
  }));
}

export function validate(schemas) {
  const parts = ["body", "params", "query"].filter((part) => schemas[part]);

  return (req, res, next) => {
    const valid = {};

    for (const part of parts) {
      const schema = schemas[part];
      const result = schema.safeParse(req[part]);
      if (!result.success) {
        return res.status(400).json({ ...ERROR_BODY, issues: toIssues(result.error) });
      }
      valid[part] = result.data;
    }

    req.valid = valid;
    return next();
  };
}
