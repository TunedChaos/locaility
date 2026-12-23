# tests/test_energy.py
"""Energy tracking: parity between gateway/src/energy.rs and the Python
backup (src/locaility/energy.py), plus the locaility energy CLI and the
/admin/energy endpoint.

Fixtures mirror the Rust unit tests in gateway/src/energy.rs so both
implementations agree on migration, config, sensors, generation, integration,
summaries, hints, and payloads. Python 3.9 compatible."""

import contextlib
import datetime
import email.message
import io
import json
import os
import sqlite3
import sys
import tempfile
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "src"))
from locaility import cli, energy as pyenergy  # noqa: E402

USAGE_SCHEMA = (
    "CREATE TABLE schema_version (version INTEGER NOT NULL); "
    "INSERT INTO schema_version VALUES (1); "
    "CREATE TABLE usage (id INTEGER PRIMARY KEY, ts TEXT NOT NULL, kind TEXT NOT NULL);"
)


def mem_db():
    conn = sqlite3.connect(":memory:")
    conn.executescript(USAGE_SCHEMA)
    pyenergy.migrate(conn)
    return conn


def write_config(dir, body):
    path = os.path.join(dir, "config.json")
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(body)
    return path


def reading(gpu, cpu, gen):
    return {"gpu_w": gpu, "cpu_w": cpu, "generation_w": gen}


def wh_state(gpu=0.0, cpu=0.0, gen=0.0):
    return {"gpu_wh": gpu, "cpu_wh": cpu, "generation_wh": gen}


def insert_at(conn, ts, net, gen, gpu_wh):
    s = {"ts": ts, "gpu_w": 100.0, "cpu_w": 20.0, "total_w": 120.0,
         "generation_w": gen, "net_w": net, "interval_s": 10.0,
         "gpu_wh": gpu_wh, "cpu_wh": gpu_wh / 5.0,
         "generation_wh": gpu_wh / 2.0}
    pyenergy.insert_sample(conn, s)


