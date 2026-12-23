# src/locaility/setup_cmd.py
"""Python backup implementation of locaility setup (gap report and --mark).

Matches the Rust setup report (gateway/src/setup): --json/--status prints
{version, items:[{id, label, status, summary, command, applicable}], unconfigured_count, reconfigure}.
Without a report flag it prints the unconfigured features, the same list INSTALL.md
step 0 asks agents to walk through. The interactive progressive prompts live in the
Rust binary; this backup never installs services or changes settings by itself.
"""
import json
import os
import sys

from locaility import paths, rules_render, version

USAGE = """usage: locaility setup [options]

  --status | --json     report {version, items, unconfigured_count, reconfigure}
  --reconfigure         report every feature again, including configured ones
  --dry-run             show what would happen; write nothing
  --mark ID=STATUS      record a status (configured or skipped); repeatable
  -h | --help | help    show this help

Features, in priority order: idle_timeout, secret_guard, cloud_send_backs,
service, harness, harness_migrate.
Never installs services or third-party binaries without asking."""

VALID_IDS = ("idle_timeout", "secret_guard", "cloud_send_backs", "service", "harness", "harness_migrate")
MARK_STATUSES = ("configured", "skipped")


def _status_for(cfg, iid, auto):
    rec = (cfg.get("setup") or {}).get(iid) if isinstance(cfg.get("setup"), dict) else None
    if auto or rec == "configured":
        return "configured"
    if rec == "skipped":
        return "skipped"
    return "unconfigured"


def _service_path():
    home = os.environ.get("HOME") or os.environ.get("USERPROFILE")
    if not home:
        return None
    if sys.platform.startswith("linux"):
        return os.path.join(home, ".config", "systemd", "user", "locaility-gateway.service")
    if sys.platform == "darwin":
        return os.path.join(home, "Library", "LaunchAgents", "com.locaility.gateway.plist")
    return None


def inspect(cfg, svc_path="unset"):
    gw = cfg.get("gateway") if isinstance(cfg.get("gateway"), dict) else {}
    idle = gw.get("idle_timeout_s")
    idle_auto = isinstance(idle, int) and not isinstance(idle, bool) and idle >= 0
    if idle_auto and idle == 0:
        idle_summary = "idle auto-unload disabled (gateway.idle_timeout_s = 0)"
    elif idle_auto:
        idle_summary = "idle model slots auto-unload after %ds" % idle
    else:
        idle_auto = False
        idle_summary = "idle auto-unload timeout is not set"

    guard = gw.get("secret_guard") if isinstance(gw.get("secret_guard"), str) else None
    guard_ok = guard in ("redact", "block", "off")
    if guard_ok:
        guard_summary = "request secret guard is set to '%s'" % guard
    elif guard is not None:
        guard_summary = "gateway.secret_guard has an unknown value '%s'" % guard
    else:
        guard_summary = "request secret guard uses the default ('redact')"

    rules = cfg.get("rules") if isinstance(cfg.get("rules"), dict) else {}
    saved_level = rules.get("iteration_level")
    rules_level = rules_render.DEFAULT_LEVEL
    if isinstance(saved_level, str):
        try:
            rules_level = rules_render.normalize_level(saved_level)
        except ValueError:
            pass
    send_backs = rules.get("max_send_backs")
    send_backs_set = isinstance(send_backs, int) and not isinstance(send_backs, bool) and send_backs >= 0
    send_backs_applicable = rules_level != "local-only"
    if send_backs_set:
        if send_backs == 0:
            send_backs_summary = "cloud-to-local send-backs disabled (rules.max_send_backs = 0)"
        else:
            send_backs_summary = "cloud-to-local send-backs capped at %d per prompt" % send_backs
    elif not send_backs_applicable:
        send_backs_summary = "not used in local-only mode"
    else:
        send_backs_summary = "cloud-to-local send-backs use the default (3)"

    svc = _service_path() if svc_path == "unset" else svc_path
    svc_installed = bool(svc) and os.path.isfile(svc)
    svc_summary = ("background gateway service installed (%s)" % svc if svc_installed
                   else "the gateway does not run as a background service yet")

    harness = cfg.get("harness") if isinstance(cfg.get("harness"), dict) else {}
    hid = harness.get("id") if isinstance(harness.get("id"), str) and harness.get("id") else None
    harness_summary = ("agent harness '%s' is wired into config.json" % hid if hid
                       else "no agent harness is selected yet")
    migrate_rec = (cfg.get("setup") or {}).get("harness_migrate") if isinstance(cfg.get("setup"), dict) else None
    if hid is None:
        migrate_summary = "needs a selected harness first (locaility harness select ID)"
    elif migrate_rec == "configured":
        migrate_summary = "harness migration recorded as configured"
    else:
        migrate_summary = "check migration sources with: locaility harness migrate --json (Rust binary)"

    def item(iid, label, auto, summary, command, applicable):
        return {"id": iid, "label": label, "status": _status_for(cfg, iid, auto),
                "summary": summary, "command": command, "applicable": applicable}

    return [
        item("idle_timeout", "Idle auto-unload timeout", idle_auto, idle_summary, "locaility setup", True),
        item("secret_guard", "Request secret guard", guard_ok, guard_summary, "locaility setup", True),
        item("cloud_send_backs", "Cloud-to-local send-backs", send_backs_set, send_backs_summary,
             "locaility setup", send_backs_applicable),
        item("service", "Background gateway service", svc_installed, svc_summary,
             "locaility service install", svc is not None),
        item("harness", "Agent harness", hid is not None, harness_summary,
             "locaility harness select %s" % (hid or "ID"), True),
        item("harness_migrate", "Harness migration", False, migrate_summary,
             "locaility harness migrate", False),
    ]


