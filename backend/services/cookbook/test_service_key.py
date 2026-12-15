"""Service-key middleware (Task 1). Same PASS/FAIL style as test_download_cap.py.

Runs inside the cookbook image, where FastAPI is installed:
    docker run --rm --network none -v <cookbook dir>:/app -w /app \
        --entrypoint python nexus-record-cookbook:latest test_service_key.py
"""
import os

KEY = "k" * 43
# Set before importing the app; the middleware reads NEXUS_SERVICE_KEY from the
# environment when no explicit key was passed.
os.environ["NEXUS_SERVICE_KEY"] = KEY

import app as cookbook  # noqa: E402
from fastapi.testclient import TestClient  # noqa: E402
from service_key import SERVICE_KEY_HEADER, ServiceKeyMiddleware  # noqa: E402
from fastapi import FastAPI  # noqa: E402

client = TestClient(cookbook.app)


def check(name, ok, detail=""):
    print(("PASS  " if ok else "FAIL  ") + name + (f" - {detail}" if detail else ""))
    return ok


def is_forbidden(r):
    if r.status_code != 403:
        return False
    try:
        body = r.json()
    except Exception:
        return False
    return (
        body.get("code") == "FORBIDDEN"
        and body.get("message") == "You are not allowed to do that."
        and body.get("retryable") is False
    )


results = []

results.append(check("header name is x-nexus-service-key", SERVICE_KEY_HEADER == "x-nexus-service-key"))

# No header -> 403 FORBIDDEN on a non-open route.
r = client.get("/cached")
results.append(check("no header -> 403 FORBIDDEN", is_forbidden(r), f"HTTP {r.status_code} {r.text[:120]}"))

# Wrong key (same length) -> 403.
r = client.get("/cached", headers={SERVICE_KEY_HEADER: "x" * 43})
results.append(check("wrong key -> 403 FORBIDDEN", is_forbidden(r), f"HTTP {r.status_code}"))

# Wrong key (different length) -> 403, no error.
r = client.get("/cached", headers={SERVICE_KEY_HEADER: "short"})
results.append(check("short wrong key -> 403 FORBIDDEN", is_forbidden(r), f"HTTP {r.status_code}"))

# Right key -> reaches the handler.
r = client.get("/cached", headers={SERVICE_KEY_HEADER: KEY})
results.append(check("right key -> 200", r.status_code == 200 and "models" in r.json(), f"HTTP {r.status_code}"))

# GET /api stays open without a key.
r = client.get("/api")
results.append(check("GET /api without key -> 200", r.status_code == 200 and r.json().get("msg") == "cookbook", f"HTTP {r.status_code} {r.text[:120]}"))

# Unknown route with the right key keeps FastAPI's 404 (RC3 behaviour through
# the gateway, where the key is always present).
r = client.get("/no-such-route", headers={SERVICE_KEY_HEADER: KEY})
results.append(check(
    "unknown route with key keeps FastAPI 404",
    r.status_code == 404 and r.json().get("detail") == "Not Found",
    f"HTTP {r.status_code} {r.text[:120]}",
))

# Unknown route without the key is refused by the middleware first.
r = client.get("/no-such-route")
results.append(check("unknown route without key -> 403", is_forbidden(r), f"HTTP {r.status_code}"))

# Key unset in env -> fail closed: every non-/api request is refused, even one
# carrying a header; /api stays open.
del os.environ["NEXUS_SERVICE_KEY"]
r = client.get("/cached", headers={SERVICE_KEY_HEADER: KEY})
results.append(check("key unset -> 403 even with a header (fail closed)", is_forbidden(r), f"HTTP {r.status_code}"))
r = client.get("/api")
results.append(check("key unset -> GET /api still open", r.status_code == 200, f"HTTP {r.status_code}"))
os.environ["NEXUS_SERVICE_KEY"] = KEY

# The middleware class also accepts an explicit key, on a bare app.
mini = FastAPI()
mini.add_middleware(ServiceKeyMiddleware, key=KEY)


@mini.get("/thing")
def thing():
    return {"ok": True}


mini_client = TestClient(mini)
r = mini_client.get("/thing")
results.append(check("explicit-key middleware: no header -> 403", is_forbidden(r), f"HTTP {r.status_code}"))
r = mini_client.get("/thing", headers={SERVICE_KEY_HEADER: KEY})
results.append(check("explicit-key middleware: right key -> 200", r.status_code == 200, f"HTTP {r.status_code}"))

raise SystemExit(0 if all(results) else 1)
