# Local Laya router

Offline loopback classifier for Nexus **Auto** routing. It loads one pinned checkpoint once per process and answers the six-way question in `routing-config.json` (chat, search, coding, pdf, ppt, image).

- Checkpoint: `laya-typed-decisions` revision `4d97aac55f30519d9a992818523e81cd33eedc94`
- `model.safetensors` SHA-256 `4fa56de72383a9d3efa9cfa78955733c81b9fc8067a587ca4beb82c78107a24e` (checked before load and again by Laya)
- Held-out result from the earlier experiment: 67/80 correct, CPU p95 about 824 ms.

Weights are not in this repository. Supply a local checkpoint directory.

## Run

Requires Python with `laya==0.5.13` and CPU `torch` (the existing experiment venv works):

```powershell
$py = 'D:\AisOS-projects\temp-ais\laya-experiment\.venv\Scripts\python.exe'
& $py -B tools\laya\serve.py --model-dir 'D:\AisOS-projects\temp-ais\laya-models\laya-typed-decisions' --port 8768
```

It binds `127.0.0.1` only, blocks outbound sockets after start, writes no access logs and prints `Ready: ...` once the model is resident.

- `GET /health` returns `{"status":"ready","checkpoint":...,"revision":...}`
- `POST /classify` with `Content-Type: application/json` and `{"prompt":"..."}` (at most 4096 UTF-8 bytes) returns `{"route":"coding","confidence":0.41}`
- Returns `400` for bad input, `415` for the wrong content type, `404` for other paths or hosts, and `503` when busy or when the model answer is invalid. `--concurrency` (default 1) bounds in-flight classifications; extra requests are refused, not queued.

## Enable in the Agent service

```powershell
$env:NEXUS_LAYA_URL = 'http://127.0.0.1:8768/classify'   # full POST URL; unset = old Groq/keyword routing
$env:NEXUS_LAYA_MIN_CONFIDENCE = '0.05'                  # optional; default 0.05
```

Only Auto consults Laya; an explicit agent choice wins. A decision that times out (1500 ms), is busy, invalid, oversized or below the minimum confidence falls back to Groq, then keywords. With `LOCAL_ONLY_MODE=true`, Groq is skipped and `NEXUS_LAYA_URL` must point at loopback (`127.x.x.x`, `localhost`, `[::1]`) or `host.docker.internal`; any other host is refused before the prompt is sent (reason `remote_blocked`). A blank or out-of-range `NEXUS_LAYA_MIN_CONFIDENCE` uses the default. Responses over 4 KB are cut off while streaming. Responses include `routing: {source, reason?, elapsedMs}` where `source` is `explicit`, `laya`, `groq` or `keyword`. The token ledger records Laya latency, outcome and the validated label (model `laya-typed-decisions:<route>`) under agent `router`, provider `laya`, never the prompt. The Agent must share the host loopback with this process; a containerised Agent needs a different address.

## Tests

```powershell
cd tools\laya
& $py -B -m unittest -v test_serve
```

These use a fake model and load no weights.