class EnergyCoreTests(unittest.TestCase):
    def setUp(self):
        # Sensor and generation reads must not be short-circuited by a
        # leftover LOCAILITY_TEST_ENERGY from the environment.
        self._old_energy_env = os.environ.get("LOCAILITY_TEST_ENERGY")
        os.environ.pop("LOCAILITY_TEST_ENERGY", None)

    def tearDown(self):
        if self._old_energy_env is None:
            os.environ.pop("LOCAILITY_TEST_ENERGY", None)
        else:
            os.environ["LOCAILITY_TEST_ENERGY"] = self._old_energy_env

    def test_migration_creates_energy_samples(self):
        conn = mem_db()
        self.addCleanup(conn.close)
        n = conn.execute(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table'"
            " AND name='energy_samples'").fetchone()[0]
        self.assertEqual(n, 1)
        # Idempotent.
        pyenergy.migrate(conn)

    def test_config_defaults_when_missing(self):
        cfg = pyenergy.load_config(None)
        self.assertTrue(cfg["enabled"])
        self.assertEqual(cfg["interval_s"], 10)
        self.assertEqual(cfg["retention_days"], 31)
        self.assertIsNone(cfg["cost_per_kwh"])
        self.assertEqual(cfg["currency"], "USD")
        self.assertIsNone(cfg["generation"])
        self.assertEqual(cfg["surplus_threshold_w"], 0.0)
        self.assertIsNone(cfg["idle_baseline_w"])

    def test_config_overrides_and_clamps(self):
        with tempfile.TemporaryDirectory(prefix="locaility-energy-config-") as d:
            path = write_config(d, json.dumps({"energy": {
                "enabled": False, "interval_s": 0, "retention_days": 7,
                "cost_per_kwh": 0.12, "currency": "EUR",
                "surplus_threshold_w": 50.0, "idle_baseline_w": 25.0}}))
            cfg = pyenergy.load_config(path)
            self.assertFalse(cfg["enabled"])
            self.assertEqual(cfg["interval_s"], 1,
                             "interval_s clamps to a minimum of 1")
            self.assertEqual(cfg["retention_days"], 7)
            self.assertEqual(cfg["cost_per_kwh"], 0.12)
            self.assertEqual(cfg["currency"], "EUR")
            self.assertEqual(cfg["surplus_threshold_w"], 50.0)
            self.assertEqual(cfg["idle_baseline_w"], 25.0)

    def test_config_generation_requires_kind_and_target(self):
        with tempfile.TemporaryDirectory(prefix="locaility-energy-gen-") as d:
            # kind without target: ignored.
            path = write_config(d, json.dumps(
                {"energy": {"generation": {"kind": "file", "unit": "w"}}}))
            self.assertIsNone(pyenergy.load_config(path)["generation"])
            # url kind with a url: kept, unit normalised.
            path = write_config(d, json.dumps(
                {"energy": {"generation": {
                    "kind": "url", "url": "http://x.invalid/p", "unit": "KW"}}}))
            g = pyenergy.load_config(path)["generation"]
            self.assertEqual(g["kind"], "url")
            self.assertEqual(g["unit"], "kw")
            # file kind with a path: kept.
            path = write_config(d, json.dumps(
                {"energy": {"generation": {"kind": "file", "path": "/tmp/gen.txt"}}}))
            g = pyenergy.load_config(path)["generation"]
            self.assertEqual(g["kind"], "file")
            self.assertEqual(g["unit"], "w", "missing unit defaults to w")

    def test_test_override_parses_json(self):
        self.assertIsNone(pyenergy.test_override())
        os.environ["LOCAILITY_TEST_ENERGY"] = '{"gpu_w": 12.5, "cpu_w": 8.0}'
        self.assertEqual(pyenergy.test_override(), (12.5, 8.0, None))
        os.environ["LOCAILITY_TEST_ENERGY"] = "not json"
        self.assertIsNone(pyenergy.test_override(), "garbage falls through")
        os.environ["LOCAILITY_TEST_ENERGY"] = "[1, 2]"
        self.assertIsNone(pyenergy.test_override(), "non-object falls through")

    def test_integrate_seeds_then_accumulates(self):
        # A 3600 s step needs an interval whose 10x gap threshold covers it,
        # so use 400 s (gap threshold 4000 s).
        interval = 400
        # First reading only seeds the counters.
        wh, elapsed = pyenergy.integrate(
            None, 1000, reading(10.0, 5.0, None), interval)
        self.assertEqual(wh, wh_state())
        self.assertEqual(elapsed, 400.0)
        # 10 W average over 3600 s = 10 Wh.
        prev = (1000, reading(10.0, 5.0, None), wh_state())
        wh, elapsed = pyenergy.integrate(
            prev, 4600, reading(10.0, 5.0, None), interval)
        self.assertEqual(elapsed, 3600.0)
        self.assertAlmostEqual(wh["gpu_wh"], 10.0, places=9)
        self.assertAlmostEqual(wh["cpu_wh"], 5.0, places=9)
        # Midpoint averaging: 0 -> 20 W over an hour is 10 Wh.
        prev = (1000, reading(0.0, None, None), wh_state())
        wh, _ = pyenergy.integrate(
            prev, 4600, reading(20.0, None, None), interval)
        self.assertAlmostEqual(wh["gpu_wh"], 10.0, places=9)

    def test_integrate_skips_gaps_over_ten_intervals(self):
        prev = (1000, reading(10.0, 5.0, None), wh_state())
        # 10x interval (100 s) is still integrated; 10x+1 s is skipped.
        wh, elapsed = pyenergy.integrate(prev, 1000 + 100,
                                         reading(10.0, 5.0, None), 10)
        self.assertEqual(elapsed, 100.0)
        self.assertGreater(wh["gpu_wh"], 0.0)
        prev = (1000, reading(10.0, 5.0, None), wh_state())
        wh, elapsed = pyenergy.integrate(prev, 1000 + 101,
                                         reading(10.0, 5.0, None), 10)
        self.assertEqual(elapsed, 101.0)
        self.assertEqual(wh, wh_state(), "gap skips accumulation")

    def test_rapl_delta_handles_wraparound(self):
        # Simple forward delta in joules.
        self.assertAlmostEqual(pyenergy.rapl_delta(100.0, 300.0, None),
                               0.0002, places=12)
        # Wraparound: range 1e6, prev 900k, cur 100k -> 200k uJ = 0.2 J.
        d = pyenergy.rapl_delta(900000.0, 100000.0, 1000000.0)
        self.assertAlmostEqual(d, 0.2, places=9)
        # Wrapped with no range: 0 J for that step, never negative.
        self.assertEqual(pyenergy.rapl_delta(900000.0, 100000.0, None), 0.0)

    def test_parse_generation_variants(self):
        # Bare number.
        self.assertEqual(pyenergy.parse_generation_value(123.4, "w"), 123.4)
        # JSON watts field.
        self.assertEqual(pyenergy.parse_generation_value({"watts": 50.0}, "w"),
                         50.0)
        # JSON kw field scales to watts.
        self.assertEqual(pyenergy.parse_generation_value({"kw": 1.5}, "w"),
                         1500.0)
        # unit "kw" scales a bare number too.
        self.assertEqual(pyenergy.parse_generation_value(2.0, "kw"), 2000.0)
        # Invalid: strings, negatives, non-finite, null, bools.
        self.assertIsNone(pyenergy.parse_generation_value("abc", "w"))
        self.assertIsNone(pyenergy.parse_generation_value(-5.0, "w"))
        self.assertIsNone(pyenergy.parse_generation_value(None, "w"))
        self.assertIsNone(pyenergy.parse_generation_value(True, "w"))
        self.assertIsNone(pyenergy.parse_generation_value(
            float("nan"), "w"))

    def test_generation_file_read(self):
        with tempfile.TemporaryDirectory(prefix="locaility-energy-file-") as d:
            path = os.path.join(d, "gen.txt")
            with open(path, "w", encoding="utf-8") as fh:
                fh.write("123.4\n")
            cfg = dict(pyenergy.DEFAULTS)
            cfg["generation"] = {"kind": "file", "path": path,
                                 "url": None, "unit": "w"}
            self.assertEqual(pyenergy.read_generation(cfg), 123.4)
            # JSON file with a watts field.
            with open(path, "w", encoding="utf-8") as fh:
                fh.write('{"watts": 42}')
            self.assertEqual(pyenergy.read_generation(cfg), 42.0)
            # Missing file: None, no raise.
            os.remove(path)
            self.assertIsNone(pyenergy.read_generation(cfg))
            # Unconfigured: None.
            self.assertIsNone(pyenergy.read_generation(dict(pyenergy.DEFAULTS)))

    def test_net_and_surplus_from_sample(self):
        # Generation known: net = total - generation.
        s = pyenergy.build_sample(1000, reading(100.0, 20.0, 50.0),
                                  wh_state(), 10.0)
        self.assertEqual(s["total_w"], 120.0)
        self.assertEqual(s["net_w"], 70.0)
        # Generation unknown: net is None.
        s = pyenergy.build_sample(1000, reading(100.0, None, None),
                                  wh_state(), 10.0)
        self.assertEqual(s["total_w"], 100.0)
        self.assertIsNone(s["net_w"])
        # No sensors at all.
        s = pyenergy.build_sample(1000, reading(None, None, None),
                                  wh_state(), 10.0)
        self.assertIsNone(s["total_w"])
        self.assertIsNone(s["net_w"])

    def test_summarize_energy_and_cost(self):
        conn = mem_db()
        self.addCleanup(conn.close)
        now = 1000000
        start = pyenergy.range_start("24h", now)
        # Baseline before the range plus two rows inside it.
        insert_at(conn, start - 100, 70.0, 50.0, 1000.0)
        insert_at(conn, start + 10, 70.0, 50.0, 1010.0)
        insert_at(conn, start + 20, None, None, 1020.0)
        cfg = dict(pyenergy.DEFAULTS)
        cfg["cost_per_kwh"] = 0.30
        s = pyenergy.summarize(conn, cfg, "24h", now)
        self.assertEqual(s["samples"], 2)
        # gpu_wh delta 20 Wh = 0.02 kWh; cpu 4 Wh = 0.004; generation 10 Wh.
        self.assertAlmostEqual(s["gpu_kwh"], 0.02, places=9)
        self.assertAlmostEqual(s["cpu_kwh"], 0.004, places=9)
        self.assertAlmostEqual(s["total_kwh"], 0.024, places=9)
        self.assertAlmostEqual(s["generation_kwh"], 0.01, places=9)
        self.assertAlmostEqual(s["net_kwh"], 0.014, places=9)
        self.assertAlmostEqual(s["cost"], 0.024 * 0.30, places=9)
        self.assertAlmostEqual(s["net_cost"], 0.014 * 0.30, places=9)
        self.assertEqual(s["currency"], "USD")
        # Surplus: one row net 70 > threshold 0, one row net unknown.
        self.assertEqual(s["surplus_seconds"], 0.0)
        self.assertEqual(s["surplus_share"], 0.0)
        # Unknown range raises.
        with self.assertRaises(ValueError):
            pyenergy.summarize(conn, cfg, "9d", now)

    def test_summarize_no_baseline_counts_from_zero(self):
        conn = mem_db()
        self.addCleanup(conn.close)
        now = 1000000
        start = pyenergy.range_start("24h", now)
        insert_at(conn, start + 10, 70.0, 50.0, 1000.0)
        s = pyenergy.summarize(conn, dict(pyenergy.DEFAULTS), "24h", now)
        # No row before the range: counting starts at 0, so the energy
        # recorded inside the range is reported.
        self.assertAlmostEqual(s["gpu_kwh"], 1.0)

    def test_summarize_surplus_share(self):
        conn = mem_db()
        self.addCleanup(conn.close)
        now = 1000000
        start = pyenergy.range_start("24h", now)
        insert_at(conn, start + 10, -10.0, 130.0, 1000.0)
        insert_at(conn, start + 20, 80.0, 40.0, 1010.0)
        cfg = dict(pyenergy.DEFAULTS)
        cfg["surplus_threshold_w"] = 0.0
        s = pyenergy.summarize(conn, cfg, "24h", now)
        self.assertEqual(s["surplus_seconds"], 10.0)
        self.assertAlmostEqual(s["surplus_share"], 0.5, places=9)

    def test_prune_removes_old_rows(self):
        conn = mem_db()
        self.addCleanup(conn.close)
        now = 1000000
        insert_at(conn, now - 40 * 86400, None, None, 0.0)
        insert_at(conn, now - 10, None, None, 0.0)
        n = pyenergy.prune(conn, now, 31)
        self.assertEqual(n, 1)
        left = conn.execute("SELECT COUNT(*) FROM energy_samples").fetchone()[0]
        self.assertEqual(left, 1)

    def test_hint_texts_and_preferred(self):
        # No generation source configured.
        cfg = dict(pyenergy.DEFAULTS)
        h = pyenergy.scheduling_hint(cfg, None, False)
        self.assertEqual(h["hint"], "no generation source configured")
        self.assertIsNone(h["heavy_jobs_preferred"])
        # Generation configured, surplus net.
        cfg = dict(pyenergy.DEFAULTS)
        cfg["generation"] = {"kind": "file", "path": "/tmp/x",
                             "url": None, "unit": "w"}
        s = pyenergy.build_sample(1, reading(10.0, None, 50.0),
                                  wh_state(), 10.0)
        h = pyenergy.scheduling_hint(cfg, s, False)
        self.assertEqual(h["hint"], "surplus window: good time for heavy jobs")
        self.assertTrue(h["heavy_jobs_preferred"])
        # Generation configured, net draw above threshold.
        s = pyenergy.build_sample(1, reading(200.0, None, 50.0),
                                  wh_state(), 10.0)
        h = pyenergy.scheduling_hint(cfg, s, False)
        self.assertEqual(
            h["hint"],
            "drawing more than local generation: prefer deferring heavy jobs")
        self.assertFalse(h["heavy_jobs_preferred"])
        # Generation configured but net unknown: no preference.
        s = pyenergy.build_sample(1, reading(200.0, None, None),
                                  wh_state(), 10.0)
        h = pyenergy.scheduling_hint(cfg, s, False)
        self.assertIsNone(h["heavy_jobs_preferred"])
        # App guard defer is mentioned via the flag, hint text stays exact.
        h = pyenergy.scheduling_hint(cfg, s, True)
        self.assertTrue(h["defer_heavy_jobs"])
        self.assertEqual(
            h["hint"],
            "drawing more than local generation: prefer deferring heavy jobs")

    def test_payload_shape_and_bad_range(self):
        conn = mem_db()
        self.addCleanup(conn.close)
        now = 1000000
        cfg = dict(pyenergy.DEFAULTS)
        with tempfile.TemporaryDirectory(prefix="locaility-energy-payload-") as d:
            v = pyenergy.build_payload(conn, cfg, "today", now, d)
            self.assertEqual(v["now"], now)
            self.assertIsNone(v["latest"])
            self.assertEqual(v["summary"]["range"], "today")
            self.assertEqual(v["config"]["currency"], "USD")
            self.assertIsNone(v["config"]["generation"])
            self.assertEqual(v["hint"]["hint"],
                             "no generation source configured")
            with self.assertRaises(ValueError):
                pyenergy.build_payload(conn, cfg, "9d", now, d)

    def test_insert_and_latest_roundtrip(self):
        conn = mem_db()
        self.addCleanup(conn.close)
        self.assertIsNone(pyenergy.latest_sample(conn))
        s = pyenergy.build_sample(
            42, reading(1.5, 2.5, 0.5),
            wh_state(1.0, 2.0, 0.5), 10.0)
        pyenergy.insert_sample(conn, s)
        # Same ts replaces (latest-wins).
        s2 = pyenergy.build_sample(42, reading(9.0, None, None),
                                   wh_state(), 5.0)
        pyenergy.insert_sample(conn, s2)
        latest = pyenergy.latest_sample(conn)
        self.assertEqual(latest["ts"], 42)
        self.assertEqual(latest["gpu_w"], 9.0)
        self.assertEqual(latest["interval_s"], 5.0)
        rows = pyenergy.samples_in_range(conn, 0, 100)
        self.assertEqual(len(rows), 1)
        pyenergy.sample_before(conn, 41)

    def test_range_start_values(self):
        now = 90000  # 25:00:00 UTC day 2 (not midnight-aligned)
        # today starts at local midnight in the system timezone. Derive the
        # offset that applied at the start from the timestamp itself, so the check
        # does not depend on the current wall clock.
        start = pyenergy.range_start("today", now)
        self.assertEqual(start, pyenergy.local_day_start(now))
        self.assertLessEqual(start, now)
        self.assertGreater(start, now - 86400)
        off = int(datetime.datetime.fromtimestamp(start).astimezone().utcoffset().total_seconds())
        self.assertEqual((start + off) % 86400, 0)
        self.assertEqual(pyenergy.range_start("24h", now), now - 86400)
        self.assertEqual(pyenergy.range_start("7d", now), now - 7 * 86400)
        self.assertEqual(pyenergy.range_start("30d", now), now - 30 * 86400)
        self.assertIsNone(pyenergy.range_start("nope", now))

    def test_sensors_never_raise_when_missing(self):
        # On a machine without the sensors these simply read None; the
        # important part is that nothing raises.
        pyenergy.gpu_power_w()
        rapl = pyenergy.Rapl()
        rapl.read(pyenergy.now_epoch())
        pyenergy.read_sensors(rapl, pyenergy.now_epoch())

