# tests/test_finder.py
"""Tests for llm-find (locaility.llm_find + locaility.finder + locaility.finder_estimate).

No network: HF API responses come from fixtures via LOCAILITY_HF_FIXTURES, hardware is fake via
LOCAILITY_HARDWARE_JSON, and all state lives in a temp dir via LOCAILITY_STATE + HF_HUB_CACHE. Nothing
here downloads or starts a gateway.
"""

try:
    import fcntl
except ImportError:  # native Windows: no flock locks (use WSL)
    fcntl = None
import io
import json
import os
import shutil
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from datetime import datetime
from pathlib import Path
from unittest import mock

SRC_DIR = str(Path(__file__).resolve().parents[1] / "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from locaility import llm_find, paths, planner  # noqa: E402
from locaility import finder_estimate as fe  # noqa: E402
from locaility.finder import commands, state  # noqa: E402

GIB = 1024 ** 3


def srow(mid, downloads=0, likes=0, last_modified="2026-12-01", gated=False):
    """One row of an HF /api/models search response."""
    return {"id": mid, "downloads": downloads, "likes": likes, "lastModified": last_modified,
            "gated": gated, "private": False, "disabled": False}


def sibling(name, size):
    return {"rfilename": name, "size": size}


def detail(mid, siblings, downloads=0, likes=0, last_modified="2026-12-01",
           pipeline="text-generation", gguf_total=None, tags=None, gated=False):
    """One HF /api/models/<id>?blobs=true response."""
    d = {"id": mid, "siblings": siblings, "downloads": downloads, "likes": likes,
         "lastModified": last_modified, "pipeline_tag": pipeline,
         "tags": tags if tags is not None else [], "gated": gated}
    if gguf_total:
        d["gguf"] = {"total": gguf_total}
    return d


class FinderTest(unittest.TestCase):
    """Isolated state, fake hardware, fixture-backed HF API."""

    ENV_KEYS = ("LOCAILITY_STATE", "LOCAILITY_HARDWARE_JSON", "LOCAILITY_HF_FIXTURES", "HF_HUB_CACHE",
                "HF_HOME", "LOCAILITY_GATEWAY_URL", "LOCAILITY_AGENT", "LOCAILITY_ADMIN_TOKEN",
                "HF_HUB_ENABLE_HF_TRANSFER")

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="locaility-finder-test-")
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self._old_env = {k: os.environ.get(k) for k in self.ENV_KEYS}
        for k in self.ENV_KEYS:
            os.environ.pop(k, None)
        self.addCleanup(self._restore_env)

        self.state_dir = os.path.join(self.tmp, "state")
        self.hub = os.path.join(self.tmp, "hub")
        self.fx_dir = os.path.join(self.tmp, "fixtures")
        for d in (self.state_dir, self.hub, self.fx_dir):
            os.makedirs(d)
        os.environ["LOCAILITY_STATE"] = self.state_dir
        os.environ["HF_HUB_CACHE"] = self.hub
        os.environ["LOCAILITY_HF_FIXTURES"] = self.fx_dir
        self.write_hardware()
        self.write_config({"gateway": {"enabled": False}})
        # Never leak a download lock into the next test (fds are process-wide).
        self.addCleanup(state.release_locks)

    def _restore_env(self):
        for k, v in self._old_env.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v

    # -- environment helpers ------------------------------------------------

    def write_hardware(self, gpus=None, ram_total_gib=64, ram_avail_gib=32, disk_free_gib=500):
        info = {"os": "linux", "arch": "x86_64", "cpu": "Test CPU", "cpu_count": 16,
                "profile": "llamacpp-single",
                "ram_total_bytes": int(ram_total_gib * GIB),
                "ram_available_bytes": int(ram_avail_gib * GIB),
                "disk_free_bytes": int(disk_free_gib * GIB),
                "gpus": gpus if gpus is not None else [
                    {"vendor": "nvidia", "index": 0, "name": "Test GPU",
                     "vram_total_mib": 24576, "vram_free_mib": 24576}]}
        path = os.path.join(self.tmp, "hardware.json")
        with open(path, "w", encoding="utf-8") as f:
            json.dump(info, f)
        os.environ["LOCAILITY_HARDWARE_JSON"] = path

    def write_config(self, cfg):
        paths.save_json(paths.config_path(), cfg)

    def read_config(self):
        return paths.load_json(paths.config_path(), {})

    def fx(self, name, data):
        with open(os.path.join(self.fx_dir, name), "w", encoding="utf-8") as f:
            json.dump(data, f)

    def search_fx(self, pipeline, sort, search, rows):
        self.fx("search_%s__%s__%s.json" % (pipeline or "none", sort, search or "none"), rows)

    def writing_search_fx(self, rows):
        for sort in ("downloads", "trendingScore"):
            self.search_fx("text-generation", sort, None, rows)

    def detail_fx(self, mid, d):
        self.fx("model_%s.json" % mid.replace("/", "_"), d)

    def hub_file(self, repo, rel, size):
        """Pretend the hub cache already holds repo/rel at the given byte size."""
        slug = os.path.join(self.hub, "models--" + repo.replace("/", "--"))
        full = os.path.join(slug, "snapshots", "abc123", rel)
        os.makedirs(os.path.dirname(full), exist_ok=True)
        with open(full, "wb") as f:
            f.truncate(size)
        return slug

    def run_find(self, *argv):
        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = llm_find.main(list(argv))
        return rc, buf.getvalue()

    def quiet(self, inside):
        """Force the quiet-hours verdict regardless of the wall clock."""
        return mock.patch.object(state, "in_window", return_value=inside)


