"""Slot placement, config normalization, and the usage database. No GPU, no servers."""
import json
import os
import shutil
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))

from locaility import paths, slots, usage_db  # noqa: E402

SLOTS = [{"name": "big", "memory_gib": 20}, {"name": "small", "memory_gib": 6}]


class PlaceTest(unittest.TestCase):
    def setUp(self):
        self.defs = slots.slot_list({"slots": SLOTS})

    def test_defaults(self):
        self.assertEqual(self.defs[0]["max_concurrency"], 1)
        self.assertEqual(slots.slot_list({})[0]["name"], "slot1")

    def test_smallest_empty_slot_that_fits(self):
        self.assertEqual(slots.place(self.defs, {"name": "a", "memory_gib": 5}, {}, {}), ("small", None))
        self.assertEqual(slots.place(self.defs, {"name": "a", "memory_gib": 9}, {}, {}), ("big", None))

    def test_evicts_least_recently_used(self):
        held = {"big": "x", "small": "y"}
        used = {"big": 100.0, "small": 50.0}
        self.assertEqual(slots.place(self.defs, {"name": "a", "memory_gib": 4}, held, used), ("small", "y"))
        self.assertEqual(slots.place(self.defs, {"name": "a", "memory_gib": 9}, held, used), ("big", "x"))

    def test_pin_and_errors(self):
        self.assertEqual(slots.place(self.defs, {"name": "a", "memory_gib": 4, "pin": "big"}, {}, {})[0], "big")
        with self.assertRaises(slots.PlacementError):
            slots.place(self.defs, {"name": "a", "memory_gib": 30}, {}, {})
        with self.assertRaises(slots.PlacementError):
            slots.place(self.defs, {"name": "a", "memory_gib": 9}, {}, {}, wanted="small")
        with self.assertRaises(slots.PlacementError):
            slots.place(self.defs, {"name": "a"}, {}, {}, wanted="nope")

    def test_normalize_models_mapping(self):
        cfg = paths.normalize_config({"models": {"m": {"source": "x/y"}}})
        self.assertEqual(cfg["models"], [{"source": "x/y", "name": "m"}])
        self.assertEqual(paths.normalize_config({})["models"], [])


class UsageDbTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="locaility-usage-")
        self.env = mock.patch.dict(os.environ, {"LOCAILITY_STATE": self.tmp})
        self.env.start()

    def tearDown(self):
        self.env.stop()
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_pragmas(self):
        conn = usage_db.connect()
        try:
            self.assertEqual(conn.execute("PRAGMA journal_mode").fetchone()[0].lower(), "wal")
            self.assertEqual(conn.execute("PRAGMA cache_size").fetchone()[0], -2000)
            self.assertEqual(conn.execute("PRAGMA mmap_size").fetchone()[0], 0)
        finally:
            conn.close()

    def test_record_and_report(self):
        usage_db.record({"kind": "local", "agent": "a", "model": "m", "outcome": "ok", "prompt_tokens": 5,
                         "completion_tokens": 2, "latency_ms": 100})
        usage_db.record({"kind": "local", "agent": "a", "model": "m", "outcome": "queue_timeout"})
        usage_db.record({"kind": "skip", "agent": "b", "reason": "trivial"})
        rep = usage_db.report(group_by="agent")
        self.assertEqual(rep["local_requests"], 1)
        self.assertEqual(rep["skipped"], 1)
        self.assertAlmostEqual(rep["local_ratio"], 0.5)
        self.assertEqual(rep["groups"][0]["key"], "a")
        self.assertEqual(len(usage_db.rows()), 3)

    def test_record_cloud_and_savings(self):
        # issue #18: cached prompt tokens split from the prompt total, the
        # shared savings calc prices cached tokens at 10% of the input rate,
        # and recorded cloud usage shows up alongside local tokens.
        usage_db.record({"kind": "local", "agent": "a", "model": "m", "outcome": "ok",
                         "prompt_tokens": 2000, "cached_prompt_tokens": 1000,
                         "completion_tokens": 1000, "latency_ms": 500})
        self.assertTrue(usage_db.record_cloud({"agent": "cloud", "task_id": "t1",
                                               "tokens_in": 3000, "tokens_out": 700,
                                               "cached_tokens": 9000}))
        rep = usage_db.report(group_by="model")
        self.assertEqual(rep["prompt_tokens"], 2000)
        self.assertEqual(rep["new_prompt_tokens"], 1000)
        self.assertEqual(rep["cached_prompt_tokens"], 1000)
        # (1000*3.0 + 1000*3.0*0.1 + 1000*15.0) / 1e6, rounded to 4 places.
        self.assertEqual(rep["est_cloud_saved_usd"], 0.0183)
        self.assertTrue(rep["is_estimate"])
        self.assertEqual(rep["cloud_requests"], 1)
        self.assertEqual(rep["cloud_tokens_in"], 3000)
        self.assertEqual(rep["cloud_tokens_out"], 700)
        # record_cloud clamps cached tokens to tokens_in.
        self.assertEqual(rep["cloud_cached_tokens"], 3000)

    def test_imports_old_jsonl_once(self):
        with open(os.path.join(self.tmp, "usage.jsonl"), "w") as f:
            f.write(json.dumps({"ts": "2026-01-01T10:00:00-05:00", "agent": "llm-ask", "local": True,
                                "model": "m", "prompt_tokens": 3, "completion_tokens": 1, "seconds": 1.5}) + "\n")
            f.write(json.dumps({"ts": "2026-01-01T11:00:00-05:00", "agent": "x", "local": False,
                                "reason": "voice"}) + "\n")
            f.write("not json\n")
        rows = usage_db.rows()
        self.assertEqual([r["kind"] for r in rows], ["local", "skip"])
        self.assertEqual(rows[0]["ts"], "2026-01-01T15:00:00+00:00")
        self.assertEqual(rows[0]["latency_ms"], 1500)
        self.assertTrue(os.path.exists(os.path.join(self.tmp, "usage.jsonl.imported")))
        self.assertEqual(len(usage_db.rows()), 2)


if __name__ == "__main__":
    unittest.main()
