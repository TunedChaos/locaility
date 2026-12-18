# tests/test_distributed.py
"""Hardware-free tests for multi-GPU isolation, distributed node pooling, and load balancing."""

import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

SRC_DIR = str(Path(__file__).resolve().parents[1] / "src")
TESTS_DIR = str(Path(__file__).resolve().parent)
for path in (SRC_DIR, TESTS_DIR):
    if path not in sys.path:
        sys.path.insert(0, path)

from locaility import cli, gateway, node_agent, nodes, planner, runtime, slots  # noqa: E402
from test_planner import apple_info, check_common_invariants, make_gpu, make_info  # noqa: E402


def h100_rig(count):
    gpus = [make_gpu(i, 81920, "NVIDIA H100 80GB HBM3") for i in range(count)]
    return make_info(gpus, 512 * max(1, count // 2))


def heterogeneous_rig():
    gpus = [
        make_gpu(0, 81920, "NVIDIA H100 80GB HBM3"),
        make_gpu(1, 24576, "NVIDIA GeForce RTX 4090"),
    ]
    return make_info(gpus, 256)


class DistributedPlannerTests(unittest.TestCase):
    def test_two_four_eight_h100_layouts(self):
        for count, expected_ids in ((2, ["1", "2"]), (4, ["1", "2", "4"]), (8, ["1", "2", "4", "8"])):
            opts = planner.plan_layouts(h100_rig(count))
            check_common_invariants(self, opts)
            self.assertEqual([o["id"] for o in opts], expected_ids)
            built = planner.build_slots(opts[-1])
            self.assertEqual([s["gpus"] for s in built], [[i] for i in range(count)])

    def test_three_h100_offers_pp3_mixed_and_three_single(self):
        opts = planner.plan_layouts(h100_rig(3))
        check_common_invariants(self, opts)
        self.assertEqual([o["id"] for o in opts], ["1", "2-mixed", "3"])

        opt1, opt_mix, opt3 = opts
        self.assertEqual(opt1["tensor_parallel_size"], 1)
        self.assertEqual(opt1["pipeline_parallel_size"], 3)
        self.assertTrue(any("pipeline_parallel_size=3" in n for n in opt1["notes"]))

        mix_slots = planner.build_slots(opt_mix)
        self.assertEqual(len(mix_slots), 2)
        self.assertEqual(mix_slots[0]["gpus"], [0, 1])
        self.assertEqual(mix_slots[0]["tensor_parallel_size"], 2)
        self.assertEqual(mix_slots[1]["gpus"], [2])
        self.assertEqual(mix_slots[1]["tensor_parallel_size"], 1)
        self.assertGreater(mix_slots[0]["memory_gib"], mix_slots[1]["memory_gib"])

        three_slots = planner.build_slots(opt3)
        self.assertEqual([s["gpus"] for s in three_slots], [[0], [1], [2]])

        formatted = planner.format_options(opts)
        self.assertIn("pipeline parallel: 3", formatted)
        self.assertIn("locaility-node", cli.LAUNCHERS)

    def test_heterogeneous_gpus_get_per_card_budgets(self):
        opts = planner.plan_layouts(heterogeneous_rig())
        check_common_invariants(self, opts)
        self.assertEqual([o["id"] for o in opts], ["1", "2"])
        isolated = planner.build_slots(opts[1])
        self.assertEqual(isolated[0]["gpus"], [0])
        self.assertEqual(isolated[1]["gpus"], [1])
        self.assertAlmostEqual(isolated[0]["memory_gib"], 68.0, delta=0.2)
        self.assertAlmostEqual(isolated[1]["memory_gib"], 20.4, delta=0.2)


class RuntimeIsolationAndFlagsTests(unittest.TestCase):
    def test_vllm_gpu_env_and_pp_ray_flags(self):
        cfg = {
            "runtime": "vllm",
            "host": "127.0.0.1",
            "backend_port": 18766,
            "slots": [
                {
                    "name": "slot1",
                    "gpus": [2, 3],
                    "memory_gib": 136.0,
                    "max_concurrency": 8,
                    "tensor_parallel_size": 2,
                    "pipeline_parallel_size": 2,
                    "distributed_executor_backend": "ray",
                }
            ],
            "models": [{"name": "big", "source": "org/big", "context": 32768}],
        }
        rt = runtime.get_runtime(cfg)
        env = rt.gpu_env(0, cfg["slots"][0])
        self.assertEqual(env["CUDA_VISIBLE_DEVICES"], "2,3")
        self.assertEqual(env["HIP_VISIBLE_DEVICES"], "2,3")
        self.assertEqual(env["ROCR_VISIBLE_DEVICES"], "2,3")
        argv = rt.argv(cfg["models"][0], 18766, cfg["slots"][0])
        self.assertIn("--pipeline-parallel-size", argv)
        self.assertIn("--distributed-executor-backend", argv)
        self.assertIn("ray", argv)

    def test_sglang_multinode_flags(self):
        cfg = {
            "runtime": "sglang",
            "host": "0.0.0.0",
            "backend_port": 18766,
            "slots": [
                {
                    "name": "slot1",
                    "memory_gib": 500.0,
                    "max_concurrency": 8,
                    "tensor_parallel_size": 8,
                    "pipeline_parallel_size": 2,
                    "distributed": {
                        "nnodes": 2,
                        "node_rank": 0,
                        "dist_init_addr": "198.51.100.10:5000",
                    },
                }
            ],
            "models": [{"name": "m", "source": "org/m"}],
        }
        rt = runtime.get_runtime(cfg)
        argv = rt.argv(cfg["models"][0], 18766, cfg["slots"][0])
        for flag in ("--pp-size", "--nnodes", "--node-rank", "--dist-init-addr"):
            self.assertIn(flag, argv)

    def test_llamacpp_rpc_tensor_split_and_vk_env(self):
        cfg = {
            "runtime": "llamacpp",
            "host": "127.0.0.1",
            "backend_port": 18766,
            "gpus": [1],
            "rpc_workers": ["198.51.100.20:50052", "198.51.100.21:50052"],
            "tensor_split": "1,1,1",
            "slots": [{"name": "slot1", "memory_gib": 20.0, "max_concurrency": 1}],
            "models": [],
        }
        rt = runtime.get_runtime(cfg)
        argv = rt.build_argv("/tmp/models.ini")
        self.assertIn("--rpc", argv)
        self.assertIn("198.51.100.20:50052,198.51.100.21:50052", argv)
        self.assertIn("--tensor-split", argv)
        self.assertIn("1,1,1", argv)
        env = rt.gpu_env()
        self.assertEqual(env["GGML_VK_VISIBLE_DEVICES"], "1")
        self.assertEqual(env["CUDA_VISIBLE_DEVICES"], "1")


class ClusterPlannerAndNodeAgentTests(unittest.TestCase):
    def test_plan_cluster_combines_heterogeneous_nodes(self):
        workstation = make_info(
            [{"vendor": "amd", "index": 0, "name": "RX 7900 XTX", "vram_total_mib": 24576, "vram_free_mib": 24576}],
            64,
        )
        cluster = nodes.plan_cluster(
            {"head": h100_rig(2), "mac": apple_info(), "workstation": workstation},
            node_layouts={"head": "2"},
        )
        self.assertEqual(cluster["slot_count"], 4)
        self.assertEqual([s["name"] for s in cluster["slots"]], ["slot1", "slot2", "slot3", "slot4"])
        self.assertEqual([s["node"] for s in cluster["slots"]], ["head", "head", "mac", "workstation"])
        self.assertEqual(cluster["slots"][0]["gpus"], [0])
        self.assertEqual(cluster["slots"][1]["gpus"], [1])

    def test_node_agent_security_and_in_process_service(self):
        with self.assertRaises(ValueError):
            node_agent.validate_auth_config("0.0.0.0", None, allow_insecure_lan=False)
        node_agent.validate_auth_config("127.0.0.1", None, allow_insecure_lan=False)
        node_agent.validate_auth_config("0.0.0.0", "secret-token", allow_insecure_lan=False)
        node_agent.validate_auth_config("0.0.0.0", None, allow_insecure_lan=True)

        self.assertTrue(node_agent.check_bearer("Bearer secret-token", "secret-token"))
        self.assertFalse(node_agent.check_bearer("Bearer wrong", "secret-token"))
        self.assertFalse(node_agent.check_bearer(None, "secret-token"))

        self.assertEqual(
            node_agent.rewrite_advertise_url("http://127.0.0.1:18766", "198.51.100.20"),
            "http://198.51.100.20:18766",
        )

        class FakeRuntime:
            name = "vllm"

            def __init__(self, cfg):
                self.cfg = cfg
                self.slots = list(cfg.get("slots", []))
                self.loaded = {}

            def assignments(self):
                return dict(self.loaded)

            def load_slot(self, model, slot):
                self.loaded[slot] = model
                return "http://127.0.0.1:18766"

            def unload_slot(self, model, slot):
                self.loaded.pop(slot, None)

            def api_model(self, model):
                return model

            def down(self):
                self.loaded.clear()

        svc = node_agent.NodeService(
            cfg={"runtime": "vllm", "slots": [], "models": {}},
            runtime_factory=FakeRuntime,
            detect_fn=lambda: h100_rig(2),
            advertise_host="198.51.100.20",
        )
        self.assertEqual(svc.handle_hardware()["gpu_count"], 2)
        res = svc.handle_load({
            "model": "qwen",
            "slot": "slot2",
            "model_spec": {"source": "org/qwen", "memory_gib": 40.0},
            "slot_spec": {"name": "slot2", "memory_gib": 68.0, "gpus": [0]},
        })
        self.assertEqual(res["url"], "http://198.51.100.20:18766")
        self.assertEqual(svc.handle_slots()["assignments"], {"slot2": "qwen"})
        svc.handle_unload({"model": "qwen", "slot": "slot2"})
        self.assertEqual(svc.handle_slots()["assignments"], {})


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


class DistributedSchedulerTests(unittest.TestCase):
    def _make_scheduler(self, models_cfg, slot_list=None):
        tmp = tempfile.mkdtemp(prefix="locaility-sched-test-")
        cfg = {
            "runtime": "static",
            "gateway": {"queue_timeout_s": 2.0, "max_queue": 16},
            "slots": slot_list or [
                {"name": "slot1", "node": "local", "gpus": [0], "memory_gib": 80.0, "max_concurrency": 1},
                {"name": "slot2", "node": "worker-a", "gpus": [1], "memory_gib": 80.0, "max_concurrency": 1},
            ],
            "models": models_cfg,
        }
        usage = gateway.UsageLog(tmp)
        ctrl = _MockController()
        sched = gateway.Scheduler(cfg, ctrl, usage)
        return sched, ctrl, tmp

    def test_least_in_flight_balances_across_ready_slots(self):
        sched, _, _ = self._make_scheduler(
            {"m": {"memory_gib": 40.0, "max_replicas": 2}},
            slot_list=[
                {"name": "slot1", "node": "local", "memory_gib": 80.0, "max_concurrency": 2},
                {"name": "slot2", "node": "worker-a", "memory_gib": 80.0, "max_concurrency": 2},
            ],
        )
        with sched.cond:
            for name in ("slot1", "slot2"):
                sched.slots[name]["state"] = "ready"
                sched.slots[name]["model"] = "m"
                sched.slots[name]["base_url"] = "http://mock-%s:18766" % name
        s1, _, _ = sched.acquire("m", 1.0)
        s2, _, _ = sched.acquire("m", 1.0)
        self.assertEqual({s1, s2}, {"slot1", "slot2"})
        sched.release(s1)
        sched.release(s2)

    def test_max_replicas_scales_out_only_into_empty_slot_when_saturated(self):
        sched, ctrl, _ = self._make_scheduler({"m": {"memory_gib": 40.0, "max_replicas": 2}})
        s1, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(s1, "slot1")
        # While slot1 is busy (in_flight == max_concurrency == 1), a 2nd concurrent
        # acquire scales out to empty slot2 instead of waiting.
        s2, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(s2, "slot2")
        self.assertEqual(ctrl.loads, [("m", "slot1"), ("m", "slot2")])
        sched.release(s1)
        sched.release(s2)

    def test_max_replicas_default_does_not_scale_out(self):
        sched, ctrl, _ = self._make_scheduler({"m": {"memory_gib": 40.0}})
        s1, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(s1, "slot1")
        results = []

        def worker():
            results.append(sched.acquire("m", 2.0))

        t = threading.Thread(target=worker)
        t.start()
        time.sleep(0.15)
        # No second replica loaded while slot1 is busy.
        self.assertEqual(ctrl.loads, [("m", "slot1")])
        sched.release(s1)
        t.join(timeout=2.0)
        self.assertEqual(results[0][0], "slot1")
        sched.release(results[0][0])

    def test_pin_restricts_placement_by_slot_and_node(self):
        sched, ctrl, _ = self._make_scheduler({"m": {"memory_gib": 40.0, "pin": ["node:worker-a"]}})
        s1, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(s1, "slot2")
        self.assertEqual(ctrl.loads, [("m", "slot2")])
        sched.release(s1)

        # Also check slots.place list pin support.
        slot_defs = [
            {"name": "slot1", "node": "local", "memory_gib": 80.0},
            {"name": "slot2", "node": "worker-a", "memory_gib": 80.0},
        ]
        target, evict = slots.place(slot_defs, {"name": "m", "memory_gib": 40.0, "pin": ["node:worker-a"]}, {}, {})
        self.assertEqual((target, evict), ("slot2", None))


if __name__ == "__main__":
    unittest.main()
