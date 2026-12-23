# tests/test_dashboard_playwright.py
# SPDX-License-Identifier: AGPL-3.0-or-later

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

from test_gateway_http import REPO_ROOT, SRC_DIR, free_port, http_request

TEST_TOKEN = "pw-test-admin-token-01"
HEALTH_TIMEOUT_S = 10.0
POLL_INTERVAL_S = 0.2
FORCE_PYTHON = os.environ.get("LOCAILITY_TEST_IMPL", "").strip().lower() == "python"
PASS_LINES = (
    "PASS: initial_render_and_inventory",
    "PASS: collapse_all_sections_and_persist",
    "PASS: history_ranges_and_popover",
    "PASS: energy_ranges",
    "PASS: nodes_discover",
    "PASS: card_groups_full_lifecycle",
    "PASS: monitor_forensics_buttons",
    "PASS: live_card_buttons",
    "PASS: multinode_cards_and_zero_overflow",
    "PASS: reset_layout",
    "PASS: admin_token_auth",
)


def build_config(port):
    return {
        "runtime": "static",
        "gateway": {"port": port},
        "slots": [
            {"name": "slot1", "role": "general", "memory_gib": 20},
            {"name": "slot2", "role": "small", "memory_gib": 8},
        ],
        "models": {
            "alpha": {"memory_gib": 8, "url": "http://127.0.0.1:9"},
            "beta": {"memory_gib": 4, "url": "http://127.0.0.1:9"},
        },
    }


def seed_db(state_dir):
    db_path = Path(state_dir) / "locaility.db"
    conn = sqlite3.connect(str(db_path))
    try:
        cur = conn.cursor()
        cur.execute(
            "CREATE TABLE IF NOT EXISTS monitor_samples ("
            "ts INTEGER PRIMARY KEY, resolution_s INTEGER NOT NULL DEFAULT 5, "
            "cpu_pct REAL, ram_total_gib REAL, ram_used_gib REAL, ram_avail_gib REAL, "
            "swap_total_gib REAL, swap_used_gib REAL, vram_total_gib REAL, "
            "vram_used_gib REAL, gpu_util_pct REAL, gpu_power_w REAL, top_procs_json TEXT)"
        )
        cur.execute(
            "CREATE TABLE IF NOT EXISTS monitor_events ("
            "id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL, kind TEXT NOT NULL, "
            "process TEXT, pid INTEGER, source TEXT NOT NULL, summary TEXT NOT NULL, "
            "UNIQUE(ts, kind, summary))"
        )
        cur.execute(
            "CREATE TABLE IF NOT EXISTS energy_samples ("
            "ts INTEGER PRIMARY KEY, gpu_w REAL, cpu_w REAL, total_w REAL, "
            "generation_w REAL, net_w REAL, interval_s REAL, gpu_wh REAL, "
            "cpu_wh REAL, generation_wh REAL, cpu_estimated INTEGER NOT NULL DEFAULT 0)"
        )
        now = int(time.time())
        for offset in (60, 30, 5):
            cur.execute(
                "INSERT INTO monitor_samples VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                (
                    now - offset, 5, 12.5 + offset / 10.0, 32.0, 18.4, 13.6,
                    8.0, 0.5, 20.0, 7.25, 44.0, 180.0 + offset,
                    json.dumps([{"name": "alpha", "pid": 4242, "rss_mib": 7100.0}]),
                ),
            )
        for offset, kind in ((30, "load"), (10, "unload")):
            cur.execute(
                "INSERT INTO monitor_events (ts, kind, process, pid, source, summary) "
                "VALUES (?, ?, ?, ?, ?, ?)",
                (
                    now - offset, kind, "alpha", 4242, "gateway",
                    "model %s on slot1" % kind,
                ),
            )
        for offset in (60, 30, 5):
            cur.execute(
                "INSERT INTO energy_samples VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                (
                    now - offset, 175.0, 42.0, 217.0, 0.0, 217.0, 5.0,
                    0.24, 0.06, 0.0, 1,
                ),
            )
        conn.commit()
    finally:
        conn.close()


