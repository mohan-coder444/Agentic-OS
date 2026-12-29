---
type: research
project: Nexus AI
created: 2026-12-11
status: reference
measured_on: Ryzen 7 8845HS, 15.3 GB RAM, Windows, Docker Desktop 4.88.1
build: RC3 v1.0.1 portable
tags: [agentic-tools, nexus-ai, rust-migration, benchmark]
---

# Rust migration baseline

Measured on December 11, 2026, before any Rust work. Part of [[Nexus Ai]]; used by
[[2026-12-11 - Rust Migration Design]].

## How it was measured

- Docker Desktop started from stopped; free RAM compared before and after it was idle.
- The 7-container stack started from the original checkout (`docker compose up -d`).
  Container memory from `docker stats`.
- The RC3 portable app started cold; time until its window appeared, then memory of its 5
  processes after 12 s.
- 30 requests per endpoint; median and 90th percentile reported.
- Ollama `qwen2.5-coder:3b`, 96 tokens, temperature 0, three runs (first cold).
- Everything stopped afterward, and the Docker Linux VM shut down to release memory.

## Memory

| What | Memory |
|---|---|
| Docker Linux VM (`vmmemWSL`) | 2,855–3,073 MB |
| Docker Desktop app and backend | ~743 MB |
| **Docker idle total** | **~3.4 GB** |
| agent container | 137 MB |
| auth container | 43 MB |
| Cookbook container | 39 MB |
| chat container | 37 MB |
| gateway container | 20 MB |
| ChromaDB container | 12 MB |
| Redis container | 6 MB |
| **7 containers total** | **~294 MB** |
| Desktop app, Electron, 5 processes | 408 MB working set (272 MB private) |
| Model on GPU (`qwen2.5-coder:3b`) | 2,059 MB of GPU memory |

With the stack, the app, and the model all running, **only 360 MB of RAM was free** out of
15.3 GB. After everything stopped and the VM shut down, free RAM was 4.5 GB.

The container memory is small. Most of the cost is Docker itself.

## Speed

| What | Median | 90th percentile |
|---|---|---|
| Gateway `/api` | 2.6 ms | 4.1 ms |
| Gateway → Cookbook `/api` | 5.3 ms | 6.4 ms |
| Gateway → auth `/me` (not signed in, 401) | 2.8 ms | 3.4 ms |
| App window shown (cold) | 11.6 s | — |

| Ollama run | Total | Model load | Generation |
|---|---|---|---|
| 1 (cold) | 10.18 s | 8.37 s | 64.3 tokens/s |
| 2 | 1.73 s | 0.17 s | 62.9 tokens/s |
| 3 | 1.82 s | 0.20 s | 59.9 tokens/s |

## Installer

- Setup: 117 MB
- Portable: 106.5 MB

## Estimates after the migration

Estimates from typical Tauri and Rust server sizes. They are replaced by measured numbers at
each stage.

| | Today | After Stage C (Tauri) | After Stage A (all) |
|---|---|---|---|
| RAM, excluding Ollama | ~4.1 GB | ~3.9 GB | ~0.3–0.5 GB |
| Installer | 117 MB | ~10–30 MB + services setup | ~50–90 MB with Node agent helper; ~15–30 MB once ported |
| App start | 11.6 s + Docker | ~1–3 s, Docker still needed | ~1–3 s, no Docker |
| Request overhead | 2.6–5.3 ms | same | under 1 ms |
| Model answer | 1.8 s | same | same |

**What changes most:** about 3.5 GB of RAM freed, a much faster launch, and one installer.
**What doesn't:** model answer time, because Ollama does that work.

## Stage 0 re-measurement (Task 7)

Measured on 2026-12-11 at 20:47 with `rust/stage0/measure.ps1` (branch `rust/stage-0-record`),
stack, app and model all running:

```json
{
  "dockerIdleMb": 1693.0,
  "containersMb": 301.1,
  "appWorkingSetMb": 420.4,
  "appStartSeconds": 8.54,
  "gatewayMedianMs": 1.4,
  "gatewayP90Ms": 2.6,
  "ollamaWarmSeconds": 1.47,
  "freeMbAllRunning": 2589.0,
  "notes": {
    "measuredAt": "2026-12-11T20:47:43",
    "appProcessCount": 5,
    "gatewayRequests": 30,
    "ollamaEvalTokens": 96,
    "ollamaLoadSeconds": 0.23
  }
}
```