class SamplerTests(unittest.TestCase):
    def test_sampler_writes_samples_and_stops_cleanly(self):
        with tempfile.TemporaryDirectory(prefix="locaility-energy-sampler-") as d:
            db_path = os.path.join(d, "locaility.db")
            conn = sqlite3.connect(db_path, check_same_thread=False)
            conn.executescript(USAGE_SCHEMA)
            pyenergy.migrate(conn)
            conn.commit()

            class StubUsage:
                def __init__(self, c):
                    self._conn = c

            cfg_path = os.path.join(d, "config.json")
            with open(cfg_path, "w", encoding="utf-8") as fh:
                json.dump({"energy": {"enabled": True, "interval_s": 1}}, fh)

            sampler = pyenergy.Sampler(StubUsage(conn), cfg_path)
            sampler.start()
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                n = conn.execute(
                    "SELECT COUNT(*) FROM energy_samples").fetchone()[0]
                if n > 0:
                    break
                time.sleep(0.1)
            sampler.stop()
            sampler.join(timeout=5)
            self.assertFalse(sampler.is_alive(), "sampler thread stopped")
            n = conn.execute(
                "SELECT COUNT(*) FROM energy_samples").fetchone()[0]
            self.assertGreater(n, 0, "sampler wrote at least one sample")
            conn.close()


