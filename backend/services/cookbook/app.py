"""Cookbook service — hardware-aware LLM model recommender + HF downloader + runner.

Scope: "What Fits?" scan (GET /system, GET /models) + local HuggingFace
model downloads with job tracking (POST /download, GET /download/{id},
GET /cached) + GGUF serving through host Ollama (POST /serve, ...).

Serving model: the cookbook container talks to the host Ollama server over
HTTP (OLLAMA_URL, host.docker.internal on Docker Desktop). Registering a
downloaded GGUF replicates exactly what `ollama create` does: stream the
file bytes to POST /api/blobs/sha256:<hex>, then POST /api/create with
{"model": name, "files": {basename: digest}}. Verified against Ollama
0.30.10 (100% GPU on RTX 4050).

Adapted from Odysseus Cookbook (services/hwfit/, routes/hwfit_routes.py,
routes/cookbook_routes.py download flow), which itself adapts `llmfit`
(MIT, (c) Alex Jones). See THIRD_PARTY_NOTICES.md. Remote-SSH and
vLLM/llama.cpp flows from Odysseus are intentionally out of scope.
"""

import fnmatch
import concurrent.futures
import hashlib
import json
import os
import re
import threading
import time
import uuid
from copy import deepcopy
from pathlib import Path

import httpx
from fastapi import FastAPI, HTTPException
from pydantic import BaseModel, Field, field_validator

from hwfit.fit import rank_models
from hwfit.hardware import detect_system
from hwfit.models import get_models
from service_key import ServiceKeyMiddleware

app = FastAPI(title="AgenticOS Cookbook")
app.add_middleware(ServiceKeyMiddleware)

# NOTE: no CORSMiddleware here on purpose. The gateway owns CORS and echoes
# the frontend origin back. An upstream `Access-Control-Allow-Origin: *`
# header would survive the proxy and browsers REJECT `*` on credentialed
# (cookie) requests — surfacing as an opaque "Network Error" in the UI.

DATA_DIR = Path(os.environ.get("DATA_DIR", "data"))
DATA_DIR.mkdir(parents=True, exist_ok=True)

_REPO_ID_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*/[A-Za-z0-9][A-Za-z0-9._-]*$")
_INCLUDE_RE = re.compile(r"^[A-Za-z0-9._\-*?/\[\]]+$")

_jobs: dict = {}
_jobs_lock = threading.Lock()


class DownloadRequest(BaseModel):
    repo_id: str
    include: str | None = None
    hf_token: str | None = None


_jobs: dict = {}
_jobs_lock = threading.Lock()
_cancel_events: dict[str, threading.Event] = {}
_job_threads: dict[str, threading.Thread] = {}

# Cookbook-managed download dir (bind-mount friendly, resume-capable).
# Layout: <DATA_DIR>/downloads/<org>--<name>/<file…> preserving repo paths.
DL_DIR = Path(os.environ.get("COOKBOOK_DL_DIR", str(DATA_DIR / "downloads")))
DL_DIR.mkdir(parents=True, exist_ok=True)


class DownloadRequest(BaseModel):
    repo_id: str
    include: str | None = None
    hf_token: str | None = None


MAX_CONCURRENT_DOWNLOADS = 2
_TERMINAL_STATUSES = ("done", "error", "cancelled")


def _job_update(job_id: str, **fields):
    with _jobs_lock:
        if job_id in _jobs:
            _jobs[job_id].update(fields)


def _hf_url(repo_id: str, f: str) -> str:
    return f"https://huggingface.co/{repo_id}/resolve/main/{f}"


def _range_ok(repo_id: str, f: str, headers: dict) -> bool:
    try:
        r = httpx.head(_hf_url(repo_id, f), headers=headers, timeout=20, follow_redirects=True)
        return r.headers.get("accept-ranges", "").lower() == "bytes"
    except Exception:
        return False


def _fetch_single(c, repo_id: str, f: str, headers: dict, dest: Path, have: int, ev, on_chunk) -> int:
    """Single-stream download with resume and retries. Returns final on-disk size."""
    last_err = None
    for attempt in range(4):
        if ev.is_set():
            raise InterruptedError("cancelled")
        try:
            return _fetch_single_once(c, repo_id, f, headers, dest, have, ev, on_chunk)
        except InterruptedError:
            raise
        except Exception as e:
            last_err = e
            have = dest.stat().st_size if dest.is_file() else 0
            time.sleep(min(2 ** attempt, 8))
    # caller translates to job error; partial stays for resume
    raise RuntimeError(f"{f}: failed after retries: {last_err}")


def _fetch_single_once(c, repo_id: str, f: str, headers: dict, dest: Path, have: int, ev, on_chunk) -> int:
    req_h = dict(headers)
    if have > 0:
        req_h["Range"] = f"bytes={have}-"
    with c.stream("GET", _hf_url(repo_id, f), headers=req_h) as r:
        if r.status_code not in (200, 206):
            raise RuntimeError(f"HTTP {r.status_code} for {f}")
        mode = "ab" if (r.status_code == 206 and have > 0) else "wb"
        if mode == "wb":
            have = 0
        with open(dest, mode) as out:
            for chunk in r.iter_bytes(1024 * 256):
                if ev.is_set():
                    raise InterruptedError("cancelled")
                out.write(chunk)
                have += len(chunk)
                on_chunk(len(chunk))
    return have


