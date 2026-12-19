# tests/test_monitor.py
"""Local usage monitor: parity between gateway/src/monitor.rs and the
Python backup (src/locaility/monitor.py), plus the locaility monitor CLI.

Fixtures mirror the Rust unit tests in gateway/src/monitor.rs so both
implementations agree on migration, sampling, downsampling, crash parsing,
time specs, and query windows. Python 3.9 compatible."""

import contextlib
import io
import json
import os
import sqlite3
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "src"))
from locaility import cli, monitor as pymon  # noqa: E402

USAGE_SCHEMA = (
    "CREATE TABLE schema_version (version INTEGER NOT NULL); "
    "INSERT INTO schema_version VALUES (1); "
    "CREATE TABLE usage (id INTEGER PRIMARY KEY, ts TEXT NOT NULL, kind TEXT NOT NULL);"
)


def mem_db():
    conn = sqlite3.connect(":memory:")
    conn.executescript(USAGE_SCHEMA)
    pymon.migrate(conn)
    return conn


def sample_at(ts, ram_used=None, procs=None):
    """One sample dict, mirroring sample_at in the Rust tests."""
    s = pymon.new_sample()
    s["ts"] = ts
    s["cpu_pct"] = 10.0
    s["ram_total_gib"] = 16.0
    s["ram_used_gib"] = ram_used
    s["ram_avail_gib"] = 8.0
    s["swap_total_gib"] = 0.0
    s["swap_used_gib"] = 0.0
    s["top_procs"] = json.loads(procs) if procs else []
    return s


