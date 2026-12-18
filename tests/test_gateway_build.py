# tests/test_gateway_build.py
"""Tests for the source-only Rust gateway build: version parsing, the decide()
policy, installer flags, binary installation, the smoke test, and the gwclient
choice between the Rust binary and the Python prototype. No cargo, no network."""
import contextlib
import io
import os
import shutil
import stat
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))

from locaility import cli, gateway_build, gwclient  # noqa: E402

FAKE_SERVER = """#!/usr/bin/env python3
import json, sys
import socketserver
from http.server import BaseHTTPRequestHandler, HTTPServer
config = json.load(open(sys.argv[sys.argv.index("--config") + 1]))
port = config["gateway"]["port"]
class H(BaseHTTPRequestHandler):
    def do_GET(self):
        body = json.dumps({"status": "ok"}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *args):
        pass
class S(HTTPServer):
    def server_bind(self):
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address[:2]
S(("127.0.0.1", port), H).serve_forever()
"""


def make_executable(path, text):
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)
    os.chmod(path, os.stat(path).st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


class ParseRustVersionTest(unittest.TestCase):
    def test_x_y_and_x_y_z(self):
        self.assertEqual(gateway_build.parse_rust_version('[package]\nrust-version = "1.89"\n'), (1, 89))
        self.assertEqual(gateway_build.parse_rust_version('[package]\nrust-version = "1.85.0"'), (1, 85, 0))

    def test_only_in_package_section(self):
        self.assertIsNone(gateway_build.parse_rust_version('[workspace]\nrust-version = "1.70"'))
        other = '[package]\nname = "x"\n\n[dependencies]\nserde = "1"\n'
        self.assertIsNone(gateway_build.parse_rust_version(other))

    def test_missing(self):
        self.assertIsNone(gateway_build.parse_rust_version('[package]\nname = "x"\n'))
        self.assertIsNone(gateway_build.parse_rust_version(""))


class ToolVersionTest(unittest.TestCase):
    def run_with_output(self, stdout, returncode=0):
        proc = mock.Mock(returncode=returncode, stdout=stdout, stderr="")
        with mock.patch.object(gateway_build.subprocess, "run", return_value=proc):
            return gateway_build.tool_version(["cargo"])

    def test_parses_versions(self):
        self.assertEqual(self.run_with_output("cargo 1.85.0 (3acc79c0c 2026-11-05)\n"), (1, 85, 0))
        self.assertEqual(self.run_with_output("rustc 1.89.0"), (1, 89, 0))
        self.assertEqual(self.run_with_output("cargo 1.85"), (1, 85))

    def test_missing_or_broken(self):
        with mock.patch.object(gateway_build.subprocess, "run", side_effect=FileNotFoundError):
            self.assertIsNone(gateway_build.tool_version(["cargo"]))
        self.assertIsNone(self.run_with_output("", returncode=1))
        self.assertIsNone(self.run_with_output("not a version"))

    @unittest.skipIf(sys.platform == "win32", "POSIX shebang scripts do not run on Windows")
    def test_against_fake_tool(self):
        tmp = tempfile.mkdtemp(prefix="locaility-tool-")
        try:
            fake = os.path.join(tmp, "cargo")
            make_executable(fake, '#!/bin/sh\necho "cargo 1.90.0 (deadbeef 2026-12-01)"\n')
            self.assertEqual(gateway_build.tool_version([fake]), (1, 90, 0))
        finally:
            shutil.rmtree(tmp, ignore_errors=True)


class DecideTest(unittest.TestCase):
    def test_mode_python_always_wins(self):
        for versions in (((1, 100), (1, 100)), (None, None), ((1, 60), (1, 60))):
            d = gateway_build.decide(versions[0], versions[1], (1, 89), "python", None)
            self.assertEqual(d["action"], "python")
            self.assertTrue(d["reason"])

    def test_toolchain_ok_builds(self):
        d = gateway_build.decide((1, 100), (1, 100), (1, 89), "auto", None)
        self.assertEqual(d["action"], "build")
        # exactly the minimum is enough, and no minimum means any toolchain builds
        self.assertEqual(gateway_build.decide((1, 89), (1, 89), (1, 89), "auto", None)["action"], "build")
        self.assertEqual(gateway_build.decide((1, 10), (1, 10), None, "auto", None)["action"], "build")

    def test_too_old_missing_and_consent(self):
        for cargo, rustc in (((1, 85), (1, 85)), (None, None), ((1, 85), None)):
            self.assertEqual(gateway_build.decide(cargo, rustc, (1, 89), "auto", True)["action"], "install-rust")
            declined = gateway_build.decide(cargo, rustc, (1, 89), "auto", False)
            self.assertEqual(declined["action"], "python")
            self.assertIn("user declined rustup install", declined["reason"])
            not_asked = gateway_build.decide(cargo, rustc, (1, 89), "auto", None)
            self.assertEqual(not_asked["action"], "python")
            self.assertIn("--install-rust", not_asked["reason"])  # how to opt in

    def test_mode_rust(self):
        # requested Rust with a usable toolchain still builds
        self.assertEqual(gateway_build.decide((1, 100), (1, 100), (1, 89), "rust", None)["action"], "build")
        # requested Rust, no toolchain, consent True installs it
        self.assertEqual(gateway_build.decide(None, None, (1, 89), "rust", True)["action"], "install-rust")
        # requested Rust, no toolchain, declined or never asked: error (never silently downgrade)
        declined = gateway_build.decide(None, None, (1, 89), "rust", False)
        self.assertEqual(declined["action"], "error")
        self.assertIn("--gateway python", declined["reason"])
        not_asked = gateway_build.decide(None, None, (1, 89), "rust", None)
        self.assertEqual(not_asked["action"], "error")
        self.assertIn("--install-rust", not_asked["reason"])
        self.assertIn("--gateway python", not_asked["reason"])

    def test_too_old_reason_names_versions(self):
        d = gateway_build.decide((1, 85), (1, 85), (1, 89), "auto", None)
        self.assertIn("1.85", d["reason"])
        self.assertIn("1.89", d["reason"])


class BuildJobsTest(unittest.TestCase):
    def test_capped_half_cpus(self):
        for cpus, expected in ((2, 1), (4, 2), (8, 4), (16, 8), (64, 8), (1, 1), (None, 1)):
            with mock.patch.object(gateway_build.os, "cpu_count", return_value=cpus):
                self.assertEqual(gateway_build.build_jobs(), expected)


class BuildParserTest(unittest.TestCase):
    def test_new_flags(self):
        args = cli.build_parser().parse_args(
            ["install", "--gateway", "python", "--install-rust", "--no-build"])
        self.assertEqual(args.gateway, "python")
        self.assertTrue(args.install_rust)
        self.assertTrue(args.no_build)

    def test_defaults(self):
        args = cli.build_parser().parse_args(["install"])
        self.assertIsNone(args.gateway)
        args.yes = True
        self.assertEqual(cli.resolve_gateway_mode(args), "rust")
        self.assertFalse(args.install_rust)
        self.assertFalse(args.no_build)

    def test_interactive_gateway_selection(self):
        args = cli.build_parser().parse_args(["install"])
        args.yes = False
        with mock.patch.object(cli, "ask", return_value="1"):
            self.assertEqual(cli.resolve_gateway_mode(args), "rust")
        with mock.patch.object(cli, "ask", return_value="2"):
            self.assertEqual(cli.resolve_gateway_mode(args), "python")
        with mock.patch.object(cli, "ask", return_value="python"):
            self.assertEqual(cli.resolve_gateway_mode(args), "python")
        args.no_build = True
        self.assertEqual(cli.resolve_gateway_mode(args), "python")

    def test_gateway_choices_rejected(self):
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            cli.build_parser().parse_args(["install", "--gateway", "binary"])


class InstallBinaryTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="locaility-bin-")
        self.source = os.path.join(self.tmp, "built", gateway_build.binary_name())
        os.makedirs(os.path.dirname(self.source))
        with open(self.source, "w") as f:
            f.write("fake binary")
        os.chmod(self.source, 0o755)
        self.bin_dir = os.path.join(self.tmp, "bin")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    @unittest.skipIf(sys.platform == "win32", "POSIX exec-bit semantics differ on Windows")
    def test_copy_and_chmod(self):
        dest = gateway_build.install_binary(self.source, self.bin_dir, dry_run=False)
        self.assertEqual(dest, os.path.join(self.bin_dir, gateway_build.BUILD_NAME))
        self.assertTrue(os.path.isfile(dest))
        self.assertTrue(os.access(dest, os.X_OK))
        with open(dest) as f:
            self.assertEqual(f.read(), "fake binary")

    @unittest.skipIf(sys.platform == "win32", "os.symlink needs privileges or Developer Mode on Windows")
    def test_replaces_own_launcher_symlink(self):
        os.makedirs(self.bin_dir)
        dest = os.path.join(self.bin_dir, gateway_build.BUILD_NAME)
        elsewhere = os.path.join(self.tmp, "launcher-target")
        with open(elsewhere, "w") as f:
            f.write("python launcher")
        os.symlink(elsewhere, dest)
        gateway_build.install_binary(self.source, self.bin_dir, dry_run=False)
        self.assertFalse(os.path.islink(dest))  # replaced, not followed
        with open(elsewhere) as f:
            self.assertEqual(f.read(), "python launcher")  # target untouched
        with open(dest) as f:
            self.assertEqual(f.read(), "fake binary")

    def test_dry_run_writes_nothing(self):
        dest = gateway_build.install_binary(self.source, self.bin_dir, dry_run=True)
        self.assertFalse(os.path.exists(dest))
        self.assertFalse(os.path.exists(self.bin_dir))

    @unittest.skipIf(sys.platform == "win32", "POSIX atomic inode replacement check")
    def test_replaces_existing_file_atomically(self):
        os.makedirs(self.bin_dir)
        dest = os.path.join(self.bin_dir, gateway_build.BUILD_NAME)
        with open(dest, "w") as f:
            f.write("old running binary")
        old_inode = os.stat(dest).st_ino
        gateway_build.install_binary(self.source, self.bin_dir, dry_run=False)
        st = os.stat(dest)
        self.assertNotEqual(st.st_ino, old_inode)
        self.assertEqual(st.st_mode & 0o777, 0o755)
        self.assertEqual(os.listdir(self.bin_dir), [gateway_build.BUILD_NAME])
        with open(dest) as f:
            self.assertEqual(f.read(), "fake binary")


    @unittest.skipIf(sys.platform == "win32", "POSIX symlink behavior")
    def test_link_multicall_replaces_kit_symlinks_and_keeps_foreign_files(self):
        kit_bin = os.path.join(self.tmp, "kit-bin")
        os.makedirs(kit_bin)
        os.makedirs(self.bin_dir)
        gateway_build.install_binary(self.source, self.bin_dir, dry_run=False)
        for name in gateway_build.MULTICALL_LINKS:
            make_executable(os.path.join(kit_bin, name), "#!/usr/bin/env python3\n")
        # llm-use points to kit python launcher -> should be replaced
        os.symlink(os.path.join(kit_bin, "llm-use"), os.path.join(self.bin_dir, "llm-use"))
        # llm-ask is an unrelated user file -> should be skipped
        with open(os.path.join(self.bin_dir, "llm-ask"), "w") as f:
            f.write("custom user script")
        actions = dict((name, status) for name, _, status in gateway_build.link_multicall(self.bin_dir, False, kit_bin))
        self.assertEqual(actions["llm-use"], "linked")
        self.assertEqual(actions["locaility-node"], "linked")
        self.assertEqual(actions["llm-ask"], "skip")
        self.assertEqual(os.readlink(os.path.join(self.bin_dir, "llm-use")), gateway_build.BUILD_NAME)
        with open(os.path.join(self.bin_dir, "llm-ask")) as f:
            self.assertEqual(f.read(), "custom user script")


