"""Dashboard history: additive migration and /admin/history on the Rust gateway and the Python backup."""

import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_gateway_http import REPO_ROOT, free_port, http_request  # noqa: E402

sys.path.insert(0, str(REPO_ROOT / "src"))
from locaility import history as pyhistory  # noqa: E402

RUST = REPO_ROOT / "gateway" / "target" / "release" / "locaility-gateway"
if not RUST.exists():
    RUST = REPO_ROOT / "gateway" / "target" / "debug" / "locaility-gateway"
RANGES = ["1m", "5m", "15m", "30m", "1h", "24h", "7d", "30d"]


def make_v1_db(state):
    os.makedirs(state, exist_ok=True)
    conn = sqlite3.connect(os.path.join(state, "locaility.db"))
    conn.executescript("""
    CREATE TABLE schema_version (version INTEGER NOT NULL);
    INSERT INTO schema_version VALUES (1);
    CREATE TABLE usage (id INTEGER PRIMARY KEY, ts TEXT NOT NULL, kind TEXT NOT NULL, agent TEXT NOT NULL DEFAULT 'unknown',
      tag TEXT, model TEXT, slot TEXT, endpoint TEXT, status INTEGER, outcome TEXT, prompt_tokens INTEGER,
      completion_tokens INTEGER, queue_ms INTEGER, latency_ms INTEGER, stream INTEGER NOT NULL DEFAULT 0, reason TEXT);
    """)
    conn.execute("INSERT INTO usage (ts, kind, model) VALUES ('2026-01-01T00:00:00+00:00', 'local', 'old')")
    conn.commit()
    conn.close()


class MigrationTests(unittest.TestCase):
    def test_python_migration_is_additive_and_idempotent(self):
        with tempfile.TemporaryDirectory() as st:
            make_v1_db(st)
            conn = sqlite3.connect(os.path.join(st, "locaility.db"))
            pyhistory.migrate(conn)
            pyhistory.migrate(conn)
            cols = [r[1] for r in conn.execute("PRAGMA table_info(usage)")]
            for c in ("ttft_ms", "rounds", "task_id", "clean_first_pass"):
                self.assertIn(c, cols)
            self.assertEqual(conn.execute("SELECT version FROM schema_version").fetchall(), [(2,)])
            self.assertEqual(conn.execute("SELECT COUNT(*) FROM usage").fetchone()[0], 1)
            conn.close()

    def test_python_build_ranges_bounded_and_unknown_rejected(self):
        conn = sqlite3.connect(":memory:")
        conn.executescript("CREATE TABLE schema_version (version INTEGER NOT NULL); INSERT INTO schema_version VALUES (1);"
                           "CREATE TABLE usage (id INTEGER PRIMARY KEY, ts TEXT NOT NULL, kind TEXT NOT NULL, model TEXT,"
                           " prompt_tokens INTEGER, completion_tokens INTEGER, queue_ms INTEGER, latency_ms INTEGER);")
        pyhistory.migrate(conn)
        for r in RANGES:
            d = pyhistory.build(conn, r, (3.0, 15.0))
            self.assertLessEqual(len(d["t"]), 240)
            self.assertFalse(d["enough"])
        self.assertIsNone(pyhistory.build(conn, "2h", (3.0, 15.0)))


class Server:
    def __init__(self, python):
        self.tmp = tempfile.mkdtemp(prefix="locaility-hist-test-")
        self.state = os.path.join(self.tmp, "state")
        make_v1_db(self.state)
        self.port = free_port()
        cfg = {"runtime": "static", "gateway": {"port": self.port},
               "slots": [{"name": "slot1", "role": "general", "memory_gib": 10}],
               "models": {"alpha": {"memory_gib": 8, "url": "http://127.0.0.1:9"}}}
        self.config = os.path.join(self.tmp, "config.json")
        with open(self.config, "w", encoding="utf-8") as fh:
            json.dump(cfg, fh)
        env = dict(os.environ, LOCAILITY_STATE=self.state)
        env.pop("LOCAILITY_ADMIN_TOKEN", None)
        if python:
            cmd = [sys.executable, "-m", "locaility.gateway", "--config", self.config, "--state-dir", self.state]
            env["PYTHONPATH"] = str(REPO_ROOT / "src")
        else:
            cmd = [str(RUST), "--config", self.config, "--state-dir", self.state]
        self.proc = subprocess.Popen(cmd, cwd=str(REPO_ROOT), env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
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
        shutil.rmtree(self.tmp, ignore_errors=True)


def check_server(tc, python):
    gw = Server(python)
    try:
        base = "http://127.0.0.1:%d" % gw.port
        req = urllib.request.Request(base + "/admin/usage/skip", data=json.dumps({"reason": "t"}).encode(),
                                     headers={"Content-Type": "application/json"}, method="POST")
        urllib.request.urlopen(req, timeout=5).close()
        for r in RANGES:
            status, _, body = http_request(base + "/admin/history?range=" + r)
            tc.assertEqual(status, 200, r)
            d = json.loads(body)
            tc.assertEqual(d["range"], r)
            tc.assertLessEqual(len(d["t"]), 240)
            for key in ("cloud_share", "models", "effort", "queue", "resources", "savings"):
                tc.assertIn(key, d)
        status, _, _ = http_request(base + "/admin/history?range=2h")
        tc.assertEqual(status, 400)
        status, _, body = http_request(base + "/dashboard")
        tc.assertEqual(status, 200)
        tc.assertIn(b"/admin/history?range=", body)
        conn = sqlite3.connect(os.path.join(gw.state, "locaility.db"))
        tc.assertEqual(conn.execute("SELECT version FROM schema_version").fetchall(), [(2,)])
        tc.assertEqual(conn.execute("SELECT COUNT(*) FROM usage WHERE model = 'old'").fetchone()[0], 1)
        conn.close()
    finally:
        gw.stop()


class HistoryEndpointTests(unittest.TestCase):
    @unittest.skipUnless(RUST.exists(), "Rust gateway binary not built")
    def test_rust_history(self):
        check_server(self, python=False)

    def test_python_history(self):
        check_server(self, python=True)


if __name__ == "__main__":
    unittest.main()