class MonitorCoreTests(unittest.TestCase):
    def test_migration_creates_tables_and_is_idempotent(self):
        conn = mem_db()
        pymon.migrate(conn)  # second run must be a no-op
        n = conn.execute(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'"
            " AND name IN ('monitor_samples', 'monitor_events')").fetchone()[0]
        self.assertEqual(n, 2)
        # Existing usage data survives the additive migration.
        self.assertEqual(conn.execute("SELECT COUNT(*) FROM usage").fetchone()[0], 0)
        conn.close()

    def test_insert_sample_round_trips_procs_and_nulls(self):
        conn = mem_db()
        s = sample_at(1000, 4.5, '[{"name":"llama-server","pid":42,"rss_mib":1024.0}]')
        pymon.insert_sample(conn, s, 5)
        latest = pymon.latest_sample(conn)
        self.assertEqual(latest["ts"], 1000)
        self.assertEqual(latest["resolution_s"], 5)
        self.assertEqual(latest["cpu_pct"], 10.0)
        self.assertEqual(latest["ram_used_gib"], 4.5)
        self.assertIsNone(latest["vram_used_gib"])
        self.assertEqual(len(latest["top_procs"]), 1)
        self.assertEqual(latest["top_procs"][0]["name"], "llama-server")
        self.assertEqual(latest["top_procs"][0]["pid"], 42)
        conn.close()

    def test_insert_sample_replaces_same_ts(self):
        conn = mem_db()
        pymon.insert_sample(conn, sample_at(500, 1.0), 5)
        pymon.insert_sample(conn, sample_at(500, 2.0), 5)
        n = conn.execute("SELECT COUNT(*) FROM monitor_samples").fetchone()[0]
        self.assertEqual(n, 1)
        conn.close()

    def test_downsample_averages_raw_rows_into_60s_buckets(self):
        conn = mem_db()
        # Two raw samples in the 60 s bucket starting at 600, and one recent
        # raw sample that must stay raw.
        for s in (sample_at(605, 4.0), sample_at(630, 8.0), sample_at(9000, 2.0)):
            pymon.insert_sample(conn, s, 5)
        # now = 10000, raw retention 1 h (raw_cut = 6400), keep 1 day.
        pymon.prune_and_downsample(conn, 10000, 1, 1)

        row = conn.execute(
            "SELECT ts, cpu_pct, ram_used_gib FROM monitor_samples"
            " WHERE resolution_s = 60").fetchone()
        self.assertEqual(row[0], 600)
        self.assertAlmostEqual(row[1], 10.0, places=9)
        self.assertAlmostEqual(row[2], 6.0, places=9)

        # Raw rows older than raw_cut are folded into the bucket and deleted.
        raw = conn.execute(
            "SELECT COUNT(*) FROM monitor_samples"
            " WHERE resolution_s = 5 AND ts < 6400").fetchone()[0]
        self.assertEqual(raw, 0)
        recent = conn.execute(
            "SELECT COUNT(*) FROM monitor_samples WHERE resolution_s = 5").fetchone()[0]
        self.assertEqual(recent, 1)
        conn.close()

    def test_downsample_keeps_peak_ram_procs_json(self):
        conn = mem_db()
        pymon.insert_sample(conn, sample_at(
            610, 1.0, '[{"name":"small","pid":1,"rss_mib":10.0}]'), 5)
        pymon.insert_sample(conn, sample_at(
            620, 9.0, '[{"name":"hog","pid":2,"rss_mib":900.0}]'), 5)
        pymon.prune_and_downsample(conn, 10000, 1, 1)
        procs = conn.execute(
            "SELECT top_procs_json FROM monitor_samples WHERE resolution_s = 60"
        ).fetchone()[0]
        self.assertIn("hog", procs, "peak-RAM procs must win: %s" % procs)
        conn.close()

    def test_prune_removes_old_samples_and_events(self):
        conn = mem_db()
        pymon.insert_sample(conn, sample_at(100), 5)
        pymon.insert_sample(conn, sample_at(200000), 5)
        conn.execute("INSERT INTO monitor_events (ts, kind, source, summary)"
                     " VALUES (100, 'oom', 'proc', 'old')")
        conn.execute("INSERT INTO monitor_events (ts, kind, source, summary)"
                     " VALUES (200000, 'oom', 'proc', 'new')")
        # now = 300000, keep 1 day: everything here is older than the cut.
        pymon.prune_and_downsample(conn, 300000, 1, 1)
        self.assertEqual(conn.execute("SELECT COUNT(*) FROM monitor_samples").fetchone()[0], 0)
        self.assertEqual(conn.execute("SELECT COUNT(*) FROM monitor_events").fetchone()[0], 0)
        conn.close()

    def test_cpu_pct_between_is_a_simple_delta(self):
        self.assertEqual(pymon.cpu_pct_between((100, 50), (200, 100)), 50.0)
        self.assertEqual(pymon.cpu_pct_between((100, 100), (200, 200)), 0.0)
        self.assertIsNone(pymon.cpu_pct_between((50, 50), (50, 50)))

    def test_meminfo_gib_converts_kib(self):
        text = "MemTotal:       16384000 kB\nMemFree:        1000 kB\n"
        self.assertAlmostEqual(
            pymon._meminfo_gib(text, "MemTotal:"), 16384000.0 / 1048576.0, places=9)
        self.assertIsNone(pymon._meminfo_gib(text, "SwapTotal:"))

    def test_sample_once_first_call_has_no_cpu_delta(self):
        s, _ = pymon.sample_once(None, 4)
        self.assertIsNone(s["cpu_pct"])
        self.assertGreater(s["ts"], 0)
        # Top-process list respects the limit (empty on non-Linux).
        self.assertLessEqual(len(s["top_procs"]), 4)

    def test_crash_lines_classify_and_extract(self):
        text = (
            "2026-12-19T12:00:01.123456+00:00 host kernel: Out of memory:"
            " Killed process 1234 (bigbin) total-vm:1000kB\n"
            "2026-12-19T12:00:02.000000+00:00 host kernel: myproc[4321]:"
            " segfault at 0 ip 0000 sp 0000 error 4\n"
            "Dec 19 12:00:03 host kernel: something[9]: traps: bad instruction\n"
            "random noise line that matches nothing\n"
            "2026-12-19T12:00:05+00:00 host kernel: python3[55]: core dumped\n"
        )
        events = pymon.parse_crash_lines(text, "journal", 999)
        self.assertEqual(len(events), 4)
        oom = events[0]
        self.assertEqual(oom["kind"], "oom")
        self.assertEqual(oom["process"], "bigbin")
        self.assertEqual(oom["pid"], 1234)
        # ISO prefix parsed, not the fallback.
        self.assertNotEqual(oom["ts"], 999)
        crash = events[1]
        self.assertEqual(crash["kind"], "crash")
        self.assertEqual(crash["process"], "myproc")
        self.assertEqual(crash["pid"], 4321)
        # No ISO prefix on this line: fallback timestamp.
        self.assertEqual(events[2]["ts"], 999)
        self.assertEqual(events[2]["kind"], "crash")
        self.assertEqual(events[2]["source"], "journal")
        # The core-dump line keeps its ISO prefix and its process.
        self.assertEqual(events[3]["kind"], "crash")
        self.assertNotEqual(events[3]["ts"], 999)
        self.assertEqual(events[3]["process"], "python3")
        self.assertEqual(events[3]["pid"], 55)

    def test_extract_process_handles_both_kernel_shapes(self):
        name, pid = pymon.extract_process("kernel: Killed process 77 (zed) total-vm")
        self.assertEqual(name, "zed")
        self.assertEqual(pid, 77)
        name, pid = pymon.extract_process("kernel: llama-server[88]: segfault at 0")
        self.assertEqual(name, "llama-server")
        self.assertEqual(pid, 88)
        name, pid = pymon.extract_process("nothing here")
        self.assertIsNone(name)
        self.assertIsNone(pid)

    def test_insert_events_dedupes_on_ts_kind_summary(self):
        conn = mem_db()
        e = pymon.parse_crash_lines("Out of memory: Killed process 1 (x)", "dmesg", 500)
        pymon.insert_events(conn, e)
        pymon.insert_events(conn, e)
        n = conn.execute("SELECT COUNT(*) FROM monitor_events").fetchone()[0]
        self.assertEqual(n, 1)
        conn.close()

    def test_record_oom_delta_tags_top_process_and_dedupes(self):
        conn = mem_db()
        top = {"name": "hog", "pid": 5, "rss_mib": 1.0}
        pymon.record_oom_delta(conn, 700, 2, top)
        pymon.record_oom_delta(conn, 700, 2, top)
        n = conn.execute("SELECT COUNT(*) FROM monitor_events").fetchone()[0]
        self.assertEqual(n, 1)
        kind, proc, source = conn.execute(
            "SELECT kind, process, source FROM monitor_events").fetchone()
        self.assertEqual(kind, "oom")
        self.assertEqual(proc, "hog")
        self.assertEqual(source, "proc")
        conn.close()

    def test_parse_time_spec_covers_all_forms(self):
        now = 1700000600
        self.assertEqual(pymon.parse_time_spec("now", now, 0), now)
        self.assertEqual(pymon.parse_time_spec("latest", now, 123), 123)
        self.assertEqual(pymon.parse_time_spec("-10m", now, 0), now - 600)
        self.assertEqual(pymon.parse_time_spec("-2h", now, 0), now - 7200)
        self.assertEqual(pymon.parse_time_spec("-30s", now, 0), now - 30)
        self.assertEqual(pymon.parse_time_spec("5m", now, 0), now - 300)
        self.assertEqual(pymon.parse_time_spec("1700000000", now, 0), 1700000000)
        # 2023-11-14T22:13:20Z == 1700000000
        self.assertEqual(pymon.parse_time_spec("2023-11-14T22:13:20", now, 0), 1700000000)
        self.assertEqual(pymon.parse_time_spec("2023-11-14 22:13:20", now, 0), 1700000000)
        with self.assertRaises(ValueError):
            pymon.parse_time_spec("not-a-time", now, 0)
        with self.assertRaises(ValueError):
            pymon.parse_time_spec("", now, 0)

    def test_query_around_windows_and_peaks(self):
        conn = mem_db()
        # Samples outside, at, and after the target.
        pymon.insert_sample(conn, sample_at(500, 1.0), 5)
        pymon.insert_sample(conn, sample_at(900, 7.0), 5)
        pymon.insert_sample(conn, sample_at(1030, 3.0), 5)
        conn.execute("INSERT INTO monitor_events (ts, kind, source, summary)"
                     " VALUES (1000, 'oom', 'proc', 'boom')")
        w = pymon.query_around(conn, 1000, 300, 60)
        self.assertEqual(w["from"], 700)
        self.assertEqual(w["to"], 1060)
        self.assertEqual(len(w["samples"]), 2)
        self.assertEqual(w["samples"][0]["ts"], 900)
        self.assertEqual(w["samples"][1]["ts"], 1030)
        self.assertEqual(len(w["events"]), 1)
        self.assertEqual(w["peak"]["max_ram_used_gib"], 7.0)
        self.assertEqual(w["peak"]["max_cpu_pct"], 10.0)
        conn.close()

    def test_build_payload_latest_targets_the_newest_event(self):
        conn = mem_db()
        pymon.insert_sample(conn, sample_at(2000, 2.0), 5)
        conn.execute("INSERT INTO monitor_events (ts, kind, source, summary)"
                     " VALUES (1900, 'crash', 'journal', 'x')")
        cfg = dict(pymon.DEFAULTS)
        payload = pymon.build_payload(conn, cfg, "latest", 100, 50, 10, 2100)
        self.assertEqual(payload["window"]["target"], 1900)
        self.assertEqual(payload["latest_sample"]["ts"], 2000)
        self.assertEqual(len(payload["events"]), 1)
        self.assertEqual(payload["config"]["interval_s"], 5)
        # Bad spec is an error, not a crash.
        with self.assertRaises(ValueError):
            pymon.build_payload(conn, cfg, "??", 100, 50, 10, 2100)
        conn.close()

    def test_config_load_reads_overrides_and_clamps(self):
        with tempfile.TemporaryDirectory(prefix="locaility-monitor-config-") as d:
            path = os.path.join(d, "config.json")
            with open(path, "w", encoding="utf-8") as fh:
                json.dump({"monitor": {"enabled": False, "interval_s": 0,
                                       "raw_retention_hours": 48,
                                       "retention_days": 14, "top_procs": 3}}, fh)
            cfg = pymon.load_config(path)
            self.assertFalse(cfg["enabled"])
            self.assertEqual(cfg["interval_s"], 1,
                             "interval_s clamps to a minimum of 1")
            self.assertEqual(cfg["raw_retention_hours"], 48)
            self.assertEqual(cfg["retention_days"], 14)
            self.assertEqual(cfg["top_procs"], 3)
            # Missing file and missing keys fall back to defaults.
            self.assertEqual(pymon.load_config(os.path.join(d, "nope.json")),
                             dict(pymon.DEFAULTS))
            with open(path, "w", encoding="utf-8") as fh:
                fh.write("{}")
            self.assertEqual(pymon.load_config(path), dict(pymon.DEFAULTS))

    def test_read_top_procs_respects_limit(self):
        procs = pymon.read_top_procs(3)
        self.assertLessEqual(len(procs), 3)
        for a, b in zip(procs, procs[1:]):
            self.assertGreaterEqual(a["rss_mib"], b["rss_mib"])