| Value | Baseline | Now | Change | ±15% | Why |
|---|---|---|---|---|---|
| Docker (VM + Desktop) | ~3,400 MB idle | 1,693 MB, stack running | −50% | outside | Not the same condition (baseline was idle, this ran with the stack). `vmmemWSL` working set was 1,131 MB vs 2,855–3,073 MB; Windows and WSL trim this working set, so it varies with memory pressure. Not treated as comparable. |
| 7 containers | ~294 MB | 301.1 MB | +2% | inside | |
| App, 5 processes | 408 MB | 420.4 MB | +3% | inside | |
| App window shown | 11.6 s | 8.54 s | −26% | outside | Faster. The portable exe had run minutes earlier for the desktop proof, so disk cache was warm. |
| Gateway `/api` median | 2.6 ms | 1.4 ms | −46% | not comparable (method) | Faster. The script reuses one keep-alive connection after a warm-up request; absolute gap is 1.2 ms. |
| Gateway `/api` p90 | 4.1 ms | 2.6 ms | −37% | not comparable (method) | Same reason as the median. |
| Ollama warm run | 1.73–1.82 s | 1.47 s | −15% to −19% | borderline outside | Faster; 96 tokens generated, load 0.23 s. |
| Free RAM, all running | 360 MB | 2,589 MB | +619% | outside | Follows from the smaller `vmmemWSL` working set and different other load on the machine. |

Method differences from "How it was measured":

- Docker memory was measured with the stack running, not idle. That run's field was named
  `dockerIdleMb`, but the value is a running number.
- The app start was not cold: the portable exe had run minutes earlier for the desktop proof.
- Only gateway `/api` was measured (not Cookbook `/api` or auth `/me`).
- The 30 GETs used one keep-alive connection after one uncounted warm-up request.
- Ollama: one warm-up run, then one measured run (not three runs).
- Docker idle memory changes a lot with the state of the WSL VM. For stage comparisons, measure
  `-Phase idle` right after Docker Desktop starts.

**From now on, the output of `rust/stage0/measure.ps1` is the reference for later stages.**
The earlier gateway figures (2.6 ms median, 4.1 ms p90) are not comparable with it.

The script now has two phases:

- `-Phase idle`: Docker Desktop is running and no 1cortexai container is running. It prints
  `dockerIdleMb`, `vmmemWslMb` and `freeMbIdle`.
- `-Phase running` (the default): the stack, app and model are running. It prints
  `dockerRunningMb` and `vmmemWslMb` along with the other fields, and records cold-start
  evidence in `notes`.

The cold-start precondition is that the app has not been launched in the previous 10 minutes.
The first run after a reboot is the strict cold case.

Idle phase, 2026-12-11 20:54, after the stack was stopped:

```json
{
  "phase": "idle",
  "dockerIdleMb": 1552.6,
  "vmmemWslMb": 1018.0,
  "freeMbIdle": 3761.0,
  "notes": { "measuredAt": "2026-12-11T20:54:20", "containerCount": 0 }
}
```

Compared with the baseline, `dockerIdleMb` was 1552.6 MB vs about 3,400 MB (−54%). After a long
session, Windows had trimmed the WSL VM's working set: `vmmemWslMb` was 1018 MB vs 2,855–3,073 MB.
Docker idle memory therefore varies widely with VM state. For stage comparisons, measure it right
after Docker starts. A second idle run at 21:01 gave 2499.8 MB (`vmmemWslMb` 1963.7), which shows
the same spread.

The running JSON above is from the earlier version of the script.

## Stage 1 preflight — 2026-12-13

The revised running phase measured the verified RC3 portable executable with a disposable
profile and the seven existing containers: 423.8 MB across five app processes, 9.51 s to
window, gateway median/p90 1.7/2.8 ms, warm Ollama 1.41 s. The script marked the launch
cold, but neither prior timestamp was available. This is a fresh-profile reference.
Repeat both versions together for the actual comparison. See [[2026-12-13 - Stage 1 Results]].

## Stage 7 installer — 2026-12-29

The personal setup is 53,658,456 bytes (53.7 MB), under half of RC3's 117 MB setup. It
includes the app, Node 22.24.0 and the agent; Docker and Ollama are not included. Its payload
is 17,973 files, 302,491,540 bytes.

This is the only Stage 7 measurement. Installed size, window time, agent readiness, RAM and
latency are unmeasured, because the setup has not been run. See `rust/stage7/RESULTS.md`.

## Issue found while measuring

The local `redis:7-alpine` image was the ARM version and kept crashing on this x64 laptop. It
was replaced with the x64 image. No project files changed.
