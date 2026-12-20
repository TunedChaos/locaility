# tests/test_version.py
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


class CheckVersionScriptTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="locaility-check-version-")
        self.env = dict(os.environ, LOCAILITY_ROOT=self.tmp)
        os.makedirs(os.path.join(self.tmp, "scripts"), exist_ok=True)
        shutil.copy2(os.path.join(ROOT, "scripts", "bump-version"),
                     os.path.join(self.tmp, "scripts", "bump-version"))
        subprocess.run(["git", "init", self.tmp], check=True, capture_output=True)
        subprocess.run(["git", "-C", self.tmp, "config", "user.email", "test@example.com"], check=True, capture_output=True)
        subprocess.run(["git", "-C", self.tmp, "config", "user.name", "Test User"], check=True, capture_output=True)
        self._write_files("0.1.0")
        subprocess.run(["git", "-C", self.tmp, "add", "."], check=True, capture_output=True)
        subprocess.run(["git", "-C", self.tmp, "commit", "-m", "init (0.1.0)"], check=True, capture_output=True)
        self.init_sha = subprocess.check_output(
            ["git", "-C", self.tmp, "rev-parse", "HEAD"], text=True
        ).strip()

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _write_files(self, ver):
        os.makedirs(os.path.join(self.tmp, "gateway"), exist_ok=True)
        os.makedirs(os.path.join(self.tmp, "src", "locaility"), exist_ok=True)
        with open(os.path.join(self.tmp, "VERSION"), "w", encoding="utf-8") as f:
            f.write(ver + "\n")
        with open(os.path.join(self.tmp, "gateway", "Cargo.toml"), "w", encoding="utf-8") as f:
            f.write(f'[package]\nname = "locaility-gateway"\nversion = "{ver}"\n')
        with open(os.path.join(self.tmp, "gateway", "Cargo.lock"), "w", encoding="utf-8") as f:
            f.write(f'[[package]]\nname = "locaility-gateway"\nversion = "{ver}"\n')
        with open(os.path.join(self.tmp, "src", "locaility", "gateway.py"), "w", encoding="utf-8") as f:
            f.write(f'VERSION = "{ver}"\n')

    def run_check(self, *args):
        script = os.path.join(ROOT, "scripts", "check-version")
        return subprocess.run([sys.executable, script] + list(args),
                              capture_output=True, text=True, env=self.env)

    def test_check_version_fails_when_not_increased(self):
        rc = self.run_check("HEAD")
        self.assertEqual(rc.returncode, 1, rc.stdout + rc.stderr)
        self.assertIn("was not increased since HEAD", rc.stdout)

    def test_check_version_increased(self):
        self._write_files("0.1.1")
        rc = self.run_check("HEAD")
        self.assertEqual(rc.returncode, 0, rc.stdout + rc.stderr)
        self.assertIn("version increased: 0.1.0 -> 0.1.1", rc.stdout)

    def test_check_version_each_commit_permits_intermediate_wip(self):
        with open(os.path.join(self.tmp, "wip.txt"), "w") as f:
            f.write("wip\n")
        subprocess.run(["git", "-C", self.tmp, "add", "."], check=True, capture_output=True)
        subprocess.run(["git", "-C", self.tmp, "commit", "-m", "wip commit"], check=True, capture_output=True)

        self._write_files("0.1.1")
        subprocess.run(["git", "-C", self.tmp, "add", "."], check=True, capture_output=True)
        subprocess.run(["git", "-C", self.tmp, "commit", "-m", "bump to 0.1.1"], check=True, capture_output=True)

        rc = self.run_check("--each-commit", self.init_sha)
        self.assertEqual(rc.returncode, 0, rc.stdout + rc.stderr)
        self.assertIn("version increased: 0.1.0 -> 0.1.1", rc.stdout)

    def test_check_version_each_commit_fails_when_lowered(self):
        self._write_files("0.2.0")
        subprocess.run(["git", "-C", self.tmp, "add", "."], check=True, capture_output=True)
        subprocess.run(["git", "-C", self.tmp, "commit", "-m", "bump 0.2.0"], check=True, capture_output=True)

        self._write_files("0.1.0")
        subprocess.run(["git", "-C", self.tmp, "add", "."], check=True, capture_output=True)
        subprocess.run(["git", "-C", self.tmp, "commit", "-m", "lower to 0.1.0"], check=True, capture_output=True)

        rc = self.run_check("--each-commit", self.init_sha)
        self.assertEqual(rc.returncode, 1, rc.stdout + rc.stderr)
        self.assertIn("lowered VERSION", rc.stdout)

    def test_check_version_skips_when_base_not_found(self):
        rc = self.run_check("nonexistent-rev-000000")
        self.assertEqual(rc.returncode, 0, rc.stdout + rc.stderr)
        self.assertIn("not found; skipping the increase check", rc.stdout)


if __name__ == "__main__":
    unittest.main()
