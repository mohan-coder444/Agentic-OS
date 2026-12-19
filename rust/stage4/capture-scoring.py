#!/usr/bin/env python
"""Capture the unchanged Python Cookbook scorer as a development-only oracle.

Reads the pinned hardware profiles in ./profiles, imports hwfit.fit and
hwfit.models from backend/services/cookbook (the service itself is not started,
no network is used), and writes deterministic JSON captures for later comparison
against the Rust port. Nothing here ships.

Usage (from the repository root):
    python -B rust/stage4/capture-scoring.py --out rust/stage4/oracle
"""
import argparse
import copy
import json
import os
import re
import sys
from decimal import Decimal

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
PROFILES = os.path.join(HERE, "profiles")
COOKBOOK = os.path.join(REPO, "backend", "services", "cookbook")

# The Python service directory must stay untouched, so never drop __pycache__
# next to it even when this script is run without -B.
sys.dont_write_bytecode = True
sys.path.insert(0, COOKBOOK)

from hwfit.fit import SORT_KEYS, rank_models  # noqa: E402
from hwfit.models import (  # noqa: E402
    QUANT_BYTES_PER_PARAM,
    _active_params_b,
    estimate_memory_gb,
    get_models,
    infer_use_case,
    is_prequantized,
    params_b,
)

ALL_LIMIT = 100000  # large enough to keep every ranked row
HELPER_CONTEXTS = (2048, 4096, 131072)
CASE_LIMIT = 20


def _cases():
    """Ranking requests covering every filter, sort and limit the routes use."""
    cases = [
        {"limit": 5, "gpu_count": "0"},
        {"limit": 1},
        {"limit": 5},
        {"use_case": "chat", "limit": CASE_LIMIT},
        {"use_case": "coding", "limit": CASE_LIMIT},
        {"use_case": "image_gen", "limit": CASE_LIMIT},
        {"quant": "Q4_K_M", "limit": CASE_LIMIT},
        {"quant": "Q8_0", "limit": CASE_LIMIT},
        {"quant": "AWQ-4bit", "limit": CASE_LIMIT},
        # 0 reaches analyze_model as "no target context" (see fit.py:320-324).
        {"target_context": 0, "limit": CASE_LIMIT},
        {"target_context": 2048, "limit": CASE_LIMIT},
        {"target_context": 1000000, "limit": CASE_LIMIT},
        {"search": "qwen", "limit": CASE_LIMIT},
        {"search": "zzzz-no-such-model", "limit": CASE_LIMIT},
        {"fit_only": True, "limit": CASE_LIMIT},
    ]
    cases.extend({"sort": key, "limit": CASE_LIMIT} for key in SORT_KEYS)
    return cases


def _apply_gpu_count(system, gpu_count):
    """Mirror the app.py request handling for `gpu_count=0` (app.py:401-411)."""
    count = int(gpu_count)
    if count == 0:
        system["has_gpu"] = False
        system["gpu_vram_gb"] = 0
        system["gpu_count"] = 0
        system["gpu_only"] = False
        system.pop("active_group", None)
    return system


def _rank_case(profile, args):
    system = copy.deepcopy(profile)
    kwargs = dict(args)
    gpu_count = kwargs.pop("gpu_count", None)
    if gpu_count is not None:
        system = _apply_gpu_count(system, gpu_count)
    return {"args": args, "rows": rank_models(system, **kwargs)}


def _scoring_payload(profile):
    return {
        "system": profile,
        "all": rank_models(copy.deepcopy(profile), limit=ALL_LIMIT, sort="score"),
        "cases": [_rank_case(profile, args) for args in _cases()],
    }


def _helpers_payload():
    models = []
    for model in get_models():
        models.append({
            "name": model.get("name"),
            "params_b": params_b(model),
            "active_params_b": _active_params_b(model),
            "use_case": infer_use_case(model),
            "prequantized": is_prequantized(model),
            "estimate_memory_gb": {
                str(ctx): {
                    quant: estimate_memory_gb(model, quant, ctx)
                    for quant in QUANT_BYTES_PER_PARAM
                }
                for ctx in HELPER_CONTEXTS
            },
        })
    return {
        "quants": list(QUANT_BYTES_PER_PARAM),
        "contexts": list(HELPER_CONTEXTS),
        "models": models,
    }


_EXPONENT_NUMBER = re.compile(r"-?\d+(?:\.\d+)?[eE][+-]?\d+")


def _plain_number_tokens(text):
    """Rewrite exponent-form number tokens as fixed decimals, value unchanged.

    json.dumps writes values below 1e-4 (two catalog entries are that small) as
    `8.0074e-05`; the oracle keeps every number in plain decimal so a later
    JSON comparison cannot trip on exponent spelling alone. Strings are copied
    verbatim, so a model name with `4e1` inside it is never touched.
    """
    out = []
    i = 0
    length = len(text)
    in_string = False
    while i < length:
        ch = text[i]
        if in_string:
            out.append(ch)
            if ch == "\\" and i + 1 < length:
                out.append(text[i + 1])
                i += 2
                continue
            if ch == '"':
                in_string = False
            i += 1
            continue
        if ch == '"':
            in_string = True
            out.append(ch)
            i += 1
            continue
        match = _EXPONENT_NUMBER.match(text, i)
        if match:
            out.append(format(Decimal(match.group(0)), "f"))
            i = match.end()
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def _write_json(path, payload):
    text = json.dumps(payload, ensure_ascii=False, separators=(",", ":"))
    text = _plain_number_tokens(text)
    if json.loads(text) != payload:
        raise SystemExit(f"number rewriting changed the value of {path}")
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8", newline="\n") as handle:
        handle.write(text + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--out", required=True, help="directory for the captures")
    options = parser.parse_args()
    out = os.path.abspath(options.out)

    names = sorted(
        name[:-5] for name in os.listdir(PROFILES) if name.endswith(".json")
    )
    for name in names:
        with open(os.path.join(PROFILES, name + ".json"), encoding="utf-8") as handle:
            profile = json.load(handle)
        _write_json(os.path.join(out, "scoring", name + ".json"), _scoring_payload(profile))
        print(f"scoring/{name}.json")
    _write_json(os.path.join(out, "helpers.json"), _helpers_payload())
    print("helpers.json")
    return 0


if __name__ == "__main__":
    sys.exit(main())
