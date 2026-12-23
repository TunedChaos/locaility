# src/locaility/doctor.py
"""Python backup implementation of locaility doctor [--json].

Runs the same eight checks as the Rust doctor (gateway/src/doctor.rs) and prints
the same text and JSON shapes: {"status": ok|warn|fail, "checks": [{"id", "status", "detail"}]}.
"""
import json
import os
import shutil
import socket
import sqlite3
import sys

from locaility import cli, hardware, paths, version

USAGE = "usage: locaility doctor [--json]"
LINKS = ("locaility", "llm-use", "llm-ask", "llm-find")


def _check(cid, status, detail):
    return {"id": cid, "status": status, "detail": detail}


def _load_config(state_dir):
    try:
        with open(os.path.join(state_dir, "config.json"), encoding="utf-8") as f:
            cfg = json.load(f)
        return cfg if isinstance(cfg, dict) else {}
    except (OSError, ValueError):
        return {}


def overall(checks):
    statuses = [c["status"] for c in checks]
    if "fail" in statuses:
        return "fail"
    if "warn" in statuses:
        return "warn"
    return "ok"


def version_sync_check():
    kit = version.kit_version()
    installed = version.installed_version()
    if installed is None:
        return _check("version_sync", "warn",
                      "kit %s but no installed-version marker; run: locaility install" % kit)
    if installed == kit:
        status, detail = "ok", "kit and install both %s" % kit
    else:
        status, detail = "warn", "kit %s differs from installed %s; run: locaility update" % (kit, installed)
    binary = _binary_version()
    if binary is not None and binary != kit:
        status = "warn"
        detail += "; kit VERSION %s differs from this binary %s; rebuild with: locaility update" % (kit, binary)
    return _check("version_sync", status, detail)


def _binary_version():
    """Version of the built Rust binary, or None when it is not built."""
    import subprocess
    root = paths.kit_path("") if hasattr(paths, "kit_path") else None
    for profile in ("release", "debug"):
        exe = os.path.join(str(root), "gateway", "target", profile, "locaility-gateway")
        if os.path.isfile(exe):
            try:
                out = subprocess.run([exe, "--version"], capture_output=True, text=True, timeout=10).stdout
            except Exception:
                return None
            parts = out.split()
            return parts[1] if len(parts) > 1 and parts[0] == "locaility" else None
    return None


def _runtime_bin_name(cfg):
    server_bin = cfg.get("server_bin")
    if isinstance(server_bin, str) and server_bin:
        return server_bin
    runtime = cfg.get("runtime") or "static"
    if runtime == "static":
        return None
    if runtime == "llamacpp":
        return "llama-server"
    if runtime == "vllm":
        return "vllm"
    if runtime == "sglang":
        py = cfg.get("python")
        return py if isinstance(py, str) and py else "python3"
    if runtime == "mlx":
        return "mlx_lm.server"
    return runtime


def runtime_bin_check(cfg):
    binary = _runtime_bin_name(cfg)
    if binary is None:
        return _check("runtime_bin", "ok", "static runtime: no backend binary required")
    found = shutil.which(binary)
    if found:
        return _check("runtime_bin", "ok", "%s found at %s" % (binary, found))
    return _check("runtime_bin", "fail",
                  "'%s' (runtime '%s') not found on PATH; install the runtime for this profile"
                  % (binary, cfg.get("runtime") or "static"))


def hardware_gpus_check():
    try:
        info = hardware.detect()
    except Exception as e:  # detection must never crash the report
        return _check("hardware_gpus", "warn", "detection failed: %s" % e)
    gpus = info.get("gpus") or []
    if not gpus:
        return _check("hardware_gpus", "warn",
                      "no GPUs detected; CPU-only profile '%s'" % info.get("profile"))
    names = ["%s %s" % (g.get("vendor"), g.get("name")) for g in gpus]
    return _check("hardware_gpus", "ok", "%d GPU(s): %s" % (len(gpus), ", ".join(names)))


def path_links_check():
    local_bin = os.path.expanduser("~/.local/bin")
    missing = [b for b in LINKS
               if not shutil.which(b)
               and not os.path.isfile(os.path.join(local_bin, b))
               and not os.path.isfile(os.path.join(local_bin, b + ".exe"))]
    if not missing:
        return _check("path_links", "ok", "locaility, llm-use, llm-ask, llm-find all reachable")
    return _check("path_links", "warn",
                  "missing from PATH and ~/.local/bin: %s; run: locaility install" % ", ".join(missing))


