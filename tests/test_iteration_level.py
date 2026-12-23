# tests/test_iteration_level.py
"""Iteration level tests: render_level, normalize_level, CLI flags, and the
rules file rendered per level. Fake HOME and temp projects only; no network."""

import contextlib
import io
import json
import os
import shutil
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))

from locaility import cli, paths, rules_render  # noqa: E402

GIB = 1024 ** 3
FAKE_HW = {
    "os": "linux", "arch": "x86_64", "cpu": "Test CPU", "cpu_count": 16,
    "ram_total_bytes": 64 * GIB, "ram_available_bytes": 48 * GIB,
    "gpus": [{"vendor": "nvidia", "index": 0, "name": "Test GPU", "vram_total_mib": 24576, "vram_free_mib": 24000}],
    "disk_free_bytes": 500 * GIB,
}

SYNTH = """# Rules

## Iteration

<!-- level:single -->
- Single: one local draft, then the cloud review.
<!-- /level -->

<!-- level:iterate -->
- Iterate: fix locally until clean, cap {max_rounds}.
- Cap send-backs at {max_send_backs} per prompt.
<!-- /level -->

<!-- level:local-only -->
- Local-only: local does everything.
<!-- /level -->

## More

Keep going.
"""

# Marker wording unique to each variant of the real rules file.
REAL_MARKERS = {
    "single": "one local first draft, then send the draft (or a diff) to the cloud model",
    "iterate": "the local model keeps fixing its own output until it compiles or builds",
    "local-only": "Local models do all of the work",
}

# Labels used by the SYNTH variants, unique per variant.
SYNTH_LABEL = {"single": "Single", "iterate": "Iterate", "local-only": "Local-only"}


class RenderLevelTests(unittest.TestCase):
    def test_each_level_keeps_only_its_wording(self):
        for level in rules_render.LEVELS:
            with self.subTest(level=level):
                rendered = rules_render.render_level(SYNTH, level, 7)
                self.assertNotIn("<!-- level:", rendered)
                self.assertNotIn("<!-- /level -->", rendered)
                for other in rules_render.LEVELS:
                    if other != level:
                        self.assertNotIn("- %s:" % SYNTH_LABEL[other], rendered)
                self.assertIn("- %s:" % SYNTH_LABEL[level], rendered)

    def test_max_rounds_placeholder_is_substituted(self):
        rendered = rules_render.render_level(SYNTH, "iterate", 7)
        self.assertIn("cap 7.", rendered)
        self.assertNotIn("{max_rounds}", rendered)

    def test_max_send_backs_placeholder_is_substituted(self):
        for n in (0, 3, 7):
            with self.subTest(n=n):
                rendered = rules_render.render_level(SYNTH, "iterate", 5, n)
                self.assertIn("Cap send-backs at %d per prompt." % n, rendered)
                self.assertNotIn("{max_send_backs}", rendered)

    def test_max_send_backs_defaults_to_three(self):
        rendered = rules_render.render_level(SYNTH, "iterate", 5)
        self.assertIn("Cap send-backs at 3 per prompt.", rendered)

    def test_blank_runs_collapse_to_one(self):
        text = ("A\n\n"
                "<!-- level:single -->\nS\n<!-- /level -->\n\n"
                "<!-- level:iterate -->\nI\n<!-- /level -->\n\n"
                "<!-- level:local-only -->\nL\n<!-- /level -->\n\n"
                "B\n")
        rendered = rules_render.render_level(text, "local-only", 5)
        self.assertEqual(rendered, "A\n\nL\n\nB\n")
        self.assertNotIn("\n\n\n", rendered)

    def test_text_without_markers_is_unchanged(self):
        plain = "# Rules\n\nNothing here.\n"
        self.assertEqual(rules_render.render_level(plain, "iterate", 5), plain)

    def test_level_accepts_aliases(self):
        for value, canonical in (("single", "single"), ("1", "single"), (1, "single"),
                                 ("iterate", "iterate"), ("2", "iterate"), (2, "iterate"),
                                 ("local-only", "local-only"), ("3", "local-only"), (3, "local-only"),
                                 ("SINGLE", "single"), (" Local-Only ", "local-only")):
            with self.subTest(value=value):
                self.assertEqual(rules_render.render_level(SYNTH, value, 5),
                                 rules_render.render_level(SYNTH, canonical, 5))

    def test_normalize_level_rejects_bad_values(self):
        for bad in ("4", "0", "-1", "", "nope", "single-only", None, True, 1.5, [1]):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    rules_render.normalize_level(bad)

    def test_render_level_rejects_bad_max_rounds(self):
        for bad in (0, -1):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    rules_render.render_level(SYNTH, "iterate", bad)

    def test_render_level_rejects_bad_max_send_backs(self):
        for bad in (-1, True, "3", 1.5, None):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    rules_render.render_level(SYNTH, "iterate", 5, bad)

    def test_render_level_rejects_bad_level(self):
        with self.assertRaises(ValueError):
            rules_render.render_level(SYNTH, "cloud", 5)

    def test_constants(self):
        self.assertEqual(rules_render.LEVELS, ("single", "iterate", "local-only"))
        self.assertEqual(rules_render.DEFAULT_LEVEL, "iterate")
        self.assertEqual(rules_render.DEFAULT_MAX_ROUNDS, 5)
        self.assertEqual(rules_render.DEFAULT_MAX_SEND_BACKS, 3)


