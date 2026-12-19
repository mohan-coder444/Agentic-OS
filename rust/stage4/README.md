# Stage 4 Cookbook scoring oracle

`capture-scoring.py` records what the *unchanged* Python Cookbook scorer
(`backend/services/cookbook/hwfit`) returns for eight pinned hardware profiles.
It is a development oracle only: it is never shipped, never started as a
service and never used at runtime. Later Stage 4 tasks compare the Rust port
against these files value for value, so a ranking difference is separated from
hardware detection, downloads or routing.

The script imports `hwfit.fit` and `hwfit.models` directly, asks
`rank_models` / `estimate_memory_gb` for their answers and writes JSON. It does
not start the service, does not use the network and does not read any recorded
HTTP response; `capture-scoring.test.mjs` enforces that last point and is the
only side that may compare against the recordings. It also disables bytecode
writing so `backend/services/cookbook` stays byte-unchanged.

## Running it

Python 3.10 at `C:\Program Files\Python310\python.exe` (anything 3.10+ works for
the scorer; the oracle was captured with 3.10.11):

```powershell
& "C:\Program Files\Python310\python.exe" -B rust/stage4/capture-scoring.py --out rust/stage4/oracle
node --test rust/stage4/capture-scoring.test.mjs
```

Re-running the capture must not change `rust/stage4/oracle` (`git diff --exit-code`).

## Inputs: `profiles/<name>.json`

Each file is the `system` dict `detect_system` returns, key order included.

| Profile | Shape |
| --- | --- |
| `case-103` | The recorded case-102 CPU-only shape: `AMD Ryzen 7 8845HS w/ Radeon 780M Graphics`, 16 cores, 7.4 GiB total, **6.2 GiB available**, no GPU, `cpu_x86`, `gpu_error: null` |
| `cpu-64g` | CPU-only, 64 GiB total / 51.2 GiB available, 32 threads |
| `amd-igpu` | `has_gpu: false` with a `gpu_error` diagnostic: an AMD iGPU without usable dedicated memory falls back to CPU scoring |
| `nvidia-6g` | One CUDA GPU, 6 GiB (`RTX 3060 Laptop`) |
| `nvidia-24g` | One CUDA GPU, 24 GiB (`RTX 4090`) |
| `nvidia-2x24g` | Two identical CUDA GPUs (`gpu_count: 2`, `homogeneous: true`, 48 GiB total) |
| `rocm-rdna` | `backend: "rocm"`, `gpu_arch: "gfx1100"`, `gpu_family: "rdna"` (`RX 7900 XTX`, 24 GiB) |
| `apple-mps` | `backend: "mps"`, unified memory, 48 GiB GPU budget out of 64 GiB (`Apple M4 Max`) |

`case-103` is the recorded case-102 body with the masked free-RAM field filled
with `"available_ram_gb":6.2`. That value is a test input inferred from the
recording (only 6.2 of the 75 tenths reproduced the full case-103 body); it is a
profile input, never an injected answer.

`apple-mps` pins the literal `backend: "mps"` because the brief requires it. Real
detection never emits that string: the Apple path returns `"metal"`
(`hardware.py:351`), and only the GGUF-only filter at `fit.py:577` treats `mps`,
`metal` and `apple` alike. Everywhere else the backend string is read literally:
`_estimate_speed` falls through to `FALLBACK_K.get(backend, 70)` (`fit.py:38`,
`fit.py:115`), so `mps` gets 70 where `metal` gets 150 whenever the bandwidth
lookup does not apply (it only serves the `gpu` and `cpu_offload` run modes). The
oracle shows the difference: in the `gpu_count=0` case Qwen/Qwen3.6-35B-A3B runs
`cpu_only` at 26.8 tok/s under `mps`, where `metal` would give 57.5. The Rust
port must treat the backend string literally — reproduce the `mps` default of 70
and never map `mps` to `metal`.

The discrete-GPU profiles carry `"unified_memory": false`, a key the Windows
detection path does not emit for discrete CUDA or ROCm GPUs (`_detect_windows`
never sets it; only the Linux GPU block in `detect_system` adds it). It is inert
for scoring: `fit.py` never reads it and sizes GPU models from `gpu_vram_gb`
alone.

## Outputs: `oracle/`

`oracle/scoring/<profile>.json` is

```json
{"system": {…}, "all": [rank_models(system, limit=100000, sort="score")], "cases": [{"args": {…}, "rows": […]}]}
```

`all` is the full ranked catalog for that profile, so nothing is hidden by a
limit. `cases` covers the request surface the routes expose:

- `{"limit": 5, "gpu_count": "0"}` — the pinned case-103 request; for every
  profile `gpu_count: "0"` applies the `app.py:401-411` zeroing first.
- `use_case` `chat`, `coding` and `image_gen`.
- every key of `SORT_KEYS` (`score`, `speed`, `vram`, `params`, `context`,
  `newest`).
- `quant` `Q4_K_M`, `Q8_0` and `AWQ-4bit`.
- `target_context` `0`, `2048` and `1000000` (`0` is the scorer-level "no target
  context"). The route clamps a real request `ctx=0` to 1024 (`app.py:413-417`),
  so this case is not the input a `ctx=0` request produces.
- `search` hit (`qwen`) and miss (`zzzz-no-such-model`).
- `fit_only: true`.
- `limit` `1` and `5`, with `20` on the broad cases.

`args` are the ranking arguments; only `gpu_count` is a request-level knob the
capture applies before calling `rank_models`, exactly like the route does.

`oracle/helpers.json` is

```json
{"quants": […], "contexts": [2048, 4096, 131072], "models": [{"name": …, "params_b": …, "active_params_b": …, "use_case": …, "prequantized": …, "estimate_memory_gb": {"2048": {…}, "4096": {…}, "131072": {…}}}]}
```

It holds every one of the 911 catalog entries (`get_models()`, so name-inferred
quantization is normalized the same way the scorer sees it) and
`estimate_memory_gb` for every quant key of `QUANT_BYTES_PER_PARAM` at the three
contexts.

## Conventions

- Files are written with `json.dumps(ensure_ascii=False, separators=(",", ":"))`
  plus exactly one trailing newline (`\n`).
- Numbers are compared as serialized JSON, including int versus float (`100`
  against `100.0`), so the files keep Python's own float spelling.
- Two catalog entries have `params_b` below `1e-4`, which `json.dumps` writes as
  `8.0074e-05`. The capture rewrites exponent-form number tokens as fixed
  decimals (`0.000080074`) with the same IEEE-754 value, so no oracle file
  contains an exponent-form number; the rewrite asserts the parsed value is
  unchanged and never touches text inside strings (one catalog name contains
  `4e1`).
- The capture is deterministic: two runs to different directories produce
  identical files.

## Size

`oracle/` is about 5.1 MiB (8 scoring files plus `helpers.json`), below the
12 MiB budget, so no `all` array was dropped.