def _fetch_segmented(c, repo_id: str, f: str, headers: dict, dest: Path, size: int, ev, on_chunk, workers: int = 4):
    """Parallel Range download: 4 connections, preallocated file, sidecar resume."""
    n = max(2, min(workers, 8))
    seg = size // n
    bounds = [(i * seg, (i + 1) * seg if i < n - 1 else size) for i in range(n)]
    sidecar = dest.with_name(dest.name + ".parts.json")
    done_set = set()
    try:
        state = json.loads(sidecar.read_text(encoding="utf-8"))
        if state.get("size") == size:
            done_set = set(state.get("done", []))
    except Exception:
        pass
    have = dest.stat().st_size if dest.is_file() else 0
    if not done_set and have > 0:
        for i, (a, b) in enumerate(bounds):  # legacy contiguous prefix
            if have >= b:
                done_set.add(i)
            else:
                break
    with open(dest, "ab"):
        pass
    os.truncate(dest, size)
    fd = os.open(dest, os.O_WRONLY)
    stop = threading.Event()
    try:
        def one(i: int):
            a, b = bounds[i]
            if i in done_set:
                return (i, True)
            h = dict(headers)
            last_err = None
            for attempt in range(4):
                if ev.is_set() or stop.is_set():
                    return (i, False)
                h["Range"] = f"bytes={a}-{b - 1}"
                try:
                    with c.stream("GET", _hf_url(repo_id, f), headers=h) as r:
                        if r.status_code != 206:
                            raise RuntimeError(f"segment {i}: HTTP {r.status_code} (Range refused)")
                        for chunk in r.iter_bytes(1024 * 256):
                            if ev.is_set() or stop.is_set():
                                return (i, False)
                            os.pwrite(fd, chunk, a)
                            a += len(chunk)
                            on_chunk(len(chunk))
                    return (i, True)
                except InterruptedError:
                    raise
                except Exception as e:
                    last_err = e
                    time.sleep(min(2 ** attempt, 8))
            raise RuntimeError(f"segment {i} failed after retries: {last_err}")

        with concurrent.futures.ThreadPoolExecutor(max_workers=n) as ex:
            try:
                results = list(ex.map(one, range(n)))
            except Exception:
                stop.set()
                raise
        finished = done_set | {i for i, ok in results if ok}
        if ev.is_set() or len(finished) < n:
            sidecar.write_text(json.dumps({"size": size, "done": sorted(finished)}), encoding="utf-8")
            raise InterruptedError("cancelled")
        if dest.stat().st_size != size:
            raise RuntimeError("size mismatch after segments")
        try:
            sidecar.unlink()
        except Exception:
            pass
    finally:
        os.close(fd)


def _digest_cache_get(path: Path):
    try:
        cache = json.loads((DL_DIR / ".digests.json").read_text(encoding="utf-8"))
        e = cache.get(str(path))
        st = path.stat()
        if e and e.get("size") == st.st_size and e.get("mtime") == int(st.st_mtime):
            return e.get("digest")
    except Exception:
        pass
    return None


def _digest_cache_put(path: Path, digest: str):
    try:
        p = DL_DIR / ".digests.json"
        cache = json.loads(p.read_text(encoding="utf-8")) if p.exists() else {}
        st = path.stat()
        cache[str(path)] = {"digest": digest, "size": st.st_size, "mtime": int(st.st_mtime)}
        p.write_text(json.dumps(cache), encoding="utf-8")
    except Exception:
        pass


def _run_download(job_id: str, repo_id: str, include: str | None, token: str | None):
    """Streaming, resumable, cancellable HF download with live progress.

    Progress lands in the job dict: status, current_file, files_done,
    files_total, bytes_done, bytes_total, speed_bps (EMA), eta_s.
    """
    try:
        from huggingface_hub import list_repo_files
    except ImportError as e:
        with _jobs_lock:
            _jobs[job_id]["status"] = "error"
            _jobs[job_id]["error"] = f"huggingface_hub not installed: {e}"
            _record_job(_jobs[job_id])
        return
    ev = _cancel_events[job_id]
    headers = {"Authorization": f"Bearer {token}"} if token else {}
    try:
        _job_update(job_id, status="listing")
        try:
            all_files = list_repo_files(repo_id, token=token or None)
        except Exception as e:
            raise RuntimeError(f"cannot list repo files: {e}")
        patterns = [p.strip() for p in (include or "*").split(",") if p.strip()] or ["*"]
        wanted = [f for f in all_files
                  if not f.endswith("/") and any(fnmatch.fnmatch(f, p) or fnmatch.fnmatch(f.split("/")[-1], p) for p in patterns)]
        if not wanted:
            exts = sorted({f.rsplit(".", 1)[-1].lower() for f in all_files if "." in f.split("/")[-1]})
            hint = f" repo has {len(all_files)} files ({', '.join(exts[:8])})"
            gguf_hint = "" if any(e == "gguf" for e in exts) else " - no GGUF here; Run needs a -GGUF build"
            raise RuntimeError(f"no files match {include!r}.{hint}{gguf_hint}")
        dest_root = DL_DIR / repo_id.replace("/", "--")
        total_size, known = 0, 0
        _job_update(job_id, status="sizing", files_total=len(wanted), files_done=0,
                    bytes_done=0, bytes_total=0, current_file="")
        with httpx.Client(timeout=60, follow_redirects=True) as probe:
            sizes = {}
            for f in wanted:
                if ev.is_set():
                    raise InterruptedError("cancelled")
                dest = dest_root / f
                have = dest.stat().st_size if dest.is_file() else 0
                try:
                    hr = probe.head(f"https://huggingface.co/{repo_id}/resolve/main/{f}", headers=headers)
                    size = int(hr.headers.get("content-length") or 0)
                except Exception:
                    size = 0
                if size > 0:
                    known += 1
                    total_size += max(size - have, 0)
                sizes[f] = (size, have)
        _job_update(job_id, bytes_total=total_size if known else 0)
        t_start = time.time()
        done_bytes, ema = 0, 0.0
        last_t, last_b = t_start, 0
        prog_lock = threading.Lock()

        def note_progress():
            nonlocal ema, last_t, last_b
            now = time.time()
            dt = now - last_t
            if dt >= 1.0:
                inst = (done_bytes - last_b) / dt
                ema = inst if ema == 0 else ema * 0.6 + inst * 0.4
                last_t, last_b = now, done_bytes
                remain = max(total_size - done_bytes, 0)
                _job_update(job_id, bytes_done=done_bytes, speed_bps=round(ema),
                            eta_s=round(remain / ema) if ema > 0 else None,
                            elapsed_s=round(now - t_start))

        def add_bytes(n: int):
            nonlocal done_bytes
            with prog_lock:
                done_bytes += n
            note_progress()

        with httpx.Client(timeout=None, follow_redirects=True) as c:
            for idx, f in enumerate(wanted):
                if ev.is_set():
                    raise InterruptedError("cancelled")
                size, have = sizes[f]
                dest = dest_root / f
                if size > 0 and have >= size:
                    _job_update(job_id, files_done=idx + 1, current_file=f)
                    continue
                dest.parent.mkdir(parents=True, exist_ok=True)
                _job_update(job_id, status="downloading", files_done=idx, current_file=f)
                if size >= 32 * 1024 * 1024 and _range_ok(repo_id, f, headers):
                    _fetch_segmented(c, repo_id, f, headers, dest, size, ev, add_bytes)
                    have = size
                else:
                    have = _fetch_single(c, repo_id, f, headers, dest, have, ev, add_bytes)
                _job_update(job_id, files_done=idx + 1, bytes_done=done_bytes)
        # Ground truth from disk: HEAD sizes are unreliable (often absent),
        # so a finished job reports what actually landed.
        actual = sum(f.stat().st_size for f in dest_root.rglob("*") if f.is_file())
        with _jobs_lock:
            _jobs[job_id]["status"] = "done"
            _jobs[job_id]["path"] = str(dest_root)
            _jobs[job_id]["bytes_done"] = actual
            _jobs[job_id]["bytes_total"] = actual
            _jobs[job_id]["elapsed_s"] = round(time.time() - t_start)
        # Auto-run: a finished download with a GGUF registers itself with
        # host Ollama, so it shows up in Running with zero extra clicks.
        ggufs = sorted(dest_root.rglob("*.gguf"), key=lambda f: f.stat().st_size, reverse=True)
        if ggufs and _ollama_ok():
            try:
                name = _register_gguf(ggufs[0], repo_id, job_id)
                with _jobs_lock:
                    _jobs[job_id]["status"] = "done"
                    _jobs[job_id]["path"] = name
                    _jobs[job_id]["ollama_name"] = name
            except Exception as e:
                with _jobs_lock:
                    _jobs[job_id]["run_note"] = f"auto-run failed: {e}"[:300]
        elif ggufs:
            with _jobs_lock:
                _jobs[job_id]["run_note"] = "Ollama offline — press Run to register"
        else:
            with _jobs_lock:
                _jobs[job_id]["run_note"] = "safetensors weights — Running needs a GGUF build (Ollama can't serve safetensors)"
        with _jobs_lock:
            _record_job(_jobs[job_id])
    except InterruptedError:
        with _jobs_lock:
            _jobs[job_id]["status"] = "cancelled"
            _record_job(_jobs[job_id])
    except Exception as e:
        with _jobs_lock:
            _jobs[job_id]["status"] = "error"
            _jobs[job_id]["error"] = str(e)[:500]
            _record_job(_jobs[job_id])


