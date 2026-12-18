"""Resource reserves: presets, overrides, and Rust vs Python parity."""
import json
import os
import subprocess
import sys
import tempfile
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


if __name__ == "__main__":
    unittest.main()