class RealRulesFileTests(unittest.TestCase):
    def setUp(self):
        with open(os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
                               "rules", "local-first.md"), encoding="utf-8") as f:
            self.text = f.read()

    def test_real_file_renders_each_level(self):
        for level in rules_render.LEVELS:
            with self.subTest(level=level):
                rendered = rules_render.render_level(self.text, level, 7)
                self.assertNotIn("<!-- level:", rendered)
                self.assertNotIn("<!-- /level -->", rendered)
                self.assertNotIn("{max_rounds}", rendered)
                self.assertNotIn("{max_send_backs}", rendered)
                for other in rules_render.LEVELS:
                    if other != level:
                        self.assertNotIn(REAL_MARKERS[other], rendered)
                self.assertIn(REAL_MARKERS[level], rendered)

    def test_real_file_iterate_substitutes_max_rounds(self):
        rendered = rules_render.render_level(self.text, "iterate", 7)
        self.assertIn("Cap the local fix rounds at 7.", rendered)

    def test_real_file_iterate_substitutes_max_send_backs(self):
        rendered = rules_render.render_level(self.text, "iterate", 5, 7)
        self.assertIn("Cap send-backs at 7 per prompt", rendered)
        disabled = rules_render.render_level(self.text, "iterate", 5, 0)
        self.assertIn("Cap send-backs at 0 per prompt", disabled)

    def test_real_file_keeps_shared_sections(self):
        rendered = rules_render.render_level(self.text, "single", 5)
        self.assertIn("## Local iteration level", rendered)
        self.assertIn("## Routing and workflow", rendered)
        self.assertIn("## Heavy jobs and lifecycle", rendered)
        self.assertIn("## Exceptions and guardrails", rendered)
        self.assertIn("llm-use run", rendered)
        self.assertIn("llm-use pick", rendered)
        self.assertIn("llm-ask auto", rendered)
        self.assertIn("llm-use down", rendered)
        self.assertIn("--notify-url", rendered)
        self.assertIn("locaility-gateway mcp", rendered)
        self.assertIn("locaility bench", rendered)
        self.assertIn("docs/rules-guide.md", rendered)

    def test_real_file_stays_compact_under_token_budget(self):
        for level in rules_render.LEVELS:
            with self.subTest(level=level):
                rendered = rules_render.render_level(self.text, level, 5, 3)
                self.assertLessEqual(len(rendered.split()), 560)
                self.assertLessEqual(len(rendered), 3650)

    def test_cli_rules_text_matches_render_level(self):
        for level in rules_render.LEVELS:
            with self.subTest(level=level):
                self.assertEqual(cli.rules_text(level, 7), rules_render.render_level(self.text, level, 7))
        self.assertEqual(cli.rules_text(), cli.rules_text(rules_render.DEFAULT_LEVEL, rules_render.DEFAULT_MAX_ROUNDS))


