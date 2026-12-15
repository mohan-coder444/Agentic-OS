"""Shared-secret gate for the Cookbook service.

Every request must carry the local service key (`x-nexus-service-key`)
except `GET /api`. The gateway strips any client-sent copy and sets its
own, so a direct hit on the published loopback port without the key is
refused. Fail closed: when no key is configured, everything except the
open routes is refused.
"""
import hmac
import os

from starlette.middleware.base import BaseHTTPMiddleware
from starlette.responses import JSONResponse

SERVICE_KEY_HEADER = "x-nexus-service-key"

_FORBIDDEN_BODY = {
    "message": "You are not allowed to do that.",
    "code": "FORBIDDEN",
    "retryable": False,
}


class ServiceKeyMiddleware(BaseHTTPMiddleware):
    def __init__(self, app, key=None, open=(("GET", "/api"),)):
        super().__init__(app)
        self.key = key
        self.open = frozenset(open)

    async def dispatch(self, request, call_next):
        if (request.method, request.url.path) in self.open:
            return await call_next(request)
        key = self.key if self.key is not None else os.environ.get("NEXUS_SERVICE_KEY")
        if not key:
            return JSONResponse(status_code=403, content=dict(_FORBIDDEN_BODY))
        provided = request.headers.get(SERVICE_KEY_HEADER)
        if not provided or not hmac.compare_digest(
            provided.encode("utf-8"), str(key).encode("utf-8")
        ):
            return JSONResponse(status_code=403, content=dict(_FORBIDDEN_BODY))
        return await call_next(request)