@app.get("/api")
def health():
    return {"msg": "cookbook"}


@app.get("/system")
def get_system(fresh: bool = False):
    """Local hardware probe: RAM, CPU, GPU. fresh=true bypasses the cache."""
    return detect_system(fresh=fresh)


@app.get("/models")
def get_ranked_models(
    use_case: str = "",
    sort: str = "score",
    limit: int = 50,
    search: str = "",
    quant: str = "",
    ctx: str = "",
    gpu_count: str = "",
    fresh: bool = False,
    fit_only: bool = False,
):
    """Rank the model catalog against local hardware."""
    system = deepcopy(detect_system(fresh=fresh))
    if system.get("error"):
        return {"system": system, "models": [], "error": system["error"]}
    if not get_models():
        return {"system": system, "models": [], "error": "model catalog missing"}
    if gpu_count != "":
        try:
            n = int(gpu_count)
        except ValueError:
            raise HTTPException(400, "gpu_count must be an integer")
        if n == 0:
            system["has_gpu"] = False
            system["gpu_vram_gb"] = 0
            system["gpu_count"] = 0
            system["gpu_only"] = False
            system.pop("active_group", None)
    try:
        target_context = int(ctx) if ctx else None
    except ValueError:
        target_context = None
    if target_context is not None:
        target_context = max(1024, min(target_context, 1000000))
    results = rank_models(
        system,
        use_case=use_case or None,
        limit=limit,
        search=search or None,
        sort=sort,
        quant=quant or None,
        target_context=target_context,
        fit_only=fit_only,
    )
    return {"system": system, "models": results}


@app.post("/download")
def start_download(req: DownloadRequest):
    """Download a HuggingFace repo in a background thread. Returns a job id."""
    if not req.repo_id or not _REPO_ID_RE.match(req.repo_id):
        raise HTTPException(400, "Invalid repo_id — must be <org>/<name>")
    if req.include and not _INCLUDE_RE.match(req.include):
        raise HTTPException(400, "Invalid include pattern")
    token = req.hf_token or os.environ.get("HF_TOKEN") or None
    job_id = f"cookbook-dl-{uuid.uuid4().hex[:8]}"
    with _jobs_lock:
        running = sum(
            1 for j in _jobs.values()
            if j.get("kind") == "download" and j.get("status") not in _TERMINAL_STATUSES
        )
        if running >= MAX_CONCURRENT_DOWNLOADS:
            raise HTTPException(429, "Two downloads are already running. Wait for one to finish, then try again.")
        _jobs[job_id] = {"job_id": job_id, "repo_id": req.repo_id, "status": "queued", "kind": "download",
                         "bytes_done": 0, "bytes_total": 0, "speed_bps": 0, "eta_s": None,
                         "started_at": time.time()}
    _cancel_events[job_id] = threading.Event()
    t = threading.Thread(
        target=_run_download, args=(job_id, req.repo_id, req.include, token), daemon=True
    )
    _job_threads[job_id] = t
    t.start()
    return {"ok": True, "job_id": job_id}


