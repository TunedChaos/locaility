# tests/test_planner.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Unit tests for locaility.planner.

No GPU is required: hardware info dicts are built directly here, so the
planner is exercised against fixed fake machines.
"""

import os
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

SRC_DIR = str(Path(__file__).resolve().parents[1] / "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from locaility import planner  # noqa: E402

GIB = 1024 * 1024 * 1024
DISK_FREE_BYTES = 500 * GIB

# Pin LOCAILITY_STATE to an empty temp dir so reserve presets (used by the
# hybrid layout's spare-RAM check and the memory budget) are deterministic
# regardless of the host's real config. Mirrors the Rust state_guard.
_STATE_TMP = None
_PREV_STATE = None


def setUpModule():
    global _STATE_TMP, _PREV_STATE
    _PREV_STATE = os.environ.get("LOCAILITY_STATE")
    _STATE_TMP = tempfile.mkdtemp(prefix="locaility-planner-test")
    os.environ["LOCAILITY_STATE"] = _STATE_TMP


def tearDownModule():
    global _STATE_TMP, _PREV_STATE
    if _STATE_TMP:
        shutil.rmtree(_STATE_TMP, ignore_errors=True)
        _STATE_TMP = None
    if _PREV_STATE is None:
        os.environ.pop("LOCAILITY_STATE", None)
    else:
        os.environ["LOCAILITY_STATE"] = _PREV_STATE
    _PREV_STATE = None


def make_gpu(index, total_mib, name="Test GPU"):
    return {
        "vendor": "nvidia",
        "index": index,
        "name": name,
        "vram_total_mib": total_mib,
        "vram_free_mib": total_mib,
    }


def make_info(gpus, ram_gib, os_name="linux", arch="x86_64"):
    return {
        "os": os_name,
        "arch": arch,
        "cpu": "Test CPU",
        "cpu_count": 16,
        "ram_total_bytes": int(ram_gib * GIB),
        "ram_available_bytes": int(ram_gib * GIB),
        "gpus": gpus,
        "gpu_count": len(gpus),
        "disk_free_bytes": DISK_FREE_BYTES,
    }


def single_gpu_info():
    return make_info([make_gpu(0, 24576, "NVIDIA RTX 4090")], 64)


def multi_gpu_info():
    gpus = [make_gpu(i, 81920, "NVIDIA A100 80GB") for i in range(8)]
    return make_info(gpus, 1024)


def apple_info():
    apple = {
        "vendor": "apple",
        "index": 0,
        "name": "Apple M2 Max",
        "vram_total_mib": 49152,
        "vram_free_mib": 49152,
        "unified": True,
    }
    return make_info([apple], 64, os_name="darwin", arch="arm64")


def cpu_info():
    return make_info([], 32)


def find_example(option, quant):
    for example in option["examples"]:
        if example["quant"] == quant:
            return example
    return None


def check_common_invariants(case, options):
    """Invariants that must hold for every planned layout list."""
    case.assertTrue(options, "expected at least one option")
    recommended = [o for o in options if o.get("recommended")]
    case.assertEqual(len(recommended), 1, "expected exactly one recommended")
    case.assertEqual(recommended[0]["id"], "1")

    largest_by_slots = []
    for option in options:
        case.assertTrue(option["examples"])
        for example in option["examples"]:
            case.assertLessEqual(
                example["est_memory_gib"],
                option["slot_memory_gib"],
                "example {} exceeds slot memory".format(example["quant"]),
            )
            case.assertGreater(example["example_size_b"], 0)
        largest = max(
            example["example_size_b"] for example in option["examples"]
        )
        # Hybrid layouts opt in after the main ladder with a fixed slot
        # count, so they do not participate in the slot-order check.
        if option.get("cpu_slot_memory_gib") is None:
            largest_by_slots.append((option["slots"], largest))

    # Max example size must be non-increasing as slots grow.
    for (slots_a, size_a), (slots_b, size_b) in zip(
        largest_by_slots, largest_by_slots[1:]
    ):
        case.assertGreater(slots_b, slots_a)
        case.assertLessEqual(size_b, size_a)


class PlanLayoutsSingleGpuTests(unittest.TestCase):
    def setUp(self):
        self.options = planner.plan_layouts(single_gpu_info())
        self.profile = planner.hardware.choose_profile(single_gpu_info())[0]

    def test_profile_is_llamacpp_single(self):
        self.assertEqual(self.profile, "llamacpp-single")

    def test_option_ids(self):
        # 1..4 slot layouts plus the opt-in hybrid layout (issue #27).
        self.assertEqual(
            [o["id"] for o in self.options], ["1", "2", "3", "4", "1-hybrid"]
        )
        # Non-hybrid layouts keep single-device slots.
        self.assertTrue(
            all("cpu_slot_memory_gib" not in o for o in self.options[:4])
        )

    def test_one_slot_q4_k_m_example_size_between_24_and_35(self):
        option = self.options[0]
        example = find_example(option, "Q4_K_M")
        self.assertIsNotNone(example)
        self.assertGreaterEqual(example["example_size_b"], 24)
        self.assertLessEqual(example["example_size_b"], 35)

    def test_common_invariants(self):
        check_common_invariants(self, self.options)


class PlanLayoutsMultiGpuTests(unittest.TestCase):
    def setUp(self):
        self.options = planner.plan_layouts(multi_gpu_info())

    def test_profile_is_multi_gpu(self):
        for option in self.options:
            self.assertEqual(option["profile"], "multi-gpu")
            self.assertEqual(option["runtime"], "vllm")

    def test_option_ids_and_tensor_parallel(self):
        self.assertEqual(
            [o["id"] for o in self.options], ["1", "2", "4", "8"]
        )
        self.assertEqual(
            [o["tensor_parallel_size"] for o in self.options], [8, 4, 2, 1]
        )

    def test_one_slot_bf16_example_at_least_120b(self):
        option = self.options[0]
        example = find_example(option, "BF16")
        self.assertIsNotNone(example)
        self.assertGreaterEqual(example["example_size_b"], 120)

    def test_common_invariants(self):
        check_common_invariants(self, self.options)


class PlanLayoutsAppleTests(unittest.TestCase):
    def setUp(self):
        self.options = planner.plan_layouts(apple_info())

    def test_profile_is_mlx_apple_and_runtime_mlx(self):
        self.assertTrue(self.options)
        for option in self.options:
            self.assertEqual(option["profile"], "mlx-apple")
            self.assertEqual(option["runtime"], "mlx")

    def test_common_invariants(self):
        check_common_invariants(self, self.options)


class PlanLayoutsCpuTests(unittest.TestCase):
    def setUp(self):
        self.options = planner.plan_layouts(cpu_info())

    def test_profile_is_cpu_with_cpu_note(self):
        self.assertTrue(self.options)
        noted = [
            option for option in self.options
            if any("CPU inference is slow" in note for note in option["notes"])
        ]
        self.assertEqual(len(noted), len(self.options))
        for option in self.options:
            self.assertEqual(option["profile"], "cpu")
            self.assertEqual(option["runtime"], "llamacpp")

    def test_no_hybrid_option_for_cpu_profile(self):
        # CPU-only machines already run on the CPU; the hybrid GPU+CPU
        # layout never applies (issue #27).
        self.assertTrue(
            all("cpu_slot_memory_gib" not in o for o in self.options)
        )

    def test_common_invariants(self):
        check_common_invariants(self, self.options)


class HybridLayoutTests(unittest.TestCase):
    """Issue #27: the opt-in 1 GPU + 1 CPU hybrid layout for llamacpp GPU
    profiles, mirroring the Rust tests in gateway/src/planner.rs."""

    def setUp(self):
        self.options = planner.plan_layouts(
            single_gpu_info(), "llamacpp-single", planner.DEFAULT_CONTEXT
        )

    def test_hybrid_option_shape(self):
        hybrid = planner.choose_layout(self.options, "1-hybrid")
        self.assertFalse(hybrid["recommended"])
        self.assertEqual(hybrid["slots"], 2)
        self.assertEqual(hybrid["id"], "1-hybrid")
        self.assertIn("dedicated CPU slot", hybrid["summary"])
        self.assertTrue(
            any("never evicts the GPU model" in n for n in hybrid["notes"])
        )

    def test_hybrid_slots_mark_cpu_slot(self):
        hybrid = planner.choose_layout(self.options, "1-hybrid")
        slots = planner.build_slots(hybrid)
        self.assertEqual(len(slots), 2)
        # Slot 1 stays the general GPU slot; slot 2 is the small CPU slot.
        self.assertEqual(slots[0]["role"], "general")
        self.assertNotIn("device", slots[0])
        self.assertFalse(slots[0].get("keep_warm"))
        self.assertEqual(slots[1]["role"], "small")
        self.assertEqual(slots[1]["device"], "cpu")
        self.assertTrue(slots[1]["keep_warm"])
        # Spare RAM is 64 - max(15% * 64, 2) = 54.4 GiB; the CPU slot keeps
        # 1 GiB of OS headroom on top of the reserve.
        self.assertAlmostEqual(slots[1]["memory_gib"], 53.4, delta=0.05)
        self.assertEqual(slots[1]["tensor_parallel_size"], 1)

    def test_hybrid_ignores_provided_roles(self):
        # The hybrid pairing is fixed: general GPU + small CPU.
        hybrid = planner.choose_layout(self.options, "1-hybrid")
        slots = planner.build_slots(hybrid, ["chat", "batch"])
        self.assertEqual(
            [slot["role"] for slot in slots], ["general", "small"]
        )

    def test_hybrid_requires_spare_ram(self):
        # 4 GiB RAM: spare is max(0, 4 - 2) = 2 GiB, below the 3 GiB floor.
        info = make_info([make_gpu(0, 24576)], 4)
        options = planner.plan_layouts(
            info, "llamacpp-single", planner.DEFAULT_CONTEXT
        )
        self.assertTrue(options)
        self.assertTrue(
            all("cpu_slot_memory_gib" not in o for o in options)
        )

    def test_hybrid_never_offered_for_cpu_profile(self):
        options = planner.plan_layouts(
            single_gpu_info(), "cpu", planner.DEFAULT_CONTEXT
        )
        self.assertTrue(options)
        self.assertTrue(
            all("cpu_slot_memory_gib" not in o for o in options)
        )

    def test_common_invariants_include_hybrid(self):
        check_common_invariants(self, self.options)

    def test_format_options_ascii_with_hybrid(self):
        text = planner.format_options(self.options)
        self.assertTrue(text.isascii())
        self.assertIn("1-hybrid", text)
        self.assertEqual(text.count("(recommended)"), 1)


class MemoryMathTests(unittest.TestCase):
    def test_weight_gib_8b_bf16_is_about_14_9(self):
        self.assertAlmostEqual(planner.weight_gib(8, 16.0), 14.9, delta=0.05)

    def test_max_params_b_inverse_of_model_memory_gib(self):
        for budget in (5.0, 20.4, 100.0, 640.0):
            for bpw in (4.85, 8.5, 16.0):
                params = planner.max_params_b(budget, bpw)
                self.assertGreaterEqual(params, 0.0)
                self.assertAlmostEqual(
                    planner.model_memory_gib(params, bpw), budget, places=6
                )

    def test_max_params_b_never_negative(self):
        self.assertEqual(planner.max_params_b(0.0, 8.5), 0.0)

    def test_nice_size(self):
        self.assertEqual(planner.nice_size(0.4), 0)
        self.assertEqual(planner.nice_size(0.5), 0.5)
        self.assertEqual(planner.nice_size(9.0), 8)
        self.assertEqual(planner.nice_size(14.0), 14)
        self.assertEqual(planner.nice_size(700.0), 671)


class ChooseLayoutTests(unittest.TestCase):
    def setUp(self):
        self.options = planner.plan_layouts(single_gpu_info())

    def test_choose_by_id(self):
        option = planner.choose_layout(self.options, "2")
        self.assertEqual(option["id"], "2")
        self.assertEqual(option["slots"], 2)

    def test_choose_by_name_case_insensitive(self):
        option = planner.choose_layout(self.options, "2 MEDIUM MODELS")
        self.assertEqual(option["id"], "2")

    def test_invalid_answer_raises_with_valid_ids(self):
        with self.assertRaises(ValueError) as ctx:
            planner.choose_layout(self.options, "99")
        message = str(ctx.exception)
        for option_id in ("1", "2", "3", "4"):
            self.assertIn(option_id, message)


class BuildSlotsTests(unittest.TestCase):
    def setUp(self):
        self.options = planner.plan_layouts(single_gpu_info())

    def test_default_roles_and_names(self):
        slots = planner.build_slots(self.options[2])  # 3 slots
        self.assertEqual(len(slots), 3)
        self.assertEqual(
            [slot["role"] for slot in slots], ["general", "code", "small"]
        )
        self.assertEqual(
            [slot["name"] for slot in slots], ["slot1", "slot2", "slot3"]
        )
        for slot in slots:
            self.assertEqual(
                slot["memory_gib"], self.options[2]["slot_memory_gib"]
            )
            self.assertEqual(
                slot["max_concurrency"], self.options[2]["max_concurrency"]
            )
            self.assertEqual(
                slot["tensor_parallel_size"],
                self.options[2]["tensor_parallel_size"],
            )

    def test_default_roles_extra_slots(self):
        self.assertEqual(
            planner.default_roles(1), ["general"]
        )
        self.assertEqual(
            planner.default_roles(2), ["general", "code"]
        )
        self.assertEqual(
            planner.default_roles(6),
            ["general", "code", "small", "embeddings", "extra5", "extra6"],
        )

    def test_custom_roles_of_right_length(self):
        slots = planner.build_slots(
            self.options[1], ["chat", "batch"]
        )
        self.assertEqual([slot["role"] for slot in slots], ["chat", "batch"])

    def test_wrong_roles_length_raises(self):
        with self.assertRaises(ValueError):
            planner.build_slots(self.options[0], ["a", "b"])
        with self.assertRaises(ValueError):
            planner.build_slots(self.options[3], ["a", "b", "c"])


class FormatOptionsTests(unittest.TestCase):
    def test_plain_ascii_with_recommended_marker(self):
        options = planner.plan_layouts(single_gpu_info())
        text = planner.format_options(options)
        self.assertTrue(text.isascii())
        self.assertIn("(recommended)", text)
        self.assertEqual(text.count("(recommended)"), 1)
        self.assertIn("Q4_K_M", text)


if __name__ == "__main__":
    unittest.main()