# --------------------------------------------------------------------------- estimation (pure)

class TestFinderEstimate(unittest.TestCase):
    def test_parse_params_plain_name(self):
        p = fe.parse_params("org/model-7B", {})
        self.assertEqual(p, {"total_b": 7.0, "active_b": None, "moe": False})

    def test_parse_params_active_from_name(self):
        p = fe.parse_params("org/model-30B-A3B", {})
        self.assertEqual(p["total_b"], 30.0)
        self.assertEqual(p["active_b"], 3.0)
        self.assertTrue(p["moe"])

    def test_parse_params_moe_multiplier_name(self):
        p = fe.parse_params("org/mixtral-8x7B", {})
        self.assertEqual(p["total_b"], 56.0)
        self.assertTrue(p["moe"])

    def test_parse_params_total_from_gguf_meta(self):
        p = fe.parse_params("org/model", {"gguf": {"total": "14.2B"}})
        self.assertEqual(p["total_b"], 14.2)

    def test_parse_params_total_from_safetensors_meta(self):
        p = fe.parse_params("org/model", {"safetensors": {"total": 7_000_000_000}})
        self.assertEqual(p["total_b"], 7.0)

    def test_parse_params_active_from_config(self):
        meta = {"gguf": {"total": "56B"},
                "config": {"num_experts": 64, "num_experts_per_tok": 4}}
        p = fe.parse_params("org/model", meta)
        self.assertEqual(p["total_b"], 56.0)
        self.assertAlmostEqual(p["active_b"], 56.0 * 4 / 64 * 1.10)
        self.assertTrue(p["moe"])

    def test_estimate_params_method(self):
        est = fe.estimate(7.0, 4.85, 32768)
        weights = planner.weight_gib(7.0, 4.85)
        kv = planner.kv_gib(7.0, 32768, 1.0)
        self.assertEqual(est["method"], "params")
        self.assertAlmostEqual(est["weights_gib"], weights)
        self.assertAlmostEqual(est["total_gib"], weights * 1.05 + planner.OVERHEAD_GIB + kv)
        self.assertAlmostEqual(est["offload_vram_gib"], est["total_gib"])

    def test_estimate_file_size_method(self):
        est = fe.estimate(None, 4.85, 32768, file_bytes=4 * GIB)
        self.assertEqual(est["method"], "file-size")
        self.assertAlmostEqual(est["weights_gib"], 4.0)

    def test_estimate_needs_inputs(self):
        with self.assertRaises(ValueError):
            fe.estimate(None, 4.85, 32768)

    def test_estimate_moe_offload(self):
        est = fe.estimate(30.0, 4.85, 32768, active_b=3.0)
        full_weights = planner.weight_gib(30.0, 4.85)
        kv = planner.kv_gib(30.0, 32768, 1.0)
        expected = ((planner.weight_gib(3.0, 4.85) + 0.10 * full_weights) * 1.05
                    + planner.OVERHEAD_GIB + kv)
        self.assertLess(est["offload_vram_gib"], est["total_gib"])
        self.assertAlmostEqual(est["offload_vram_gib"], expected)

    def test_fit_smallest_slot(self):
        slots = [{"name": "big", "memory_gib": 64}, {"name": "small", "memory_gib": 8}]
        res = fe.fit({"total_gib": 7.0}, slots, 16.0)
        self.assertEqual(res["fits"], "slot")
        self.assertEqual(res["slot"], "small")

    def test_fit_unbounded_slot(self):
        res = fe.fit({"total_gib": 70.0}, [{"name": "any", "memory_gib": None}], 0.0)
        self.assertEqual(res["fits"], "slot")

    def test_fit_moe_offload(self):
        slots = [{"name": "small", "memory_gib": 12}]
        est = {"total_gib": 40.0, "offload_vram_gib": 12.0}
        res = fe.fit(est, slots, 40.0)
        self.assertEqual(res["fits"], "offload")
        self.assertEqual(res["slot"], "small")

    def test_fit_no(self):
        slots = [{"name": "small", "memory_gib": 8}]
        est = {"total_gib": 40.0, "offload_vram_gib": 12.0}
        res = fe.fit(est, slots, 5.0)
        self.assertEqual(res["fits"], "no")
        self.assertIsNone(res["slot"])