class WindowsLinkTest(unittest.TestCase):
    """Windows multi-call fallback chain: symlink -> NTFS hardlink -> .cmd shim.
    The os.symlink/os.link tiers are mocked so the chain is exercised the same
    way on every OS (real symlinks need privileges or Developer Mode on Windows)."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="locaility-winlink-")
        self.bin_dir = os.path.join(self.tmp, "bin")
        os.makedirs(self.bin_dir)
        self.target = os.path.join(self.bin_dir, gateway_build.BUILD_NAME)
        with open(self.target, "w") as f:
            f.write("fake gateway")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_render_cmd_shim_exact_content(self):
        self.assertEqual(
            gateway_build._render_cmd_shim("locaility-gateway.exe", "use"),
            '@echo off\r\n"%~dp0locaility-gateway.exe" use %*\r\n',
        )

    def test_symlink_tier_wins(self):
        def fake_symlink(src, dst):
            with open(dst, "w") as f:
                f.write("symlink stand-in")

        with mock.patch.object(os, "symlink", side_effect=fake_symlink):
            status = gateway_build._install_windows_link(self.bin_dir, self.target, "llm-use")
        self.assertEqual(status, "linked")
        self.assertTrue(os.path.isfile(os.path.join(self.bin_dir, "llm-use.exe")))
        self.assertFalse(os.path.exists(os.path.join(self.bin_dir, "llm-use.cmd")))

    def test_hardlink_tier_when_symlink_fails(self):
        def fake_link(src, dst):
            with open(dst, "w") as f:
                f.write("hardlink stand-in")

        with mock.patch.object(os, "symlink", side_effect=OSError("no symlink rights")), \
                mock.patch.object(os, "link", side_effect=fake_link):
            status = gateway_build._install_windows_link(self.bin_dir, self.target, "llm-ask")
        self.assertEqual(status, "hardlinked")
        self.assertTrue(os.path.isfile(os.path.join(self.bin_dir, "llm-ask.exe")))
        self.assertFalse(os.path.exists(os.path.join(self.bin_dir, "llm-ask.cmd")))

    def test_cmd_shim_tier_removes_stale_exe(self):
        stale = os.path.join(self.bin_dir, "llm-find.exe")
        with open(stale, "w") as f:
            f.write("stale copy")
        with mock.patch.object(os, "symlink", side_effect=OSError("no symlink rights")), \
                mock.patch.object(os, "link", side_effect=OSError("cross-volume")):
            status = gateway_build._install_windows_link(self.bin_dir, self.target, "llm-find")
        self.assertEqual(status, "shimmed")
        self.assertFalse(os.path.exists(stale))  # PATHEXT prefers .exe; it must not shadow the shim
        with open(os.path.join(self.bin_dir, "llm-find.cmd"), newline="") as f:
            self.assertEqual(
                f.read(),
                '@echo off\r\n"%~dp0locaility-gateway.exe" find %*\r\n',
            )

    def test_link_multicall_windows_dry_run_writes_nothing(self):
        with mock.patch.object(gateway_build.sys, "platform", "win32"):
            actions = dict((name, status) for name, _, status
                           in gateway_build.link_multicall(self.bin_dir, True, None))
        self.assertEqual(len(actions), len(gateway_build.MULTICALL_LINKS))
        for status in actions.values():
            self.assertEqual(status, "would link")
        self.assertFalse(os.path.exists(os.path.join(self.bin_dir, "llm-use.exe")))
        self.assertFalse(os.path.exists(os.path.join(self.bin_dir, "llm-use.cmd")))


class SmokeTestTest(unittest.TestCase):
    def test_missing_binary_is_false(self):
        missing = os.path.join(tempfile.gettempdir(), "no-such-locaility-binary")
        self.assertFalse(gateway_build.smoke_test(missing, timeout=3))

    @unittest.skipIf(sys.platform == "win32", "POSIX shebang scripts do not run on Windows")
    def test_fake_server_answers_health(self):
        tmp = tempfile.mkdtemp(prefix="locaility-smoke-")
        try:
            fake = os.path.join(tmp, "fake-gateway")
            make_executable(fake, FAKE_SERVER)
            self.assertTrue(gateway_build.smoke_test(fake, timeout=15))
        finally:
            shutil.rmtree(tmp, ignore_errors=True)


class GatewayStepDryRunTest(unittest.TestCase):
    """install_gateway() in dry run prints what would happen and runs nothing."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="locaility-dry-")
        self.args = mock.Mock()
        self.args.gateway = None
        self.args.no_build = False
        self.args.install_rust = False
        self.args.yes = True  # never interactive; --yes enforces rust default
        self.args.dry_run = True
        self.args.bin_dir = os.path.join(self.tmp, "bin")
        self.cfg = {"gateway": {"host": "127.0.0.1", "port": 8765}}

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def run_step(self):
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            cli.install_gateway(self.args, self.cfg)
        return buf.getvalue()

    def test_dry_run_with_toolchain_prints_build_steps(self):
        with mock.patch.object(gateway_build, "find_tool", return_value="/usr/bin/cargo"), \
                mock.patch.object(gateway_build, "tool_version", return_value=(1, 90, 0)), \
                mock.patch.object(cli.paths, "save_json") as save:
            out = self.run_step()
        self.assertIn("== Gateway", out)
        self.assertIn("cargo build --release --locked", out)
        self.assertIn("would run it under nice -n 19", out)
        self.assertIn('would save gateway.impl="rust"', out)
        self.assertNotIn("impl", self.cfg["gateway"])  # dry run changes nothing
        save.assert_not_called()

    def test_dry_run_without_toolchain_enforces_rust_by_default(self):
        with mock.patch.object(gateway_build, "find_tool", return_value=None), \
                self.assertRaises(cli.GatewayBuildFailed):
            self.run_step()

    def test_dry_run_auto_without_toolchain_offers_python_with_warning(self):
        self.args.gateway = "auto"
        with mock.patch.object(gateway_build, "find_tool", return_value=None), \
                mock.patch.object(cli.paths, "save_json") as save:
            out = self.run_step()
        self.assertIn("WARNING: Falling back to the Python backup gateway", out)
        self.assertIn("--install-rust", out)  # says how to opt in
        self.assertIn('would save gateway.impl="python"', out)
        save.assert_not_called()

    def test_gateway_python_selects_python_backup(self):
        self.args.gateway = "python"
        with mock.patch.object(gateway_build, "find_tool") as find:
            out = self.run_step()
        find.assert_not_called()
        self.assertIn("Using the Python backup gateway", out)

    def test_dry_run_with_install_rust_prints_rustup_command(self):
        self.args.install_rust = True
        with mock.patch.object(gateway_build, "find_tool", return_value=None), \
                mock.patch.object(cli.paths, "save_json") as save:
            out = self.run_step()
        self.assertIn("would run: sh -c", out)
        self.assertIn("rustup.rs", out)
        self.assertIn("then build the gateway from source", out)
        save.assert_not_called()

    def test_no_build_flag_short_circuits(self):
        self.args.no_build = True
        with mock.patch.object(gateway_build, "find_tool") as find:
            out = self.run_step()
        find.assert_not_called()  # never even looks for cargo
        self.assertIn("Using the Python backup gateway", out)

    def test_mode_rust_missing_toolchain_raises(self):
        self.args.gateway = "rust"
        with mock.patch.object(gateway_build, "find_tool", return_value=None), \
                self.assertRaises(cli.GatewayBuildFailed):
            self.run_step()

    @unittest.skipIf(sys.platform == "win32", "POSIX exec-bit semantics differ on Windows")
    def test_auto_keeps_existing_rust_binary_on_build_failure(self):
        self.args.gateway = "auto"
        binary = os.path.join(self.tmp, "locaility-gateway")
        make_executable(binary, "#!/bin/sh\nexit 0\n")
        self.cfg["gateway"] = {"host": "127.0.0.1", "port": 8765, "impl": "rust", "binary": binary}
        self.args.dry_run = False
        with mock.patch.object(gateway_build, "find_tool", return_value="/usr/bin/cargo"), \
                mock.patch.object(gateway_build, "tool_version", return_value=(1, 90, 0)), \
                mock.patch.object(gateway_build, "build", side_effect=gateway_build.BuildError("boom")):
            out = self.run_step()
        self.assertIn("keeping existing Rust gateway", out)
        self.assertEqual(self.cfg["gateway"]["impl"], "rust")
        self.assertEqual(self.cfg["gateway"]["binary"], binary)


