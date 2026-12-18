"""Estimate-based quant choice, role-aware ranking, and finder slot budgets. Pure functions."""
import os
import sys
import unittest
from datetime import datetime, timezone

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))

from locaility.finder import hf, state  # noqa: E402

GIB = 1024 ** 3


def machine(slots, ram=32.0):
    return {"slots": slots, "ram_free_gib": ram, "kv_factor": 0.5}


class QuantByEstimateTest(unittest.TestCase):
    def test_prefers_q4_k_m_when_it_fits(self):
        groups = {"Q8_0": 15 * GIB, "Q4_K_M": 8.5 * GIB, "Q6_K": 11.5 * GIB}
        label, size, too_big, est, fit = hf.pick_quant_by_estimate(
            groups, {"total_b": 14.0, "active_b": None}, machine([{"name": "s", "role": "general", "memory_gib": 20}]))
        self.assertEqual(label, "Q4_K_M")
        self.assertFalse(too_big)
        self.assertEqual(est["method"], "params")
        self.assertEqual(fit["fits"], "slot")

    def test_estimate_counts_kv_cache_not_just_file_size(self):
        # File (13.9 GiB) is below the 15 GiB slot, but weights + KV + overhead are not.
        groups = {"Q8_0": int(13.9 * GIB)}
        label, _size, too_big, est, _fit = hf.pick_quant_by_estimate(
            groups, {"total_b": 14.0, "active_b": None}, machine([{"name": "s", "role": "general", "memory_gib": 15}]))
        self.assertTrue(too_big)
        self.assertGreater(est["total_gib"], 15)

    def test_moe_fits_with_expert_offload(self):
        groups = {"Q4_K_M": 18 * GIB}
        label, _size, too_big, est, fit = hf.pick_quant_by_estimate(
            groups, {"total_b": 30.0, "active_b": 3.0}, machine([{"name": "s", "role": "general", "memory_gib": 12}], ram=48))
        self.assertFalse(too_big)
        self.assertEqual(fit["fits"], "offload")
        self.assertLess(est["offload_vram_gib"], est["total_gib"])

    def test_unknown_params_fall_back_to_file_size(self):
        label, _s, _t, est, _f = hf.pick_quant_by_estimate(
            {"Q4_K_M": 5 * GIB}, {"total_b": None, "active_b": None}, machine([{"name": "s", "memory_gib": 20}]))
        self.assertEqual(est["method"], "file-size")


class RankingTest(unittest.TestCase):
    now = datetime(2026, 12, 14, tzinfo=timezone.utc)

    def row(self, fits, role, cap="code", **kw):
        r = {"fit": {"fits": fits, "role": role}, "capability": cap, "cap_score": 1.0, "size_known": True,
             "last_modified": "2026-11-01", "downloads": 1000, "likes": 10}
        r.update(kw)
        return r

    def test_role_match_beats_other_slot(self):
        self.assertEqual(hf.fit_score(self.row("slot", "code")), 1.0)
        self.assertEqual(hf.fit_score(self.row("slot", "general")), 0.8)
        self.assertEqual(hf.fit_score(self.row("slot", "general", cap="writing")), 1.0)
        self.assertEqual(hf.fit_score(self.row("offload", "code")), 0.4)
        self.assertEqual(hf.fit_score(self.row("no", None)), 0.0)

    def test_recent_fitting_beats_popular_misfit(self):
        good = self.row("slot", "code")
        popular = self.row("no", None, downloads=50_000_000, likes=100_000, last_modified="2025-01-01")
        self.assertGreater(hf.rank_score(good, self.now), hf.rank_score(popular, self.now))

    def test_capability_score(self):
        spec = {"pipeline": "text-generation", "search": "coder", "keywords": ["code"], "name": "code"}
        self.assertEqual(hf._cap_score({"id": "a/tiny-coder-7B", "pipeline_tag": "text-generation"}, spec), 1.0)
        self.assertEqual(hf._cap_score({"id": "a/chat-7B", "pipeline_tag": "text-generation"}, spec), 0.7)
        self.assertEqual(hf._cap_score({"id": "a/x", "pipeline_tag": "image-to-text"}, spec), 0.3)

    def test_recency_window(self):
        self.assertEqual(hf.recency_score("2026-10-01", self.now), 1.0)
        self.assertEqual(hf.recency_score("2020-01-01", self.now), 0.0)


class FinderSlotsTest(unittest.TestCase):
    def test_no_slots_means_budget_not_unbounded(self):
        s = state._finder_slots({}, 20.4, None)
        self.assertEqual(s[0]["memory_gib"], 20.4)

    def test_max_gb_overrides_every_slot(self):
        cfg = {"slots": [{"name": "a", "memory_gib": 10}, {"name": "b", "memory_gib": 5}]}
        self.assertEqual([x["memory_gib"] for x in state._finder_slots(cfg, 99, 7)], [7.0, 7.0])


if __name__ == "__main__":
    unittest.main()
