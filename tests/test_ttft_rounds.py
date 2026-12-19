# tests/test_ttft_rounds.py
"""TTFT and task-rounds recording (issue 9), black-box against the gateway.

Covers: streaming TTFT recorded on the first content chunk, non-stream
ttft falling back to latency, task rounds counting with and without the
X-LOCAILITY-Task header, effort history showing tasks after recording, and
embeddings staying out of rounds and effort. Runs against the Python backup
gateway and, when built, the Rust gateway, so both record the same fields.

Run with:  python3 -m unittest tests.test_ttft_rounds -v
"""

import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_gateway_http import REPO_ROOT, free_port, http_request  # noqa: E402

sys.path.insert(0, str(REPO_ROOT))
from tests.fake_backend import FakeBackend  # noqa: E402

RUST = REPO_ROOT / "gateway" / "target" / "release" / "locaility-gateway"
if not RUST.exists():
    RUST = REPO_ROOT / "gateway" / "target" / "debug" / "locaility-gateway"


class Gateway:
    """One gateway subprocess in front of a fake OpenAI-compatible backend."""

    def __init__(self, python):
        self.tmp = tempfile.mkdtemp(prefix="locaility-ttft-test-")
        self.state = os.path.join(self.tmp, "state")
        self.fake = FakeBackend().start()
        self.port = free_port()
        cfg = {
            "runtime": "static",
            "gateway": {"port": self.port, "queue_timeout_s": 2},
            "slots": [{"name": "slot1", "role": "general", "memory_gib": 10}],
            "models": {"alpha": {"memory_gib": 8, "url": self.fake.url}},
        }
        self.config = os.path.join(self.tmp, "config.json")
        with open(self.config, "w", encoding="utf-8") as fh:
            json.dump(cfg, fh)
        env = dict(os.environ)
        env["LOCAILITY_STATE"] = self.state
        env.pop("LOCAILITY_ADMIN_TOKEN", None)
        if python:
            env["PYTHONPATH"] = str(REPO_ROOT / "src")
            cmd = [sys.executable, "-m", "locaility.gateway",
                   "--config", self.config, "--state-dir", self.state]
        else:
            cmd = [str(RUST), "--config", self.config, "--state-dir", self.state]
        self.proc = subprocess.Popen(
            cmd, cwd=str(REPO_ROOT), env=env,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            try:
                if http_request("http://127.0.0.1:%d/health" % self.port, timeout=1)[0] == 200:
                    return
            except Exception:
                pass
            time.sleep(0.1)
        raise RuntimeError("gateway did not start")

    def stop(self):
        self.proc.terminate()
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()
        self.fake.stop()
        shutil.rmtree(self.tmp, ignore_errors=True)

    @property
    def base(self):
        return "http://127.0.0.1:%d" % self.port

    def chat(self, content, extra=None, task=None):
        body = {"model": "alpha", "messages": [{"role": "user", "content": content}]}
        if extra:
            body.update(extra)
        headers = {"X-LOCAILITY-Agent": "tester"}
        if task is not None:
            headers["X-LOCAILITY-Task"] = task
        return http_request(self.base + "/v1/chat/completions", method="POST",
                            body=body, headers=headers)

    def _connect(self):
        conn = sqlite3.connect(os.path.join(self.state, "locaility.db"))
        conn.row_factory = sqlite3.Row
        return conn

    def usage_row(self, predicate, timeout=3.0):
        """The first local usage row matching PREDICATE, waiting briefly for
        the gateway to finish writing it."""
        deadline = time.monotonic() + timeout
        conn = self._connect()
        try:
            while True:
                for row in conn.execute("SELECT * FROM usage WHERE kind = 'local' ORDER BY id"):
                    if predicate(dict(row)):
                        return dict(row)
                if time.monotonic() >= deadline:
                    raise AssertionError("no usage row matched; saw %r" % (
                        [dict(r) for r in conn.execute("SELECT * FROM usage")],))
                time.sleep(0.05)
        finally:
            conn.close()

    def effort_row(self, task_id):
        conn = self._connect()
        try:
            rows = [dict(r) for r in conn.execute(
                "SELECT * FROM effort_events WHERE task_id = ?", (task_id,))]
            return rows[0] if rows else None
        finally:
            conn.close()

    def effort_count(self):
        conn = self._connect()
        try:
            return conn.execute("SELECT COUNT(*) FROM effort_events").fetchone()[0]
        finally:
            conn.close()


def check_recording(tc, python):
    gw = Gateway(python)
    try:
        # 1. Streaming TTFT with a task header: recorded on the first chunk.
        status, _, body = gw.chat("stream me", extra={"stream": True}, task="tt-task")
        tc.assertEqual(status, 200)
        tc.assertIn(b"data: [DONE]", body)
        row = gw.usage_row(lambda r: r.get("task_id") == "tt-task")
        tc.assertEqual(row["outcome"], "ok")
        tc.assertIsNotNone(row["ttft_ms"], "streaming request must record ttft_ms")
        tc.assertEqual(row["rounds"], 1)
        tc.assertEqual(row["clean_first_pass"], 1)
        effort = gw.effort_row("tt-task")
        tc.assertIsNotNone(effort, "streaming task must create an effort row")
        tc.assertEqual(effort["rounds"], 1)
        tc.assertEqual(effort["clean_first_pass"], 1)
        # The fake backend reports 2 prompt + 3 completion tokens.
        tc.assertEqual(effort["tokens"], 5)
        tc.assertEqual(effort["agent"], "tester")
        rel_status, _, _ = http_request(gw.base + "/admin/tasks/tt-task/release", method="POST")
        tc.assertEqual(rel_status, 200)

        # 2. Non-stream: ttft falls back to latency; no header means its own
        #    single-round task with a generated id.
        status, _, _ = gw.chat("hello world")
        tc.assertEqual(status, 200)
        row = gw.usage_row(lambda r: r.get("endpoint") == "/v1/chat/completions"
                           and r.get("task_id") != "tt-task" and r.get("rounds") is not None)
        tc.assertEqual(row["ttft_ms"], row["latency_ms"])
        tc.assertIsNotNone(row["latency_ms"])
        tc.assertEqual(row["rounds"], 1)
        tc.assertEqual(row["clean_first_pass"], 1)
        tc.assertTrue(str(row["task_id"]).startswith("req_"),
                      "headerless requests get a generated req_ task id")

        # 3. Two rounds of one task count up; the effort row aggregates.
        status, _, _ = gw.chat("one two", task="rt-task")
        tc.assertEqual(status, 200)
        first = gw.usage_row(lambda r: r.get("task_id") == "rt-task" and r.get("rounds") == 1)
        tc.assertEqual(first["clean_first_pass"], 1)
        status, _, _ = gw.chat("three four", task="rt-task")
        tc.assertEqual(status, 200)
        second = gw.usage_row(lambda r: r.get("task_id") == "rt-task" and r.get("rounds") == 2)
        tc.assertEqual(second["clean_first_pass"], 0)
        effort = gw.effort_row("rt-task")
        tc.assertEqual(effort["rounds"], 2)
        tc.assertEqual(effort["clean_first_pass"], 0)
        tc.assertEqual(effort["tokens"], 10)  # 2+3 tokens per round
        tc.assertGreaterEqual(effort["wall_ms"], 0)
        rel_status, _, _ = http_request(gw.base + "/admin/tasks/rt-task/release", method="POST")
        tc.assertEqual(rel_status, 200)

        # 4. Embeddings stay out of rounds and effort.
        status, _, _ = http_request(
            gw.base + "/v1/embeddings", method="POST",
            body={"model": "alpha", "input": "hi"},
            headers={"X-LOCAILITY-Agent": "tester"},
        )
        tc.assertEqual(status, 200)
        row = gw.usage_row(lambda r: r.get("endpoint") == "/v1/embeddings")
        tc.assertIsNone(row["rounds"])
        tc.assertIsNone(row["task_id"])
        tc.assertIsNone(row["ttft_ms"])
        tc.assertEqual(gw.effort_count(), 3)  # tt-task, the generated task, rt-task

        # 5. The history effort graph now has real tasks.
        status, _, body = http_request(gw.base + "/admin/history?range=1h")
        tc.assertEqual(status, 200)
        data = json.loads(body)
        tc.assertGreaterEqual(data["effort"]["tasks"], 3)
        tc.assertGreaterEqual(data["effort"]["avg_rounds"], 1)
    finally:
        gw.stop()


class TtftRoundsTests(unittest.TestCase):
    @unittest.skipUnless(RUST.exists(), "Rust gateway binary not built")
    def test_rust_records_ttft_and_rounds(self):
        check_recording(self, python=False)

    def test_python_records_ttft_and_rounds(self):
        check_recording(self, python=True)


if __name__ == "__main__":
    unittest.main()