@app.post("/download/{job_id}/cancel")
def cancel_download(job_id: str):
    """Stop a running download (partial files stay for resume)."""
    with _jobs_lock:
        job = _jobs.get(job_id)
    if not job:
        raise HTTPException(404, "unknown job id")
    if job.get("status") in ("done", "error", "cancelled"):
        return {"ok": True, "status": job["status"]}
    ev = _cancel_events.get(job_id)
    if ev:
        ev.set()
    t = _job_threads.get(job_id)
    if t is None or not t.is_alive():
        # No live worker to observe the event — flip it now.
        with _jobs_lock:
            _jobs[job_id]["status"] = "cancelled"
            _record_job(_jobs[job_id])
        return {"ok": True, "status": "cancelled"}
    return {"ok": True, "status": "cancelling"}


@app.delete("/downloaded/{repo_id:path}")
def delete_downloaded(repo_id: str):
    """Delete a cookbook-downloaded model from disk and drop its history rows.

    Idempotent: unknown or already-removed repos still purge history and
    return ok, so the UI row visibly clears instead of erroring. A repo with
    an in-flight download is refused instead — deleting it would orphan the
    worker: it keeps transferring bytes while no longer counting toward the
    concurrent-download cap, and its purged cancel event means it can never
    be stopped.
    """
    if not repo_id or not _REPO_ID_RE.match(repo_id):
        raise HTTPException(400, "Invalid repo_id")
    with _jobs_lock:
        running = [
            jid for jid, j in _jobs.items()
            if j.get("repo_id") == repo_id and j.get("kind") == "download"
            and j.get("status") not in _TERMINAL_STATUSES
        ]
    if running:
        raise HTTPException(
            409,
            f"A download for {repo_id} is still running. Cancel it, wait for it to stop, then delete this repo again.",
        )
    removed = []
    target = DL_DIR / repo_id.replace("/", "--")
    if target.is_dir():
        import shutil
        shutil.rmtree(target, ignore_errors=True)
        removed.append(str(target))
    cache = Path(os.path.expanduser("~/.cache/huggingface/hub")) / ("models--" + repo_id.replace("/", "--"))
    if cache.is_dir():
        import shutil
        shutil.rmtree(cache, ignore_errors=True)
        removed.append("hfcache:" + repo_id)
    purged = _purge_history_for_repo(repo_id)
    with _jobs_lock:
        for jid in [jid for jid, j in _jobs.items() if j.get("repo_id") == repo_id]:
            _jobs.pop(jid, None)
            _cancel_events.pop(jid, None)
    # Cascade: unregister every Ollama model sourced from this repo, wiping
    # its bytes from the laptop too (API delete leaves orphan blobs).
    ollama_purged, bytes_freed = [], 0
    for nm, info in list(_load_registry().items()):
        if (info or {}).get("repo_id") == repo_id:
            try:
                res = _ollama_purge_model(nm)
                ollama_purged.append(nm)
                bytes_freed += res.get("freed_bytes", 0)
            except Exception:
                pass
    return {"ok": True, "removed": removed, "history_purged": purged,
            "ollama_purged": ollama_purged, "bytes_freed": bytes_freed}


def _purge_history_for_repo(repo_id: str) -> int:
    try:
        hist = json.loads(_JOBS_PATH.read_text(encoding="utf-8"))
    except Exception:
        return 0
    kept = [h for h in hist if h.get("repo_id") != repo_id]
    _JOBS_PATH.write_text(json.dumps(kept[:50], indent=2), encoding="utf-8")
    return len(hist) - len(kept)


@app.get("/download/{job_id}")
def download_status(job_id: str):
    with _jobs_lock:
        job = _jobs.get(job_id)
    if not job:
        raise HTTPException(404, "unknown job id")
    # Reap orphans: a non-terminal job whose worker thread is gone (service
    # restart, killed thread) would otherwise read "registering" forever.
    # Grace period avoids racing a thread that hasn't started yet.
    if job.get("status") not in ("done", "error", "cancelled"):
        t = _job_threads.get(job_id)
        age = time.time() - job.get("started_at", time.time())
        if age > 30 and (t is None or not t.is_alive()):
            with _jobs_lock:
                _jobs[job_id]["status"] = "error"
                _jobs[job_id]["error"] = "worker stopped unexpectedly — retry the operation"
                _record_job(_jobs[job_id])
                job = _jobs[job_id]
    return job


@app.get("/cached")
def cached_models():
    """List repos already on disk (cookbook downloads dir + HF hub cache)."""
    models = {}
    if DL_DIR.is_dir():
        for d in sorted(DL_DIR.iterdir()):
            if not d.is_dir() or "--" not in d.name:
                continue
            # org--name → org/name (first -- is the separator)
            parts = d.name.split("--")
            rid = parts[0] + "/" + "--".join(parts[1:])
            size = sum(f.stat().st_size for f in d.rglob("*") if f.is_file())
            models[rid] = {"repo_id": rid, "size_bytes": size, "gguf_files": [f.name for f in _ggufs_for_repo(rid)], "location": "cookbook"}
    cache = Path(os.path.expanduser("~/.cache/huggingface/hub"))
    if cache.is_dir():
        for d in sorted(cache.iterdir()):
            if not d.name.startswith("models--"):
                continue
            rid = d.name.replace("models--", "").replace("--", "/")
            if rid in models:
                continue
            size = sum(f.stat().st_size for f in (d / "blobs").glob("*") if f.is_file()) if (d / "blobs").is_dir() else 0
            models[rid] = {"repo_id": rid, "size_bytes": size, "gguf_files": [f.name for f in _ggufs_for_repo(rid)], "location": "hfcache"}
    return {"models": list(models.values())}


# ── Serve: register downloaded GGUFs with host Ollama ──

OLLAMA_URL = os.environ.get("OLLAMA_URL", "http://host.docker.internal:11434").rstrip("/")
# Optional bind-mount of the host Ollama store (e.g. /ollama-models). When
# present, deletes also remove blob bytes + manifests from laptop disk —
# the Ollama API alone only drops the manifest and orphans the blobs.
OLLAMA_STORE_DIR = os.environ.get("OLLAMA_STORE_DIR", "")
_REGISTRY_PATH = DATA_DIR / "serve_registry.json"
_ACTIVE_PATH = DATA_DIR / "active_model.json"
_OLLAMA_NAME_RE = re.compile(r"[^a-z0-9._-]+")