def resolve_gateway_command():
    if FORCE_PYTHON:
        return None
    override = os.environ.get("LOCAILITY_TEST_GATEWAY_BIN", "").strip()
    if override:
        cand = Path(override)
        if cand.exists() and os.access(str(cand), os.X_OK):
            return cand
    for candidate in (
        REPO_ROOT / "gateway" / "target" / "release" / "locaility-gateway",
        REPO_ROOT / "gateway" / "target" / "debug" / "locaility-gateway",
    ):
        if candidate.exists() and os.access(str(candidate), os.X_OK):
            return candidate
    return None


class TempGateway:
    def __init__(self, token=None, seed=False):
        self.tmp_dir = Path(tempfile.mkdtemp(prefix="locaility-pw-"))
        self.state_dir = self.tmp_dir / "state"
        self.state_dir.mkdir(parents=True, exist_ok=True)
        self.port = free_port()
        self.cfg_path = self.tmp_dir / "config.json"
        self.cfg_path.write_text(json.dumps(build_config(self.port)), encoding="utf-8")
        if seed:
            seed_db(self.state_dir)
        self.proc = self._spawn(token)
        self._wait_healthy()

    @property
    def base_url(self):
        return "http://127.0.0.1:%d" % self.port

    def _command(self):
        binary = resolve_gateway_command()
        if binary is None:
            return [
                sys.executable, "-m", "locaility.gateway",
                "--config", str(self.cfg_path), "--state-dir", str(self.state_dir),
            ]
        return [str(binary), "--config", str(self.cfg_path), "--state-dir", str(self.state_dir)]

    def _spawn(self, token):
        env = dict(os.environ)
        env["PYTHONPATH"] = SRC_DIR + os.pathsep + env.get("PYTHONPATH", "")
        env["LOCAILITY_STATE"] = str(self.state_dir)
        env.pop("LOCAILITY_ADMIN_TOKEN", None)
        if token:
            env["LOCAILITY_ADMIN_TOKEN"] = token
        return subprocess.Popen(
            self._command(), env=env, cwd=str(REPO_ROOT),
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )

    def _status(self, url):
        try:
            result = http_request(url, timeout=1)
        except Exception:
            return None
        if isinstance(result, tuple):
            return int(result[0])
        return int(result)

    def _wait_healthy(self):
        url = self.base_url + "/health"
        deadline = time.monotonic() + HEALTH_TIMEOUT_S
        last = None
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError("gateway exited early with code %s" % self.proc.returncode)
            last = self._status(url)
            if last == 200:
                return
            time.sleep(POLL_INTERVAL_S)
        self.stop()
        raise RuntimeError("gateway never became healthy at %s (last status: %s)" % (url, last))

    def stop(self):
        if self.proc is None:
            return
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)
        self.proc = None
        shutil.rmtree(str(self.tmp_dir), ignore_errors=True)


class DashboardPlaywrightTests(unittest.TestCase):
    def test_dashboard_every_control_in_playwright(self):
        node = shutil.which("node")
        if not node:
            self.skipTest("node not installed")
        open_gw = None
        auth_gw = None
        try:
            open_gw = TempGateway(seed=True)
            auth_gw = TempGateway(token=TEST_TOKEN)
            proc = subprocess.run(
                [
                    node, str(REPO_ROOT / "tests" / "dashboard_playwright.mjs"),
                    "--url", "%s/dashboard" % open_gw.base_url,
                    "--auth-url", "%s/dashboard" % auth_gw.base_url,
                    "--token", TEST_TOKEN,
                ],
                cwd=str(REPO_ROOT), capture_output=True, text=True, timeout=180,
            )
        finally:
            for gw in (auth_gw, open_gw):
                if gw is not None:
                    gw.stop()
        if proc.returncode == 77:
            self.skipTest((proc.stderr or proc.stdout).strip() or "Playwright or Chromium unavailable")
        self.assertEqual(
            proc.returncode, 0,
            "Playwright dashboard E2E failed:\nSTDOUT:\n%s\nSTDERR:\n%s" % (proc.stdout, proc.stderr),
        )
        for line in PASS_LINES:
            self.assertIn(line, proc.stdout)


if __name__ == "__main__":
    unittest.main()
