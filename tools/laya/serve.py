"""Offline loopback Laya router for Nexus Auto.

Loads one pinned typed-decisions checkpoint once and serves
GET /health and POST /classify {"prompt"} -> {"route", "confidence"}.
"""

import argparse
import hashlib
import json
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import socket
import threading

HERE = Path(__file__).resolve().parent
MAX_BODY_BYTES = 32 * 1024
MAX_PROMPT_BYTES = 4096


def load_config():
    return json.loads((HERE / "routing-config.json").read_text(encoding="utf-8"))


def load_question():
    return load_config()["question"]


def deny_connection(*_args, **_kwargs):
    raise OSError("outbound connections disabled")


class Handler(BaseHTTPRequestHandler):
    timeout = 3
    server_version = "nexus-laya"
    sys_version = ""

    def log_message(self, *_args):
        # Access logs could contain client input.
        pass

    def reply(self, status, result):
        data = json.dumps(result, separators=(",", ":")).encode()
        try:
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(data)
        except (ConnectionError, TimeoutError):
            # The caller may have given up at its deadline.
            pass

    def host_ok(self):
        host, port = self.server.server_address[:2]
        return self.headers.get("Host") in (f"{host}:{port}", f"localhost:{port}")

    def do_GET(self):
        if self.path != "/health" or not self.host_ok():
            return self.reply(404, {})
        self.reply(200, {"status": "ready", **self.server.info})

    def do_POST(self):
        if self.path != "/classify" or not self.host_ok():
            return self.reply(404, {})
        if self.headers.get_content_type() != "application/json":
            return self.reply(415, {})
        try:
            length = int(self.headers.get("Content-Length", "0"))
            if not 0 < length <= MAX_BODY_BYTES:
                return self.reply(413, {})
            payload = json.loads(self.rfile.read(length))
            prompt = payload.get("prompt") if isinstance(payload, dict) else None
            if not isinstance(prompt, str) or not prompt.strip() or len(prompt.encode()) > MAX_PROMPT_BYTES:
                return self.reply(400, {})
        except (ValueError, TimeoutError):
            return self.reply(400, {})

        if not self.server.slots.acquire(blocking=False):
            return self.reply(503, {"error": "busy"})
        try:
            with self.server.model_lock:
                answer = self.server.agent.predict(prompt, {"decision": self.server.question})
            decision = answer["answers"]["decision"]
            route = decision.get("choice")
            confidence = decision.get("confidence")
            if route not in self.server.question["criteria"] or not isinstance(confidence, (int, float)):
                return self.reply(503, {})
        except Exception:
            return self.reply(503, {})
        finally:
            self.server.slots.release()
        self.reply(200, {"route": route, "confidence": float(confidence)})


def make_server(host, port, agent, question, concurrency=1, info=None):
    server = ThreadingHTTPServer((host, port), Handler)
    server.daemon_threads = True
    server.agent = agent
    server.question = question
    server.info = info or {}
    # One resident model; requests beyond `concurrency` get 503 busy instead of queueing.
    server.slots = threading.BoundedSemaphore(max(1, concurrency))
    server.model_lock = threading.Lock()
    return server


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def load_agent(model_dir, sha):
    os.environ.update(HF_HUB_OFFLINE="1", TRANSFORMERS_OFFLINE="1", USE_TF="0")
    import torch
    from laya import Agent

    torch.set_num_threads(min(4, os.cpu_count() or 1))
    return Agent(str(model_dir), device="cpu", vegaml=False, expected_sha256={"model.safetensors": sha})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model-dir", required=True, help="laya-typed-decisions checkpoint directory")
    parser.add_argument("--port", type=int, default=8768)
    parser.add_argument("--concurrency", type=int, default=1)
    args = parser.parse_args()

    config = load_config()
    model_dir = Path(args.model_dir).resolve()
    weights = model_dir / "model.safetensors"
    if not weights.is_file():
        raise SystemExit(f"missing {weights}")
    if sha256_file(weights) != config["sha256"]:
        raise SystemExit("model.safetensors does not match the pinned SHA-256")

    socket.socket.connect = deny_connection
    socket.socket.connect_ex = deny_connection
    agent = load_agent(model_dir, config["sha256"])
    info = {"checkpoint": config["checkpoint"], "revision": config["revision"]}
    with make_server("127.0.0.1", args.port, agent, config["question"], args.concurrency, info) as server:
        print(f"Ready: {config['checkpoint']}@{config['revision']} at http://127.0.0.1:{args.port}", flush=True)
        server.serve_forever()


if __name__ == "__main__":
    main()
