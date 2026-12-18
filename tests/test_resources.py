"""Resource reserves: presets, overrides, the reserve gate (issue #10), and
Rust vs Python parity."""
import json
import os
import subprocess
import sys
import tempfile
import threading
import time
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "src"))
from locaility import resources  # noqa: E402


def _rust():
    env = os.environ.get("LOCAILITY_RUST_BIN")
    if env and os.path.isfile(env):
        return env
    for profile in ("release", "debug"):
        p = os.path.join(ROOT, "gateway", "target", profile, "locaility-gateway")
        if os.path.isfile(p):
            return p
    return None


class ResourceReserveTests(unittest.TestCase):
    def test_presets(self):
        shared = resources.from_config({})
        self.assertEqual(shared["preset"], "shared")
        self.assertAlmostEqual(resources.reserve_gib(shared["ram"], 24.0), 3.6)
        self.assertAlmostEqual(resources.reserve_gib(shared["ram"], 8.0), 2.0)
        self.assertAlmostEqual(resources.reserve_gib(shared["disk"], 100.0), 20.0)
        dedicated = resources.from_config({"resources": {"preset": "dedicated"}})
        self.assertAlmostEqual(resources.reserve_gib(dedicated["vram"], 24.0), 1.2)
        light = resources.from_config({"resources": {"preset": "light"}})
        self.assertEqual(light["cpu_threads"], 2)
        unknown = resources.from_config({"resources": {"preset": "nope"}})
        self.assertEqual(unknown["preset"], "shared")

    def test_overrides(self):
        r = resources.from_config({"resources": {
            "reserved_vram": "10%", "reserved_ram": 3, "reserved_disk": "25 GiB",
            "reserved_cpu_threads": 4}})
        self.assertAlmostEqual(resources.reserve_gib(r["vram"], 20.0), 2.0)
        self.assertAlmostEqual(resources.reserve_gib(r["ram"], 64.0), 3.0)
        self.assertAlmostEqual(resources.reserve_gib(r["disk"], 1000.0), 25.0)
        self.assertEqual(r["cpu_threads"], 4)
        bad = resources.from_config({"resources": {"reserved_ram": "abc"}})
        self.assertEqual(bad["ram"], (0.15, 2.0))

    @unittest.skipUnless(_rust(), "Rust gateway binary not built")
    def test_rust_python_budget_parity_per_preset(self):
        rust = _rust()
        for cfg in ({}, {"resources": {"preset": "dedicated"}}, {"resources": {"preset": "light"}},
                    {"resources": {"preset": "shared", "reserved_vram": "10%", "reserved_disk": 50}}):
            with tempfile.TemporaryDirectory() as st:
                with open(os.path.join(st, "config.json"), "w", encoding="utf-8") as f:
                    json.dump(cfg, f)
                env = dict(os.environ, LOCAILITY_STATE=st, LOCAILITY_KIT=ROOT)
                rs = subprocess.run([rust, "find", "status", "--json"], cwd=ROOT, env=env,
                                    capture_output=True, text=True, timeout=60)
                py = subprocess.run([sys.executable, os.path.join(ROOT, "bin", "llm-find"), "status", "--json"],
                                    cwd=ROOT, env=dict(env, LOCAILITY_FORCE_PYTHON="1"),
                                    capture_output=True, text=True, timeout=60)
                self.assertEqual(rs.returncode, 0, rs.stderr)
                self.assertEqual(py.returncode, 0, py.stderr)
                a, b = json.loads(rs.stdout), json.loads(py.stdout)
                self.assertAlmostEqual(a["memory_budget_gib"], b["memory_budget_gib"], places=6, msg=str(cfg))
                self.assertAlmostEqual(a["disk_margin_gib"], b["disk_margin_gib"], places=6, msg=str(cfg))

    def test_live_check_refuses_impossible_reserve(self):
        with tempfile.TemporaryDirectory() as st:
            with open(os.path.join(st, "config.json"), "w", encoding="utf-8") as f:
                json.dump({"resources": {"reserved_ram": "100%"}}, f)
            env = dict(os.environ, LOCAILITY_STATE=st)
            env.pop("LOCAILITY_SKIP_RESERVE_CHECK", None)
            code = "import sys; sys.path.insert(0, %r); from locaility import resources; print(resources.check_load(0))" % os.path.join(ROOT, "src")
            if not os.path.exists("/proc/meminfo"):
                self.skipTest("live check reads /proc/meminfo")
            out = subprocess.run([sys.executable, "-c", code], env=env, capture_output=True, text=True, timeout=60)
            self.assertIn("resource reserve", out.stdout)


