# src/locaility/llm_use.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""llm-use: load, unload, and inspect local models within the configured slot budget.

  llm-use list                     configured models, downloaded or not, where loaded, tier, tags, pick hint
  llm-use status                   runtime, gateway, slots and what each holds, queue
  llm-use pick [TASK] [opts]       pick the best model for TASK (--tier small|medium|large --allow-swap --json)
  llm-use load NAME [--slot S]     load NAME into a slot (prints the API model id)
  llm-use NAME                     same as load
  llm-use unload [NAME]            unload one model, or all models
  llm-use release TASK             end a task's slot holds through the gateway (POST /admin/tasks/TASK/release)
  llm-use up                      start the backend (and gateway if enabled)
  llm-use down [--task ID]        release task holds (all, or just --task ID), unload everything, stop backends
  llm-use run [opts] -- CMD...     unload models, run CMD niced, save output to log file
  llm-use wait [opts]              block until a gateway event matches (see docs/events.md)
  llm-use gateway start|stop|status

With the gateway running, load and unload go through its admin API, so they wait for in-flight
requests and agree with the gateway's queue. Without it, a lock serializes agents. Models that are
not downloaded yet are refused unless --allow-download is given (ask the user first).
Run "llm-use down" when your work is done.
"wait" is the event-driven replacement for polling: it blocks until a gateway event
matches (--for open|idle|ready|drained|done|failed or a concrete type), with --stream to
follow the live event stream. See docs/events.md.
Exit codes: 0 ok, 2 usage or unknown model or slot, 3 not downloaded, 4 lock timeout, 5 server error, 6 timeout, 124 event wait timeout.
"""
import contextlib
import json
import os
import shutil
import subprocess
import sys
import time
import urllib.error

from . import error_slice, gwclient, hardware, paths, selector, wait_client
from .runtime import RuntimeFailure, get_runtime, is_downloaded
from .slots import PlacementError, effective_device, slot_list

try:
    import fcntl
except ImportError:  # native Windows: no lock (use WSL)
    fcntl = None

COMMANDS = ("list", "status", "pick", "load", "unload", "release", "up", "down", "run", "wait", "gateway", "-h", "--help", "help")
RUN_USAGE = """llm-use run: run a resource-intensive command with models unloaded and logs captured.

  llm-use run [--log PATH] [--keep-loaded] [--nice N] [--tail N]
              [--json] [--errors-only] [--notify-url URL]
              [--notify-token-env VAR] [--notify-include-tail] [--on-done CMD]
              -- COMMAND [ARGS...]