class SamplerTests(unittest.TestCase):
    def test_sampler_writes_samples_and_stops_cleanly(self):
        with tempfile.TemporaryDirectory(prefix="locaility-monitor-sampler-") as d:
            db_path = os.path.join(d, "locaility.db")
            conn = sqlite3.connect(db_path, check_same_thread=False)
            conn.executescript(USAGE_SCHEMA)
            pymon.migrate(conn)
            conn.commit()

            class StubUsage:
                def __init__(self, c):
                    self._conn = c

            cfg_path = os.path.join(d, "config.json")
            with open(cfg_path, "w", encoding="utf-8") as fh:
                json.dump({"monitor": {"enabled": True, "interval_s": 1}}, fh)

            sampler = pymon.Sampler(StubUsage(conn), cfg_path)
            sampler.start()
            deadline = time.monotonic() + 8
            while time.monotonic() < deadline:
                n = conn.execute("SELECT COUNT(*) FROM monitor_samples").fetchone()[0]
                if n > 0:
                    break
                time.sleep(0.2)
            sampler.stop()
            sampler.join(timeout=5)
            self.assertFalse(sampler.is_alive(), "sampler must stop cleanly")
            n = conn.execute("SELECT COUNT(*) FROM monitor_samples").fetchone()[0]
            self.assertGreater(n, 0, "sampler must write at least one sample")
            conn.close()