# --------------------------------------------------------------------------- quiet hours

class TestQuietHours(unittest.TestCase):
    def test_parse_window(self):
        self.assertEqual(state.parse_window("02:00-08:00"), (120, 480))

    def test_parse_window_bad(self):
        self.assertIsNone(state.parse_window("nonsense"))
        self.assertIsNone(state.parse_window("25:00-26:00"))

    def test_in_window_simple(self):
        spec = "02:00-08:00"
        self.assertTrue(state.in_window(datetime(2026, 1, 1, 2, 0), spec))
        self.assertTrue(state.in_window(datetime(2026, 1, 1, 7, 59), spec))
        self.assertFalse(state.in_window(datetime(2026, 1, 1, 8, 0), spec))
        self.assertFalse(state.in_window(datetime(2026, 1, 1, 12, 0), spec))

    def test_in_window_wraps_midnight(self):
        spec = "22:00-06:00"
        self.assertTrue(state.in_window(datetime(2026, 1, 1, 23, 0), spec))
        self.assertTrue(state.in_window(datetime(2026, 1, 1, 5, 59), spec))
        self.assertFalse(state.in_window(datetime(2026, 1, 1, 6, 0), spec))
        self.assertFalse(state.in_window(datetime(2026, 1, 1, 12, 0), spec))

    def test_in_window_all_day(self):
        self.assertTrue(state.in_window(datetime(2026, 1, 1, 13, 30), "02:00-02:00"))

    def test_in_window_bad_spec_is_closed(self):
        self.assertFalse(state.in_window(datetime(2026, 1, 1, 3, 0), "bad"))


# --------------------------------------------------------------------------- need / status / caps / installed

