# src/locaility/gwclient.py
"""Small client for the local gateway (see docs/gateway-spec.md), used by llm-use and llm-ask.

start() runs the installed Rust gateway binary when the config selects it
(gateway.impl == "rust" with a usable gateway.binary) and the Python reference
prototype otherwise. The kit src directory is on PYTHONPATH either way, because
the Rust gateway drives model loads through the Python hook runtime.
"""
import json
import os
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.request

from . import paths

DEFAULT_PORT = 18765


def settings(cfg):
    g = dict(cfg.get("gateway") or {})
    g.setdefault("host", "127.0.0.1")
    g.setdefault("port", DEFAULT_PORT)
    g.setdefault("admin_token_env", "LOCAILITY_ADMIN_TOKEN")
    return g


def url(cfg):
    env = os.environ.get("LOCAILITY_GATEWAY_URL")
    if env:
        return env.rstrip("/")
    g = settings(cfg)
    return "http://%s:%d" % (g["host"], int(g["port"]))


def headers(cfg, extra=None):
    h = {"Content-Type": "application/json"}
    token = os.environ.get(settings(cfg)["admin_token_env"])
    if token:
        h["Authorization"] = "Bearer " + token
    h.update(extra or {})
    return h


def request(cfg, path, data=None, timeout=10, extra_headers=None):
    body = None if data is None else json.dumps(data).encode()
    req = urllib.request.Request(url(cfg) + path, data=body, method="GET" if data is None else "POST",
                                 headers=headers(cfg, extra_headers))
    with urllib.request.urlopen(req, timeout=timeout) as r:
        text = r.read().decode("utf-8", "replace")
    return json.loads(text) if text.strip() else {}


def is_up(cfg):
    if (cfg.get("gateway") or {}).get("enabled") is False and not os.environ.get("LOCAILITY_GATEWAY_URL"):
        return False
    try:
        return request(cfg, "/health", timeout=2).get("status") == "ok"
    except Exception:
        return False


def pidfile():
    return paths.state_path("gateway.json")


def _is_rust_binary(path):
    if not path or not os.path.isfile(path) or not os.access(path, os.X_OK):
        return False
    py_wrapper = paths.kit_path("bin", "locaility-gateway")
    return os.path.realpath(path) != os.path.realpath(py_wrapper)


def rust_binary(cfg):
    """The installed Rust gateway binary unless gateway.impl == "python".
    Checks configured gateway.binary first; when unset, auto-discovers
    ~/.local/bin/locaility-gateway and PATH (excluding the Python wrapper)."""
    g = cfg.get("gateway") or {}
    if g.get("impl") == "python":
        return None
    configured = g.get("binary")
    if configured:
        return configured if _is_rust_binary(configured) else None
    candidates = [
        os.path.expanduser(os.path.join("~", ".local", "bin", "locaility-gateway")),
        shutil.which("locaility-gateway"),
    ]
    for candidate in candidates:
        if _is_rust_binary(candidate):
            return candidate
    return None


def gateway_argv(cfg):
    """Command line for start(): the Rust binary or the Python backup module,
    always with --config and --state-dir."""
    binary = rust_binary(cfg)
    if binary:
        return [binary, "--config", paths.config_path(), "--state-dir", paths.state_dir()]
    return [sys.executable, "-m", "locaility.gateway", "--config", paths.config_path(),
            "--state-dir", paths.state_dir()]


def start(cfg, wait=15):
    """Start the local gateway in the background (Rust binary by default, or
    Python backup). Returns its URL."""
    if is_up(cfg):
        return url(cfg)
    argv = gateway_argv(cfg)
    if rust_binary(cfg) is None:
        if (cfg.get("gateway") or {}).get("impl") == "python":
            print("locaility: using Python backup gateway (gateway.impl=python)", file=sys.stderr)
        else:
            print("locaility: WARNING: Rust gateway binary not found; falling back to Python backup gateway",
                  file=sys.stderr)
    os.makedirs(paths.state_dir(), exist_ok=True)
    log = open(paths.state_path("gateway.log"), "ab")
    env = dict(os.environ)
    src = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    env["PYTHONPATH"] = src + (os.pathsep + env["PYTHONPATH"] if env.get("PYTHONPATH") else "")
    if shutil.which("nice"):
        argv = ["nice", "-n", "5"] + argv
    proc = subprocess.Popen(argv, stdout=log, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL,
                            start_new_session=True, env=env)
    log.close()
    paths.save_json(pidfile(), {"pid": proc.pid, "started": int(time.time())})
    end = time.time() + wait
    while time.time() < end:
        if proc.poll() is not None:
            break
        if is_up(cfg):
            return url(cfg)
        time.sleep(0.3)
    raise RuntimeError("gateway did not start; see %s" % paths.state_path("gateway.log"))


def stop():
    import signal
    st = paths.load_json(pidfile(), {}) or {}
    pid = st.get("pid")
    if pid:
        try:
            os.killpg(int(pid), signal.SIGTERM)
        except OSError:
            try:
                os.kill(int(pid), signal.SIGTERM)
            except OSError:
                pass
    try:
        os.unlink(pidfile())
    except FileNotFoundError:
        pass
    return bool(pid)
