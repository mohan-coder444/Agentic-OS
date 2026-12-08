// The failure vocabulary of the agent service (spec §3.1).
//
// An agent either returns real content or throws one of these. There is no
// third option: a stub string is never returned as an answer, because the
// user cannot tell it from a real one.
//
// `retryable` tells the frontend whether offering a Retry button makes
// sense. A provider outage is worth retrying; a missing local model is not,
// because the user has to go and start one first.

const CODES = {
  MODEL_UNAVAILABLE: { status: 503, retryable: true },
  LOCAL_MODEL_NOT_RUNNING: { status: 503, retryable: false },
  FILE_NOT_FOUND: { status: 404, retryable: false },
  VECTOR_UNAVAILABLE: { status: 503, retryable: true },
  INVALID_INPUT: { status: 400, retryable: false },
  FORBIDDEN: { status: 403, retryable: false },
};

// The codes an agent may answer with. A code outside this table is our own
// mistake, not a failure the client can act on, so the controller answers it
// as INTERNAL (500) instead of passing an unknown code through.
export const AGENT_ERROR_CODES = Object.freeze(Object.keys(CODES));

export class AgentError extends Error {
  constructor(code, message) {
    super(message);
    const spec = CODES[code] || { status: 500, retryable: false };
    this.name = "AgentError";
    this.code = code;
    this.status = spec.status;
    this.retryable = spec.retryable;
  }
}