class TestFinderQueries(FinderTest):
    def setUp(self):
        super().setUp()
        # A bounded 8 GiB slot makes "fits" meaningful: small models fit, huge ones do not.
        self.write_config({"gateway": {"enabled": False},
                           "slots": [{"name": "small", "memory_gib": 8}]})
        rows = [
            srow("acme/tiny-7B", downloads=100, likes=10, last_modified="2026-12-01"),
            srow("acme/giant-400B", downloads=1_000_000, likes=50_000,
                 last_modified="2026-11-01"),
        ]
        self.writing_search_fx(rows)
        self.detail_fx("acme/tiny-7B", detail("acme/tiny-7B", [
            sibling("tiny-7B.Q4_K_M.gguf", 4 * GIB)]))
        self.detail_fx("acme/giant-400B", detail("acme/giant-400B", [
            sibling("giant-400B.Q4_K_M.gguf", 220 * GIB)]))

    def test_need_lists_candidates_ranked_fitting_first(self):
        rc, out = self.run_find("need", "writing", "--json")
        self.assertEqual(rc, 0)
        data = json.loads(out)
        self.assertEqual(data["resolved"], ["writing"])
        self.assertEqual(data["covered"]["writing"], [])
        rows = data["candidates"]["writing"]
        ids = [r["id"] for r in rows]
        self.assertIn("acme/tiny-7B", ids)
        self.assertIn("acme/giant-400B", ids)
        # The fitting small model outranks the popular-but-huge one.
        self.assertLess(ids.index("acme/tiny-7B"), ids.index("acme/giant-400B"))
        tiny = next(r for r in rows if r["id"] == "acme/tiny-7B")
        self.assertEqual(tiny["fit"]["fits"], "slot")
        giant = next(r for r in rows if r["id"] == "acme/giant-400B")
        self.assertEqual(giant["fit"]["fits"], "no")

    def test_need_max_gb_flips_the_fit_verdict(self):
        rc, out = self.run_find("need", "writing", "--max-gb", "3", "--json")
        self.assertEqual(rc, 0)
        rows = json.loads(out)["candidates"]["writing"]
        tiny = next(r for r in rows if r["id"] == "acme/tiny-7B")
        self.assertTrue(tiny["too_big"])
        self.assertFalse(tiny["vram_ok"])

    def test_need_unknown_workload_is_usage_error(self):
        rc, _ = self.run_find("need", "underwater-basket-weaving", "--json")
        self.assertEqual(rc, 2)

    def test_need_covered_by_installed_model_skips_search(self):
        self.write_config({"gateway": {"enabled": False}, "models": {
            "tiny-7B": {"source": "acme/tiny-7B:Q4_K_M", "roles": ["writing"]}}})
        os.makedirs(os.path.join(self.hub, "models--acme--tiny-7B"))
        rc, out = self.run_find("need", "writing", "--json")
        self.assertEqual(rc, 0)
        data = json.loads(out)
        self.assertEqual(data["covered"]["writing"], ["tiny-7B"])
        self.assertEqual(data["candidates"], {})
        # --all searches anyway.
        rc, out = self.run_find("need", "writing", "--all", "--json")
        self.assertEqual(rc, 0)
        self.assertIn("writing", json.loads(out)["candidates"])

    def test_status_json(self):
        rc, out = self.run_find("status", "--json")
        self.assertEqual(rc, 0)
        data = json.loads(out)
        for key in ("memory_budget_gib", "disk_free_gib", "usable_disk_gib", "slots",
                    "quiet_hours", "download_running", "local_time"):
            self.assertIn(key, data)

    def test_installed_empty(self):
        rc, out = self.run_find("installed", "--json")
        self.assertEqual(rc, 0)
        self.assertEqual(json.loads(out), [])

    def test_installed_lists_models_and_tools(self):
        self.write_config({"gateway": {"enabled": False}, "models": {
            "tiny-7b": {"source": "acme/tiny-7B:Q4_K_M", "roles": ["writing"]}},
            "tools": {"stemmer": {"model_repo": "acme/stemmer", "capabilities": ["stem-separation"],
                                  "venv": os.path.join(self.state_dir, "tools", "stemmer"),
                                  "run": "echo hi"}}})
        os.makedirs(os.path.join(self.hub, "models--acme--tiny-7B"))
        rc, out = self.run_find("installed", "--json")
        self.assertEqual(rc, 0)
        rows = {r["name"]: r for r in json.loads(out)}
        self.assertTrue(rows["tiny-7b"]["installed"])
        self.assertIn("writing", rows["tiny-7b"]["capabilities"])
        self.assertFalse(rows["stemmer"]["installed"])  # venv does not exist

    def test_caps_lists_catalog(self):
        rc, out = self.run_find("caps", "--json")
        self.assertEqual(rc, 0)
        names = {r["name"] for r in json.loads(out)}
        self.assertIn("writing", names)
        self.assertIn("code", names)
        self.assertIn("stem-separation", names)

    def test_gated_repo_excluded_by_default(self):
        self.writing_search_fx([srow("acme/gated-7B", downloads=5, gated=True)])
        self.detail_fx("acme/gated-7B", detail("acme/gated-7B", [
            sibling("gated-7B.Q4_K_M.gguf", 4 * GIB)], gated=True))
        rc, out = self.run_find("need", "writing", "--json")
        self.assertEqual(rc, 0)
        self.assertEqual(json.loads(out)["candidates"]["writing"], [])
        rc, out = self.run_find("need", "writing", "--gated", "--json")
        rows = json.loads(out)["candidates"]["writing"]
        self.assertEqual([r["id"] for r in rows], ["acme/gated-7B"])


