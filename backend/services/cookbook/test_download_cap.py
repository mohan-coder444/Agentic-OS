"""Concurrent download cap (spec §4.4).

Runs inside the cookbook container, where FastAPI and httpx are installed:
    docker compose exec cookbook python test_download_cap.py
"""
import os

# Synthetic service key: the app now refuses requests without one, so this
# fixture sends it (the assertions below are unchanged).
KEY = "k" * 43
os.environ["NEXUS_SERVICE_KEY"] = KEY

import app as cookbook
import threading
from fastapi.testclient import TestClient

# Never start a real download thread from this test.
cookbook._run_download = lambda *args, **kwargs: None
client = TestClient(cookbook.app, headers={"x-nexus-service-key": KEY})
MESSAGE = "Two downloads are already running. Wait for one to finish, then try again."


def job(job_id, kind="download", status="downloading"):
    return {"job_id": job_id, "repo_id": "org/model", "status": status, "kind": kind}


def check(name, ok, detail=""):
    print(("PASS  " if ok else "FAIL  ") + name + (f" - {detail}" if detail else ""))
    return ok


with cookbook._jobs_lock:
    cookbook._jobs.clear()
    cookbook._jobs["dl-1"] = job("dl-1")
    cookbook._jobs["dl-2"] = job("dl-2", status="queued")
    cookbook._jobs["sv-1"] = job("sv-1", kind="serve", status="uploading")
    cookbook._jobs["dl-old"] = job("dl-old", status="done")

results = []
r = client.post("/download", json={"repo_id": "org/model"})
results.append(check("a third running download is refused", r.status_code == 429, f"HTTP {r.status_code}"))
results.append(check("the refusal explains itself", r.json().get("detail") == MESSAGE, r.text[:160]))

with cookbook._jobs_lock:
    cookbook._jobs["dl-2"]["status"] = "error"
r = client.post("/download", json={"repo_id": "org/model"})
results.append(check("a download starts once a slot is free", r.status_code == 200, f"HTTP {r.status_code}"))
results.append(check("serve and finished jobs do not count", sum(1 for j in cookbook._jobs.values() if j["kind"] == "download" and j["status"] not in ("done", "error", "cancelled")) == 2))

# Deleting a repo must not silently orphan an in-flight download: its worker
# would keep running while no longer counting toward the cap, and with the
# cancel event purged it could no longer even be stopped.
with cookbook._jobs_lock:
    cookbook._jobs.clear()
    cookbook._cancel_events.clear()
    cookbook._jobs["dl-run"] = {**job("dl-run"), "repo_id": "org/model", "status": "downloading"}
    cookbook._jobs["dl-fin"] = {**job("dl-fin"), "repo_id": "other/model", "status": "done"}
    cookbook._cancel_events["dl-run"] = threading.Event()

r = client.delete("/downloaded/org/model")
results.append(check("deleting a repo with a running download is refused", r.status_code == 409, f"HTTP {r.status_code}"))
with cookbook._jobs_lock:
    kept = "dl-run" in cookbook._jobs
    event_kept = "dl-run" in cookbook._cancel_events
results.append(check("the running job and its cancel event are left intact", kept and event_kept,
                     f"job={kept} cancel_event={event_kept}"))

r = client.delete("/downloaded/other/model")
with cookbook._jobs_lock:
    terminal_dropped = "dl-fin" not in cookbook._jobs
results.append(check("deleting a finished repo still succeeds and drops its job",
                     r.status_code == 200 and terminal_dropped, f"HTTP {r.status_code}"))

# --- Input validation (spec §4.5) -------------------------------------
# The two handlers that took a bare `dict` body get real pydantic models, so
# FastAPI answers 422 with the field name instead of the handler's own 400.
#
# POST /serve/active writes the active model, so the previous value is
# restored afterwards: the live stack must not be left pointing at a model
# that does not exist.

active_before = cookbook._ACTIVE_PATH.read_text(encoding="utf-8") if cookbook._ACTIVE_PATH.exists() else None

r = client.post("/serve/active", json={})
results.append(check("POST /serve/active with no name is refused",
                     r.status_code == 422 and "name" in str(r.json()), f"HTTP {r.status_code}"))

r = client.post("/serve/active", json={"name": "cb-model-x"})
results.append(check("POST /serve/active with a name is accepted",
                     r.status_code == 200, f"HTTP {r.status_code}"))

r = client.post("/serve/some-model/config", json={"backend": "not-a-backend"})
results.append(check("POST /serve/{name}/config with a bad backend is refused",
                     r.status_code == 422 and "backend" in str(r.json()), f"HTTP {r.status_code}"))

r = client.post("/serve/some-model/config", json={"backend": "ollama", "port": 99999})
results.append(check("POST /serve/{name}/config with an out-of-range port is refused",
                     r.status_code == 422 and "port" in str(r.json()), f"HTTP {r.status_code}"))

if active_before is None:
    if cookbook._ACTIVE_PATH.exists():
        cookbook._ACTIVE_PATH.unlink()
else:
    cookbook._ACTIVE_PATH.write_text(active_before, encoding="utf-8")

raise SystemExit(0 if all(results) else 1)
