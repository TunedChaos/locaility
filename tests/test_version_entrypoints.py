# tests/test_version_entrypoints.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Every entry point prints the one VERSION value, in Rust and the Python backup."""
import os
import subprocess
import sys
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
with open(os.path.join(ROOT, "VERSION"), encoding="utf-8") as _f:
    VERSION = _f.read().strip()


def _rust():
    for profile in ("release", "debug"):
        p = os.path.join(ROOT, "gateway", "target", profile, "locaility-gateway")
        if os.path.isfile(p):
            return p
    return None


ENTRY_POINTS = ["locaility", "llm-use", "llm-ask", "llm-find", "locaility-gateway"]


class VersionEntryPointTests(unittest.TestCase):
    def _check(self, out, label):
        self.assertTrue(out.startswith("locaility %s (installed: " % VERSION), "%s: %r" % (label, out))

    def test_python_backup_entry_points(self):
        env = dict(os.environ, LOCAILITY_FORCE_PYTHON="1", LOCAILITY_KIT=ROOT)
        for name in ENTRY_POINTS:
            for flag in ("--version", "-V"):
                r = subprocess.run([sys.executable, os.path.join(ROOT, "bin", name), flag], cwd=ROOT,
                                   env=env, capture_output=True, text=True, timeout=30)
                self.assertEqual(r.returncode, 0, name + r.stderr)
                self._check(r.stdout.strip(), "python %s %s" % (name, flag))
        r = subprocess.run([sys.executable, os.path.join(ROOT, "bin", "locaility-gateway"), "mcp", "--version"],
                           cwd=ROOT, env=env, capture_output=True, text=True, timeout=30)
        self._check(r.stdout.strip(), "python mcp")

    @unittest.skipUnless(_rust(), "Rust gateway binary not built")
    def test_rust_entry_points(self):
        import shutil
        import tempfile
        rust = _rust()
        tmp = tempfile.mkdtemp(prefix="locaility-version-")
        self.addCleanup(shutil.rmtree, tmp, True)
        exe = ".exe" if sys.platform == "win32" else ""
        target = os.path.join(tmp, "locaility-gateway" + exe)
        shutil.copy2(rust, target)
        env = dict(os.environ, LOCAILITY_KIT=ROOT)
        for name in ENTRY_POINTS + ["locaility-mcp", "locaility-node"]:
            link = os.path.join(tmp, name + exe)
            if name != "locaility-gateway":
                try:
                    os.symlink(target, link)
                except (OSError, NotImplementedError):
                    shutil.copy2(rust, link)
            r = subprocess.run([link, "--version"], cwd=ROOT, capture_output=True, text=True, timeout=30, env=env)
            self.assertEqual(r.returncode, 0, r.stderr)
            self._check(r.stdout.strip(), "rust %s" % name)

    def test_python_falls_back_to_synced_constant(self):
        sys.path.insert(0, os.path.join(ROOT, "src"))
        from locaility import gateway, version
        self.assertEqual(gateway.VERSION, VERSION)
        self.assertEqual(version.kit_version(), VERSION)

    def test_dashboard_has_no_hardcoded_version(self):
        with open(os.path.join(ROOT, "gateway", "src", "dashboard.rs"), encoding="utf-8") as f:
            self.assertNotIn(VERSION, f.read())


if __name__ == "__main__":
    unittest.main()
