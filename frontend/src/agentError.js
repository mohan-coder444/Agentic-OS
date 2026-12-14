// Turns a failed request into what the user needs to see (spec §3.5).
//
// Typed service failures answer `{ message, code, retryable }`. This
// reads that shape and falls back to the status when a body is missing, so
// an old or unexpected response still produces a readable line instead of
// an empty bubble.

const FALLBACKS = {
  400: "That request was not valid.",
  401: "Please sign in again.",
  403: "You are not allowed to do that.",
  404: "That item no longer exists.",
  413: "That request was too large.",
  429: "Too many requests. Wait a moment and try again.",
  502: "The service answered badly. Try again.",
  503: "The service is unavailable right now.",
  504: "The service took too long to answer. Try again.",
};

export function describeAgentError(err) {
  const status = err?.response?.status ?? 0;
  const data = err?.response?.data;

  // A 429 body carries resetIn; a validation body carries issues.
  const message = typeof data?.message === "string" ? data.message : null;
  const resetIn = typeof data?.resetIn === "number" ? data.resetIn : null;
  const code = typeof data?.code === "string" ? data.code : null;

  // A validation refusal names the actual problem in its issues; show that, not "Invalid input".
  const issue = code === "INVALID_INPUT" && Array.isArray(data?.issues) && typeof data.issues[0]?.message === "string"
    ? data.issues[0].message : null;
  let text = issue || message || (status ? FALLBACKS[status] : null) || err?.message || "Something went wrong.";
  // The rate limiter's own text already ends "Try again in 42s."; appending
  // the wait again would print it twice. Only add it when the seconds are
  // not already in the sentence.
  if (resetIn !== null && !text.includes(`${resetIn}s`)) {
    text = `${text} (wait ${resetIn}s)`;
  }

  // The server says whether a retry can help. Without that answer, a
  // network failure, a rate limit and a gateway fault are worth retrying
  // and a client error is not.
  const retryable =
    typeof data?.retryable === "boolean"
      ? data.retryable
      : status === 0 || status === 429 || status === 502 || status === 503 || status === 504;

  // Did the agent already store the user's prompt? It stores it after the
  // rate-limit check and before it runs (agentController.js:90-111). A rate
  // limit, a validation refusal and a connection that never got an answer all
  // happen before that, so a retry must let the agent store; a failure after
  // the call was handled must not store it twice.
  const stored = status !== 0 && status !== 400 && status !== 401 && status !== 403 && status !== 413 && status !== 429
    && code !== "SERVICE_UNAVAILABLE";

  return { text, retryable, code, status, resetIn, stored };
}