# --------------------------------------------------------------------------- ranking and quant pick (pure)

class TestRanking(unittest.TestCase):
    def test_recency_decay(self):
        now = datetime(2026, 12, 1)
        self.assertGreaterEqual(llm_find.recency_score("2026-11-30", now),
                                llm_find.recency_score("2026-06-01", now))
        self.assertGreaterEqual(llm_find.recency_score("2026-11-30", now),
                                llm_find.recency_score("2020-01-01", now))
        self.assertEqual(llm_find.recency_score("not-a-date", now), 0.3)

    def test_popularity_log_scale(self):
        self.assertAlmostEqual(llm_find.popularity_score(0), 0.0)
        self.assertGreater(llm_find.popularity_score(1_000_000),
                           llm_find.popularity_score(100))
        self.assertLessEqual(llm_find.popularity_score(10 ** 20), 1.0)

    def test_rank_score_weights_fit_over_popularity(self):
        now = datetime(2026, 12, 14)
        fitting = {"fit": {"fits": "slot"}, "cap_score": 1.0, "downloads": 10,
                   "last_modified": "2026-12-01"}
        too_big = {"fit": {"fits": "no"}, "cap_score": 1.0, "downloads": 10 ** 9,
                   "last_modified": "2026-12-01"}
        self.assertGreater(llm_find.rank_score(fitting, now),
                           llm_find.rank_score(too_big, now))


class TestQuantPick(unittest.TestCase):
    def test_prefers_recommended_order(self):
        groups = {"Q8_0": 8 * GIB, "Q4_K_M": 4 * GIB}
        label, size, too_big = llm_find.pick_quant(groups, 16 * GIB)
        self.assertEqual(label, "Q4_K_M")
        self.assertEqual(size, 4 * GIB)
        self.assertFalse(too_big)

    def test_respects_budget(self):
        groups = {"Q8_0": 30 * GIB, "Q4_K_M": 4 * GIB}
        label, _size, _too_big = llm_find.pick_quant(groups, 8 * GIB)
        self.assertEqual(label, "Q4_K_M")

    def test_budget_too_small_flags_too_big(self):
        groups = {"Q4_K_M": 4 * GIB}
        label, _size, too_big = llm_find.pick_quant(groups, 1 * GIB)
        self.assertEqual(label, "Q4_K_M")
        self.assertTrue(too_big)

    def test_no_groups_returns_none(self):
        label, _size, _too_big = llm_find.pick_quant({}, 8 * GIB)
        self.assertIsNone(label)


# --------------------------------------------------------------------------- get: guards and dry run