class ReserveGateTests(unittest.TestCase):
    """Issue #10: a load that would break the reserve queues (FIFO) until it
    fits, bounded by resources.load_queue_timeout_s. The checks below are fake
    (no real memory pressure); one end-to-end test uses the live check."""

    FAST = 0.02

    def test_refused_load_waits_then_starts(self):
        gate = resources.ReserveGate()
        attempts = []

        def check():
            attempts.append(1)
            return None if len(attempts) >= 3 else "resource reserve: simulated"

        self.assertIsNone(gate.acquire("m", 10.0, check, poll=self.FAST))
        self.assertEqual(len(attempts), 3)
        self.assertEqual(gate.waiting(), [])

    def test_fifo_order_head_blocks_later_waiters(self):
        gate = resources.ReserveGate()
        release = threading.Event()
        order = []
        lock = threading.Lock()
        results = {}

        def check_a():
            with lock:
                order.append("a")
            return None if release.is_set() else "resource reserve: simulated"

        def check_b():
            with lock:
                order.append("b")
            return None

        def run(name, check):
            results[name] = gate.acquire(name, 30.0, check, poll=self.FAST)

        ta = threading.Thread(target=run, args=("a", check_a))
        ta.start()
        time.sleep(self.FAST * 5)  # A becomes the head and fails a few checks.
        tb = threading.Thread(target=run, args=("b", check_b))
        tb.start()
        time.sleep(self.FAST * 8)
        with lock:
            self.assertNotIn("b", order, "B jumped the queue ahead of head A")
        release.set()
        ta.join(10)
        tb.join(10)
        self.assertIsNone(results["a"])
        self.assertIsNone(results["b"])
        with lock:
            last_a = max(i for i, m in enumerate(order) if m == "a")
            self.assertLess(last_a, order.index("b"), "A must leave before B is attempted")

    def test_timeout_reports_wait_and_last_reason(self):
        gate = resources.ReserveGate()
        out = gate.acquire(
            "m", 0.1,
            lambda: "resource reserve: loading needs about 40.0 GiB RAM",
            poll=self.FAST,
        )
        self.assertIn("waited", out)
        self.assertIn("timed out", out)
        self.assertIn("40.0 GiB RAM", out)
        self.assertEqual(gate.waiting(), [])

    def test_timeout_zero_refuses_immediately(self):
        gate = resources.ReserveGate()
        calls = []

        def check():
            calls.append(1)
            return "resource reserve: simulated"

        out = gate.acquire("m", 0.0, check, poll=self.FAST)
        self.assertEqual(out, "resource reserve: simulated",
                         "timeout 0 keeps the old refuse-immediately behavior")
        self.assertEqual(len(calls), 1)
        self.assertEqual(gate.waiting(), [])

    def test_waiting_snapshot_shows_model_wait_and_reason(self):
        gate = resources.ReserveGate()
        release = threading.Event()

        def check():
            return None if release.is_set() else "resource reserve: simulated"

        t = threading.Thread(target=lambda: gate.acquire("big-model", 30.0, check, poll=self.FAST))
        t.start()
        snap = []
        for _ in range(200):
            time.sleep(self.FAST)
            snap = gate.waiting()
            if snap and snap[0].get("reason"):
                break
        self.assertEqual(snap[0]["model"], "big-model")
        self.assertGreaterEqual(snap[0]["waited_s"], 0.0)
        self.assertIn("resource reserve", snap[0]["reason"])
        release.set()
        t.join(10)
        self.assertEqual(gate.waiting(), [])

    def test_load_queue_timeout_s_reads_config(self):
        with tempfile.TemporaryDirectory() as st:
            self.assertIsNone(resources.load_queue_timeout_s(st))
            with open(os.path.join(st, "config.json"), "w", encoding="utf-8") as f:
                json.dump({"resources": {"load_queue_timeout_s": 42.5}}, f)
            self.assertEqual(resources.load_queue_timeout_s(st), 42.5)
            with open(os.path.join(st, "config.json"), "w", encoding="utf-8") as f:
                json.dump({"resources": {"load_queue_timeout_s": 0}}, f)
            self.assertEqual(resources.load_queue_timeout_s(st), 0.0)
            with open(os.path.join(st, "config.json"), "w", encoding="utf-8") as f:
                f.write("{not json")
            self.assertIsNone(resources.load_queue_timeout_s(st))

    @unittest.skipUnless(os.path.exists("/proc/meminfo"), "live check reads /proc/meminfo")
    def test_check_load_gated_honours_state_timeout(self):
        # End to end: an impossible reserve plus a short timeout in the state
        # config; the gated check must wait, then time out with the reserve
        # reason instead of refusing at once.
        with tempfile.TemporaryDirectory() as st:
            with open(os.path.join(st, "config.json"), "w", encoding="utf-8") as f:
                json.dump({"resources": {"reserved_ram": "100%",
                                         "load_queue_timeout_s": 0.1}}, f)
            old_state = os.environ.get("LOCAILITY_STATE")
            old_skip = os.environ.pop("LOCAILITY_SKIP_RESERVE_CHECK", None)
            os.environ["LOCAILITY_STATE"] = st
            try:
                out = resources.check_load_gated("m", 0, poll=self.FAST)
            finally:
                if old_state is None:
                    os.environ.pop("LOCAILITY_STATE", None)
                else:
                    os.environ["LOCAILITY_STATE"] = old_state
                if old_skip is not None:
                    os.environ["LOCAILITY_SKIP_RESERVE_CHECK"] = old_skip
            self.assertIn("waited", out)
            self.assertIn("timed out", out)
            self.assertIn("resource reserve", out)


if __name__ == "__main__":
    unittest.main()