def _ollama_name(repo_id: str, gguf_name: str) -> str:
    short = repo_id.split("/")[-1].lower()
    short = re.sub(r"[-_.]?gguf$", "", short)
    quant = ""
    m = re.search(r"(q\d[^.]*|iq\d[^.]*|bf16|f16|fp16)", gguf_name.lower())
    if m:
        quant = "-" + m.group(1).replace("_", "-")
    name = _OLLAMA_NAME_RE.sub("-", f"cb-{short}{quant}")[:60].strip("-")
    return name or f"cb-model-{uuid.uuid4().hex[:6]}"


def _ggufs_for_repo(repo_id: str) -> list[Path]:
    """Find .gguf files for a repo: cookbook downloads dir first, then HF cache."""
    out = []
    mine = DL_DIR / repo_id.replace("/", "--")
    if mine.is_dir():
        out.extend(sorted(mine.rglob("*.gguf"), key=lambda f: f.stat().st_size, reverse=True))
    if out:
        return out
    cache = Path(os.path.expanduser("~/.cache/huggingface/hub"))
    d = cache / ("models--" + repo_id.replace("/", "--"))
    snaps = d / "snapshots"
    if not snaps.is_dir():
        return []
    for snap in snaps.iterdir():
        if snap.is_dir():
            out.extend(sorted(snap.rglob("*.gguf"), key=lambda f: f.stat().st_size, reverse=True))
    return out


def _load_registry() -> dict:
    try:
        return json.loads(_REGISTRY_PATH.read_text(encoding="utf-8"))
    except Exception:
        return {}


def _save_registry(reg: dict):
    _REGISTRY_PATH.write_text(json.dumps(reg, indent=2), encoding="utf-8")


def _sha256_file(path: Path) -> str:
    cached = _digest_cache_get(path)
    if cached:
        return cached
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(8 * 1024 * 1024), b""):
            h.update(chunk)
    digest = f"sha256:{h.hexdigest()}"
    _digest_cache_put(path, digest)
    return digest


def _ollama_purge_model(name: str) -> dict:
    """Remove an Ollama model COMPLETELY: API delete (manifest) + blob bytes
    + manifest dirs from the mounted host store. Returns freed byte count."""
    freed = 0
    removed = []
    reg = _load_registry()
    entry = reg.get(name, {})
    digest = entry.get("blob_digest", "")
    try:
        # NOTE: httpx.delete() takes no body kwarg — use request().
        r = httpx.request("DELETE", f"{OLLAMA_URL}/api/delete", json={"model": name}, timeout=30)
        if r.status_code not in (200, 404):
            raise RuntimeError(f"HTTP {r.status_code}: {r.text[:200]}")
        removed.append("manifest(api)")
    except Exception as e:
        # keep going: file-level cleanup below still frees the bytes
        removed.append(f"api-skip:{type(e).__name__}")
    store = Path(OLLAMA_STORE_DIR) if OLLAMA_STORE_DIR else None
    if store and store.is_dir():
        hexpart = (digest.split(":", 1)[-1] if digest and ":" in digest else "")
        if hexpart:
            bf = store / "blobs" / f"sha256-{hexpart}"
            if bf.is_file():
                try:
                    freed += bf.stat().st_size
                    bf.unlink()
                    removed.append(f"blob:sha256-{hexpart[:12]}")
                except Exception:
                    pass
        for tag in (name, name.split(":")[0]):
            for mf in list((store / "manifests").rglob("*")):
                if mf.is_file() and tag in mf.parts:
                    try:
                        mf.unlink()
                        removed.append("manifest(file)")
                    except Exception:
                        pass
    if name in reg:
        reg.pop(name, None)
        _save_registry(reg)
    try:
        active = json.loads(_ACTIVE_PATH.read_text(encoding="utf-8"))
        if active.get("name") in (name, name.split(":")[0]) and _ACTIVE_PATH.exists():
            _ACTIVE_PATH.unlink()
    except Exception:
        pass
    return {"freed_bytes": freed, "removed": removed}


def _ollama_ok() -> bool:
    try:
        r = httpx.get(f"{OLLAMA_URL}/api/tags", timeout=8)
        return r.status_code == 200
    except Exception:
        return False
    try:
        r = httpx.get(f"{OLLAMA_URL}/api/tags", timeout=8)
        return r.status_code == 200
    except Exception:
        return False


class ServeRequest(BaseModel):
    repo_id: str
    filename: str | None = None  # pick a specific .gguf; default = largest


class SetActiveRequest(BaseModel):
    """Body for POST /serve/active. A model name from the registry."""
    name: str = Field(min_length=1, max_length=200)


class SetRunConfigRequest(BaseModel):
    """Body for POST /serve/{name}/config.

    Only the keys the run-config UI sends are accepted. `options` holds the
    per-flag values; unknown flags are still filtered by the handler so the
    UI can report them.
    """
    backend: str = Field(default="ollama", max_length=32)
    port: int = Field(default=8000, ge=1, le=65535)
    options: dict = Field(default_factory=dict)

    # BACKENDS lives further down the module, so it is read at request time.
    # Checking it here keeps a typo in the backend name a 422 with the field
    # name, next to the other body validation, instead of a handler 400.
    @field_validator("backend")
    @classmethod
    def _known_backend(cls, v: str) -> str:
        if v.lower() not in BACKENDS:
            raise ValueError(f"backend must be one of {BACKENDS}")
        return v