class TestFinderGet(FinderTest):
    def setUp(self):
        super().setUp()
        self.detail_fx("acme/tiny-7B", detail("acme/tiny-7B", [
            sibling("tiny-7B.Q4_K_M.gguf", 4 * GIB),
            sibling("README.md", 2048),
        ]))

    def test_get_dry_run_exit_0(self):
        rc, out = self.run_find("get", "acme/tiny-7B", "--capability", "writing")
        self.assertEqual(rc, 0)
        self.assertIn("dry run", out.lower())
        # Nothing registered yet.
        self.assertEqual(self.read_config().get("models", {}), {})

    def test_get_unknown_repo_exit_3(self):
        rc, _ = self.run_find("get", "acme/nope", "--capability", "writing", "--download")
        self.assertEqual(rc, 3)

    def test_get_gated_repo_exit_3(self):
        self.detail_fx("acme/gated-7B", detail("acme/gated-7B", [
            sibling("g.Q4_K_M.gguf", 4 * GIB)], gated=True))
        rc, _ = self.run_find("get", "acme/gated-7B", "--capability", "writing", "--download")
        self.assertEqual(rc, 3)

    def test_get_name_taken_exit_8(self):
        # derive_name lowercases the repo basename, so the collision is "tiny-7b".
        self.write_config({"gateway": {"enabled": False}, "models": {
            "tiny-7b": {"source": "repo:Q4_K_M", "added_by": "hand"}}})
        rc, _ = self.run_find("get", "acme/tiny-7B", "--capability", "writing", "--download")
        self.assertEqual(rc, 8)

    def test_get_quant_too_big_exit_6(self):
        self.detail_fx("acme/huge-70B", detail("acme/huge-70B", [
            sibling("huge-70B.Q8_0.gguf", 80 * GIB)]))
        rc, _ = self.run_find("get", "acme/huge-70B", "--capability", "writing",
                              "--quant", "Q8_0", "--download", "--max-gb", "2")
        self.assertEqual(rc, 6)

    def test_get_disk_too_small_exit_5(self):
        self.detail_fx("acme/mid-14B", detail("acme/mid-14B", [
            sibling("mid-14B.Q4_K_M.gguf", 9 * GIB)]))
        # 10 GiB free with a 30 GiB margin leaves no usable disk.
        self.write_hardware(disk_free_gib=10)
        rc, _ = self.run_find("get", "acme/mid-14B", "--capability", "writing", "--download")
        self.assertEqual(rc, 5)

    def test_get_large_outside_quiet_hours_exit_7(self):
        self.detail_fx("acme/big-70B", detail("acme/big-70B", [
            sibling("big-70B.Q4_K_M.gguf", 40 * GIB)]))
        with self.quiet(False):
            rc, _ = self.run_find("get", "acme/big-70B", "--capability", "writing",
                                  "--download", "--max-gb", "64")
        self.assertEqual(rc, 7)

    def test_get_large_inside_quiet_hours_planned(self):
        self.detail_fx("acme/big-70B", detail("acme/big-70B", [
            sibling("big-70B.Q4_K_M.gguf", 40 * GIB)]))
        with self.quiet(True):
            rc, out = self.run_find("get", "acme/big-70B", "--capability", "writing",
                                    "--max-gb", "64")
        self.assertEqual(rc, 0)
        self.assertIn("inside", out)

    def test_get_large_now_flag_bypasses_quiet(self):
        self.detail_fx("acme/big-70B", detail("acme/big-70B", [
            sibling("big-70B.Q4_K_M.gguf", 40 * GIB)]))
        with self.quiet(False):
            rc, _ = self.run_find("get", "acme/big-70B", "--capability", "writing",
                                  "--now", "--max-gb", "64")
        self.assertEqual(rc, 0)

    def test_get_large_schedules(self):
        # 15 GiB file: large enough for the quiet-hours rule, small enough to fit the slot.
        self.detail_fx("acme/mid-14B", detail("acme/mid-14B", [
            sibling("mid-14B.Q8_0.gguf", 15 * GIB)]))
        with self.quiet(False):
            rc, out = self.run_find("get", "acme/mid-14B", "--capability", "writing",
                                    "--download", "--schedule")
        self.assertEqual(rc, 0, out)
        rc, out = self.run_find("pending", "--json")
        rows = json.loads(out)
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["model"], "mid-14b")
        self.assertEqual(rows[0]["state"], "pending")

    def test_schedule_refuses_model_that_fits_no_slot(self):
        # A 70B at Q4_K_M needs about 40 GiB plus KV cache: scheduling cannot fix that.
        self.detail_fx("acme/big-70B", detail("acme/big-70B", [
            sibling("big-70B.Q4_K_M.gguf", 40 * GIB)]))
        with self.quiet(False):
            rc, out = self.run_find("get", "acme/big-70B", "--capability", "writing",
                                    "--download", "--schedule")
        self.assertEqual(rc, 6)
        rc, out = self.run_find("pending", "--json")
        self.assertEqual(json.loads(out), [])

    def test_run_pending_outside_quiet_exit_7(self):
        actions = sys.modules["locaility.finder.actions"]
        actions.queue_pending({"repo": "acme/big-70B", "capability": "writing",
                               "kind": "gguf", "name": "big-70B", "quant": "Q4_K_M",
                               "files": ["big-70B.Q4_K_M.gguf"], "size_bytes": 40 * GIB,
                               "ctx": 32768, "pip": None, "python": "python3",
                               "run": None, "agent": None})
        with self.quiet(False):
            rc, _ = self.run_find("run-pending")
        self.assertEqual(rc, 7)

    def test_run_pending_force_runs(self):
        actions = sys.modules["locaility.finder.actions"]
        actions.queue_pending({"repo": "acme/big-70B", "capability": "writing",
                               "kind": "gguf", "name": "big-70B", "quant": "Q4_K_M",
                               "files": ["big-70B.Q4_K_M.gguf"], "size_bytes": 40 * GIB,
                               "ctx": 32768, "pip": None, "python": "python3",
                               "run": None, "agent": None})
        ran = []
        with mock.patch.object(commands, "_run",
                               side_effect=lambda cmd, **kw: ran.append(cmd) or 0):
            rc, out = self.run_find("run-pending", "--force")
        self.assertEqual(rc, 0)
        self.assertTrue(ran)
        self.assertIn("completed", out)
        # The row is marked done and leaves the pending view.
        con = actions.downloads_db()
        try:
            row = con.execute("SELECT state FROM downloads WHERE model='big-70B'").fetchone()
        finally:
            con.close()
        self.assertEqual(row[0], "done")
        rc, out = self.run_find("pending", "--json")
        self.assertEqual(json.loads(out), [])

    @unittest.skipIf(sys.platform == "win32", "fcntl.flock is POSIX-only")
    def test_lock_held_exit_4(self):
        os.makedirs(self.state_dir, exist_ok=True)
        fd = os.open(state.download_lock_path(), os.O_CREAT | os.O_RDWR)
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        self.addCleanup(os.close, fd)
        rc, _ = self.run_find("get", "acme/tiny-7B", "--capability", "writing", "--download")
        self.assertEqual(rc, 4)