def _load(cfg_path):
    try:
        with open(cfg_path, encoding="utf-8") as f:
            cfg = json.load(f)
        return cfg if isinstance(cfg, dict) else {}
    except (OSError, ValueError):
        return {}


def main(argv=None):
    argv = list(argv or [])
    if any(a in ("-h", "--help", "help") for a in argv):
        print(USAGE)
        return 0
    reconfigure = "--reconfigure" in argv
    dry_run = "--dry-run" in argv
    marks = []
    i = 0
    while i < len(argv):
        a = argv[i]
        key, eq, inline = a.partition("=")
        if key in ("--reconfigure", "--dry-run", "--status", "--json"):
            pass
        elif key == "--mark":
            if eq:
                marks.append(inline)
            else:
                i += 1
                if i >= len(argv):
                    sys.stderr.write("locaility: --mark needs a value\n")
                    return 2
                marks.append(argv[i])
        else:
            sys.stderr.write("locaility: unknown option %s\n" % a)
            return 2
        i += 1

    st = str(paths.state_dir())
    cfg_path = os.path.join(st, "config.json")
    cfg = _load(cfg_path)
    if marks:
        for m in marks:
            if "=" not in m:
                sys.stderr.write("locaility: --mark expects ID=STATUS, got '%s'\n" % m)
                return 2
            iid, status = m.split("=", 1)
            if status not in MARK_STATUSES:
                sys.stderr.write("locaility: invalid status '%s' (valid: %s)\n" % (status, ", ".join(MARK_STATUSES)))
                return 2
            if iid not in VALID_IDS:
                sys.stderr.write("locaility: unknown setup item '%s'\n" % iid)
                return 2
        for m in marks:
            iid, status = m.split("=", 1)
            setup = cfg.get("setup") if isinstance(cfg.get("setup"), dict) else {}
            setup[iid] = status
            cfg["setup"] = setup
        if not dry_run:
            os.makedirs(st, exist_ok=True)
            tmp = cfg_path + ".tmp"
            with open(tmp, "w", encoding="utf-8") as f:
                json.dump(cfg, f, indent=2)
                f.write("\n")
            os.replace(tmp, cfg_path)
        print("marked: %s" % ", ".join(marks))
        if dry_run:
            print("(dry run: nothing was written)")
        return 0

    items = inspect(cfg)
    if reconfigure:
        for it in items:
            if it["status"] != "unconfigured" and it["applicable"]:
                it["status"] = "unconfigured"
    if "--json" in argv or "--status" in argv:
        print(json.dumps({
            "version": version.kit_version(),
            "items": items,
            "unconfigured_count": sum(1 for it in items if it["status"] == "unconfigured"),
            "reconfigure": reconfigure,
        }, indent=2))
        return 0
    gaps = [it for it in items if it["status"] == "unconfigured"]
    print("")
    print("== Unconfigured features")
    if not gaps:
        print("  none")
    for it in gaps:
        print("  %-16s %s - %s" % (it["id"], it["label"], it["command"]))
    print('Run "locaility setup" (or "locaility setup --json") to configure them.')
    return 0