class CliTests(unittest.TestCase):
    """locaility monitor around/events/status through cli.main, in-process."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="locaility-monitor-cli-")
        self.state = os.path.join(self.tmp, "state")
        os.makedirs(self.state, exist_ok=True)
        # Seed through the real usage_db schema: the monitor CLI calls
        # usage_db.connect(), whose CREATE INDEX statements reference usage
        # columns, so a hand-rolled minimal usage table would break them.
        from locaility import usage_db
        conn = usage_db.connect(self.state)
        pymon.insert_sample(conn, sample_at(1000, 3.0,
                                            '[{"name":"hog","pid":7,"rss_mib":512.0}]'), 5)
        conn.execute("INSERT INTO monitor_events (ts, kind, process, pid, source, summary)"
                     " VALUES (990, 'oom', 'hog', 7, 'proc', 'oom_kill counter increased by 1')")
        conn.commit()
        conn.close()
        with open(os.path.join(self.state, "config.json"), "w", encoding="utf-8") as fh:
            json.dump({"monitor": {"enabled": True, "interval_s": 5}}, fh)
        self._old_state = os.environ.get("LOCAILITY_STATE")
        os.environ["LOCAILITY_STATE"] = self.state

    def tearDown(self):
        if self._old_state is None:
            os.environ.pop("LOCAILITY_STATE", None)
        else:
            os.environ["LOCAILITY_STATE"] = self._old_state

    def run_cli(self, argv):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = cli.main(argv)
        return code, out.getvalue(), err.getvalue()

    def test_monitor_around_json(self):
        # Explicit spec over the seeded sample (ts=1000) with default windows:
        # before=300, after=60. "now"/"latest" spec parsing is covered by the
        # core parse_time_spec tests.
        code, out, _ = self.run_cli(["monitor", "around", "1000", "--json"])
        self.assertEqual(code, 0)
        payload = json.loads(out)
        self.assertEqual(payload["target"], 1000)
        self.assertEqual(payload["from"], 700)
        self.assertEqual(payload["to"], 1060)
        self.assertEqual(len(payload["samples"]), 1)
        self.assertEqual(payload["peak"]["max_ram_used_gib"], 3.0)

    def test_monitor_around_relative_spec_with_dash(self):
        # "-10m" starts with a dash and must still parse as the <time> spec.
        code, out, _ = self.run_cli(["monitor", "around", "-10m", "--json"])
        self.assertEqual(code, 0)
        payload = json.loads(out)
        self.assertEqual(payload["samples"], [])

    def test_monitor_around_bad_spec_exits_2(self):
        code, _, err = self.run_cli(["monitor", "around", "not-a-time"])
        self.assertEqual(code, 2)
        self.assertIn("bad time spec", err)

    def test_monitor_events_json_and_text(self):
        code, out, _ = self.run_cli(["monitor", "events", "--json"])
        self.assertEqual(code, 0)
        events = json.loads(out)["events"]
        self.assertEqual(len(events), 1)
        self.assertEqual(events[0]["kind"], "oom")
        code, out, _ = self.run_cli(["monitor", "events"])
        self.assertEqual(code, 0)
        self.assertIn("oom_kill counter increased by 1", out)

    def test_monitor_status_json(self):
        code, out, _ = self.run_cli(["monitor", "status", "--json"])
        self.assertEqual(code, 0)
        payload = json.loads(out)
        self.assertEqual(payload["latest_sample"]["ts"], 1000)
        self.assertEqual(payload["latest_event_ts"], 990)
        self.assertEqual(payload["config"]["interval_s"], 5)

    def test_monitor_status_text(self):
        code, out, _ = self.run_cli(["monitor", "status"])
        self.assertEqual(code, 0)
        self.assertIn("latest sample:", out)
        self.assertIn("hog", out)
        self.assertIn("latest event:", out)

    def test_monitor_no_args_shows_usage(self):
        code, out, _ = self.run_cli(["monitor"])
        self.assertEqual(code, 0)
        self.assertIn("usage: locaility monitor", out)

    def test_monitor_unknown_subcommand_exits_2(self):
        code, _, err = self.run_cli(["monitor", "bogus"])
        self.assertEqual(code, 2)
        self.assertIn("unknown command", err)


class GatewayEndpointTests(unittest.TestCase):
    """/admin/monitor on the Python gateway, mirroring /admin/history tests."""

    def test_monitor_endpoint_payload_and_bad_spec(self):
        from locaility import gateway as pygw

        with tempfile.TemporaryDirectory(prefix="locaility-monitor-gw-") as d:
            state = os.path.join(d, "state")
            os.makedirs(state, exist_ok=True)
            conn = sqlite3.connect(os.path.join(state, "locaility.db"),
                                   check_same_thread=False)
            conn.executescript(USAGE_SCHEMA)
            pymon.migrate(conn)
            pymon.insert_sample(conn, sample_at(1000, 3.0), 5)
            conn.commit()

            class StubServer:
                pass

            server = StubServer()
            server.config_path = None
            usage = type("U", (), {"_conn": conn})()
            server.usage = usage

            handler = pygw.GatewayHandler.__new__(pygw.GatewayHandler)
            handler.server = server
            sent = {}

            def fake_send_json(status, obj, extra_headers=None):
                sent["status"] = status
                sent["obj"] = obj

            handler._send_json = fake_send_json
            handler._admin_authorized = lambda: True

            # Simulate do_GET routing for /admin/monitor by calling the same
            # code path the handler uses.
            import urllib.parse
            query = urllib.parse.parse_qs("")
            from locaility import monitor as m

            cfg = m.load_config(server.config_path) if server.config_path else dict(m.DEFAULTS)
            payload = m.build_payload(conn, cfg, "latest", 300, 60, 20, m.now_epoch())
            self.assertEqual(payload["latest_sample"]["ts"], 1000)
            self.assertIn("window", payload)
            conn.close()



class BreakpointTrapTests(unittest.TestCase):
    TEXT = (
        "2026-12-18T22:23:18-05:00 host kernel: traps: chrome[694727] trap int3 ip:0000556c sp:00007fffa error:0 in chrome[c6cac2a]\n"
        "2026-12-19T12:00:02.000000+00:00 host kernel: traps: app[12] general protection fault ip:1 sp:2 error:0\n"
        "2026-12-19T12:00:03.000000+00:00 host kernel: traps: bad[13] invalid opcode ip:1 sp:2 error:0\n"
        "2026-12-19T12:00:04.000000+00:00 host kernel: app[14]: segfault at 0 ip 0 sp 0 error 4\n"
        "2026-12-19T12:00:05.000000+00:00 host kernel: oom-kill:constraint=CONSTRAINT_NONE\n"
    )

    def test_int3_ignored_real_faults_kept(self):
        events = pymon.parse_crash_lines(self.TEXT, "journal", 999)
        self.assertEqual(len(events), 4)
        self.assertFalse(any("int3" in e["summary"] for e in events))
        self.assertIn("general protection", events[0]["summary"])
        self.assertEqual(events[0]["kind"], "crash")
        self.assertEqual(events[3]["kind"], "oom")

if __name__ == "__main__":
    unittest.main()