class ParserTests(unittest.TestCase):
    def parse(self, argv):
        return cli.build_parser().parse_args(argv)

    def test_install_iteration_level_numeric_alias(self):
        self.assertEqual(self.parse(["install", "--iteration-level", "1"]).iteration_level, "single")

    def test_install_iteration_level_canonical(self):
        self.assertEqual(self.parse(["install", "--iteration-level", "local-only"]).iteration_level, "local-only")

    def test_install_max_rounds(self):
        self.assertEqual(self.parse(["install", "--max-rounds", "3"]).max_rounds, 3)

    def test_install_max_send_backs(self):
        self.assertEqual(self.parse(["install", "--max-send-backs", "3"]).max_send_backs, 3)
        self.assertEqual(self.parse(["install", "--max-send-backs", "0"]).max_send_backs, 0)

    def test_update_max_send_backs(self):
        self.assertEqual(self.parse(["update", "--max-send-backs", "5"]).max_send_backs, 5)

    def test_rules_flags(self):
        args = self.parse(["rules", "install", "--iteration-level", "local-only", "--max-rounds", "3",
                           "--max-send-backs", "2"])
        self.assertEqual(args.iteration_level, "local-only")
        self.assertEqual(args.max_rounds, 3)
        self.assertEqual(args.max_send_backs, 2)

    def test_invalid_level_exits(self):
        for argv in (["install", "--iteration-level", "9"],
                     ["install", "--iteration-level", "nope"],
                     ["rules", "install", "--iteration-level", "9"]):
            with self.subTest(argv=argv):
                with contextlib.redirect_stderr(io.StringIO()):
                    with self.assertRaises(SystemExit):
                        self.parse(argv)

    def test_bad_max_rounds_exits(self):
        for argv in (["install", "--max-rounds", "0"],
                     ["install", "--max-rounds", "-2"],
                     ["rules", "install", "--max-rounds", "0"],
                     ["install", "--max-rounds", "x"]):
            with self.subTest(argv=argv):
                with contextlib.redirect_stderr(io.StringIO()):
                    with self.assertRaises(SystemExit):
                        self.parse(argv)

    def test_bad_max_send_backs_exits(self):
        for argv in (["install", "--max-send-backs", "-1"],
                     ["install", "--max-send-backs", "x"],
                     ["rules", "install", "--max-send-backs", "-2"],
                     ["update", "--max-send-backs", "nope"]):
            with self.subTest(argv=argv):
                with contextlib.redirect_stderr(io.StringIO()):
                    with self.assertRaises(SystemExit):
                        self.parse(argv)