class GwclientSelectionTest(unittest.TestCase):
    """start() picks the Rust binary when the config says so and the file is a
    usable executable; otherwise it runs the Python module. Popen is captured."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="locaility-gw-")
        self.state = os.path.join(self.tmp, "state")
        self.env = mock.patch.dict(os.environ, {"LOCAILITY_STATE": self.state})
        self.env.start()
        self.captured = {}

    def tearDown(self):
        self.env.stop()
        shutil.rmtree(self.tmp, ignore_errors=True)

    def fake_popen(self, argv, **kwargs):
        self.captured["argv"] = list(argv)
        self.captured["env"] = kwargs.get("env")

        class FakeProc:
            pid = 4242

            def poll(self):
                return None

        return FakeProc()

    def start_with(self, cfg, no_rust_on_host=True):
        patches = [
            mock.patch.object(gwclient.subprocess, "Popen", side_effect=self.fake_popen),
            mock.patch.object(gwclient, "is_up", side_effect=[False] + [True] * 5),
        ]
        if no_rust_on_host:
            patches += [
                mock.patch.object(gwclient.shutil, "which", return_value=None),
                mock.patch.object(gwclient.os.path, "expanduser",
                                  side_effect=lambda p: os.path.join(self.tmp, "missing-bin") if ".local" in p else p),
            ]
        with contextlib.ExitStack() as stack:
            for p in patches:
                stack.enter_context(p)
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                url = gwclient.start(cfg, wait=2)
            self.captured["stderr"] = err.getvalue()
            return url

    def rust_cfg(self, binary=None):
        return {"gateway": {"host": "127.0.0.1", "port": 1, "impl": "rust",
                            "binary": binary if binary is not None else "/nonexistent/gateway"}}

    @unittest.skipIf(sys.platform == "win32",
                     "exec-bit selection is POSIX-only; os.access X_OK is True for any existing file on Windows")
    def test_rust_binary_selected_and_autodiscovered_by_default(self):
        binary = os.path.join(self.tmp, "locaility-gateway")
        make_executable(binary, "#!/bin/sh\nexit 0\n")
        self.start_with(self.rust_cfg(binary))
        argv = self.captured["argv"]
        self.assertIn(binary, argv)  # after an optional "nice -n 5" prefix
        self.assertIn("--config", argv)
        self.assertIn("--state-dir", argv)
        self.assertNotIn("locaility.gateway", argv)

        # Unset impl still picks up Rust binary from PATH/home by default.
        self.captured.clear()
        with mock.patch.object(gwclient.shutil, "which", return_value=binary), \
                mock.patch.object(gwclient.os.path, "expanduser",
                                  side_effect=lambda p: os.path.join(self.tmp, "missing-bin") if ".local" in p else p):
            self.start_with({}, no_rust_on_host=False)
        self.assertIn(binary, self.captured["argv"])

    @unittest.skipIf(sys.platform == "win32",
                     "exec-bit selection is POSIX-only; os.access X_OK is True for any existing file on Windows")
    def test_python_when_impl_python_or_missing(self):
        binary = os.path.join(self.tmp, "locaility-gateway")
        make_executable(binary, "#!/bin/sh\nexit 0\n")
        with mock.patch.object(gwclient.shutil, "which", return_value=binary):
            self.start_with({"gateway": {"impl": "python"}}, no_rust_on_host=False)
        self.assertIn("locaility.gateway", self.captured["argv"])
        self.assertIn("Python backup gateway", self.captured["stderr"])

        self.captured.clear()
        self.start_with({})
        argv = self.captured["argv"]
        if argv[:1] == ["nice"]:  # start() runs under nice when it exists
            argv = argv[3:]
        self.assertEqual(argv[0], sys.executable)
        self.assertIn("-m", argv)
        self.assertIn("locaility.gateway", argv)
        self.assertIn("WARNING: Rust gateway binary not found", self.captured["stderr"])

    @unittest.skipIf(sys.platform == "win32",
                     "exec-bit selection is POSIX-only; os.access X_OK is True for any existing file on Windows")
    def test_python_when_rust_binary_missing_or_not_executable(self):
        self.start_with(self.rust_cfg())  # impl rust, file does not exist
        self.assertIn("locaility.gateway", self.captured["argv"])
        plain = os.path.join(self.tmp, "not-executable")
        with open(plain, "w") as f:
            f.write("no exec bit")
        self.start_with(self.rust_cfg(plain))
        self.assertIn("locaility.gateway", self.captured["argv"])

    @unittest.skipIf(sys.platform == "win32", "relies on the POSIX exec-bit gate for Rust binary selection")
    def test_pythonpath_includes_kit_src_for_both(self):
        src = os.path.dirname(os.path.dirname(os.path.abspath(gwclient.__file__)))
        self.start_with({})
        self.assertIn(src, self.captured["env"]["PYTHONPATH"].split(os.pathsep))
        binary = os.path.join(self.tmp, "locaility-gateway")
        make_executable(binary, "#!/bin/sh\nexit 0\n")
        self.start_with(self.rust_cfg(binary))
        self.assertIn(src, self.captured["env"]["PYTHONPATH"].split(os.pathsep))


if __name__ == "__main__":
    unittest.main()