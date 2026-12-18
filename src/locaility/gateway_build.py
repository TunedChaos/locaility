# src/locaility/gateway_build.py
"""Build and install the Rust gateway from source.

Policy: the project ships source only, never compiled binaries. The installer
builds gateway/ (binary locaility-gateway) on the user's machine with cargo and
falls back to the Python prototype (src/locaility/gateway.py) when that is not
possible. Every function here is used by the installer's "== Gateway" step.
"""
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

BUILD_NAME = "locaility-gateway"
MULTICALL_LINKS = ("locaility", "locaility-node", "llm-use", "llm-ask", "llm-find", "locaility-mcp")
MULTICALL_SUBCMDS = {
    "locaility": "kit",
    "locaility-node": "node",
    "llm-use": "use",
    "llm-ask": "ask",
    "llm-find": "find",
    "locaility-mcp": "mcp",
}
RUSTUP_CMD = ('sh -c "curl --proto \'=https\' --tlsv1.2 -sSf https://sh.rustup.rs | '
              'sh -s -- -y --profile minimal --no-modify-path"')
_TAIL_LINES = 20


class BuildError(Exception):
    """The cargo build or the smoke test failed; the message carries the output tail."""


def binary_name():
    """The gateway binary name, with .exe on Windows."""
    return BUILD_NAME + (".exe" if sys.platform == "win32" else "")


def release_binary_path(kit_dir):
    """gateway/target/release/<binary> inside the kit checkout."""
    return os.path.join(kit_dir, "gateway", "target", "release", binary_name())


def find_tool(name):
    """Absolute path to a tool (cargo, rustc): first on PATH, then ~/.cargo/bin.
    Returns None when it is nowhere."""
    found = shutil.which(name)
    if found:
        return found
    fallback = os.path.expanduser(os.path.join("~", ".cargo", "bin", name))
    if os.path.isfile(fallback) and os.access(fallback, os.X_OK):
        return fallback
    return None


def rustup_install_cmd():
    """The user-level rustup install command: minimal profile, no PATH edits
    (cargo then lives at ~/.cargo/bin/cargo). Run it as a shell command."""
    return RUSTUP_CMD


def _fmt_version(ver):
    return ".".join(str(p) for p in ver) if ver else None


_PACKAGE_VERSION_RE = re.compile(r'rust-version\s*=\s*"(\d+(?:\.\d+){1,2})"')
_TOOL_VERSION_RE = re.compile(r"\b(?:cargo|rustc)\s+(\d+)\.(\d+)(?:\.(\d+))?")


def parse_rust_version(cargo_toml_text):
    """Read rust-version = "X.Y" or "X.Y.Z" from the [package] section.

    Returns a tuple like (1, 89) or (1, 89, 0), or None when absent."""
    in_package = False
    for line in cargo_toml_text.splitlines():
        stripped = line.strip()
        if stripped.startswith("["):
            in_package = stripped == "[package]"
            continue
        if not in_package:
            continue
        match = _PACKAGE_VERSION_RE.match(stripped)
        if match:
            return tuple(int(part) for part in match.group(1).split("."))
    return None


def tool_version(cmd):
    """Run "cmd --version" (e.g. ["cargo"]) and parse "cargo 1.85.0 (...)".

    Returns a tuple like (1, 85, 0), or None when the tool is missing, fails,
    or prints an unparsable version."""
    try:
        proc = subprocess.run(cmd + ["--version"], capture_output=True, text=True, timeout=30)
    except (OSError, subprocess.TimeoutExpired):
        return None
    if proc.returncode != 0:
        return None
    match = _TOOL_VERSION_RE.search(proc.stdout or "")
    if not match:
        return None
    return tuple(int(part) for part in match.groups() if part is not None)