Options:
  --log PATH              log file path (default: <state-dir>/logs/last-run.log)
  --keep-loaded           keep loaded models warm instead of unloading first
  --nice N                nice priority on Unix (default: 10; 0 disables nice)
  --tail N                tail lines in failure output / JSON (default: 40; 0 disables)
  --json                  print completion summary JSON to stdout
  --errors-only           on failure, print only sliced error lines and add error_slice to JSON
  --notify-url URL        POST completion JSON to this webhook URL when finished;
                          sends command and metadata only (add --notify-include-tail for log tail)
  --notify-token-env VAR  env var holding bearer token for --notify-url (default: LOCAILITY_NOTIFY_TOKEN)
  --notify-include-tail   include the log tail in the --notify-url body
  --on-done CMD           shell command run on completion (receives JSON on stdin + LOCAILITY_* env)
  -h, --help              show this help"""


def log(msg):
    print("llm-use: " + msg, file=sys.stderr)


@contextlib.contextmanager
def switch_lock(timeout=None):
    timeout = float(timeout if timeout is not None else os.environ.get("LLM_USE_LOCK_TIMEOUT", 1800))
    if fcntl is None:
        yield
        return
    os.makedirs(paths.state_dir(), exist_ok=True)
    with open(paths.state_path("llm-use.lock"), "w") as f:
        end = time.time() + timeout
        while True:
            try:
                fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except OSError:
                if time.time() > end:
                    raise RuntimeFailure("could not get the model switch lock", 4)
                time.sleep(1)
        try:
            yield
        finally:
            fcntl.flock(f, fcntl.LOCK_UN)


def gateway_error(e):
    if isinstance(e, urllib.error.HTTPError):
        try:
            msg = json.loads(e.read().decode("utf-8", "replace")).get("error", {}).get("message")
        except Exception:
            msg = None
        code = {404: 2, 413: 2, 400: 2}.get(e.code, 5)
        return RuntimeFailure("gateway: HTTP %d %s" % (e.code, msg or ""), code)
    return RuntimeFailure("gateway: %s" % e, 5)


def release_task(cfg, task=None):
    """End task holds through the gateway admin API (issue #16): one task's
    holds, or every hold when task is None. Raises on gateway errors; the
    caller decides how strict to be."""
    path = "/admin/tasks/release-all" if task is None else "/admin/tasks/%s/release" % task
    return gwclient.request(cfg, path, {}, timeout=30)


def where_loaded(cfg, rt, gw):
    if gw:
        try:
            return {s["model"]: s["name"] for s in gwclient.request(cfg, "/admin/slots")["slots"] if s.get("model")}
        except Exception:
            return {}
    return {m: s for s, m in rt.assignments().items()} if rt.running() else {}


def collect_slot_snapshots(cfg, rt, gw):
    if gw:
        try:
            return gwclient.request(cfg, "/admin/slots").get("slots", [])
        except Exception:
            pass
    held = rt.assignments() if rt.running() else {}
    # Issue #27: standalone snapshots carry the effective device so the
    # selector can prefer a dedicated CPU slot for small work, mirroring the
    # gateway's /admin/slots payloads and the Rust cli_use path.
    profile = hardware.cached_profile()
    return [{
        "name": s["name"], "memory_gib": s.get("memory_gib"),
        "model": held.get(s["name"]), "state": "ready" if held.get(s["name"]) else "empty",
        "device": effective_device(s, profile),
    } for s in slot_list(cfg)]


def cmd_list(cfg, rt, gw):
    loaded = where_loaded(cfg, rt, gw)
    if not cfg.get("models"):
        print("no models configured; add them to %s (see profiles/)" % paths.config_path())
    for m in cfg.get("models", []):
        name = m["name"]
        tier = selector.infer_tier(name, m)
        state = ("loaded in " + loaded[name]) if name in loaded else ("downloaded" if is_downloaded(m) else "NOT DOWNLOADED")
        print("%s  [%s]  tier=%s  ctx=%s  memory~%sG  size~%sG" % (name, state, tier, m.get("context", "?"),
                                                                  m.get("memory_gib", "?"), m.get("size_gib", "?")))
        if m.get("roles") or m.get("tags"):
            print("  roles/tags: " + ", ".join(list(m.get("roles", [])) + list(m.get("tags", []))))
        if m.get("pick"):
            print("  pick: " + m["pick"])


def cmd_status(cfg, rt, gw):
    up = rt.running() and rt.healthy()
    print("runtime: %s (%s)" % (rt.name, "up" if up else "down"))
    print("gateway: %s" % (gwclient.url(cfg) + "/v1  (point agents here)" if gw else "not running"))
    if gw:
        slots = gwclient.request(cfg, "/admin/slots")["slots"]
        queue = gwclient.request(cfg, "/admin/queue").get("models", {})
        for s in slots:
            print("  %s  role=%s  budget=%sG  cap=%s  %s  %s  in_flight=%s" % (
                s["name"], s.get("role"), s.get("memory_gib"), s.get("max_concurrency"), s.get("state"),
                s.get("model") or "-", s.get("in_flight", 0)))
        waiting = {k: v for k, v in queue.items() if v.get("waiting")}
        print("queue: %s" % (", ".join("%s=%d" % (k, v["waiting"]) for k, v in waiting.items()) or "empty"))
        return
    print("endpoint: %s/v1" % rt.base_url())
    held = rt.assignments() if up else {}
    for s in slot_list(cfg):
        print("  %s  role=%s  budget=%sG  cap=%s  %s" % (s["name"], s.get("role"), s.get("memory_gib"),
                                                        s.get("max_concurrency"), held.get(s["name"]) or "-"))


def take_opt(argv, name):
    if name in argv:
        i = argv.index(name)
        if i + 1 >= len(argv):
            raise RuntimeFailure("%s needs a value" % name, 2)
        val = argv[i + 1]
        del argv[i:i + 2]
        return val
    return None


def parse_run_args(argv, state_dir=None):
    """Parse options for `llm-use run`; returns None on --help, else an options dict."""
    base = state_dir or paths.state_dir()
    opts = {
        "log_path": os.path.join(base, "logs", "last-run.log"),
        "keep_loaded": False,
        "nice": 10,
        "tail": 40,
        "json": False,
        "errors_only": False,
        "notify_url": None,
        "notify_token_env": "LOCAILITY_NOTIFY_TOKEN",
        "notify_include_tail": False,
        "on_done": None,
        "cmd": [],
    }
    i = 0
    while i < len(argv):
        a = argv[i]
        if a == "--":
            opts["cmd"] = list(argv[i + 1:])
            break
        if a in ("-h", "--help"):
            return None
        if not a.startswith("-"):
            opts["cmd"] = list(argv[i:])
            break
        if a == "--keep-loaded":
            opts["keep_loaded"] = True
        elif a == "--json":
            opts["json"] = True
        elif a == "--errors-only":
            opts["errors_only"] = True
        elif a == "--notify-include-tail":
            opts["notify_include_tail"] = True
        elif a in ("--log", "--nice", "--tail", "--notify-url", "--notify-token-env", "--on-done"):
            i += 1
            if i >= len(argv):
                raise RuntimeFailure("%s needs a value" % a, 2)
            val = argv[i]
            if a == "--log":
                opts["log_path"] = os.path.expanduser(val)
            elif a in ("--nice", "--tail"):
                try:
                    n = int(val)
                except ValueError:
                    raise RuntimeFailure("%s must be an integer" % a, 2)
                if a == "--tail" and n < 0:
                    raise RuntimeFailure("--tail must be a non-negative integer", 2)
                opts[a[2:]] = n
            else:
                opts[a[2:].replace("-", "_")] = val
        else:
            raise RuntimeFailure("unknown option: %s" % a, 2)
        i += 1
    if not opts["cmd"]:
        raise RuntimeFailure("missing command after 'run' (example: llm-use run -- cargo build)", 2)
    return opts


def _unload_for_build():
    try:
        cfg = paths.load_config()
    except Exception:
        return False
    rt = get_runtime(cfg)
    if gwclient.is_up(cfg):
        try:
            gwclient.request(cfg, "/admin/unload", {"all": True}, timeout=1800)
        except Exception:
            pass
    with switch_lock():
        rt.down()
    log("unloaded models for task")
    return True


def execute_run(opts):
    """Run command per parsed options dict; returns RunResult dict."""
    import urllib.request

    unloaded = False if opts["keep_loaded"] else bool(_unload_for_build())
    parent = os.path.dirname(os.path.abspath(opts["log_path"]))
    os.makedirs(parent, exist_ok=True)
    cmd = list(opts["cmd"])
    if opts["nice"] > 0 and shutil.which("nice"):
        cmd = ["nice", "-n", str(opts["nice"])] + cmd
    t0 = time.monotonic()
    try:
        with open(opts["log_path"], "wb") as lf:
            proc = subprocess.run(cmd, stdin=subprocess.DEVNULL, stdout=lf, stderr=subprocess.STDOUT)
        code = proc.returncode
    except FileNotFoundError:
        raise RuntimeFailure("command not found: %s" % opts["cmd"][0], 127)
    except OSError as e:
        raise RuntimeFailure("failed to start %s: %s" % (opts["cmd"][0], e), 127)
    duration_ms = int((time.monotonic() - t0) * 1000)
    try:
        with open(opts["log_path"], encoding="utf-8", errors="replace") as f:
            lines = f.read().splitlines()
    except OSError:
        lines = []
    tail_n = opts["tail"]
    tail = lines[-tail_n:] if (tail_n > 0 and lines) else []
    res = {
        "status": "ok" if code == 0 else "failed",
        "exit_code": code,
        "duration_ms": duration_ms,
        "log": opts["log_path"],
        "lines": len(lines),
        "tail": tail,
        "unloaded": unloaded,
        "command": list(opts["cmd"]),
    }
    if opts.get("errors_only"):
        res["error_slice"] = error_slice.extract_errors("\n".join(lines))
    _fire_callbacks(opts, res, urllib.request)
    return res


def _fire_callbacks(opts, res, urllib_request):
    if not opts.get("notify_url") and not opts.get("on_done"):
        return
    payload = json.dumps(res).encode("utf-8")
    if opts.get("notify_url"):
        wh = dict(res)
        if not opts.get("notify_include_tail"):
            wh["tail"] = []
        wh_payload = json.dumps(wh).encode("utf-8")
        headers = {"Content-Type": "application/json"}
        tok = os.environ.get(opts.get("notify_token_env") or "LOCAILITY_NOTIFY_TOKEN", "")
        if tok:
            headers["Authorization"] = "Bearer " + tok
        req = urllib_request.Request(opts["notify_url"], data=wh_payload, headers=headers, method="POST")
        try:
            with urllib_request.urlopen(req, timeout=15) as resp:
                if resp.status >= 400:
                    log("notify webhook %s returned HTTP %d" % (opts["notify_url"], resp.status))
        except Exception as e:
            log("notify webhook %s error: %s" % (opts["notify_url"], e))
    if opts.get("on_done"):
        env = dict(os.environ)
        env["LOCAILITY_EXIT_CODE"] = str(res["exit_code"])
        env["LOCAILITY_STATUS"] = res["status"]
        env["LOCAILITY_LOG"] = res["log"]
        env["LOCAILITY_DURATION_MS"] = str(res["duration_ms"])
        env["LOCAILITY_LINES"] = str(res["lines"])
        try:
            proc = subprocess.run(opts["on_done"], shell=True, input=payload, env=env, stdout=subprocess.DEVNULL)
            if proc.returncode != 0:
                log("--on-done hook exited %d" % proc.returncode)
        except Exception as e:
            log("--on-done hook failed: %s" % e)


def cmd_run(argv):
    try:
        opts = parse_run_args(argv)
    except RuntimeFailure as e:
        log(str(e))
        return e.code
    if opts is None:
        print(RUN_USAGE)
        return 0
    try:
        res = execute_run(opts)
    except RuntimeFailure as e:
        log(str(e))
        return e.code
    if opts["json"]:
        print(json.dumps(res))
    else:
        log("command exited %d in %.1fs (log: %s, %d lines)" % (
            res["exit_code"], res["duration_ms"] / 1000.0, res["log"], res["lines"]))
        if res["exit_code"] != 0 and res["tail"]:
            print("--- last %d lines of %s ---" % (len(res["tail"]), res["log"]), file=sys.stderr)
            for line in res["tail"]:
                print(line, file=sys.stderr)
    return res["exit_code"]


def cmd_top(argv, cfg):
    once = "--once" in argv
    interval = 2.0
    for i, a in enumerate(argv):
        if a == "--interval" and i + 1 < len(argv):
            try:
                interval = max(0.5, float(argv[i + 1]))
            except ValueError:
                log("invalid --interval")
                return 2
    while True:
        up = gwclient.is_up(cfg)
        if not up:
            print("gateway: down (%s)" % gwclient.url(cfg))
        else:
            health = gwclient.request(cfg, "/health", method="GET") or {}
            slots = (gwclient.request(cfg, "/admin/slots", method="GET") or {}).get("slots", [])
            queue = gwclient.request(cfg, "/admin/queue", method="GET") or {}
            usage = gwclient.request(cfg, "/admin/usage", method="GET") or {}
            print("gateway: up (%s)  version=%s  slots=%d  queued=%d" % (
                gwclient.url(cfg), health.get("version", "?"), len(slots), queue.get("queued", 0)))
            for sl in slots:
                print("  %s  role=%s  state=%s  model=%s  in_flight=%s" % (
                    sl.get("name"), sl.get("role"), sl.get("state"), sl.get("model") or "-", sl.get("in_flight", 0)))
            print("usage: local=%s  skipped=%s  local_pct=%s%%" % (
                usage.get("local_requests", 0), usage.get("skipped", 0), usage.get("local_pct", 0)))
        if once:
            return 0
        try:
            time.sleep(interval)
        except KeyboardInterrupt:
            return 0

def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    if argv and argv[0] == "run":
        return cmd_run(argv[1:])
    if argv and argv[0] == "wait":
        return wait_client.cmd_wait(argv[1:])
    allow = "--allow-download" in argv
    argv = [a for a in argv if a != "--allow-download"]
    if not argv or argv[0] in ("-h", "--help", "help"):
        print(__doc__.strip())
        return 0
    cmd = argv[0]
    if cmd not in COMMANDS:
        argv = ["load"] + argv
        cmd = "load"
    try:
        slot = take_opt(argv, "--slot")
        cfg = paths.load_config()
        rt = get_runtime(cfg)
        gw = gwclient.is_up(cfg)
        if cmd == "list":
            cmd_list(cfg, rt, gw)
        elif cmd == "pick":
            allow_swap = "--allow-swap" in argv
            json_out = "--json" in argv
            tier = take_opt(argv, "--tier")
            rest = [a for a in argv[1:] if a not in ("--allow-swap", "--json")]
            task = rest[0] if rest else None
            try:
                pick = selector.select_model(
                    cfg, collect_slot_snapshots(cfg, rt, gw), is_downloaded,
                    task=task, tier=tier, allow_swap=allow_swap, require_downloaded=True,
                )
            except ValueError as e:
                log(str(e))
                return 2
            print(json.dumps(pick) if json_out else pick["model"])
        elif cmd == "status":
            cmd_status(cfg, rt, gw)
        elif cmd == "load":
            if len(argv) < 2:
                log("usage: llm-use load NAME [--slot S]")
                return 2
            name = argv[1]
            if gw:
                rt.check_downloaded(rt.model(name), allow)
                try:
                    body = {"model": name}
                    if slot:
                        body["slot"] = slot
                    res = gwclient.request(cfg, "/admin/load", body, timeout=float(cfg.get("load_timeout", 900)) + 60)
                except Exception as e:
                    raise gateway_error(e)
                log("%s ready in %s; use %s/v1" % (name, res.get("name", "a slot"), gwclient.url(cfg)))
            else:
                with switch_lock():
                    where = rt.load(name, allow_download=allow, slot=slot)
                log("%s ready in %s at %s/v1" % (name, where, rt.url_for(name) or rt.base_url()))
            print(rt.api_model(name))
        elif cmd == "unload":
            name = argv[1] if len(argv) > 1 else None
            if gw:
                try:
                    gwclient.request(cfg, "/admin/unload", {"model": name} if name else {"all": True}, timeout=1800)
                except Exception as e:
                    raise gateway_error(e)
            else:
                with switch_lock():
                    rt.unload(name)
            log("unloaded %s" % (name or "all models"))
        elif cmd == "release":
            task = argv[1] if len(argv) > 1 and not argv[1].startswith("-") else None
            if task is None:
                log("usage: llm-use release TASK")
                return 2
            if not gw:
                log("gateway is not running; no task holds to release")
                return 2
            try:
                res = release_task(cfg, task)
            except Exception as e:
                raise gateway_error(e)
            freed = res.get("released") if isinstance(res, dict) else None
            count = len(freed) if isinstance(freed, (list, tuple)) else (freed if isinstance(freed, int) else 0)
            log("released %d hold%s for task %s" % (count, "" if count == 1 else "s", task))
        elif cmd == "up":
            with switch_lock():
                if rt.name == "llamacpp":
                    rt.up()
            if (cfg.get("gateway") or {}).get("enabled", True) and not gw:
                gwclient.start(cfg)
            log("ready; point agents at %s/v1" % (gwclient.url(cfg) if gwclient.is_up(cfg) else rt.base_url()))
        elif cmd == "down":
            task = take_opt(argv, "--task")
            if gw:
                # Release task holds before unloading so no slot is left claimed
                # (issue #16); a failing gateway call must not block the shutdown.
                try:
                    release_task(cfg, task)
                except Exception as e:
                    log("gateway task release failed (%s); unloading anyway" % e)
                try:
                    gwclient.request(cfg, "/admin/unload", {"all": True}, timeout=1800)
                except Exception as e:
                    log("gateway unload failed (%s); stopping backends anyway" % e)
            with switch_lock():
                rt.down()
            log("models unloaded and backends stopped" + ("; the gateway stays up (llm-use gateway stop)" if gw else ""))
        elif cmd == "gateway":
            sub = argv[1] if len(argv) > 1 else "status"
            if sub == "start":
                print(gwclient.start(cfg) + "/v1")
            elif sub == "stop":
                log("gateway stopped" if gwclient.stop() else "no gateway started by llm-use")
            else:
                print("up at %s/v1" % gwclient.url(cfg) if gw else "not running")
        return 0
    except paths.ConfigError as e:
        log(str(e))
        return 2
    except PlacementError as e:
        log(str(e))
        return e.code
    except RuntimeFailure as e:
        log(str(e))
        return e.code
    except RuntimeError as e:
        log(str(e))
        return 5
    except KeyboardInterrupt:
        return 130


if __name__ == "__main__":
    sys.exit(main())