def _register_gguf(gguf: Path, repo_id: str, job_id: str | None = None) -> str:
    """Hash → blob upload → ollama create → registry. Returns model name.

    Raises on failure. When job_id is given, posts hashing/uploading/
    registering status updates to that job and honors its cancel event.
    """
    def mark(**fields):
        if job_id:
            with _jobs_lock:
                if job_id in _jobs:
                    _jobs[job_id].update(fields)

    def cancelled() -> bool:
        ev = _cancel_events.get(job_id) if job_id else None
        return bool(ev and ev.is_set())

    name = _ollama_name(repo_id, gguf.name)
    mark(status="hashing", ollama_name=name)
    digest = _sha256_file(gguf)
    if cancelled():
        raise InterruptedError("cancelled")
    # Fail fast when the host disk can't hold blob + working copy.
    store = Path(OLLAMA_STORE_DIR) if OLLAMA_STORE_DIR else None
    if store and store.is_dir():
        import shutil
        free = shutil.disk_usage(store).free
        need = gguf.stat().st_size * 2 + 512 * 1024 * 1024
        if free < need:
            raise RuntimeError(
                f"not enough disk for register (~{need / 1e9:.1f} GB needed, "
                f"{free / 1e9:.1f} GB free on {store})")
    with httpx.Client(base_url=OLLAMA_URL, timeout=600) as c:
        head = c.head(f"/api/blobs/{digest}")
        if head.status_code != 200:
            mark(status="uploading")
            size = gguf.stat().st_size
            sent = 0

            def chunked():
                nonlocal sent
                with open(gguf, "rb") as f:
                    while True:
                        if cancelled():
                            raise InterruptedError("cancelled")
                        chunk = f.read(4 * 1024 * 1024)
                        if not chunk:
                            return
                        sent += len(chunk)
                        mark(uploaded_bytes=sent, upload_total=size)
                        yield chunk

            try:
                up = c.post(f"/api/blobs/{digest}", content=chunked())
            except InterruptedError:
                raise
            if up.status_code not in (200, 201):
                raise RuntimeError(f"blob upload failed: HTTP {up.status_code}")
        if cancelled():
            raise InterruptedError("cancelled")
        mark(status="registering")
        params = {k: v for k, v in _run_config(name)["options"].items() if v is not None}
        payload = {"model": name, "files": {gguf.name: digest}}
        if params:
            payload["parameters"] = params
        cr = c.post("/api/create", json=payload)
        if cr.status_code != 200:
            raise RuntimeError(f"ollama create failed: {cr.text[:300]}")
        ok, tail = False, ""
        for line in cr.text.splitlines():
            try:
                tail = json.loads(line).get("status", tail)
            except Exception:
                pass
            if tail == "success":
                ok = True
        if not ok:
            raise RuntimeError(f"ollama create did not succeed (last status: {tail})")
    reg = _load_registry()
    reg[name] = {"repo_id": repo_id, "gguf": gguf.name, "size_bytes": gguf.stat().st_size,
                 "blob_digest": digest}
    _save_registry(reg)
    return name


def _run_serve(job_id: str, repo_id: str, filename: str | None):
    def fail(msg: str):
        with _jobs_lock:
            _jobs[job_id]["status"] = "error"
            _jobs[job_id]["error"] = msg[:500]
            _record_job(_jobs[job_id])

    with _jobs_lock:
        _jobs[job_id]["status"] = "preparing"
    ggufs = _ggufs_for_repo(repo_id)
    if filename:
        ggufs = [g for g in ggufs if g.name == filename]
    if not ggufs:
        fail(f"no .gguf found for {repo_id} — download a GGUF build first")
        return
    try:
        name = _register_gguf(ggufs[0], repo_id, job_id)
        with _jobs_lock:
            _jobs[job_id]["status"] = "done"
            _jobs[job_id]["path"] = name
            _record_job(_jobs[job_id])
    except InterruptedError:
        with _jobs_lock:
            _jobs[job_id]["status"] = "cancelled"
            _record_job(_jobs[job_id])
    except Exception as e:
        fail(f"{type(e).__name__}: {e}")


@app.post("/serve")
def start_serve(req: ServeRequest):
    """Register a downloaded GGUF with host Ollama so Chat/Builds can use it."""
    if not req.repo_id or not _REPO_ID_RE.match(req.repo_id):
        raise HTTPException(400, "Invalid repo_id — must be <org>/<name>")
    if not _ollama_ok():
        raise HTTPException(502, f"Ollama not reachable at {OLLAMA_URL} — start `ollama serve` on the host")
    job_id = f"cookbook-run-{uuid.uuid4().hex[:8]}"
    with _jobs_lock:
        _jobs[job_id] = {"job_id": job_id, "repo_id": req.repo_id, "status": "queued", "kind": "serve",
                         "started_at": time.time()}
    _cancel_events[job_id] = threading.Event()
    t = threading.Thread(target=_run_serve, args=(job_id, req.repo_id, req.filename), daemon=True)
    _job_threads[job_id] = t
    t.start()
    return {"ok": True, "job_id": job_id}


@app.get("/serve/models")
def serve_models():
    """Ollama models merged with the cookbook registry (source repo link)."""
    reg = _load_registry()
    try:
        r = httpx.get(f"{OLLAMA_URL}/api/tags", timeout=15)
        tags = r.json().get("models", []) if r.status_code == 200 else []
    except Exception:
        tags = []
    models = []
    for t in tags:
        nm = t.get("model") or t.get("name", "")
        info = reg.get(nm, {}) or reg.get(nm.split(":")[0], {})
        short = nm.split(":")[0]
        models.append({
            "name": short,
            "size_bytes": t.get("size", 0),
            "repo_id": info.get("repo_id", ""),
            "gguf": info.get("gguf", ""),
            "managed": short in reg or nm in reg,
        })
    return {"models": models, "ollama_reachable": _ollama_ok()}


@app.delete("/serve/{name}")
def delete_served(name: str):
    if not re.fullmatch(r"[A-Za-z0-9._:-]+", name):
        raise HTTPException(400, "invalid model name")
    if not _ollama_ok():
        raise HTTPException(502, f"Ollama not reachable at {OLLAMA_URL}")
    res = _ollama_purge_model(name)
    return {"ok": True, **res}


@app.get("/serve/active")
def get_active():
    """Which local model Chat/Builds use by default (agent service reads this)."""
    try:
        return json.loads(_ACTIVE_PATH.read_text(encoding="utf-8"))
    except Exception:
        return {"name": os.environ.get("LOCAL_LLM_MODEL", "")}


@app.post("/serve/active")
def set_active(req: SetActiveRequest):
    name = req.name.strip()
    if not name:
        raise HTTPException(400, "name is required")
    _ACTIVE_PATH.write_text(json.dumps({"name": name}), encoding="utf-8")
    return {"ok": True, "name": name}