# --------------------------------------------------------------------------- registration and remove

class TestFinderRegister(FinderTest):
    def setUp(self):
        super().setUp()
        self.detail_fx("acme/tiny-7B", detail("acme/tiny-7B", [
            sibling("tiny-7B.Q4_K_M.gguf", 4 * GIB),
            sibling("README.md", 2048)], gguf_total="7B"))
        self.hub_file("acme/tiny-7B", "tiny-7B.Q4_K_M.gguf", 4 * GIB)

    def test_register_gguf_writes_config(self):
        actions = sys.modules["locaility.finder.actions"]
        cfg = self.read_config()
        actions.register_gguf(cfg, "tiny-7B", "acme/tiny-7B", "Q4_K_M", 4 * GIB, "writing",
                              "2026-12-14", 32768, None)
        m = self.read_config()["models"]["tiny-7B"]
        self.assertEqual(m["source"], "acme/tiny-7B:Q4_K_M")
        self.assertEqual(m["added_by"], "llm-find")
        self.assertEqual(m["roles"], ["writing"])

    def test_full_get_download_registers(self):
        with mock.patch.object(commands, "_run", return_value=0), \
             mock.patch.object(commands, "notify_gateway"):
            rc, out = self.run_find("get", "acme/tiny-7B", "--capability", "writing",
                                    "--download", "--agent", "unittest")
        self.assertEqual(rc, 0)
        self.assertIn("registered", out)
        m = self.read_config()["models"]["tiny-7b"]
        self.assertEqual(m["added_by"], "llm-find")
        self.assertEqual(m["source"], "acme/tiny-7B:Q4_K_M")
        # A config backup was made before the first write.
        backups = [n for n in os.listdir(self.state_dir) if n.startswith("config.json.bak-")]
        self.assertEqual(len(backups), 1)
        # The download log was appended.
        self.assertTrue(os.path.exists(os.path.join(self.state_dir, "downloads.jsonl")))

    def test_get_verification_failure_exit_9(self):
        # The hub cache lacks the weights: verification must fail before registration.
        shutil.rmtree(os.path.join(self.hub, "models--acme--tiny-7B"), ignore_errors=True)
        with mock.patch.object(commands, "_run", return_value=0), \
             mock.patch.object(commands, "notify_gateway"):
            rc, _ = self.run_find("get", "acme/tiny-7B", "--capability", "writing", "--download")
        self.assertEqual(rc, 9)
        self.assertEqual(self.read_config().get("models", {}), {})

    def test_remove_dry_run_default(self):
        self.write_config({"gateway": {"enabled": False}, "models": {
            "tiny-7B": {"source": "acme/tiny-7B:Q4_K_M", "added_by": "llm-find"}}})
        rc, out = self.run_find("remove", "tiny-7B")
        self.assertEqual(rc, 0)
        self.assertIn("dry run", out.lower())
        self.assertIn("tiny-7B", self.read_config()["models"])

    def test_remove_yes(self):
        self.write_config({"gateway": {"enabled": False}, "models": {
            "tiny-7B": {"source": "acme/tiny-7B:Q4_K_M", "added_by": "llm-find"},
            "keep-me": {"source": "x/y", "added_by": "hand"}}})
        with mock.patch.object(commands, "notify_gateway"):
            rc, _ = self.run_find("remove", "tiny-7B", "--yes")
        self.assertEqual(rc, 0)
        models = self.read_config()["models"]
        self.assertNotIn("tiny-7B", models)
        self.assertIn("keep-me", models)

    def test_remove_refuses_non_llm_find_entry(self):
        self.write_config({"gateway": {"enabled": False}, "models": {
            "handmade": {"source": "x/y", "added_by": "hand"}}})
        rc, _ = self.run_find("remove", "handmade", "--yes")
        self.assertEqual(rc, 8)
        self.assertIn("handmade", self.read_config()["models"])

    def test_remove_unknown_exit_2(self):
        self.write_config({"gateway": {"enabled": False}})
        rc, _ = self.run_find("remove", "ghost", "--yes")
        self.assertEqual(rc, 2)

    def test_remove_keeps_hub_cache_when_shared(self):
        self.write_config({"gateway": {"enabled": False}, "models": {
            "tiny-7B": {"source": "acme/tiny-7B:Q4_K_M", "added_by": "llm-find"},
            "tiny-7B-alt": {"source": "acme/tiny-7B:Q8_0", "added_by": "llm-find"}}})
        with mock.patch.object(commands, "notify_gateway"):
            rc, out = self.run_find("remove", "tiny-7B", "--yes")
        self.assertEqual(rc, 0)
        self.assertIn("keep", out)
        self.assertTrue(os.path.isdir(os.path.join(self.hub, "models--acme--tiny-7B")))


if __name__ == "__main__":
    unittest.main()