class CliTests(unittest.TestCase):
    """locaility energy status/history through cli.main, in-process."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="locaility-energy-cli-")
        self.state = os.path.join(self.tmp, "state")
        os.makedirs(self.state, exist_ok=True)
        # Seed through the real usage_db schema so every migration runs.
        from locaility import usage_db
        conn = usage_db.connect(self.state)
        now = pyenergy.now_epoch()
        self.now = now
        # Baseline older than 24h, two rows inside the 24h window.
        insert_at(conn, now - 90000, 70.0, 50.0, 1000.0)
        insert_at(conn, now - 7200, 70.0, 50.0, 1010.0)
        insert_at(conn, now - 3600, None, None, 1020.0)
        conn.commit()
        conn.close()
        with open(os.path.join(self.state, "config.json"), "w",
                  encoding="utf-8") as fh:
            json.dump({"energy": {"enabled": True, "interval_s": 10,
                                  "cost_per_kwh": 0.30}}, fh)
        self._old_state = os.environ.get("LOCAILITY_STATE")
        os.environ["LOCAILITY_STATE"] = self.state
        self._old_energy_env = os.environ.get("LOCAILITY_TEST_ENERGY")
        os.environ.pop("LOCAILITY_TEST_ENERGY", None)

    def tearDown(self):
        if self._old_state is None:
            os.environ.pop("LOCAILITY_STATE", None)
        else:
            os.environ["LOCAILITY_STATE"] = self._old_state
        if self._old_energy_env is None:
            os.environ.pop("LOCAILITY_TEST_ENERGY", None)
        else:
            os.environ["LOCAILITY_TEST_ENERGY"] = self._old_energy_env

    def run_cli(self, argv):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = cli.main(argv)
        return code, out.getvalue(), err.getvalue()

    def test_energy_status_json_24h(self):
        code, out, _ = self.run_cli(
            ["energy", "status", "--range", "24h", "--json"])
        self.assertEqual(code, 0)
        payload = json.loads(out)
        self.assertEqual(payload["latest"]["ts"], self.now - 3600)
        self.assertEqual(payload["summary"]["range"], "24h")
        self.assertEqual(payload["summary"]["samples"], 2)
        self.assertAlmostEqual(payload["summary"]["gpu_kwh"], 0.02, places=6)
        self.assertAlmostEqual(payload["summary"]["cost"], 0.024 * 0.30,
                               places=6)
        self.assertEqual(payload["hint"]["hint"],
                         "no generation source configured")
        self.assertEqual(payload["config"]["cost_per_kwh"], 0.30)

    def test_energy_bare_defaults_to_status(self):
        code, out, _ = self.run_cli(["energy"])
        self.assertEqual(code, 0)
        self.assertIn("energy range: today", out)
        code, out, _ = self.run_cli(["energy", "--json"])
        self.assertEqual(code, 0)
        payload = json.loads(out)
        self.assertEqual(payload["range"], "today")
        self.assertIn("summary", payload)

    def test_energy_history_json_newest_first(self):
        code, out, _ = self.run_cli(
            ["energy", "history", "--range", "24h", "--json"])
        self.assertEqual(code, 0)
        rows = json.loads(out)
        self.assertEqual(len(rows), 2)
        self.assertEqual(rows[0]["ts"], self.now - 3600)
        self.assertEqual(rows[1]["ts"], self.now - 7200)

    def test_energy_help(self):
        code, out, _ = self.run_cli(["energy", "help"])
        self.assertEqual(code, 0)
        self.assertIn("usage: locaility energy", out)

    def test_energy_unknown_command_exits_2(self):
        code, _, err = self.run_cli(["energy", "bogus"])
        self.assertEqual(code, 2)
        self.assertIn("unknown command", err)

    def test_energy_bad_range_exits_2(self):
        code, _, err = self.run_cli(["energy", "status", "--range", "9d"])
        self.assertEqual(code, 2)
        self.assertIn("locaility energy:", err)
        code, _, err = self.run_cli(["energy", "history", "--range", "9d"])
        self.assertEqual(code, 2)
        self.assertIn("unknown range", err)


class GatewayEndpointTests(unittest.TestCase):
    """/admin/energy on the Python gateway, mirroring /admin/monitor tests."""

    def test_energy_endpoint_payload_and_bad_range(self):
        from locaility import gateway as pygw

        with tempfile.TemporaryDirectory(prefix="locaility-energy-gw-") as d:
            state = os.path.join(d, "state")
            os.makedirs(state, exist_ok=True)
            conn = sqlite3.connect(os.path.join(state, "locaility.db"),
                                   check_same_thread=False)
            conn.executescript(USAGE_SCHEMA)
            pyenergy.migrate(conn)
            insert_at(conn, pyenergy.now_epoch() - 60, 70.0, 50.0, 1000.0)
            conn.commit()

            class StubServer:
                pass

            server = StubServer()
            server.config_path = None
            server.usage = type("U", (), {"_conn": conn})()
            # Issue #53: do_GET runs the Host allowlist gauntlet first.
            server.cfg = {"gateway": {"host": "127.0.0.1", "allowed_hosts": []}}

            old_state = os.environ.get("LOCAILITY_STATE")
            os.environ["LOCAILITY_STATE"] = state
            try:
                for target, expect in (("/admin/energy?range=24h", 200),
                                       ("/admin/energy?range=9d", 400)):
                    handler = pygw.GatewayHandler.__new__(pygw.GatewayHandler)
                    handler.server = server
                    handler.path = target
                    handler.command = "GET"
                    handler.headers = email.message.Message()
                    handler.headers["Host"] = "127.0.0.1:18765"
                    sent = {}

                    def fake_send_json(status, obj, extra_headers=None,
                                       _sent=sent):
                        _sent["status"] = status
                        _sent["obj"] = obj

                    handler._send_json = fake_send_json
                    handler._admin_authorized = lambda: True
                    handler.do_GET()
                    self.assertEqual(sent.get("status"), expect)
                    if expect == 200:
                        self.assertIn("summary", sent["obj"])
                        self.assertEqual(sent["obj"]["range"], "24h")
                    else:
                        self.assertEqual(sent["obj"]["error"]["type"],
                                         "invalid_request_error")
            finally:
                if old_state is None:
                    os.environ.pop("LOCAILITY_STATE", None)
                else:
                    os.environ["LOCAILITY_STATE"] = old_state
            conn.close()



class EnergyFollowUpTests(unittest.TestCase):
    def test_cpu_estimate_scales_with_utilization(self):
        self.assertAlmostEqual(pyenergy.estimate_cpu_watts(0.0, 100.0), 15.0)
        self.assertAlmostEqual(pyenergy.estimate_cpu_watts(100.0, 100.0), 100.0)
        self.assertAlmostEqual(pyenergy.estimate_cpu_watts(50.0, 100.0), 57.5)
        cfg = dict(pyenergy.DEFAULTS, cpu_tdp_w=170.0)
        self.assertEqual(pyenergy.cpu_budget_w(cfg), 170.0)

    def test_surplus_hold(self):
        cfg = dict(pyenergy.DEFAULTS, generation={"kind": "file", "path": "g.txt", "unit": "w"})
        now = 10000
        hold = pyenergy.surplus_hold
        self.assertTrue(hold(cfg, (now, 100.0, 50.0), now, 5.0))
        self.assertFalse(hold(cfg, (now, 100.0, -20.0), now, 5.0))
        self.assertFalse(hold(cfg, (now, None, None), now, 5.0))
        self.assertFalse(hold(cfg, None, now, 5.0))
        self.assertFalse(hold(cfg, (now - 1000, 100.0, 50.0), now, 5.0))
        self.assertFalse(hold(cfg, (now, 100.0, 50.0), now, 300.0))
        self.assertFalse(hold(dict(pyenergy.DEFAULTS), (now, 100.0, 50.0), now, 5.0))
        self.assertFalse(hold(dict(cfg, prefer_surplus_windows=False), (now, 100.0, 50.0), now, 5.0))

    def test_local_day_start_is_local_midnight(self):
        now = int(time.time())
        start = pyenergy.local_day_start(now)
        d = datetime.datetime.fromtimestamp(start).astimezone()
        self.assertEqual((d.hour, d.minute, d.second), (0, 0, 0))

if __name__ == "__main__":
    unittest.main()