# ── Run config: backends, ports, Ollama flags ──
# Every flag below was verified against the running Ollama (0.30.10): keys it
# rejects ("invalid option provided" in server log: num_ubatch, offload_kqv,
# flash_attention, cache_type_k/v, use_mlock) are deliberately absent.
# `llama_flag` shows the equivalent llama-server CLI switch so the UI can
# display the familiar flag names; Ollama itself is driven via options.

OPTIONS_SCHEMA = [
    {"group": "Sampling", "key": "temperature", "type": "number", "default": 0.6, "recommended": 0.6, "llama_flag": "--temp", "desc": "Creativity. Lower = deterministic."},
    {"group": "Sampling", "key": "top_p", "type": "number", "default": 0.95, "recommended": 0.95, "llama_flag": "--top-p", "desc": "Nucleus sampling cutoff."},
    {"group": "Sampling", "key": "top_k", "type": "number", "default": 20, "recommended": 20, "llama_flag": "--top-k", "desc": "Top-K sampling."},
    {"group": "Sampling", "key": "min_p", "type": "number", "default": 0.05, "recommended": 0.05, "llama_flag": "--min-p", "desc": "Minimum token probability."},
    {"group": "Sampling", "key": "repeat_penalty", "type": "number", "default": 1.05, "recommended": 1.05, "llama_flag": "--repeat-penalty", "desc": "Repetition penalty."},
    {"group": "Sampling", "key": "presence_penalty", "type": "number", "default": 0.0, "recommended": 0.0, "llama_flag": "--presence-penalty", "desc": "Presence penalty (0 = off)."},
    {"group": "Sampling", "key": "frequency_penalty", "type": "number", "default": 0.0, "recommended": 0.0, "llama_flag": "--frequency-penalty", "desc": "Frequency penalty (0 = off)."},
    {"group": "Sampling", "key": "seed", "type": "number", "default": -1, "recommended": -1, "llama_flag": "--seed", "desc": "-1 = random each run."},
    {"group": "Sampling", "key": "num_predict", "type": "number", "default": -1, "recommended": -1, "llama_flag": "-n", "desc": "Max tokens to generate (-1 = unlimited)."},
    {"group": "Context & Memory", "key": "num_ctx", "type": "number", "default": 4096, "recommended": 32768, "llama_flag": "--ctx-size", "desc": "Context window. Reloads model on change."},
    {"group": "Context & Memory", "key": "num_batch", "type": "number", "default": 512, "recommended": 512, "llama_flag": "--batch-size", "desc": "Prompt batch size."},
    {"group": "Context & Memory", "key": "num_keep", "type": "number", "default": 4, "recommended": 4, "llama_flag": "--keep", "desc": "Tokens to keep on context shift."},
    {"group": "Context & Memory", "key": "use_mmap", "type": "bool", "default": True, "recommended": True, "llama_flag": "--no-mmap off", "desc": "Memory-map weights (faster load)."},
    {"group": "GPU & Compute", "key": "num_gpu", "type": "number", "default": 999, "recommended": 999, "llama_flag": "--n-gpu-layers", "desc": "Layers on GPU (999 = all)."},
    {"group": "GPU & Compute", "key": "num_thread", "type": "number", "default": 8, "recommended": 8, "llama_flag": "--threads", "desc": "CPU threads."},
    {"group": "GPU & Compute", "key": "main_gpu", "type": "number", "default": 0, "recommended": 0, "llama_flag": "--main-gpu", "desc": "Primary GPU index."},
    {"group": "GPU & Compute", "key": "repeat_last_n", "type": "number", "default": 64, "recommended": 64, "llama_flag": "--repeat-last-n", "desc": "Lookback window for repeat penalty."},
]
_SCHEMA_KEYS = {f["key"] for f in OPTIONS_SCHEMA}
_DEFAULT_OPTIONS = {f["key"]: f["default"] for f in OPTIONS_SCHEMA}

BACKENDS = ["ollama", "vllm", "sglang"]
_PORT_PRESETS = [8000, 8001, 8080, 11434, 30000]


@app.get("/serve/options/schema")
def options_schema():
    """Flag catalog for the Run-config UI, with recommended values."""
    return {
        "flags": OPTIONS_SCHEMA,
        "backends": [
            {"id": "ollama", "label": "Ollama (GPU, one-click Run)", "ready": True},
            {"id": "vllm", "label": "vLLM (command preview)", "ready": False, "note": "Needs safetensors weights + vLLM on a CUDA host. We generate the exact command."},
            {"id": "sglang", "label": "SGLang (command preview)", "ready": False, "note": "Needs safetensors weights + SGLang on a CUDA host. We generate the exact command."},
        ],
        "port_presets": _PORT_PRESETS,
        "auto_managed": [
            "flash-attn (Ollama: auto → enabled on CUDA)",
            "KV cache q8_0 (Ollama default)",
            "ubatch 512 (Ollama default)",
        ],
    }


def _run_config(name: str) -> dict:
    reg = _load_registry()
    cfg = (reg.get(name) or {}).get("config") or {}
    merged = {
        "backend": cfg.get("backend", "ollama"),
        "port": cfg.get("port", 8000),
        "options": {**_DEFAULT_OPTIONS, **(cfg.get("options") or {})},
    }
    return merged


@app.get("/serve/{name}/config")
def get_run_config(name: str):
    return _run_config(name)


@app.post("/serve/{name}/config")
def set_run_config(name: str, req: SetRunConfigRequest):
    backend = (req.backend or "ollama").lower()
    if backend not in BACKENDS:
        raise HTTPException(400, f"backend must be one of {BACKENDS}")
    port = int(req.port)
    options, rejected = {}, []
    for k, v in (req.options or {}).items():
        if k in _SCHEMA_KEYS:
            options[k] = v
        else:
            rejected.append(k)
    reg = _load_registry()
    entry = reg.get(name, {})
    entry["config"] = {"backend": backend, "port": port, "options": options}
    reg[name] = entry
    _save_registry(reg)
    return {"ok": True, "config": _run_config(name), "rejected": rejected}