def decide(cargo_ver, rustc_ver, min_ver, mode, consent):
    """Pure decision function, no I/O. mode is "auto"|"rust"|"python"; consent is
    True (install rustup), False (declined), or None (never asked, e.g. --yes
    without --install-rust). Returns {"action": "build"|"install-rust"|"python"|"error",
    "reason": str}."""
    if mode == "python":
        return {"action": "python",
                "reason": "Python backup gateway selected (--gateway python or --no-build)"}
    have_toolchain = cargo_ver is not None and rustc_ver is not None
    if have_toolchain and (min_ver is None or (cargo_ver >= min_ver and rustc_ver >= min_ver)):
        reason = "Rust toolchain found"
        if min_ver is not None:
            reason += " and meets the rust-version %s minimum" % _fmt_version(min_ver)
        return {"action": "build", "reason": reason}
    if consent is True:
        return {"action": "install-rust", "reason": "installing the Rust toolchain with rustup for this user"}
    detail = _toolchain_detail(cargo_ver, rustc_ver, min_ver)
    if mode == "rust":
        if consent is False:
            return {"action": "error",
                    "reason": "Rust gateway is the default, but %s and rustup install was declined; "
                              "install Rust or pass --gateway python to select the Python backup" % detail}
        return {"action": "error",
                "reason": "Rust gateway is the default, but %s; pass --install-rust to install Rust with rustup, "
                          "or pass --gateway python to select the Python backup" % detail}
    if consent is False:
        return {"action": "python", "reason": "user declined rustup install (falling back to Python backup gateway)"}
    # consent is None: never asked, so do not install anything behind the user's back.
    return {"action": "python",
            "reason": "%s; pass --install-rust to install Rust with rustup and build the "
                      "gateway from source (falling back to Python backup gateway)" % _capital(detail)}


def _capital(text):
    return text[:1].upper() + text[1:] if text else text


def _toolchain_detail(cargo_ver, rustc_ver, min_ver):
    if cargo_ver is None or rustc_ver is None:
        return "no complete Rust toolchain (cargo and rustc) was found"
    return ("the installed toolchain (cargo %s, rustc %s) is older than the required rust-version %s"
            % (_fmt_version(cargo_ver), _fmt_version(rustc_ver), _fmt_version(min_ver)))


