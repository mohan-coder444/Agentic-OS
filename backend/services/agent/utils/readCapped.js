// Reads at most `limit` bytes from a fetch response, including chunked
// bodies without a length header. Throws Error("response too large") past
// the cap. An optional AbortSignal bounds the read itself: aborting cancels
// the reader and the read rejects with a TimeoutError-named error.
export async function readCapped(res, limit, { signal } = {}) {
  if (Number(res.headers?.get?.("content-length")) > limit) {
    res.body?.cancel().catch(() => {});
    throw new Error("response too large");
  }
  if (!res.body) return "";
  if (signal?.aborted) throw timeoutError();
  const reader = res.body.getReader();
  const chunks = [];
  let size = 0;
  let aborted = false;
  const onAbort = () => {
    aborted = true;
    reader.cancel().catch(() => {});
  };
  signal?.addEventListener?.("abort", onAbort, { once: true });
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (aborted || signal?.aborted) throw timeoutError();
      if (done) break;
      size += value.byteLength;
      if (size > limit) {
        reader.cancel().catch(() => {});
        throw new Error("response too large");
      }
      chunks.push(value);
    }
  } finally {
    signal?.removeEventListener?.("abort", onAbort);
  }
  if (aborted || signal?.aborted) throw timeoutError();
  return Buffer.concat(chunks).toString("utf8");
}

function timeoutError() {
  const error = new Error("response read timed out");
  error.name = "TimeoutError";
  return error;
}
