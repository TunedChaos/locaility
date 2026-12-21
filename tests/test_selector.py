# tests/test_selector.py
# SPDX-License-Identifier: AGPL-3.0-or-later
import os
import shutil
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "src"))

from locaility import selector  # noqa: E402


class SelectorTests(unittest.TestCase):
    def setUp(self):
        # select_model consults the app guard (issue #22), so pin the process
        # scan (no apps) and the state dir (builtin profiles, app_aware=true)
        # to keep the picks deterministic regardless of what runs on the host.
        self._saved = {k: os.environ.get(k) for k in
                       ("LOCAILITY_TEST_PROCESSES", "LOCAILITY_STATE",
                        "LOCAILITY_SKIP_RESERVE_CHECK")}
        self._state = tempfile.mkdtemp(prefix="locaility-selector-test-")
        os.environ["LOCAILITY_STATE"] = self._state
        os.environ["LOCAILITY_TEST_PROCESSES"] = "[]"
        os.environ.pop("LOCAILITY_SKIP_RESERVE_CHECK", None)

    def tearDown(self):
        for k, v in self._saved.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v
        shutil.rmtree(self._state, ignore_errors=True)

    def _cfg(self):
        return {
            "slots": [{"name": "slot1", "memory_gib": 20.4}],
            "models": {
                "small-7b": {
                    "source": "Qwen/Qwen2.5-7B-Instruct-GGUF:Q4_K_M",
                    "memory_gib": 5.5,
                    "tags": ["triage", "summarize"],
                },
                "qwen4": {
                    "source": "unsloth/Qwen4-35B-A3B-GGUF:UD-IQ4_XS",
                    "memory_gib": 18.5,
                    "tags": ["code", "reasoning", "triage"],
                },
            },
        }

    def test_tier_inference_variants(self):
        self.assertEqual(
            selector.infer_tier("qwen4", {"source": "unsloth/Qwen4-35B-A3B-GGUF:IQ4_XS", "memory_gib": 18.5}),
            "large",
        )
        self.assertEqual(
            selector.infer_tier("fast", {"source": "org/Gemma-3-12B-GGUF:Q4_K_M", "memory_gib": 8.0}),
            "small",
        )
        self.assertEqual(
            selector.infer_tier("custom", {"tier": "small", "params_b": 30}),
            "small",
        )
        self.assertEqual(
            selector.infer_tier("nomatch", {"memory_gib": 13.0}),
            "medium",
        )

    def test_single_slot_warm_reuse_vs_allow_swap(self):
        cfg = self._cfg()
        slots = [{"name": "slot1", "memory_gib": 20.4, "model": "qwen4", "state": "ready"}]
        reuse = selector.select_model(cfg, slots, task="triage", require_downloaded=False)
        self.assertEqual(reuse["model"], "qwen4")
        self.assertFalse(reuse["would_swap"])

        swap = selector.select_model(cfg, slots, task="triage", allow_swap=True, require_downloaded=False)
        self.assertEqual(swap["model"], "small-7b")
        self.assertTrue(swap["would_swap"])

    def test_cold_empty_slot_picks_small_model(self):
        cfg = self._cfg()
        slots = [{"name": "slot1", "memory_gib": 20.4, "model": None, "state": "empty"}]
        pick = selector.select_model(cfg, slots, task="log", require_downloaded=False)
        self.assertEqual(pick["model"], "small-7b")
        self.assertEqual(pick["tier"], "small")
        self.assertFalse(pick["would_swap"])

    def test_multi_slot_prefers_warm_small_for_triage_and_warm_large_for_code(self):
        cfg = self._cfg()
        slots = [
            {"name": "slot1", "memory_gib": 20.4, "model": "qwen4", "state": "ready"},
            {"name": "slot2", "memory_gib": 8.0, "model": "small-7b", "state": "ready"},
        ]
        triage = selector.select_model(cfg, slots, task="triage", require_downloaded=False)
        self.assertEqual(triage["model"], "small-7b")
        self.assertEqual(triage["loaded_slot"], "slot2")
        self.assertFalse(triage["would_swap"])

        code = selector.select_model(cfg, slots, task="code", require_downloaded=False)
        self.assertEqual(code["model"], "qwen4")
        self.assertEqual(code["loaded_slot"], "slot1")

    def test_small_task_prefers_empty_cpu_slot_over_warm_gpu_slot(self):
        # Hybrid layout (issue #27): a warm large GPU model plus an empty
        # dedicated CPU slot. A triage task must route to the CPU slot and
        # leave the warm GPU model alone.
        cfg = self._cfg()
        slots = [
            {"name": "slot1", "memory_gib": 20.4, "model": "qwen4",
             "state": "ready", "device": "gpu"},
            {"name": "slot2", "memory_gib": 8.0, "model": None,
             "state": "empty", "device": "cpu"},
        ]
        pick = selector.select_model(cfg, slots, task="triage", require_downloaded=False)
        # The CPU slot fits small-7b (5.5 GiB), so triage goes there instead
        # of swapping out the warm GPU model.
        self.assertEqual(pick["model"], "small-7b")
        self.assertEqual(pick["tier"], "small")
        self.assertFalse(pick["would_swap"])
        self.assertIn("CPU slot", pick["reason"])

    def test_large_task_ignores_cpu_slot_and_uses_gpu_slot(self):
        # A code task is a Large tier: the small CPU slot must not take it.
        cfg = self._cfg()
        slots = [
            {"name": "slot1", "memory_gib": 20.4, "model": None,
             "state": "empty", "device": "gpu"},
            {"name": "slot2", "memory_gib": 8.0, "model": None,
             "state": "empty", "device": "cpu"},
        ]
        pick = selector.select_model(cfg, slots, task="code", require_downloaded=False)
        self.assertEqual(pick["model"], "qwen4")
        self.assertEqual(pick["tier"], "large")

    def test_parse_auto_target(self):
        self.assertIsNone(selector.parse_auto_target("qwen4"))
        self.assertEqual(selector.parse_auto_target("auto"), (None, None))
        self.assertEqual(selector.parse_auto_target("auto:triage"), ("triage", None))
        self.assertEqual(selector.parse_auto_target("auto:small"), (None, "small"))


if __name__ == "__main__":
    unittest.main()