def build_jobs():
    """Capped parallelism for the build: at most 8 jobs, half the CPUs, at least 1."""
    return min(8, max(1, (os.cpu_count() or 1) // 2))


def output_tail(text):
    """The last lines of command output, for error messages."""
    lines = (text or "").splitlines()
    return "\n".join(lines[-_TAIL_LINES:])


def build(kit_dir, cargo, dry_run):
    """cargo build --release --locked -j N in gateway/, under nice -n 19 when nice
    exists. Returns the path to gateway/target/release/locaility-gateway(.exe).
    Raises BuildError with the tail of the output on failure. Dry run returns the
    expected path without running anything."""
    binary = release_binary_path(kit_dir)
    argv = [cargo, "build", "--release", "--locked", "-j", str(build_jobs())]
    if shutil.which("nice"):
        argv = ["nice", "-n", "19"] + argv
    if dry_run:
        return binary
    gateway_dir = os.path.join(kit_dir, "gateway")
    proc = subprocess.run(argv, cwd=gateway_dir, capture_output=True, text=True)
    if proc.returncode != 0:
        raise BuildError("cargo build failed (exit %d):\n%s"
                         % (proc.returncode, output_tail((proc.stdout or "") + (proc.stderr or ""))))
    if not os.path.exists(binary):
        raise BuildError("cargo build finished but %s is missing" % binary)
    return binary


def free_port():
    """A port nothing is listening on right now (bind, read, release)."""
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def smoke_test(binary, timeout=15):
    """Start the built binary with a minimal "static" config, poll GET /health
    until it answers {"status": "ok"} or the timeout passes, then terminate it.
    Always cleans up the process and the temp dir. Returns True on success."""
    tmp = tempfile.mkdtemp(prefix="locaility-gateway-smoke-")
    proc = None
    try:
        port = free_port()
        config_path = os.path.join(tmp, "config.json")
        cfg = {"runtime": "static",
               "gateway": {"host": "127.0.0.1", "port": port},
               "slots": [], "models": {}}
        with open(config_path, "w", encoding="utf-8") as f:
            json.dump(cfg, f)
        proc = subprocess.Popen([binary, "--config", config_path, "--state-dir", tmp],
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                stdin=subprocess.DEVNULL)
        deadline = time.time() + timeout
        while time.time() < deadline:
            if proc.poll() is not None:
                return False  # exited before becoming healthy
            try:
                with urllib.request.urlopen("http://127.0.0.1:%d/health" % port, timeout=2) as resp:
                    if json.loads(resp.read().decode("utf-8", "replace")).get("status") == "ok":
                        return True
            except (urllib.error.URLError, OSError, ValueError):
                pass  # not listening yet
            time.sleep(0.2)
        return False
    except OSError:
        return False
    finally:
        if proc is not None and proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)
        shutil.rmtree(tmp, ignore_errors=True)


def install_binary(binary, bin_dir, dry_run):
    """Atomically install the built binary to bin_dir/locaility-gateway (mode 755).
    Copies to a sibling temp file and replaces dest so running instances do not
    trigger ETXTBSY (Text file busy) and symlinks are replaced without following."""
    bin_dir = os.path.expanduser(bin_dir)
    dest = os.path.join(bin_dir, BUILD_NAME)
    if dry_run:
        return dest
    os.makedirs(bin_dir, exist_ok=True)
    tmp = os.path.join(bin_dir, ".%s.tmp.%d" % (BUILD_NAME, os.getpid()))
    try:
        shutil.copy2(binary, tmp)
        os.chmod(tmp, 0o755)
        os.replace(tmp, dest)
    except Exception:
        if os.path.exists(tmp):
            os.unlink(tmp)
        raise
    return dest


def _render_cmd_shim(target_name, subcmd):
    """A .cmd shim forwarding every argument to a gateway subcommand (CRLF)."""
    return '@echo off\r\n"%~dp0' + target_name + '" ' + subcmd + ' %*\r\n'


def _install_windows_link(bin_dir, target, name):
    """Install one Windows multi-call entry with a fallback chain: a symlink
    (needs Developer Mode or admin rights), an NTFS hardlink (same volume),
    or a .cmd shim next to the gateway binary (works across volumes).
    Returns the tier that succeeded: "linked", "hardlinked", or "shimmed"."""
    os.makedirs(bin_dir, exist_ok=True)
    link = os.path.join(bin_dir, name + ".exe")
    if os.path.lexists(link):
        os.unlink(link)
    try:
        os.symlink(target, link)
        return "linked"
    except OSError:
        pass
    try:
        os.link(target, link)
        return "hardlinked"
    except OSError:
        pass
    # A stale .exe copy from an older install would shadow the shim (PATHEXT
    # prefers .exe), so make sure the link path is clear before shimming.
    if os.path.lexists(link):
        os.unlink(link)
    with open(os.path.join(bin_dir, name + ".cmd"), "w", newline="") as fh:
        fh.write(_render_cmd_shim(BUILD_NAME + ".exe", MULTICALL_SUBCMDS[name]))
    return "shimmed"


def link_multicall(bin_dir, dry_run, kit_bin_dir=None):
    """Link multi-call tool names to the installed Rust locaility-gateway binary.
    Replaces missing paths and our own Python launcher symlinks; skips unrelated user files.
    On Windows, symlinks usually need privileges, so fall back to an NTFS
    hardlink and then to a .cmd shim next to the gateway binary."""
    bin_dir = os.path.expanduser(bin_dir)
    if kit_bin_dir is None:
        kit_bin_dir = os.path.join(
            os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))), "bin"
        )
    target = os.path.join(bin_dir, BUILD_NAME)
    actions = []
    for name in MULTICALL_LINKS:
        if sys.platform == "win32":
            dst = os.path.join(bin_dir, name + ".exe")
            if dry_run:
                actions.append((name, dst, "would link"))
                continue
            actions.append((name, dst, _install_windows_link(bin_dir, target, name)))
            continue
        dst = os.path.join(bin_dir, name)
        kit_src = os.path.realpath(os.path.join(kit_bin_dir, name))
        if os.path.islink(dst) and os.path.realpath(dst) == os.path.realpath(target):
            actions.append((name, dst, "unchanged"))
            continue
        if os.path.lexists(dst):
            if not os.path.islink(dst) or os.path.realpath(dst) != kit_src:
                actions.append((name, dst, "skip"))
                continue
        actions.append((name, dst, "would link" if dry_run else "linked"))
        if not dry_run:
            os.makedirs(bin_dir, exist_ok=True)
            tmp = os.path.join(bin_dir, ".%s.link.%d" % (name, os.getpid()))
            try:
                os.symlink(BUILD_NAME, tmp)
                os.replace(tmp, dst)
            except Exception:
                if os.path.lexists(tmp):
                    os.unlink(tmp)
                raise
    return actions