@app.get("/serve/{name}/command")
def serve_command(name: str, backend: str = "vllm", port: int = 8000):
    """Copy-paste serve command for vLLM/SGLang backends (Ollama needs none)."""
    backend = (backend or "").lower()
    if backend not in ("vllm", "sglang"):
        raise HTTPException(400, "command preview is for vllm/sglang (ollama runs one-click)")
    reg = _load_registry()
    repo = (reg.get(name) or {}).get("repo_id", name)
    if backend == "vllm":
        cmd = (
            f"pip install vllm  # once, on the CUDA host\n"
            f"vllm serve {repo} --port {port} "
            f"--gpu-memory-utilization 0.85 --max-model-len 8192 --enforce-eager"
        )
    else:
        cmd = (
            f"pip install sglang[all]  # once, on the CUDA host\n"
            f"python -m sglang.launch_server --model-path {repo} --port {port} "
            f"--mem-fraction-static 0.85 --context-length 8192"
        )
    return {"backend": backend, "port": port, "repo_id": repo, "command": cmd}


@app.post("/serve/{name}/stop")
def stop_served(name: str):
    """Unload the model from GPU (keeps it registered)."""
    try:
        with httpx.Client(base_url=OLLAMA_URL, timeout=120) as c:
            r = c.post("/api/generate", json={"model": name, "keep_alive": 0})
    except Exception as e:
        raise HTTPException(502, f"Ollama unreachable: {e}")
    if r.status_code != 200:
        raise HTTPException(502, f"Ollama stop failed: {r.text[:200]}")
    return {"ok": True, "loaded": False}


@app.post("/serve/{name}/start")
def start_served(name: str):
    """Load the model onto GPU (no tokens generated)."""
    try:
        with httpx.Client(base_url=OLLAMA_URL, timeout=600) as c:
            r = c.post("/api/generate", json={"model": name, "keep_alive": "30m"})
    except Exception as e:
        raise HTTPException(502, f"Ollama unreachable: {e}")
    if r.status_code != 200:
        raise HTTPException(502, f"Ollama start failed: {r.text[:200]}")
    return {"ok": True, "loaded": True}


@app.get("/serve/running")
def serve_running():
    """Models currently loaded (GPU/CPU) with expiry."""
    try:
        r = httpx.get(f"{OLLAMA_URL}/api/ps", timeout=15)
        items = r.json().get("models", []) if r.status_code == 200 else []
    except Exception:
        items = []
    return {"models": [
        {"name": (m.get("model") or m.get("name", "")).split(":")[0],
         "size_vram": m.get("size_vram", 0), "size": m.get("size", 0),
         "context_length": m.get("context_length", 0),
         "expires_at": m.get("expires_at", "")}
        for m in items
    ]}


# ── Downloads history (persisted; jobs dict is memory-only) ──

_JOBS_PATH = DATA_DIR / "download_jobs.json"


def _record_job(job: dict):
    try:
        hist = json.loads(_JOBS_PATH.read_text(encoding="utf-8"))
    except Exception:
        hist = []
    hist = [h for h in hist if h.get("job_id") != job.get("job_id")]
    hist.insert(0, {k: job.get(k) for k in ("job_id", "repo_id", "status", "kind", "error", "path", "ollama_name", "run_note", "bytes_done", "bytes_total", "elapsed_s")})
    _JOBS_PATH.write_text(json.dumps(hist[:50], indent=2), encoding="utf-8")


@app.get("/downloads")
def download_history():
    """Persisted download/run job history plus live jobs.

    Backfills sizes for old `done` rows recorded before byte tracking (or
    whose HEAD sizes were unknown) by statting what's actually on disk.
    """
    try:
        hist = json.loads(_JOBS_PATH.read_text(encoding="utf-8"))
    except Exception:
        hist = []
    with _jobs_lock:
        live = [dict(v) for v in _jobs.values()]
    seen = {j["job_id"] for j in live}
    out = list(live)
    dirty = False
    for h in hist:
        if h.get("job_id") in seen:
            continue
        # A persisted row in a non-terminal state is an orphan by definition:
        # live jobs are returned above, so no worker can still own this one
        # (service restarted mid-job). Flip it instead of showing it forever.
        if h.get("status") not in ("done", "error", "cancelled"):
            h = dict(h)
            h["status"] = "error"
            h["error"] = "interrupted (service restarted?) — safe to retry, partial files resume"
            dirty = True
        if h.get("status") == "done" and h.get("kind") == "download" and not h.get("bytes_total"):
            h = dict(h)
            h["bytes_done"] = h["bytes_total"] = _disk_size_for_repo(h.get("repo_id", ""))
        if (h.get("status") == "done" and h.get("kind") == "download"
                and not h.get("ollama_name") and not h.get("run_note")):
            h = dict(h)
            target = DL_DIR / h.get("repo_id", "").replace("/", "--")
            has_gguf = target.is_dir() and any(target.rglob("*.gguf"))
            if not has_gguf:
                h["run_note"] = "safetensors weights — Running needs a GGUF build (Ollama can't serve safetensors)"
        out.append(h)
    if dirty:
        try:
            fixed = {j["job_id"]: j for j in out}
            merged = [fixed.get(h.get("job_id"), h) for h in hist]
            _JOBS_PATH.write_text(json.dumps(merged[:50], indent=2), encoding="utf-8")
        except Exception:
            pass
    return {"jobs": out, "hf_token_configured": bool(os.environ.get("HF_TOKEN"))}


def _disk_size_for_repo(repo_id: str) -> int:
    total = 0
    target = DL_DIR / repo_id.replace("/", "--")
    if target.is_dir():
        total += sum(f.stat().st_size for f in target.rglob("*") if f.is_file())
    cache = Path(os.path.expanduser("~/.cache/huggingface/hub")) / ("models--" + repo_id.replace("/", "--"))
    if cache.is_dir():
        blobs = cache / "blobs"
        if blobs.is_dir():
            total += sum(f.stat().st_size for f in blobs.glob("*") if f.is_file())
    return total