class InstallRulesTests(unittest.TestCase):
    def setUp(self):
        self.tmp = os.path.realpath(tempfile.mkdtemp(prefix="locaility-iter-"))
        self.home = os.path.join(self.tmp, "home")
        self.state = os.path.join(self.tmp, "state")
        self.bin = os.path.join(self.tmp, "bin")
        os.makedirs(os.path.join(self.home, ".config", "opencode"))
        self.opencode = os.path.join(self.home, ".config", "opencode", "AGENTS.md")
        hw = os.path.join(self.tmp, "hw.json")
        with open(hw, "w") as f:
            json.dump(FAKE_HW, f)
        self.env = mock.patch.dict(os.environ, {"HOME": self.home, "USERPROFILE": self.home, "LOCAILITY_STATE": self.state,
                                                "LOCAILITY_HARDWARE_JSON": hw, "XDG_STATE_HOME": self.state})
        self.env.start()

    def tearDown(self):
        self.env.stop()
        shutil.rmtree(self.tmp, ignore_errors=True)

    def run_cli(self, *argv):
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            code = cli.main(list(argv))
        return code, buf.getvalue()

    def read_rules_file(self):
        with open(self.opencode, encoding="utf-8") as f:
            return f.read()

    def test_install_yes_defaults_to_iterate_5(self):
        code, out = self.run_cli("install", "--layout", "2", "--yes", "--gateway", "python", "--no-link")
        self.assertEqual(code, 0)
        cfg = paths.load_json(paths.config_path())
        self.assertEqual(cfg["rules"], {"iteration_level": "iterate", "max_rounds": 5, "max_send_backs": 3})
        self.assertIn("Iteration level: iterate", out)
        text = self.read_rules_file()
        self.assertIn("Cap the local fix rounds at 5.", text)
        self.assertNotIn(REAL_MARKERS["single"], text)
        self.assertNotIn(REAL_MARKERS["local-only"], text)

    def test_install_flag_wins_and_is_saved(self):
        code, out = self.run_cli("install", "--layout", "2", "--yes", "--gateway", "python", "--no-link",
                                 "--iteration-level", "3", "--max-rounds", "4")
        self.assertEqual(code, 0)
        cfg = paths.load_json(paths.config_path())
        self.assertEqual(cfg["rules"], {"iteration_level": "local-only", "max_rounds": 4, "max_send_backs": 3})
        self.assertIn("Iteration level: local-only", out)
        text = self.read_rules_file()
        self.assertIn(REAL_MARKERS["local-only"], text)
        self.assertNotIn(REAL_MARKERS["iterate"], text)
        self.assertNotIn("<!-- level:", text)

    def test_install_yes_uses_saved_config(self):
        paths.save_json(paths.config_path(), {"rules": {"iteration_level": "single", "max_rounds": 9}})
        code, _ = self.run_cli("install", "--layout", "2", "--yes", "--gateway", "python", "--no-link")
        self.assertEqual(code, 0)
        cfg = paths.load_json(paths.config_path())
        self.assertEqual(cfg["rules"], {"iteration_level": "single", "max_rounds": 9, "max_send_backs": 3})
        text = self.read_rules_file()
        self.assertIn(REAL_MARKERS["single"], text)
        self.assertNotIn(REAL_MARKERS["iterate"], text)

    def test_install_no_yes_without_tty_uses_defaults(self):
        with mock.patch.object(cli.sys, "stdin", io.StringIO("")):
            code, _ = self.run_cli("install", "--layout", "2", "--gateway", "python", "--no-link")
        self.assertEqual(code, 0)
        cfg = paths.load_json(paths.config_path())
        self.assertEqual(cfg["rules"]["iteration_level"], "iterate")
        self.assertEqual(cfg["rules"]["max_rounds"], 5)

    def test_install_flag_wins_over_saved_send_backs(self):
        paths.save_json(paths.config_path(), {"rules": {"iteration_level": "iterate", "max_rounds": 5,
                                                        "max_send_backs": 7}})
        code, _ = self.run_cli("install", "--layout", "2", "--yes", "--gateway", "python", "--no-link",
                               "--max-send-backs", "0")
        self.assertEqual(code, 0)
        cfg = paths.load_json(paths.config_path())
        self.assertEqual(cfg["rules"], {"iteration_level": "iterate", "max_rounds": 5, "max_send_backs": 0})
        self.assertIn("Cap send-backs at 0 per prompt", self.read_rules_file())

    def test_update_keeps_saved_send_backs_unless_flag(self):
        paths.save_json(paths.config_path(), {"rules": {"iteration_level": "iterate", "max_rounds": 5,
                                                        "max_send_backs": 7}})
        code, _ = self.run_cli("update", "--yes", "--gateway", "python", "--no-link")
        self.assertEqual(code, 0)
        cfg = paths.load_json(paths.config_path())
        self.assertEqual(cfg["rules"]["max_send_backs"], 7)

    def test_update_without_saved_send_backs_leaves_it_unset(self):
        paths.save_json(paths.config_path(), {"rules": {"iteration_level": "iterate", "max_rounds": 5}})
        code, _ = self.run_cli("update", "--yes", "--gateway", "python", "--no-link")
        self.assertEqual(code, 0)
        cfg = paths.load_json(paths.config_path())
        self.assertEqual(cfg["rules"], {"iteration_level": "iterate", "max_rounds": 5})

    def test_update_flag_sets_send_backs(self):
        paths.save_json(paths.config_path(), {"rules": {"iteration_level": "iterate", "max_rounds": 5}})
        code, _ = self.run_cli("update", "--yes", "--gateway", "python", "--no-link",
                               "--max-send-backs", "2")
        self.assertEqual(code, 0)
        cfg = paths.load_json(paths.config_path())
        self.assertEqual(cfg["rules"], {"iteration_level": "iterate", "max_rounds": 5, "max_send_backs": 2})

    def test_install_numeric_alias_and_max_rounds(self):
        code, out = self.run_cli("install", "--layout", "2", "--yes", "--gateway", "python", "--no-link",
                                 "--iteration-level", "2", "--max-rounds", "3")
        self.assertEqual(code, 0)
        cfg = paths.load_json(paths.config_path())
        self.assertEqual(cfg["rules"], {"iteration_level": "iterate", "max_rounds": 3, "max_send_backs": 3})
        self.assertIn("Cap the local fix rounds at 3.", self.read_rules_file())

    def test_rules_install_project_writes_chosen_level(self):
        proj = os.path.join(self.tmp, "proj")
        os.makedirs(proj)
        code, _ = self.run_cli("rules", "install", "--platform", "cursor", "--project", proj,
                               "--iteration-level", "3")
        self.assertEqual(code, 0)
        target = os.path.join(proj, ".cursor", "rules", "local-first.mdc")
        with open(target, encoding="utf-8") as f:
            text = f.read()
        self.assertIn(REAL_MARKERS["local-only"], text)
        self.assertNotIn(REAL_MARKERS["single"], text)
        self.assertNotIn("<!-- level:", text)

    def test_rules_install_dry_run_writes_nothing(self):
        proj = os.path.join(self.tmp, "proj")
        os.makedirs(proj)
        code, out = self.run_cli("rules", "install", "--platform", "cursor", "--project", proj,
                                 "--iteration-level", "1", "--dry-run")
        self.assertEqual(code, 0)
        self.assertIn("would create", out)
        self.assertIn("dry run", out)
        self.assertFalse(os.path.exists(os.path.join(proj, ".cursor", "rules", "local-first.mdc")))

    def test_rules_install_uses_saved_config(self):
        paths.save_json(paths.config_path(), {"rules": {"iteration_level": "local-only", "max_rounds": 2}})
        proj = os.path.join(self.tmp, "proj")
        os.makedirs(proj)
        code, _ = self.run_cli("rules", "install", "--platform", "cursor", "--project", proj)
        self.assertEqual(code, 0)
        with open(os.path.join(proj, ".cursor", "rules", "local-first.mdc"), encoding="utf-8") as f:
            self.assertIn(REAL_MARKERS["local-only"], f.read())

    def test_rules_install_flag_overrides_saved_config(self):
        paths.save_json(paths.config_path(), {"rules": {"iteration_level": "local-only", "max_rounds": 2}})
        proj = os.path.join(self.tmp, "proj")
        os.makedirs(proj)
        code, _ = self.run_cli("rules", "install", "--platform", "cursor", "--project", proj,
                               "--iteration-level", "single")
        self.assertEqual(code, 0)
        with open(os.path.join(proj, ".cursor", "rules", "local-first.mdc"), encoding="utf-8") as f:
            text = f.read()
        self.assertIn(REAL_MARKERS["single"], text)
        self.assertNotIn(REAL_MARKERS["local-only"], text)


if __name__ == "__main__":
    unittest.main()