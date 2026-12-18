# tests/test_hardware.py
"""Unit tests for locaility.hardware.

No GPU is required: the parsers run against fixture strings defined here
and detect() is only checked for shape, never for concrete values.
"""

import contextlib
import io
import json
import sys
import unittest
from pathlib import Path

SRC_DIR = str(Path(__file__).resolve().parents[1] / "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from locaility import hardware  # noqa: E402

MIB = 1024 * 1024
GIB = 1024 * 1024 * 1024

NVIDIA_SMI_FIXTURE = (
    "0, NVIDIA H100 80GB HBM3, 81559, 80000\n"
    "1, NVIDIA GeForce RTX 4090, 24564, 23999\n"
    "\n"
    "2, NVIDIA RTX A5000, not_a_number, 24000\n"
)

ROCM_JSON_FIXTURE = json.dumps({
    "card0": {
        "Card Series": "AMD Radeon Test GPU",
        "VRAM Total Memory (B)": "25769803776",
        "VRAM Total Used Memory (B)": "1073741824",
    },
    "card1": {
        "Card series": "AMD Radeon Graphics",
        "VRAM Total Memory (B)": "536870912",
        "VRAM Total Used Memory (B)": "0",
    },
})

SYSFS_ENTRIES = [
    ("card1", str(24 * GIB), str(2 * GIB), "Radeon Pro W6800"),
    ("card0", str(512 * MIB), "0", ""),
    ("card2", str(8 * GIB), "0", ""),
]

MEMINFO_FIXTURE = (
    "MemTotal:       32748564 kB\n"
    "MemFree:         1024000 kB\n"
    "MemAvailable:   30000000 kB\n"
    "Buffers:          512000 kB\n"
)

EXPECTED_DETECT_KEYS = {
    "os", "arch", "cpu", "cpu_count", "ram_total_bytes",
    "ram_available_bytes", "gpus", "gpu_count", "disk_free_bytes",
    "models_dir", "profile", "reasons",
}

VALID_PROFILES = {"mlx-apple", "multi-gpu", "llamacpp-single", "cpu"}


def make_gpu(vendor, index, total_mib, name="Test GPU"):
    return {
        "vendor": vendor,
        "index": index,
        "name": name,
        "vram_total_mib": total_mib,
        "vram_free_mib": total_mib // 2,
    }


class ParseNvidiaSmiTests(unittest.TestCase):
    def test_parses_two_gpus_and_skips_malformed_line(self):
        gpus = hardware.parse_nvidia_smi(NVIDIA_SMI_FIXTURE)
        self.assertEqual(len(gpus), 2)

        first = gpus[0]
        self.assertEqual(first["vendor"], "nvidia")
        self.assertEqual(first["index"], 0)
        self.assertEqual(first["name"], "NVIDIA H100 80GB HBM3")
        self.assertEqual(first["vram_total_mib"], 81559)
        self.assertEqual(first["vram_free_mib"], 80000)

        second = gpus[1]
        self.assertEqual(second["index"], 1)
        self.assertEqual(second["name"], "NVIDIA GeForce RTX 4090")
        self.assertEqual(second["vram_total_mib"], 24564)
        self.assertEqual(second["vram_free_mib"], 23999)

    def test_empty_text_returns_empty_list(self):
        self.assertEqual(hardware.parse_nvidia_smi(""), [])
        self.assertEqual(hardware.parse_nvidia_smi("\n\n"), [])


class ParseRocmSmiJsonTests(unittest.TestCase):
    def test_skips_integrated_card_and_parses_discrete_card(self):
        gpus = hardware.parse_rocm_smi_json(ROCM_JSON_FIXTURE)
        self.assertEqual(len(gpus), 1)

        gpu = gpus[0]
        self.assertEqual(gpu["vendor"], "amd")
        self.assertEqual(gpu["index"], 0)
        self.assertEqual(gpu["name"], "AMD Radeon Test GPU")
        self.assertEqual(gpu["vram_total_mib"], 24576)
        # 24 GiB total minus 1 GiB used.
        self.assertEqual(gpu["vram_free_mib"], 23552)

    def test_invalid_json_returns_empty_list(self):
        self.assertEqual(hardware.parse_rocm_smi_json("not json"), [])
        self.assertEqual(hardware.parse_rocm_smi_json(""), [])
        self.assertEqual(hardware.parse_rocm_smi_json("[1, 2, 3]"), [])


class ParseAmdSysfsTests(unittest.TestCase):
    def test_parses_discrete_cards_and_defaults_name(self):
        gpus = hardware.parse_amd_sysfs(SYSFS_ENTRIES)
        # card0 (512 MiB integrated) is skipped, leaving two cards.
        self.assertEqual(len(gpus), 2)

        by_index = {gpu["index"]: gpu for gpu in gpus}
        self.assertEqual(set(by_index), {1, 2})

        card1 = by_index[1]
        self.assertEqual(card1["vendor"], "amd")
        self.assertEqual(card1["name"], "Radeon Pro W6800")
        self.assertEqual(card1["vram_total_mib"], 24576)
        self.assertEqual(card1["vram_free_mib"], 22528)

        card2 = by_index[2]
        self.assertEqual(card2["name"], "AMD GPU")
        self.assertEqual(card2["vram_total_mib"], 8192)
        self.assertEqual(card2["vram_free_mib"], 8192)

    def test_all_integrated_returns_empty_list(self):
        entries = [("card0", str(512 * MIB), "0", "")]
        self.assertEqual(hardware.parse_amd_sysfs(entries), [])
        self.assertEqual(hardware.parse_amd_sysfs([]), [])


class ParseMacosTests(unittest.TestCase):
    def test_apple_silicon_returns_unified_gpu(self):
        gpu = hardware.parse_macos(str(48 * GIB), "Apple M3 Max")
        self.assertIsNotNone(gpu)
        self.assertEqual(gpu["vendor"], "apple")
        self.assertEqual(gpu["index"], 0)
        self.assertEqual(gpu["name"], "Apple M3 Max")
        # 75% of 48 GiB is 36 GiB = 36864 MiB.
        self.assertEqual(gpu["vram_total_mib"], 36864)
        self.assertEqual(gpu["vram_free_mib"], 36864)
        self.assertTrue(gpu["unified"])

    def test_custom_gpu_fraction(self):
        gpu = hardware.parse_macos(str(16 * GIB), "Apple M2", gpu_fraction=0.5)
        self.assertEqual(gpu["vram_total_mib"], 8192)

    def test_intel_mac_returns_none(self):
        text = "Intel(R) Core(TM) i9-9880H CPU @ 2.40GHz"
        self.assertIsNone(hardware.parse_macos(str(32 * GIB), text))

    def test_unparsable_memsize_returns_none(self):
        self.assertIsNone(hardware.parse_macos("not a number", "Apple M3"))


class ParseMeminfoTests(unittest.TestCase):
    def test_parses_total_and_available(self):
        total, available = hardware.parse_meminfo(MEMINFO_FIXTURE)
        self.assertEqual(total, 32748564 * 1024)
        self.assertEqual(available, 30000000 * 1024)

    def test_missing_values_give_zero(self):
        self.assertEqual(hardware.parse_meminfo(""), (0, 0))
        self.assertEqual(
            hardware.parse_meminfo("MemTotal:       100 kB\n"),
            (100 * 1024, 0),
        )


class ChooseProfileTests(unittest.TestCase):
    def _info(self, gpus, ram_bytes=32 * GIB, os_name="linux"):
        return {
            "os": os_name,
            "arch": "x86_64",
            "gpus": gpus,
            "ram_total_bytes": ram_bytes,
        }

    def test_apple_silicon_picks_mlx_apple(self):
        apple = {
            "vendor": "apple", "index": 0, "name": "Apple M3 Max",
            "vram_total_mib": 36864, "vram_free_mib": 36864,
            "unified": True,
        }
        profile, reasons = hardware.choose_profile(
            self._info([apple], ram_bytes=48 * GIB, os_name="darwin")
        )
        self.assertEqual(profile, "mlx-apple")
        self.assertTrue(reasons)
        self.assertTrue(all(isinstance(reason, str) for reason in reasons))

    def test_two_accelerators_pick_multi_gpu(self):
        gpus = [make_gpu("nvidia", 0, 24576), make_gpu("amd", 1, 24576)]
        profile, reasons = hardware.choose_profile(self._info(gpus))
        self.assertEqual(profile, "multi-gpu")
        self.assertTrue(reasons)

    def test_single_large_gpu_picks_llamacpp_single(self):
        gpus = [make_gpu("nvidia", 0, 24576, "NVIDIA RTX 4090")]
        profile, reasons = hardware.choose_profile(self._info(gpus))
        self.assertEqual(profile, "llamacpp-single")
        self.assertTrue(reasons)

    def test_single_small_gpu_falls_back_to_cpu(self):
        gpus = [make_gpu("amd", 0, 512, "Radeon Graphics")]
        profile, _ = hardware.choose_profile(self._info(gpus))
        self.assertEqual(profile, "cpu")

    def test_no_gpus_picks_cpu(self):
        profile, reasons = hardware.choose_profile(self._info([]))
        self.assertEqual(profile, "cpu")
        self.assertTrue(reasons)

    def test_missing_gpus_key_does_not_raise(self):
        info = {"os": "linux", "arch": "x86_64", "ram_total_bytes": 0}
        profile, _ = hardware.choose_profile(info)
        self.assertEqual(profile, "cpu")


class BudgetsTests(unittest.TestCase):
    def test_multi_gpu(self):
        gpus = [make_gpu("nvidia", 0, 24576), make_gpu("amd", 1, 24576)]
        info = {
            "gpus": gpus,
            "ram_total_bytes": 32 * GIB,
            "disk_free_bytes": 100 * GIB,
        }
        result = hardware.budgets(info, "multi-gpu")
        self.assertAlmostEqual(result["memory_total_gib"], 48.0)
        # 48 * 0.15 = 7.2 GiB headroom.
        self.assertAlmostEqual(result["headroom_gib"], 7.2)
        self.assertAlmostEqual(result["memory_budget_gib"], 40.8)
        self.assertAlmostEqual(result["disk_free_gib"], 100.0)
        # max(100 * 0.10, 20) = 20 GiB reserve.
        self.assertAlmostEqual(result["disk_reserve_gib"], 20.0)
        self.assertAlmostEqual(result["disk_budget_gib"], 80.0)
        self.assertEqual(result["gpu_count"], 2)

    def test_cpu(self):
        info = {
            "gpus": [],
            "ram_total_bytes": 32 * GIB,
            "disk_free_bytes": 5 * GIB,
        }
        result = hardware.budgets(info, "cpu")
        self.assertAlmostEqual(result["memory_total_gib"], 32.0)
        # 32 * 0.15 = 4.8 GiB headroom.
        self.assertAlmostEqual(result["headroom_gib"], 4.8)
        self.assertAlmostEqual(result["memory_budget_gib"], 27.2)
        self.assertAlmostEqual(result["disk_free_gib"], 5.0)
        # max(5 * 0.10, 20) = 20 GiB reserve.
        self.assertAlmostEqual(result["disk_reserve_gib"], 20.0)
        # max(0, 5 - 20) = 0.
        self.assertAlmostEqual(result["disk_budget_gib"], 0.0)
        self.assertEqual(result["gpu_count"], 0)

    def test_headroom_never_exceeds_total(self):
        info = {
            "gpus": [],
            "ram_total_bytes": 1 * GIB,
            "disk_free_bytes": 0,
        }
        result = hardware.budgets(info, "cpu")
        self.assertAlmostEqual(result["headroom_gib"], 1.0)
        self.assertAlmostEqual(result["memory_budget_gib"], 0.0)
        self.assertAlmostEqual(result["disk_budget_gib"], 0.0)

    def test_single_gpu_uses_largest_vram(self):
        gpus = [make_gpu("nvidia", 0, 8192), make_gpu("amd", 1, 24576)]
        info = {
            "gpus": gpus,
            "ram_total_bytes": 32 * GIB,
            "disk_free_bytes": 200 * GIB,
        }
        result = hardware.budgets(info, "llamacpp-single")
        self.assertAlmostEqual(result["memory_total_gib"], 24.0)


class DetectTests(unittest.TestCase):
    def test_returns_expected_keys_without_raising(self):
        result = hardware.detect()
        self.assertEqual(set(result), EXPECTED_DETECT_KEYS)
        self.assertIsInstance(result["gpus"], list)
        self.assertIsInstance(result["gpu_count"], int)
        self.assertIsInstance(result["profile"], str)
        self.assertIn(result["profile"], VALID_PROFILES)
        self.assertIsInstance(result["reasons"], list)
        self.assertIsInstance(result["disk_free_bytes"], int)
        self.assertGreaterEqual(result["disk_free_bytes"], 0)

    def test_nonexistent_models_dir_walks_up_to_existing_parent(self):
        result = hardware.detect(models_dir="/definitely/not/a/real/dir")
        self.assertEqual(set(result), EXPECTED_DETECT_KEYS)
        self.assertEqual(result["models_dir"], "/definitely/not/a/real/dir")
        self.assertGreaterEqual(result["disk_free_bytes"], 0)

    def test_main_prints_detect_and_budgets_json(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            exit_code = hardware.main([])
        self.assertEqual(exit_code, 0)
        report = json.loads(out.getvalue())
        self.assertIn("detect", report)
        self.assertIn("budgets", report)
        self.assertEqual(set(report["detect"]), EXPECTED_DETECT_KEYS)


if __name__ == "__main__":
    unittest.main()