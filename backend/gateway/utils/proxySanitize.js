// Strips client-supplied internal headers, then injects the identity from the
// verified session (spec §3). Services trust `x-user-id` unconditionally, so the
// strip must run before the inject: a browser must never be able to name itself.
// The service key gets the same treatment: a client-sent copy is stripped and
// the gateway's configured key is set instead (when one is configured).
export function sanitizeProxyHeaders(proxyReqOpts, srcReq, internalHeaders, serviceKey) {
  if (proxyReqOpts?.headers) {
    for (const name of internalHeaders) delete proxyReqOpts.headers[name];
    if (srcReq?.user?.userId) proxyReqOpts.headers["x-user-id"] = srcReq.user.userId;
    if (serviceKey) proxyReqOpts.headers["x-nexus-service-key"] = serviceKey;
  }
  return proxyReqOpts;
}
