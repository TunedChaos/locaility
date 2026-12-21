# tests/test_cpu_slot.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Cross-cutting tests for issue #27 (simultaneous GPU + CPU model slots):
device targeting and "device:cpu"/"device:gpu" pins, per-slot keep_warm and
idle_timeout_s reaping, the RAM-only CPU reserve check, independent GPU/CPU
reserve lanes, and the isolated per-slot CPU llama-server argv/env/ini
generation. Python parity of gateway/src/cpu_slot_tests.rs.

Companion coverage lives next to each module (no duplication here): the
hybrid planner layout in test_planner.py and CPU-preference routing in
test_selector.py."""
import contextlib
import io
import json
import os
import shutil
import tempfile
import threading
import time
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
import sys  # noqa: E402

sys.path.insert(0, os.path.join(ROOT, "src"))

from locaility import gateway, hardware, resources, runtime, slots  # noqa: E402

GPU_HOST = {"profile": "llamacpp-single",
            "gpus": [{"vendor": "amd", "vram_total_mib": 24576, "vram_free_mib": 100}]}


class CpuSlotEnvMixin:
    """Shared env hygiene: pin the state dir and process scan, fake the
    hardware as a GPU host, and clear the cached profile so each test sees
    its own fixture (unittest runs files alphabetically, so a leaked cache
    would leak into later modules too)."""

    ENV_KEYS = ("LOCAILITY_STATE", "LOCAILITY_TEST_PROCESSES",
                "LOCAILITY_SKIP_RESERVE_CHECK", "LOCAILITY_HARDWARE_JSON")

    def setUp(self):
        self._saved = {k: os.environ.get(k) for k in self.ENV_KEYS}
        self._state = tempfile.mkdtemp(prefix="locaility-cpu-slot-test-")
        os.environ["LOCAILITY_STATE"] = self._state
        os.environ["LOCAILITY_TEST_PROCESSES"] = "[]"
        os.environ.pop("LOCAILITY_SKIP_RESERVE_CHECK", None)
        hw = os.path.join(self._state, "hw.json")
        with open(hw, "w", encoding="utf-8") as fh:
            json.dump(GPU_HOST, fh)
        os.environ["LOCAILITY_HARDWARE_JSON"] = hw
        hardware._PROFILE_CACHE = None

    def tearDown(self):
        for k, v in self._saved.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v
        hardware._PROFILE_CACHE = None
        shutil.rmtree(self._state, ignore_errors=True)


class DeviceTargetingTests(unittest.TestCase):
    """Pure device helpers (parity with gateway/src/device.rs)."""

    def test_effective_device_slot_override_wins_over_profile(self):
        # An explicit slot device always wins, on both profile kinds.
        self.assertEqual(slots.effective_device({"device": "cpu"}, "llamacpp-single"), "cpu")
        self.assertEqual(slots.effective_device({"device": "gpu"}, "cpu"), "gpu")
        # Case-insensitive and whitespace-tolerant.
        self.assertEqual(slots.effective_device({"device": "CPU"}, "llamacpp-single"), "cpu")
        self.assertEqual(slots.effective_device({"device": " gpu "}, "cpu"), "gpu")

    def test_effective_device_follows_profile_without_override(self):
        # No slot device: CPU-only profiles default slots to CPU, every other
        # profile (including unknown or empty) stays GPU-capable.
        self.assertEqual(slots.effective_device({}, "cpu"), "cpu")
        self.assertEqual(slots.effective_device({}, "llamacpp-single"), "gpu")
        self.assertEqual(slots.effective_device({}, "mlx-apple"), "gpu")
        self.assertEqual(slots.effective_device({}, ""), "gpu")

    def test_model_device_targets_matching_slots_only(self):
        # "any" (or empty) fits every slot; "cpu"/"gpu" fit only their device.
        self.assertTrue(slots.model_fits_device("any", "cpu"))
        self.assertTrue(slots.model_fits_device("any", "gpu"))
        self.assertTrue(slots.model_fits_device("", "gpu"))
        self.assertTrue(slots.model_fits_device("cpu", "cpu"))
        self.assertFalse(slots.model_fits_device("cpu", "gpu"))
        self.assertTrue(slots.model_fits_device("gpu", "gpu"))
        self.assertFalse(slots.model_fits_device("gpu", "cpu"))
        # Values are case-insensitive.
        self.assertTrue(slots.model_fits_device("CPU", "cpu"))
        self.assertTrue(slots.model_fits_device("Any", "gpu"))

    def test_device_pins_target_their_device_only(self):
        # "device:cpu"/"device:gpu" pins match the slot's effective device;
        # any other pin string never matches here.
        self.assertTrue(slots.pin_targets_device("device:cpu", "cpu"))
        self.assertTrue(slots.pin_targets_device("device:CPU", "cpu"))
        self.assertTrue(slots.pin_targets_device("device:gpu", "gpu"))
        self.assertFalse(slots.pin_targets_device("device:gpu", "cpu"))
        self.assertFalse(slots.pin_targets_device("device:cpu", "gpu"))
        self.assertFalse(slots.pin_targets_device("device:", "cpu"))
        self.assertFalse(slots.pin_targets_device("node:n1", "cpu"))
        self.assertFalse(slots.pin_targets_device("slot1", "cpu"))

    def test_explicit_cpu_requires_the_device_field(self):
        # Only an explicit device: "cpu" triggers the dedicated CPU server;
        # the profile-derived device does not.
        self.assertTrue(slots.explicit_cpu({"device": "cpu"}))
        self.assertTrue(slots.explicit_cpu({"device": "CPU"}))
        self.assertTrue(slots.explicit_cpu({"device": " cpu "}))
        self.assertFalse(slots.explicit_cpu({"device": "gpu"}))
        self.assertFalse(slots.explicit_cpu({}))


class _MockController:
    def __init__(self):
        self.loads = []
        self.unloads = []

    def load(self, model_name, slot):
        self.loads.append((model_name, slot))
        return "http://mock-%s:18766" % slot

    def unload(self, model_name, slot):
        self.unloads.append((model_name, slot))

    def api_model(self, model_name):
        return model_name


class SchedulerDeviceTests(CpuSlotEnvMixin, unittest.TestCase):
    """Device targeting inside the scheduler: effective devices, /admin/slots
    exposure, model "device" targets, and "device:cpu"/"device:gpu" pins."""

    def _scheduler(self, models=None):
        cfg = {
            "runtime": "static",
            "gateway": {"queue_timeout_s": 2.0, "max_queue": 16},
            "slots": [
                {"name": "gpu-slot", "memory_gib": 20.0},
                {"name": "cpu-slot", "memory_gib": 8.0, "device": "cpu", "keep_warm": True},
            ],
            "models": models if models is not None else {
                "any-model": {"memory_gib": 5.0},
                "cpu-model": {"memory_gib": 5.0, "device": "cpu"},
                "gpu-model": {"memory_gib": 5.0, "device": "gpu"},
                "pinned-cpu": {"memory_gib": 5.0, "pin": "device:cpu"},
                "pinned-gpu": {"memory_gib": 5.0, "pin": "device:gpu"},
            },
        }
        usage = gateway.UsageLog(self._state)
        self.ctrl = _MockController()
        return gateway.Scheduler(cfg, self.ctrl, usage)

    def test_slots_get_their_effective_device(self):
        sched = self._scheduler()
        self.assertEqual(sched.slots["gpu-slot"]["device"], "gpu")
        self.assertEqual(sched.slots["cpu-slot"]["device"], "cpu")
        self.assertTrue(sched.slots["cpu-slot"]["keep_warm"])

    def test_cpu_profile_defaults_deviceless_slots_to_cpu(self):
        with open(os.environ["LOCAILITY_HARDWARE_JSON"], "w", encoding="utf-8") as fh:
            json.dump({"profile": "cpu", "gpus": []}, fh)
        hardware._PROFILE_CACHE = None
        sched = self._scheduler()
        self.assertEqual(sched.slots["gpu-slot"]["device"], "cpu")
        # An explicit device still wins over the profile.
        self.assertEqual(sched.slots["cpu-slot"]["device"], "cpu")

    def test_slot_entry_exposes_device_and_keep_warm(self):
        sched = self._scheduler()
        entry = sched._slot_entry(sched.slots["cpu-slot"])
        self.assertEqual(entry["device"], "cpu")
        self.assertTrue(entry["keep_warm"])
        entry = sched._slot_entry(sched.slots["gpu-slot"])
        self.assertEqual(entry["device"], "gpu")
        self.assertFalse(entry["keep_warm"])

    def test_model_device_targets_matching_slots_only(self):
        sched = self._scheduler()
        with sched.cond:
            self.assertTrue(sched._fits(sched.slots["gpu-slot"], "any-model"))
            self.assertTrue(sched._fits(sched.slots["cpu-slot"], "any-model"))
            self.assertFalse(sched._fits(sched.slots["gpu-slot"], "cpu-model"))
            self.assertTrue(sched._fits(sched.slots["cpu-slot"], "cpu-model"))
            self.assertTrue(sched._fits(sched.slots["gpu-slot"], "gpu-model"))
            self.assertFalse(sched._fits(sched.slots["cpu-slot"], "gpu-model"))

    def test_device_pins_route_models_to_their_device(self):
        sched = self._scheduler()
        with sched.cond:
            self.assertTrue(sched._fits(sched.slots["cpu-slot"], "pinned-cpu"))
            self.assertFalse(sched._fits(sched.slots["gpu-slot"], "pinned-cpu"))
            self.assertTrue(sched._fits(sched.slots["gpu-slot"], "pinned-gpu"))
            self.assertFalse(sched._fits(sched.slots["cpu-slot"], "pinned-gpu"))

    def test_acquire_lands_device_targeted_models_on_their_slot(self):
        sched = self._scheduler()
        slot, _, _ = sched.acquire("cpu-model", 1.0)
        self.assertEqual(slot, "cpu-slot")
        self.assertEqual(self.ctrl.loads, [("cpu-model", "cpu-slot")])
        slot, _, _ = sched.acquire("gpu-model", 1.0)
        self.assertEqual(slot, "gpu-slot")
        sched.release("cpu-slot")
        sched.release("gpu-slot")


class IdleReapTests(CpuSlotEnvMixin, unittest.TestCase):
    """Per-slot keep_warm and idle_timeout_s reaping (parity with
    idle_reap_due in gateway/src/sched_admin.rs)."""

    def _scheduler(self, **slot_overrides):
        slot_cfg = {"name": "slot1", "memory_gib": 8.0, "device": "cpu"}
        slot_cfg.update(slot_overrides)
        cfg = {
            "runtime": "static",
            "gateway": {"queue_timeout_s": 2.0, "max_queue": 16},
            "slots": [slot_cfg],
            "models": {"small-7b": {"memory_gib": 5.5}},
        }
        usage = gateway.UsageLog(self._state)
        self.ctrl = _MockController()
        return gateway.Scheduler(cfg, self.ctrl, usage)

    def _ready(self, sched, idle_s=120, **overrides):
        with sched.cond:
            slot = sched.slots["slot1"]
            slot["state"] = "ready"
            slot["model"] = "small-7b"
            slot["base_url"] = "http://mock:18766"
            slot["last_used"] = time.time() - idle_s
            for key, value in overrides.items():
                slot[key] = value

    def test_keep_warm_slots_are_never_reaped(self):
        # keep_warm wins over every timeout, however idle the slot is.
        sched = self._scheduler(keep_warm=True)
        self._ready(sched, idle_s=100000)
        self.assertEqual(sched.reap_idle(60), [])
        self.assertEqual(sched.slots["slot1"]["model"], "small-7b")
        # Even a per-slot timeout cannot override keep_warm.
        sched = self._scheduler(keep_warm=True, idle_timeout_s=5)
        self._ready(sched, idle_s=100000)
        self.assertEqual(sched.reap_idle(600), [])

    def test_per_slot_idle_timeout_overrides_gateway_default(self):
        # A per-slot timeout of 30 s reaps before the 600 s gateway default.
        sched = self._scheduler(idle_timeout_s=30)
        self._ready(sched, idle_s=60)
        self.assertEqual(sched.reap_idle(600), ["slot1"])
        self.assertEqual(self.ctrl.unloads, [("small-7b", "slot1")])
        # But not before its own timeout has elapsed.
        sched = self._scheduler(idle_timeout_s=30)
        self._ready(sched, idle_s=20)
        self.assertEqual(sched.reap_idle(600), [])
        # With no per-slot timeout the gateway default applies.
        sched = self._scheduler()
        self._ready(sched, idle_s=90)
        self.assertEqual(sched.reap_idle(60), ["slot1"])
        sched = self._scheduler()
        self._ready(sched, idle_s=30)
        self.assertEqual(sched.reap_idle(60), [])
        # A gateway default of 0 with no per-slot override disables reaping.
        sched = self._scheduler()
        self._ready(sched, idle_s=100000)
        self.assertEqual(sched.reap_idle(0), [])

    def test_per_slot_zero_timeout_disables_reaping(self):
        # idle_timeout_s: 0 turns the slot off even when the gateway default
        # would still reap (issue #27: 0 means "never").
        sched = self._scheduler(idle_timeout_s=0)
        self._ready(sched, idle_s=100000)
        self.assertEqual(sched.reap_idle(600), [])
        self.assertEqual(sched.reap_idle(0), [])

    def test_reaping_requires_idle_ready_slot(self):
        # Only a Ready slot with no in-flight work is ever due.
        sched = self._scheduler()
        self._ready(sched, state="loading")
        self.assertEqual(sched.reap_idle(60), [])
        sched = self._scheduler()
        self._ready(sched, in_flight=1)
        self.assertEqual(sched.reap_idle(60), [])
        self.assertEqual(sched.slots["slot1"]["model"], "small-7b")


class CpuReserveTests(CpuSlotEnvMixin, unittest.TestCase):
    """The RAM-only CPU reserve check (parity with check_load_for_device)."""

    def test_cpu_reserve_check_skips_vram_but_gpu_does_not(self):
        # The fake GPU host has almost no free VRAM. A CPU load enforces only
        # the RAM reserve and must pass; a GPU load on the same host must
        # fail the VRAM reserve check (issue #27: CPU slots never wait on
        # VRAM headroom).
        self.assertIsNone(
            resources.check_load_for_device(None, "cpu"),
            "CPU load must skip the VRAM reserve check",
        )
        reason = resources.check_load_for_device(None, "gpu")
        self.assertIsNotNone(reason, "GPU load must hit the VRAM reserve on the fake host")
        self.assertIn("VRAM", reason)


class ReserveLanesTests(unittest.TestCase):
    """Independent GPU/CPU reserve lanes (parity with gateway/src/reserve_gate.rs)."""

    @staticmethod
    def _spawn_blocked(gate, model, device):
        def blocked():
            return "resource reserve: busy"

        t = threading.Thread(
            target=gate.acquire, args=(model, 1.0, blocked),
            kwargs={"poll": 0.05, "device": device}, daemon=True)
        t.start()
        return t

    @staticmethod
    def _wait_for(predicate, timeout=5.0):
        deadline = time.time() + timeout
        while not predicate() and time.time() < deadline:
            time.sleep(0.02)

    def test_cpu_load_does_not_wait_behind_blocked_gpu_lane(self):
        gate = resources.ReserveGate()
        gpu = self._spawn_blocked(gate, "gpu-model", "gpu")
        self._wait_for(lambda: len(gate.waiting()) == 1)
        try:
            # The GPU ticket is queued and blocked; a CPU load that passes
            # runs immediately in its own lane instead of queueing behind it.
            with contextlib.redirect_stderr(io.StringIO()):
                result = gate.acquire("cpu-pass", 1.0, lambda: None,
                                      poll=0.05, device="cpu")
            self.assertIsNone(result)
        finally:
            gpu.join(timeout=5)

    def test_waiting_merges_lanes_in_arrival_order(self):
        gate = resources.ReserveGate()
        gpu = self._spawn_blocked(gate, "gpu-model", "gpu")
        self._wait_for(lambda: len(gate.waiting()) == 1)
        cpu = self._spawn_blocked(gate, "cpu-model", "cpu")
        self._wait_for(lambda: len(gate.waiting()) == 2)
        try:
            # Both waiters are visible, merged across lanes by arrival time.
            self.assertEqual([w["model"] for w in gate.waiting()],
                             ["gpu-model", "cpu-model"])
        finally:
            gpu.join(timeout=5)
            cpu.join(timeout=5)


class CpuServerProcessTests(CpuSlotEnvMixin, unittest.TestCase):
    """Isolated per-slot CPU llama-server generation (parity with the Rust
    builders and runtime/cpu_slot.rs)."""

    def _router(self, cfg=None):
        return runtime.LlamaCppRouter(cfg or {})

    def test_cpu_argv_is_cpu_only_with_explicit_port(self):
        rt = self._router({"host": "127.0.0.1"})
        argv = rt.cpu_argv("/tmp/cpu-slot.ini", 8081)
        self.assertEqual(argv[0], "llama-server")
        pairs = [(argv[i], argv[i + 1]) for i in range(0, len(argv) - 1)]
        self.assertIn(("--n-gpu-layers", "0"), pairs)
        self.assertIn(("--models-max", "1"), pairs)
        self.assertIn(("--port", "8081"), pairs)
        self.assertIn(("--host", "127.0.0.1"), pairs)
        self.assertIn(("--models-preset", "/tmp/cpu-slot.ini"), pairs)

    def test_cpu_argv_honors_custom_bin_and_args(self):
        rt = self._router({"server_bin": "/opt/bin/llama-server",
                           "server_args": ["--threads", "4"]})
        argv = rt.cpu_argv("/tmp/cpu.ini", 9090)
        self.assertEqual(argv[0], "/opt/bin/llama-server")
        self.assertEqual(argv[-2:], ["--threads", "4"])

    def test_cpu_env_hides_every_gpu_backend(self):
        # All four visibility variables are present and empty, so the
        # dedicated CPU server cannot touch any GPU.
        env = self._router().cpu_env()
        self.assertEqual(sorted(env), sorted([
            "CUDA_VISIBLE_DEVICES", "HIP_VISIBLE_DEVICES",
            "ROCR_VISIBLE_DEVICES", "GGML_VK_VISIBLE_DEVICES",
        ]))
        self.assertTrue(all(v == "" for v in env.values()))

    def test_router_slot_count_excludes_explicit_cpu_slots(self):
        # The shared router only serves non-CPU slots; explicit device: "cpu"
        # slots get dedicated processes and never count toward --models-max.
        mixed = self._router({"slots": [
            {"name": "slot1"}, {"name": "cpu-small", "device": "cpu"}]})
        self.assertEqual(mixed.gpu_slot_count(), 1)
        all_gpu = self._router({"slots": [
            {"name": "slot1"}, {"name": "slot2", "device": "gpu"}]})
        self.assertEqual(all_gpu.gpu_slot_count(), 2)
        cpu_only = self._router({"slots": [{"name": "cpu-only", "device": "cpu"}]})
        self.assertEqual(cpu_only.gpu_slot_count(), 1)
        # No slots at all: the default slot stays on the router.
        self.assertEqual(self._router().gpu_slot_count(), 1)

    def test_slot_models_ini_holds_exactly_one_model(self):
        rt = self._router({
            "models": [{"name": "cpu-small", "source": "org/Small-7B-GGUF:Q4_K_M"}],
            "slots": [{"name": "cpu-small", "device": "cpu"}],
        })
        path = rt.write_slot_ini("cpu-small", "cpu-small")
        with open(path, encoding="utf-8") as fh:
            ini = fh.read()
        self.assertIn("version = 1", ini)
        self.assertIn("[*]", ini)
        self.assertIn("load-on-startup = false", ini)
        self.assertIn("[cpu-small]", ini)
        self.assertIn("hf-repo = org/Small-7B-GGUF:Q4_K_M", ini)
        # An unknown model raises instead of writing a broken preset.
        with self.assertRaises(runtime.RuntimeFailure):
            rt.write_slot_ini("cpu-small", "missing")

        # GPU defaults and model presets (Vulkan0 / n-gpu-layers = 99) must not
        # leak into a dedicated CPU slot INI.
        rt_gpu_def = self._router({
            "defaults": {"device": "Vulkan0", "n-gpu-layers": 99, "flash-attn": "on"},
            "models": [{
                "name": "cpu-small",
                "source": "org/Small-7B-GGUF:Q4_K_M",
                "preset": {"device": "CUDA0", "n-gpu-layers": 32},
            }],
            "slots": [{"name": "cpu-small", "device": "cpu"}],
        })
        cpu_path = rt_gpu_def.write_slot_ini("cpu-small", "cpu-small")
        with open(cpu_path, encoding="utf-8") as fh:
            cpu_ini = fh.read()
        self.assertNotIn("Vulkan0", cpu_ini)
        self.assertNotIn("CUDA0", cpu_ini)
        self.assertNotIn("n-gpu-layers = 99", cpu_ini)
        self.assertNotIn("n-gpu-layers = 32", cpu_ini)
        self.assertIn("n-gpu-layers = 0", cpu_ini)
        self.assertIn("flash-attn = on", cpu_ini)


if __name__ == "__main__":
    unittest.main()