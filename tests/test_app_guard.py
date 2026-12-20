# tests/test_app_guard.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""App-aware resource reservation (issue #22; parity with the Rust
app_guard/resources/selector tests)."""
import json
import os
import shutil
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "src"))

from locaility import app_guard, app_identity, resources, selector  # noqa: E402


def proc(pid, name, cmdline, rss):
    return app_guard.ProcInfo(pid=pid, name=name, cmdline=cmdline, rss_gib=rss)


class AppGuardCoreTests(unittest.TestCase):
    """The pure assessment core (no env, no state dir)."""

    def test_defaults_cover_common_apps(self):
        profiles = app_guard.builtin_profiles()
        names = [p.name for p in profiles]
        for expected in ("blender", "godot", "unity", "unreal", "krita", "gimp",
                         "davinci-resolve", "houdini", "obs", "kdenlive",
                         "inkscape", "darktable"):
            self.assertIn(expected, names, "missing default profile %s" % expected)
        blender = next(p for p in profiles if p.name == "blender")
        self.assertAlmostEqual(blender.gui_export_multiplier, 1.5)
        self.assertTrue(blender.enabled)

    def test_idle_when_nothing_matches(self):
        a = app_guard.assess_with(app_guard.builtin_profiles(),
                                  [proc(1, "bash", "/bin/bash", 0.1),
                                   proc(2, "llama-server", "server", 1.0)], True)
        self.assertEqual(a.detected, [])
        self.assertEqual(a.extra_ram_gib, 0.0)
        self.assertEqual(a.extra_vram_gib, 0.0)
        self.assertIsNone(a.max_slots_cap)
        self.assertFalse(a.defer_heavy_jobs)
        self.assertIsNone(a.reason)

    def test_idle_when_process_list_empty(self):
        a = app_guard.assess_with(app_guard.builtin_profiles(), [], True)
        self.assertEqual(a.detected, [])
        self.assertIsNone(a.max_slots_cap)

    def test_active_app_uses_base_reservation(self):
        a = app_guard.assess_with(app_guard.builtin_profiles(),
                                  [proc(1, "blender", "/usr/bin/blender", 2.0)], True)
        self.assertEqual(len(a.detected), 1)
        self.assertEqual(a.detected[0].phase, "active")
        self.assertAlmostEqual(a.detected[0].ram_gib, 4.0)  # base, above the 2.0 rss
        self.assertAlmostEqual(a.detected[0].vram_gib, 2.0)
        self.assertEqual(a.max_slots_cap, 1)
        self.assertFalse(a.defer_heavy_jobs)
        self.assertTrue(a.reason.startswith("blender (active"))

    def test_active_app_never_below_observed_rss(self):
        a = app_guard.assess_with(app_guard.builtin_profiles(),
                                  [proc(1, "krita", "/usr/bin/krita", 5.5)], True)
        # Observed RSS rounds up to whole GiB, so it never churns the
        # dashboard snapshot with small fluctuations.
        self.assertAlmostEqual(a.detected[0].ram_gib, 6.0)

    def test_cli_export_uses_export_numbers_without_multiplier(self):
        a = app_guard.assess_with(app_guard.builtin_profiles(),
                                  [proc(1, "blender", "blender -b scene.blend --render-frame 5", 3.0)],
                                  True)
        self.assertEqual(a.detected[0].phase, "cli_export")
        self.assertAlmostEqual(a.detected[0].ram_gib, 10.0)
        self.assertAlmostEqual(a.detected[0].vram_gib, 6.0)

    def test_gui_export_gets_the_multiplier_and_defers(self):
        a = app_guard.assess_with(app_guard.builtin_profiles(),
                                  [proc(1, "blender", "blender --export-film out.mp4", 6.0)], True)
        self.assertEqual(a.detected[0].phase, "gui_export")
        self.assertAlmostEqual(a.detected[0].ram_gib, 15.0)  # 10.0 * 1.5
        self.assertAlmostEqual(a.detected[0].vram_gib, 9.0)  # 6.0 * 1.5
        self.assertTrue(a.defer_heavy_jobs)
        self.assertEqual(a.max_slots_cap, 0)

    def test_godot_export_release_and_headless(self):
        a = app_guard.assess_with(app_guard.builtin_profiles(),
                                  [proc(1, "godot", "godot --headless --export-release Web index.html", 2.0)],
                                  True)
        self.assertEqual(a.detected[0].phase, "cli_export")
        self.assertAlmostEqual(a.detected[0].ram_gib, 6.0)

    def test_unity_batchmode_is_cli_export(self):
        a = app_guard.assess_with(app_guard.builtin_profiles(),
                                  [proc(1, "Unity", "Unity -batchmode -quit -executeMethod Build.Run", 9.0)],
                                  True)
        self.assertEqual(a.detected[0].phase, "cli_export")
        self.assertAlmostEqual(a.detected[0].ram_gib, 16.0)

    def test_multi_app_sums_and_reason_lists_both(self):
        a = app_guard.assess_with(app_guard.builtin_profiles(),
                                  [proc(1, "blender", "blender", 3.0),
                                   proc(2, "krita", "krita", 4.0)], True)
        self.assertEqual(len(a.detected), 2)
        # blender 4.0 + krita max(3.0, 4.0)
        self.assertAlmostEqual(a.extra_ram_gib, 8.0)
        self.assertAlmostEqual(a.extra_vram_gib, 3.0)
        self.assertIn("blender", a.reason)
        self.assertIn("krita", a.reason)

    def test_app_aware_false_disables_everything(self):
        a = app_guard.assess_with(app_guard.builtin_profiles(),
                                  [proc(1, "blender", "blender", 3.0)], False)
        self.assertFalse(a.app_aware)
        self.assertEqual(a.detected, [])
        self.assertIsNone(a.max_slots_cap)
        self.assertIsNone(a.reason)

    def test_user_profile_overrides_builtin_by_name(self):
        user = [{"name": "blender", "match_names": ["blender"], "ram_gib": 2.0,
                 "vram_gib": 1.0, "export_ram_gib": 4.0, "export_vram_gib": 2.0,
                 "gui_export_multiplier": 1.5, "export_args": ["--render"],
                 "cli_flags": ["-b"]}]
        profiles = app_guard.effective_profiles(app_guard.builtin_profiles(), user)
        blender = next(p for p in profiles if p.name == "blender")
        self.assertAlmostEqual(blender.ram_gib, 2.0)
        self.assertEqual(len(profiles), len(app_guard.builtin_profiles()))

    def test_user_profile_disabled_and_added(self):
        user = [{"name": "blender", "enabled": False},
                {"name": "my-renderer", "match_names": ["myrenderer"], "ram_gib": 1.0,
                 "vram_gib": 0.5, "export_ram_gib": 2.0, "export_vram_gib": 1.0,
                 "gui_export_multiplier": 1.5, "export_args": ["--run"], "cli_flags": []}]
        profiles = app_guard.effective_profiles(app_guard.builtin_profiles(), user)
        blender = next(p for p in profiles if p.name == "blender")
        self.assertFalse(blender.enabled)
        mine = next(p for p in profiles if p.name == "my-renderer")
        self.assertTrue(mine.enabled)
        a = app_guard.assess_with(profiles,
                                  [proc(1, "blender", "blender", 3.0),
                                   proc(2, "myrenderer", "myrenderer --run", 2.0)], True)
        self.assertEqual(len(a.detected), 1)
        self.assertEqual(a.detected[0].name, "my-renderer")

    def test_malformed_user_entry_keeps_builtin(self):
        profiles = app_guard.effective_profiles(app_guard.builtin_profiles(),
                                                [{"name": 5}])
        self.assertEqual(len(profiles), len(app_guard.builtin_profiles()))

    def test_assessment_fields_drive_cap_and_budget(self):
        # A headless (cli) export stays under the VRAM defer threshold, so it
        # caps heavy jobs at one slot instead of deferring them entirely.
        a = app_guard.assess_with(app_guard.builtin_profiles(),
                                  [proc(1, "blender", "blender -b --render", 3.0)], True)
        self.assertEqual(a.max_slots_cap, 1)
        self.assertFalse(a.defer_heavy_jobs)
        self.assertGreater(a.extra_ram_gib + a.extra_vram_gib, 0.0)
        idle = app_guard.AppAssessment.idle()
        self.assertIsNone(idle.max_slots_cap)
        self.assertFalse(idle.defer_heavy_jobs)
        self.assertEqual(idle.extra_ram_gib + idle.extra_vram_gib, 0.0)

class AppGuardEnvTests(unittest.TestCase):
    """Env-driven paths: the process-scan injection, the reserve gate, the
    /admin/resources + WS snapshot payload, and the selector's app budget.
    Pins LOCAILITY_TEST_PROCESSES and LOCAILITY_STATE (empty temp dir, so the
    builtin profiles and app_aware=true apply) and removes the skip-reserve
    env so the gate is deterministic."""

    ENV_KEYS = ("LOCAILITY_TEST_PROCESSES", "LOCAILITY_STATE", "LOCAILITY_SKIP_RESERVE_CHECK")

    def setUp(self):
        self._saved = {k: os.environ.get(k) for k in self.ENV_KEYS}
        self._state = tempfile.mkdtemp(prefix="locaility-appguard-test-")
        os.environ["LOCAILITY_STATE"] = self._state
        os.environ.pop("LOCAILITY_SKIP_RESERVE_CHECK", None)
        os.environ["LOCAILITY_TEST_PROCESSES"] = "[]"

    def tearDown(self):
        for k, v in self._saved.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v
        shutil.rmtree(self._state, ignore_errors=True)

    def _set_procs(self, procs_json):
        os.environ["LOCAILITY_TEST_PROCESSES"] = procs_json

    def _write_config(self, obj):
        with open(os.path.join(self._state, "config.json"), "w", encoding="utf-8") as f:
            json.dump(obj, f)

    def test_test_env_var_scan_is_deterministic(self):
        self._set_procs('[{"pid":1,"name":"blender","cmdline":"blender","rss_gib":2.0}, '
                        '{"bogus": true}]')
        procs = app_guard.scan_processes()
        self.assertEqual(len(procs), 1)
        self.assertEqual(procs[0].name, "blender")

    def test_check_load_app_guard_reason(self):
        self._set_procs('[{"pid":1,"name":"blender","cmdline":"blender","rss_gib":3.0}]')
        # A need no machine can satisfy: the RAM check must fail and name the
        # app guard. (On a host without /proc/meminfo the check is skipped.)
        err = resources.check_load(1e9)
        if err is not None:
            self.assertIn("app guard: blender (active", err)
            self.assertIn("held by apps", err)

    def test_check_load_no_apps_keeps_plain_message(self):
        err = resources.check_load(1e9)
        if err is not None:
            self.assertIn("resource reserve", err)
            self.assertNotIn("app guard", err)

    def test_snapshot_reports_preset_and_apps(self):
        self._set_procs('[{"pid":1,"name":"blender","cmdline":"blender","rss_gib":3.0}]')
        self._write_config({"resources": {"preset": "dedicated"}})
        snap = resources.snapshot()
        self.assertEqual(snap["preset"], "dedicated")
        app = snap["app_assessment"]
        self.assertTrue(app["app_aware"])
        self.assertAlmostEqual(app["extra_ram_gib"], 4.0)
        self.assertAlmostEqual(app["extra_vram_gib"], 2.0)
        self.assertEqual(app["max_slots_cap"], 1)
        self.assertFalse(app["defer_heavy_jobs"])
        self.assertIn("blender (active", app["reason"])

    def test_snapshot_gui_export_defers_heavy_jobs(self):
        self._set_procs('[{"pid":1,"name":"blender","cmdline":"blender --export-film out.mp4",'
                        '"rss_gib":6.0}]')
        app = resources.snapshot()["app_assessment"]
        self.assertTrue(app["defer_heavy_jobs"])
        self.assertEqual(app["max_slots_cap"], 0)

    def test_snapshot_idle_without_apps(self):
        app = resources.snapshot()["app_assessment"]
        self.assertEqual(app["extra_ram_gib"], 0.0)
        self.assertEqual(app["extra_vram_gib"], 0.0)
        self.assertIsNone(app["max_slots_cap"])
        self.assertFalse(app["defer_heavy_jobs"])
        self.assertIsNone(app["reason"])

    def test_assess_from_state_app_aware_false_from_config(self):
        self._set_procs('[{"pid":1,"name":"blender","cmdline":"blender","rss_gib":3.0}]')
        self._write_config({"resources": {"app_aware": False}})
        a = app_guard.assess_from_state()
        self.assertFalse(a.app_aware)
        self.assertEqual(a.detected, [])
        self.assertIsNone(a.max_slots_cap)
        self.assertIsNone(a.reason)

    def test_assess_from_state_user_profiles(self):
        self._set_procs('[{"pid":1,"name":"blender","cmdline":"blender","rss_gib":1.0}]')
        self._write_config({"resources": {"app_profiles": [
            {"name": "blender", "match_names": ["blender"], "ram_gib": 2.0, "vram_gib": 1.0}]}})
        a = app_guard.assess_from_state()
        self.assertEqual(len(a.detected), 1)
        self.assertAlmostEqual(a.detected[0].ram_gib, 2.0)
        self.assertAlmostEqual(a.extra_vram_gib, 1.0)

    def _sel_cfg(self):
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

    def _sel_slots(self):
        return [{"name": "slot1", "memory_gib": 20.4, "model": None, "state": "ready"}]

    def test_app_guard_budget_downsizes_and_annotates(self):
        self._set_procs('[{"pid":1,"name":"blender","cmdline":"blender","rss_gib":2.0}]')
        pick = selector.select_model(self._sel_cfg(), self._sel_slots(), task="code",
                                     require_downloaded=False)
        # Active Blender holds 2.0 GiB VRAM, so the budget drops to 18.4 GiB and
        # the 18.5 GiB model no longer fits; the selector downsizes and the
        # reason explains the reduction.
        self.assertEqual(pick["model"], "small-7b")
        self.assertIn("app guard: budget reduced to 18.4 GiB VRAM", pick["reason"])
        self.assertIn("blender (active", pick["reason"])

    def test_no_apps_keeps_large_model(self):
        pick = selector.select_model(self._sel_cfg(), self._sel_slots(), task="code",
                                     require_downloaded=False)
        # No heavy app: the full 20.4 GiB slot is the budget, so the 18.5 GiB
        # large model wins and no app-guard note is added.
        self.assertEqual(pick["model"], "qwen4")
        self.assertNotIn("app guard", pick["reason"])

    def test_explicit_memory_budget_filters_without_app_note(self):
        pick = selector.select_model(self._sel_cfg(), self._sel_slots(), task="code",
                                     require_downloaded=False, memory_budget_gib=10.0)
        # An explicit budget overrides the app-guard derivation: the 18.5 GiB
        # model is filtered out, but since this budget was not derived from an
        # app scan, no app-guard note is appended.
        self.assertEqual(pick["model"], "small-7b")
        self.assertNotIn("app guard", pick["reason"])


class AppIdentityTests(unittest.TestCase):
    """Issue #37: token-boundary matching, OS reference lookup, and disk cache."""

    ENV_KEYS = ("LOCAILITY_DISABLE_PKG_LOOKUP", "XDG_DATA_DIRS")

    def setUp(self):
        self._saved = {k: os.environ.get(k) for k in self.ENV_KEYS}
        os.environ["LOCAILITY_DISABLE_PKG_LOOKUP"] = "1"
        self._tmp = tempfile.mkdtemp(prefix="locaility-identity-test-")

    def tearDown(self):
        for k, v in self._saved.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v
        shutil.rmtree(self._tmp, ignore_errors=True)

    def test_systemd_resolve_and_obsidian_do_not_false_trigger(self):
        profiles = app_guard.builtin_profiles()
        procs = [
            app_guard.ProcInfo(
                pid=1247,
                name="systemd-resolve",
                cmdline="/usr/lib/systemd/systemd-resolved",
                rss_gib=0.02,
                exe_path="/usr/lib/systemd/systemd-resolved",
            ),
            app_guard.ProcInfo(
                pid=2001,
                name="obsidian",
                cmdline="/usr/bin/obsidian",
                rss_gib=0.5,
                exe_path="/usr/bin/obsidian",
            ),
            app_guard.ProcInfo(
                pid=2002,
                name="resolve",
                cmdline="/usr/lib/systemd/systemd-resolved",
                rss_gib=0.02,
                exe_path="/usr/lib/systemd/systemd-resolved",
            ),
            app_guard.ProcInfo(
                pid=2003,
                name="blobs",
                cmdline="/usr/bin/blobs",
                rss_gib=0.1,
                exe_path=None,
            ),
        ]
        a = app_guard.assess_with(profiles, procs, True)
        self.assertEqual(a.detected, [])
        self.assertIsNone(a.reason)

    def test_token_boundary_matches_real_binaries_and_versions(self):
        profiles = app_guard.builtin_profiles()
        for name, expected in (
            ("resolve", "davinci-resolve"),
            ("Resolve.exe", "davinci-resolve"),
            ("obs", "obs"),
            ("obs-studio", "obs"),
            ("blender-4.3", "blender"),
            ("gimp-2.10", "gimp"),
            ("godot4", "godot"),
        ):
            a = app_guard.assess_with(profiles, [proc(1, name, name, 1.0)], True)
            self.assertEqual(len(a.detected), 1, "expected match for %s" % name)
            self.assertEqual(a.detected[0].name, expected)

    def test_desktop_lookup_cache_version_and_unrelated_rejection(self):
        apps_dir = os.path.join(self._tmp, "share", "applications")
        os.makedirs(apps_dir, exist_ok=True)
        blender_bin = os.path.join(self._tmp, "blender")
        with open(blender_bin, "wb") as f:
            f.write(b"fake-blender-bin")
        with open(os.path.join(apps_dir, "blender.desktop"), "w", encoding="utf-8") as f:
            f.write(
                "[Desktop Entry]\n"
                "Name=Blender\n"
                "Comment=3D modeling, animation, rendering and post-production\n"
                "Exec=%s %%f\n"
                "Categories=Graphics;3DGraphics;\n"
                "X-AppImage-Version=4.3.2\n" % blender_bin
            )

        fake_resolve = os.path.join(self._tmp, "resolve")
        with open(fake_resolve, "wb") as f:
            f.write(b"fake-dns-helper")
        with open(os.path.join(apps_dir, "dns.desktop"), "w", encoding="utf-8") as f:
            f.write(
                "[Desktop Entry]\n"
                "Name=DNS Stub Helper\n"
                "Comment=Local network name tool\n"
                "Exec=%s\n"
                "Categories=Network;System;\n" % fake_resolve
            )

        os.environ["XDG_DATA_DIRS"] = os.path.join(self._tmp, "share")
        state_dir = os.path.join(self._tmp, "state")
        cache = app_identity.IdentityCache.open(state_dir)
        profiles = app_guard.builtin_profiles()
        procs = [
            app_guard.ProcInfo(pid=10, name="blender", cmdline=blender_bin,
                               rss_gib=2.0, exe_path=blender_bin),
            app_guard.ProcInfo(pid=11, name="resolve", cmdline=fake_resolve,
                               rss_gib=0.1, exe_path=fake_resolve),
        ]
        a = app_guard.assess_with_cache(profiles, procs, True, cache=cache)
        self.assertEqual(len(a.detected), 1)
        self.assertEqual(a.detected[0].name, "blender")
        self.assertEqual(a.detected[0].version, "4.3.2")
        self.assertEqual(a.detected[0].app_name, "Blender")
        self.assertEqual(a.detected[0].identity_source, "desktop")
        self.assertIn("blender (active, v4.3.2:", a.reason)

        # Reload cache from disk and confirm persistence even after desktop file removed.
        os.remove(os.path.join(apps_dir, "blender.desktop"))
        reloaded = app_identity.IdentityCache.open(state_dir)
        cached = reloaded.lookup(blender_bin)
        self.assertIsNotNone(cached)
        self.assertEqual(cached.version, "4.3.2")
        self.assertEqual(cached.app_name, "Blender")

        # Updating the binary invalidates the cached signature automatically.
        with open(blender_bin, "wb") as f:
            f.write(b"updated-blender-binary-with-new-size")
        invalidated = reloaded.lookup(blender_bin)
        self.assertIsNotNone(invalidated)
        self.assertIsNone(invalidated.version)

    def test_macos_plist_parser_extracts_name_and_version(self):
        app_root = os.path.join(self._tmp, "Blender.app", "Contents")
        macos_dir = os.path.join(app_root, "MacOS")
        os.makedirs(macos_dir, exist_ok=True)
        exe_path = os.path.join(macos_dir, "Blender")
        with open(exe_path, "wb") as f:
            f.write(b"macho")
        with open(os.path.join(app_root, "Info.plist"), "w", encoding="utf-8") as f:
            f.write(
                '<?xml version="1.0" encoding="UTF-8"?>\n'
                '<plist version="1.0"><dict>\n'
                '  <key>CFBundleName</key><string>Blender</string>\n'
                '  <key>CFBundleIdentifier</key><string>org.blenderfoundation.blender</string>\n'
                '  <key>CFBundleShortVersionString</key><string>4.2.1</string>\n'
                '</dict></plist>\n'
            )
        ident = app_identity.parse_macos_plist(exe_path)
        self.assertIsNotNone(ident)
        self.assertEqual(ident.app_name, "Blender")
        self.assertEqual(ident.package, "org.blenderfoundation.blender")
        self.assertEqual(ident.version, "4.2.1")
        self.assertEqual(ident.source, "plist")

    def test_base_name_handles_both_separators_on_any_os(self):
        self.assertEqual(app_identity._base_name(r"C:\Program Files\App\app.exe"), "app.exe")
        self.assertEqual(app_identity._base_name("/usr/bin/firefox"), "firefox")
        self.assertEqual(app_identity._base_name(r"C:\Users\me"), "me")
        self.assertEqual(app_identity._base_name("plain"), "plain")

    def test_system_service_path_normalizes_backslashes(self):
        self.assertTrue(app_identity.is_system_service_path(r"C:\opt\usr\lib\systemd\helper"))
        self.assertFalse(app_identity.is_system_service_path(r"C:\Users\me\apps\obs.exe"))

    def test_macos_plist_resolves_with_mixed_separators(self):
        app_root = os.path.join(self._tmp, "Blender.app", "Contents")
        macos_dir = os.path.join(app_root, "MacOS")
        os.makedirs(macos_dir, exist_ok=True)
        exe_path = os.path.join(macos_dir, "Blender")
        with open(exe_path, "wb") as f:
            f.write(b"macho")
        with open(os.path.join(app_root, "Info.plist"), "w", encoding="utf-8") as f:
            f.write(
                '<?xml version="1.0" encoding="UTF-8"?>\n'
                '<plist version="1.0"><dict>\n'
                '  <key>CFBundleName</key><string>Blender</string>\n'
                '  <key>CFBundleShortVersionString</key><string>4.2.1</string>\n'
                '</dict></plist>\n'
            )
        # Windows-style tail (backslashes after .app) must still resolve: the
        # marker is found via normalization and app_dir is sliced from the
        # original path so os.path.join builds a valid plist path.
        mixed = exe_path.replace("/Contents", "\\Contents").replace("/MacOS", "\\MacOS")
        ident = app_identity.parse_macos_plist(mixed)
        self.assertIsNotNone(ident)
        self.assertEqual(ident.app_name, "Blender")
        self.assertEqual(ident.version, "4.2.1")
        self.assertEqual(ident.exe_path, mixed)
        self.assertIsNone(app_identity.parse_macos_plist(r"C:\Windows\notepad.exe"))

    def test_exec_matches_compares_base_names_case_insensitively(self):
        self.assertTrue(
            app_identity._exec_matches(r"C:\Apps\App.EXE", r"C:\apps\app.exe", "app.exe")
        )
        self.assertFalse(app_identity._exec_matches("other.exe", r"C:\apps\app.exe", "app.exe"))
        self.assertFalse(app_identity._exec_matches(None, r"C:\apps\app.exe", "app.exe"))

    def test_extract_exec_command_skips_env_and_keeps_quoted_paths(self):
        cmd = app_identity._extract_exec_command('env FOO=bar "/usr/bin/my app" --flag')
        self.assertEqual(cmd, "/usr/bin/my app")
        # Ensure stripping quotes works on both POSIX and NT mode (shlex.split posix=False)
        orig_os_name = os.name
        try:
            os.name = "nt"
            nt_cmd = app_identity._extract_exec_command('env FOO=bar "/usr/bin/my app" --flag')
            self.assertEqual(nt_cmd, "/usr/bin/my app")
            win_cmd = app_identity._extract_exec_command(r'env FOO=bar "C:\Program Files\my app.exe" --flag')
            self.assertEqual(win_cmd, r"C:\Program Files\my app.exe")
        finally:
            os.name = orig_os_name

    def test_default_desktop_dirs_split_on_os_pathsep(self):
        share_dir = os.path.join(self._tmp, "share")
        os.environ["XDG_DATA_DIRS"] = os.pathsep.join([share_dir, "/usr/share"])
        dirs = app_identity._default_desktop_dirs()
        self.assertIn(os.path.join(share_dir, "applications"), dirs)
        self.assertIn("/usr/share/applications", dirs)


if __name__ == "__main__":
    unittest.main()