def _lock_held(path):
    """True when another process holds the download lock (flock on Unix, msvcrt on Windows)."""
    if not os.path.exists(path):
        return False
    try:
        fh = open(path, "r+b")
    except OSError:
        return False
    try:
        if os.name == "nt":
            import msvcrt
            try:
                msvcrt.locking(fh.fileno(), msvcrt.LK_NBLCK, 1)
            except OSError:
                return True
            fh.seek(0)
            msvcrt.locking(fh.fileno(), msvcrt.LK_UNLCK, 1)
            return False
        import fcntl
        try:
            fcntl.flock(fh.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            return True
        fcntl.flock(fh.fileno(), fcntl.LOCK_UN)
        return False
    finally:
        fh.close()


def download_lock_check(state_dir):
    if _lock_held(os.path.join(state_dir, "download.lock")):
        return _check("download_lock", "warn", "download lock held; a model download is in progress")
    return _check("download_lock", "ok", "no download lock held")


def sqlite_wal_check(state_dir):
    db = os.path.join(state_dir, "locaility.db")
    if not os.path.exists(db):
        return _check("sqlite_wal", "warn",
                      "no usage database yet; it is created on first gateway start or log")
    try:
        conn = sqlite3.connect(db)
    except sqlite3.Error as e:
        return _check("sqlite_wal", "fail", "cannot open %s: %s" % (db, e))
    try:
        mode = str(conn.execute("PRAGMA journal_mode").fetchone()[0])
        if mode.lower() != "wal":
            return _check("sqlite_wal", "warn", "journal_mode is '%s', expected 'wal'" % mode)
        qc = str(conn.execute("PRAGMA quick_check").fetchone()[0])
    except sqlite3.Error as e:
        return _check("sqlite_wal", "fail", "cannot read %s: %s" % (db, e))
    finally:
        conn.close()
    if qc == "ok":
        return _check("sqlite_wal", "ok", "WAL mode and quick_check ok")
    return _check("sqlite_wal", "fail", "quick_check returned '%s'" % qc)


def rule_drift_check(state_dir):
    try:
        cfg = _load_config(state_dir)
        level, rounds, send_backs = cli.saved_rules_choice()
        plats = cli.select_platforms([], False)
        import io
        import contextlib
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            cli.check_rules(plats, level=level, max_rounds=rounds, max_send_backs=send_backs, as_json=True)
        data = json.loads(buf.getvalue())
    except Exception as e:
        return _check("rule_drift", "warn", "cannot check rules: %s" % e)
    results = data.get("results") or []
    checked = [r for r in results if r.get("status") != "skip" and r.get("target")]
    stale = [r["id"] for r in checked if r.get("status") != "ok"]
    if not checked:
        return _check("rule_drift", "ok", "no rule targets for detected platforms")
    if not stale:
        return _check("rule_drift", "ok",
                      "all %d rule file(s) up to date (level: %s, max_rounds: %d, max_send_backs: %d)"
                      % (len(checked), level, rounds, send_backs))
    return _check("rule_drift", "warn",
                  "%d stale rule file(s): %s (level: %s, max_rounds: %d, max_send_backs: %d); "
                  "run: locaility rules install"
                  % (len(stale), ", ".join(stale), level, rounds, send_backs))


def gateway_health_check(cfg):
    gw = cfg.get("gateway") or {}
    host = gw.get("host") or "127.0.0.1"
    port = int(gw.get("port") or 18765)
    url = "http://%s:%s/health" % (host, port)
    code = None
    try:
        with socket.create_connection((host, port), timeout=2.0) as s:
            s.sendall(("GET /health HTTP/1.1\r\nHost: %s\r\nConnection: close\r\n\r\n" % host).encode())
            data = s.recv(256).decode("latin-1", "replace")
        parts = data.split()
        if len(parts) >= 2 and parts[1].isdigit():
            code = int(parts[1])
    except OSError:
        code = None
    if code == 200:
        return _check("gateway_health", "ok", "gateway up at %s" % url)
    if code is not None:
        return _check("gateway_health", "warn", "gateway answered HTTP %d at %s" % (code, url))
    return _check("gateway_health", "warn",
                  "gateway not running at %s; start it or check gateway.host/port" % url)


def collect(state_dir=None):
    st = str(state_dir or paths.state_dir())
    cfg = _load_config(st)
    return [
        version_sync_check(),
        runtime_bin_check(cfg),
        hardware_gpus_check(),
        path_links_check(),
        download_lock_check(st),
        sqlite_wal_check(st),
        rule_drift_check(st),
        gateway_health_check(cfg),
    ]


def main(argv=None):
    argv = list(argv or [])
    if any(a in ("-h", "--help", "help") for a in argv):
        print(USAGE)
        return 0
    unknown = [a for a in argv if a != "--json"]
    if unknown:
        sys.stderr.write("locaility doctor: unknown option %s\n%s\n" % (unknown[0], USAGE))
        return 2
    checks = collect()
    status = overall(checks)
    if "--json" in argv:
        print(json.dumps({"status": status, "checks": checks}, indent=2))
    else:
        print("locaility doctor: %s" % status)
        for c in checks:
            print("  %-6s %-15s %s" % (c["status"], c["id"], c["detail"]))
    return 1 if status == "fail" else 0
