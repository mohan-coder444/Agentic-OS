# Cookbook service (AgenticOS)

Hardware-aware LLM model recommender + HuggingFace downloader + local
model runner, ported from the Odysseus Cookbook ("What Fits?" scan +
model download).

## Run locally

```bash
cd backend/services/cookbook
pip install -r requirements.txt
uvicorn app:app --port 8004
```

Requires host Ollama (`ollama serve`) for the Run flow.

## How running works

The cookbook container never runs inference itself. The host Ollama server
(GPU-native) does. Registering a downloaded GGUF replicates exactly what
`ollama create` does over HTTP — no shared filesystem, no SSH:

1. SHA-256 the `.gguf` from the container HF cache
2. `HEAD /api/blobs/sha256:<hex>` on Ollama, `PUT` the bytes if missing
3. `POST /api/create {"model": name, "files": {basename: digest}}`

Verified against Ollama 0.30.10 (100% GPU on RTX 4050).

## Endpoints (served behind the gateway at `/cookbook/*`)

| Method | Path | Purpose |
|---|---|---|
| GET | `/cookbook/system?fresh=1` | RAM/CPU/GPU probe |
| GET | `/cookbook/models?use_case=&sort=&limit=&search=&quant=&ctx=&gpu_count=&fit_only=` | Ranked fit table |
| POST | `/cookbook/download` `{repo_id, include?, hf_token?}` | Start streaming HF download (resumable, live progress) |
| GET | `/cookbook/download/{job_id}` | Job status + bytes/speed/ETA/current file |
| POST | `/cookbook/download/{job_id}/cancel` | Stop a running download (partials kept for resume) |
| DELETE | `/cookbook/downloaded/{repo_id}` | Delete downloaded files (cookbook dir + HF cache) |
| GET | `/cookbook/cached` | Repos already in the HF cache (+ GGUF files) |
| POST | `/cookbook/serve` `{repo_id, filename?}` | Register downloaded GGUF with Ollama |
| GET | `/cookbook/serve/models` | Ollama models + source repo links |
| DELETE | `/cookbook/serve/{name}` | Remove model from Ollama |
| GET/POST | `/cookbook/serve/active` | Default local model for Chat/Builds |
| GET | `/cookbook/serve/options/schema` | Flag catalog + backends + port presets |
| GET/POST | `/cookbook/serve/{name}/config` | Run config: backend, port, ticked flags |
| GET | `/cookbook/serve/{name}/command?backend=vllm&port=8000` | vLLM/SGLang command preview |
| POST | `/cookbook/serve/{name}/stop` | Unload from GPU (stays registered) |
| POST | `/cookbook/serve/{name}/start` | Load onto GPU |
| GET | `/cookbook/serve/running` | Currently loaded models |
| GET | `/cookbook/downloads` | Download/Run job history (persisted) |

## Env

| Variable | Default | Purpose |
|---|---|---|
| `OLLAMA_URL` | `http://host.docker.internal:11434` | Host Ollama server |

## Attribution

Fit engine (`hwfit/`, `data/hf_models.json`) adapts Odysseus Cookbook code,
which adapts [`llmfit`](https://github.com/AlexsJones/llmfit) (MIT,
(c) Alex Jones). See `THIRD_PARTY_NOTICES.md`.
