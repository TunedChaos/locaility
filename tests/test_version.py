"""Version file, version commands, update behavior, and the daily update check."""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "src"))

from locaility import version  # noqa: E402


class VersionFilesTest(unittest.TestCase):
    def test_version_file_is_semver_and_copies_match(self):
        with open(os.path.join(ROOT, "VERSION"), encoding="utf-8") as f:
            ver = f.read().strip()
        self.assertIsNotNone(version.parse(ver))
        self.assertEqual(version.kit_version(), ver)
        rc = subprocess.run([sys.executable, os.path.join(ROOT, "scripts", "bump-version"), "--check"],
                            capture_output=True, text=True)
        self.assertEqual(rc.returncode, 0, rc.stdout + rc.stderr)

    def test_parse_and_is_newer(self):
        self.assertEqual(version.parse("1.2.3"), (1, 2, 3))
        self.assertIsNone(version.parse("1.2"))
        self.assertTrue(version.is_newer("0.2.0", "0.1.9"))
        self.assertFalse(version.is_newer("0.1.0", "0.1.0"))
        self.assertTrue(version.is_newer("0.1.0", None))


class StateMixin:
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="locaility-version-")
        self.state = os.path.join(self.tmp, "state")
        hw = os.path.join(self.tmp, "hw.json")
        gib = 1024 ** 3
        with open(hw, "w", encoding="utf-8") as f:
            json.dump({"os": "linux", "arch": "x86_64", "cpu": "Test CPU", "cpu_count": 16,
                       "ram_total_bytes": 64 * gib, "ram_available_bytes": 48 * gib,
                       "gpus": [{"vendor": "nvidia", "index": 0, "name": "Test GPU",
                                  "vram_total_mib": 24576, "vram_free_mib": 24000}],
                       "disk_free_bytes": 500 * gib}, f)
        self.env = dict(os.environ, LOCAILITY_STATE=self.state, HOME=self.tmp, USERPROFILE=self.tmp,
                        LOCAILITY_HARDWARE_JSON=hw, XDG_STATE_HOME=self.state)
        self.old = dict(os.environ)
        os.environ.update(self.env)

    def tearDown(self):
        os.environ.clear()
        os.environ.update(self.old)
        shutil.rmtree(self.tmp, ignore_errors=True)

    def cli(self, *args):
        p = subprocess.run([sys.executable, os.path.join(ROOT, "bin", "locaility")] + list(args),
                           capture_output=True, text=True, env=self.env, stdin=subprocess.DEVNULL)
        return p.returncode, p.stdout + p.stderr


class VersionCommandTest(StateMixin, unittest.TestCase):
    def test_version_reports_not_installed_then_installed(self):
        code, out = self.cli("--version")
        self.assertEqual(code, 0)
        self.assertIn("installed: not installed", out)
        code, out = self.cli("install", "--yes", "--gateway", "python", "--no-rules", "--no-link",
                             "--bin-dir", os.path.join(self.tmp, "bin"))
        self.assertEqual(code, 0, out)
        code, out = self.cli("version", "--json")
        data = json.loads(out)
        self.assertEqual(data["installed"], version.kit_version())
        self.assertEqual(data["kit"], version.kit_version())

    def test_update_keeps_layout_and_level_and_backs_up_config(self):
        base = ["--yes", "--gateway", "python", "--no-rules", "--no-link", "--bin-dir", os.path.join(self.tmp, "bin")]
        code, out = self.cli("install", "--layout", "1", "--iteration-level", "1", *base)
        self.assertEqual(code, 0, out)
        cfg_path = os.path.join(self.state, "config.json")
        with open(cfg_path, encoding="utf-8") as f:
            before = json.load(f)
        with open(os.path.join(self.state, "installed-version"), "w", encoding="utf-8") as f:
            f.write("0.0.1\n")
        code, out = self.cli("update", "--gateway", "python", "--no-rules", "--no-link",
                             "--bin-dir", os.path.join(self.tmp, "bin"))
        self.assertEqual(code, 0, out)
        with open(cfg_path, encoding="utf-8") as f:
            after = json.load(f)
        self.assertEqual(after["layout"]["id"], before["layout"]["id"])
        self.assertEqual(after["rules"], before["rules"])
        self.assertEqual(version.installed_version(), version.kit_version())
        backups = [n for n in os.listdir(self.state) if n.startswith("config.json.locaility-bak-")]
        self.assertEqual(len(backups), 1)

    def test_daily_update_check_runs_once_per_day(self):
        os.makedirs(self.state, exist_ok=True)
        version.record_installed("0.0.1")
        first = version.update_check(today="2026-12-15")
        self.assertEqual(first["status"], "update-available")
        again = version.update_check(today="2026-12-15")
        self.assertEqual(again["status"], "skipped")
        nxt = version.update_check(today="2026-12-16")
        self.assertEqual(nxt["status"], "update-available")
        version.record_installed(version.kit_version())
        self.assertEqual(version.update_check(today="2026-12-17")["status"], "current")
        with open(os.path.join(self.state, "update-check.json"), encoding="utf-8") as f:
            self.assertEqual(json.load(f)["date"], "2026-12-17")
        self.assertEqual(version.update_check(today="2026-12-17")["status"], "skipped")

    def test_rules_check_reports_missing_ok_drifted_and_project(self):
        code, out = self.cli("rules", "check", "--platform", "agents-md")
        self.assertEqual(code, 1, out)
        self.assertIn("missing", out)

        code, out = self.cli("rules", "install", "--platform", "agents-md")
        self.assertEqual(code, 0, out)

        code, out = self.cli("rules", "check", "--platform", "agents-md")
        self.assertEqual(code, 0, out)
        self.assertIn("up to date", out)

        target = os.path.join(self.tmp, ".config", "locaility", "AGENTS.md")
        with open(target, "r+", encoding="utf-8") as f:
            txt = f.read()
            f.seek(0)
            f.write(txt.replace("Local-First AI Rules", "Stale Rules"))
            f.truncate()

        code, out = self.cli("rules", "check", "--platform", "agents-md", "--json")
        self.assertEqual(code, 1, out)
        data = json.loads(out)
        self.assertFalse(data["ok"])
        self.assertEqual(data["stale"][0]["status"], "stale")

        proj = os.path.join(self.tmp, "proj")
        os.makedirs(proj)
        code, out = self.cli("rules", "check", "--platform", "agents-md", "--project", proj)
        self.assertEqual(code, 1, out)
        code, _ = self.cli("rules", "install", "--platform", "agents-md", "--project", proj)
        self.assertEqual(code, 0)
        code, out = self.cli("rules", "check", "--platform", "agents-md", "--project", proj)
        self.assertEqual(code, 0, out)


if __name__ == "__main__":
    unittest.main()
