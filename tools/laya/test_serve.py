"""Unit tests for serve.py using a fake model; no weights are loaded."""

import http.client
import json
import threading
import time
import unittest

import serve


class FakeAgent:
    def __init__(self, choice="coding", confidence=0.42, delay=0.0):
        self.choice, self.confidence, self.delay = choice, confidence, delay
        self.calls = []

    def predict(self, state, question):
        self.calls.append((state, question))
        time.sleep(self.delay)
        return {"answers": {"decision": {"choice": self.choice, "confidence": self.confidence}}}


class ServeTest(unittest.TestCase):
    def start(self, agent, concurrency=1):
        server = serve.make_server("127.0.0.1", 0, agent, serve.load_question(), concurrency=concurrency,
                                   info={"checkpoint": "fake"})
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return server.server_address[1]

    def request(self, port, method, path, body=None, headers=None):
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
        data = body if isinstance(body, (bytes, type(None))) else json.dumps(body).encode()
        h = {"Content-Type": "application/json"} if data is not None else {}
        h.update(headers or {})
        conn.request(method, path, body=data, headers=h)
        res = conn.getresponse()
        raw = res.read()
        conn.close()
        return res.status, json.loads(raw) if raw else None

    def test_question_has_six_labels(self):
        self.assertEqual(list(serve.load_question()["criteria"]), ["chat", "search", "coding", "pdf", "ppt", "image"])

    def test_health(self):
        port = self.start(FakeAgent())
        status, body = self.request(port, "GET", "/health")
        self.assertEqual(status, 200)
        self.assertEqual(body["status"], "ready")
        self.assertEqual(body["checkpoint"], "fake")

    def test_classify_returns_route_and_confidence(self):
        agent = FakeAgent()
        port = self.start(agent)
        status, body = self.request(port, "POST", "/classify", {"prompt": "fix my bug"})
        self.assertEqual((status, body), (200, {"route": "coding", "confidence": 0.42}))
        self.assertEqual(agent.calls[0][0], "fix my bug")
        self.assertIn("decision", agent.calls[0][1])

    def test_rejects_bad_requests(self):
        port = self.start(FakeAgent())
        self.assertEqual(self.request(port, "POST", "/classify", {"prompt": "  "})[0], 400)
        self.assertEqual(self.request(port, "POST", "/classify", {"prompt": "é" * 2049})[0], 400)
        self.assertEqual(self.request(port, "POST", "/classify", {"text": "x"})[0], 400)
        self.assertEqual(self.request(port, "POST", "/classify", b"{bad")[0], 400)
        self.assertEqual(self.request(port, "POST", "/classify", b"x", {"Content-Type": "text/plain"})[0], 415)
        self.assertEqual(self.request(port, "POST", "/other", {"prompt": "x"})[0], 404)
        self.assertEqual(self.request(port, "POST", "/classify", {"prompt": "x"}, {"Host": "evil.example"})[0], 404)

    def test_invalid_model_choice_is_503(self):
        port = self.start(FakeAgent(choice="banana"))
        self.assertEqual(self.request(port, "POST", "/classify", {"prompt": "x"})[0], 503)

    def test_busy_when_concurrency_exhausted(self):
        port = self.start(FakeAgent(delay=0.5), concurrency=1)
        results = []
        t = threading.Thread(target=lambda: results.append(self.request(port, "POST", "/classify", {"prompt": "a"})[0]))
        t.start()
        time.sleep(0.15)
        status, body = self.request(port, "POST", "/classify", {"prompt": "b"})
        t.join()
        self.assertEqual(status, 503)
        self.assertEqual(body, {"error": "busy"})
        self.assertEqual(results, [200])


if __name__ == "__main__":
    unittest.main()
