"""Installer tests: fake HOME, fake hardware, temp state. No GPU, no network."""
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
EXISTING = "# My own opencode rules\n\nKeep this line.\n"


class InstallTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="locaility-install-")
        self.home = os.path.join(self.tmp, "home")
        self.state = os.path.join(self.tmp, "state")
        self.bin = os.path.join(self.tmp, "bin")
        os.makedirs(os.path.join(self.home, ".codex"))
        os.makedirs(os.path.join(self.home, ".config", "opencode"))
        self.opencode = os.path.join(self.home, ".config", "opencode", "AGENTS.md")
        with open(self.opencode, "w") as f:
            f.write(EXISTING)
        hw = os.path.join(self.tmp, "hw.json")
        with open(hw, "w") as f:
            json.dump(FAKE_HW, f)
        self.env = mock.patch.dict(os.environ, {"HOME": self.home, "LOCAILITY_STATE": self.state,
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

    def install(self, *extra):
        # --gateway python keeps the installer tests fast and deterministic: they
        # never build the Rust gateway from source (see test_gateway_build.py).
        return self.run_cli("install", "--layout", "2", "--yes", "--gateway", "python",
                            "--bin-dir", self.bin, *extra)

    def backups(self):
        d = os.path.dirname(self.opencode)
        return [n for n in os.listdir(d) if rules_render.BACKUP_SUFFIX in n]

    def test_dry_run_writes_nothing(self):
        code, out = self.install("--dry-run")
        self.assertEqual(code, 0)
        self.assertIn("dry run", out)
        self.assertFalse(os.path.exists(paths.config_path()))
        self.assertFalse(os.path.exists(self.bin))
        self.assertFalse(os.path.exists(os.path.join(self.home, ".codex", "AGENTS.md")))
        with open(self.opencode) as f:
            self.assertEqual(f.read(), EXISTING)
        self.assertEqual(self.backups(), [])

    @unittest.skipIf(sys.platform == "win32",
                     "link_launchers creates symlinks, which need privileges or Developer Mode on Windows")
    def test_install_then_idempotent_then_remove(self):
        code, _ = self.install()
        self.assertEqual(code, 0)
        cfg = paths.load_json(paths.config_path())
        self.assertEqual(cfg["profile"], "llamacpp-single")
        self.assertEqual(cfg["runtime"], "llamacpp")
        self.assertEqual(len(cfg["slots"]), 2)
        self.assertEqual([s["role"] for s in cfg["slots"]], ["general", "code"])
        with open(os.path.join(self.home, ".codex", "AGENTS.md")) as f:
            self.assertIn(rules_render.BEGIN, f.read())
        with open(self.opencode) as f:
            text = f.read()
        self.assertTrue(text.startswith(EXISTING.rstrip()))
        self.assertIn("Minimize total cloud model usage", text)
        self.assertEqual(len(self.backups()), 1)
        self.assertTrue(os.path.islink(os.path.join(self.bin, "llm-use")))
        # not-detected platforms are left alone
        self.assertFalse(os.path.exists(os.path.join(self.home, ".claude")))

        code, out = self.install()
        self.assertEqual(code, 0)
        self.assertIn("unchanged", out)
        self.assertEqual(len(self.backups()), 1)
        with open(self.opencode) as f:
            self.assertEqual(f.read(), text)

        code, _ = self.run_cli("rules", "remove", "--platform", "opencode")
        self.assertEqual(code, 0)
        with open(self.opencode) as f:
            self.assertNotIn(rules_render.BEGIN, f.read())

    @unittest.skipIf(sys.platform == "win32",
                     "link_launchers creates symlinks, which need privileges or Developer Mode on Windows")
    def test_existing_models_survive_reinstall(self):
        self.install()
        cfg = paths.load_json(paths.config_path())
        cfg["models"] = {"m": {"source": "x/y", "memory_gib": 5}}
        paths.save_json(paths.config_path(), cfg)
        self.run_cli("install", "--layout", "1", "--yes", "--gateway", "python", "--no-rules", "--no-link")
        cfg = paths.load_json(paths.config_path())
        self.assertIn("m", cfg["models"])
        self.assertEqual(len(cfg["slots"]), 1)

    def test_gateway_python_flag_saves_impl(self):
        code, out = self.run_cli("install", "--layout", "2", "--yes", "--gateway", "python",
                                 "--no-rules", "--no-link", "--bin-dir", self.bin)
        self.assertEqual(code, 0)
        self.assertIn("Using the Python backup gateway", out)
        cfg = paths.load_json(paths.config_path())
        self.assertEqual(cfg["gateway"]["impl"], "python")
        self.assertNotIn("binary", cfg["gateway"])

    def test_gateway_no_build_same_as_python(self):
        code, out = self.run_cli("install", "--layout", "2", "--yes", "--no-build",
                                 "--no-rules", "--no-link", "--bin-dir", self.bin)
        self.assertEqual(code, 0)
        self.assertIn("Using the Python backup gateway", out)
        cfg = paths.load_json(paths.config_path())
        self.assertEqual(cfg["gateway"]["impl"], "python")

    @unittest.skipIf(sys.platform == "win32",
                     "link_launchers creates symlinks, which need privileges or Developer Mode on Windows")
    def test_link_launchers_keeps_installed_rust_binary(self):
        os.makedirs(self.bin, exist_ok=True)
        installed = os.path.join(self.bin, "locaility-gateway")
        with open(installed, "w") as f:
            f.write("rust binary")
        os.chmod(installed, 0o755)
        code, out = self.install("--no-rules")
        self.assertEqual(code, 0)
        self.assertIn("installed Rust gateway", out)
        with open(installed) as f:
            self.assertEqual(f.read(), "rust binary")
        self.assertTrue(os.path.islink(os.path.join(self.bin, "llm-use")))

    def test_bad_layout(self):
        code, _ = self.run_cli("install", "--layout", "99", "--yes", "--dry-run")
        self.assertEqual(code, 2)

    def test_platform_map_has_22_platforms_plus_generic(self):
        plats = cli.load_platforms()
        self.assertEqual(len(plats), 23)
        self.assertEqual(len({p["id"] for p in plats}), 23)
        for p in plats:
            if p["target"]:
                self.assertTrue(p["target"].startswith("~/"), p["id"])

    def test_cursor_project_rules_use_mdc(self):
        proj = os.path.join(self.tmp, "proj")
        os.makedirs(proj)
        code, _ = self.run_cli("rules", "install", "--platform", "cursor", "--project", proj)
        self.assertEqual(code, 0)
        with open(os.path.join(proj, ".cursor", "rules", "local-first.mdc")) as f:
            self.assertTrue(f.read().startswith("---\n"))


if __name__ == "__main__":
    unittest.main()
