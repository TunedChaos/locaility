# src/locaility/cli_rules.py
"""Rules helpers shared by the installer and the rules subcommands.

Extracted from cli.py to keep it under the line limit: platform loading,
saved rules choices from config.json, interactive prompts, rule file
write/check/remove, and the argparse type wrappers for the iteration
flags. Mirrors the Rust gateway/src/cli_kit.rs implementations. cli.py
re-exports everything here so existing callers keep working. Standard
library only, Python 3.9+.
"""
import argparse
import json
import os
import sys

from . import paths, rules_render


def out(msg=""):
    print(msg)


def load_platforms():
    return paths.load_json(paths.kit_path("rules", "platforms.json"))["platforms"]


def rules_text(level=rules_render.DEFAULT_LEVEL, max_rounds=rules_render.DEFAULT_MAX_ROUNDS,
               max_send_backs=rules_render.DEFAULT_MAX_SEND_BACKS):
    with open(paths.kit_path("rules", "local-first.md"), encoding="utf-8") as f:
        return rules_render.render_level(f.read(), level, max_rounds, max_send_backs)


def saved_rules_choice():
    """(level, max_rounds, max_send_backs) stored in config.json under "rules",
    or the defaults. 0 is a valid saved send-backs value (disables them);
    only a missing or malformed value falls back to the default."""
    cfg = paths.load_json(paths.config_path(), {}) or {}
    rules = cfg.get("rules") if isinstance(cfg.get("rules"), dict) else {}
    level, rounds = rules_render.DEFAULT_LEVEL, rules_render.DEFAULT_MAX_ROUNDS
    try:
        level = rules_render.normalize_level(rules.get("iteration_level", rules_render.DEFAULT_LEVEL))
    except ValueError:
        pass
    saved = rules.get("max_rounds")
    if isinstance(saved, int) and not isinstance(saved, bool) and saved >= 1:
        rounds = saved
    send_backs = rules_render.DEFAULT_MAX_SEND_BACKS
    saved = rules.get("max_send_backs")
    if isinstance(saved, int) and not isinstance(saved, bool) and saved >= 0:
        send_backs = saved
    return level, rounds, send_backs


def has_saved_send_backs(cfg=None):
    """True when config.json carries an explicit rules.max_send_backs value.
    Mirrors the Rust Value::as_u64().is_some() guard: 0 counts as saved;
    missing, negative, or non-integer values do not."""
    if cfg is None:
        cfg = paths.load_json(paths.config_path(), {}) or {}
    rules = cfg.get("rules") if isinstance(cfg.get("rules"), dict) else {}
    saved = rules.get("max_send_backs")
    return isinstance(saved, int) and not isinstance(saved, bool) and saved >= 0


def resolve_rules_choice(args):
    """(level, max_rounds, max_send_backs) for a rules command: flags first,
    then saved config, then defaults."""
    level, rounds, send_backs = saved_rules_choice()
    if getattr(args, "iteration_level", None) is not None:
        level = args.iteration_level
    if getattr(args, "max_rounds", None) is not None:
        rounds = args.max_rounds
    if getattr(args, "max_send_backs", None) is not None:
        send_backs = args.max_send_backs
    return level, rounds, send_backs


def ask(prompt, default):
    if not sys.stdin.isatty():
        return default
    try:
        ans = input("%s [%s]: " % (prompt, default)).strip()
    except EOFError:
        return default
    return ans or default


def ask_yes_no(prompt):
    """Yes/no question with a No default; non-interactive stdin answers No."""
    if not sys.stdin.isatty():
        return False
    try:
        ans = input("%s [y/N]: " % prompt).strip().lower()
    except EOFError:
        return False
    return ans in ("y", "yes")


def ask_iteration_level(default=rules_render.DEFAULT_LEVEL):
    """Interactive pick of the iteration level; invalid answers re-ask."""
    while True:
        ans = ask("Iteration level (1 single, 2 iterate, 3 local-only)", default)
        try:
            return rules_render.normalize_level(ans)
        except ValueError:
            out("  not a valid level; try again")


def ask_max_rounds(default=rules_render.DEFAULT_MAX_ROUNDS):
    """Interactive pick of the max local fix rounds; invalid answers re-ask."""
    while True:
        ans = ask("Max local fix rounds", default)
        try:
            n = int(ans)
        except ValueError:
            out("  not a number; try again")
            continue
        if n < 1:
            out("  must be 1 or more; try again")
            continue
        return n


def ask_max_send_backs(default=rules_render.DEFAULT_MAX_SEND_BACKS):
    """Interactive pick of the cloud-to-local send-back cap; invalid answers
    re-ask. 0 is valid and disables send-backs."""
    while True:
        ans = ask("Max cloud-to-local send-backs (0=disable)", default)
        try:
            n = int(ans)
        except ValueError:
            out("  not a number; try again")
            continue
        if n < 0:
            out("  must be 0 or more; try again")
            continue
        return n


def is_detected(p):
    if not p.get("detect"):
        return True
    return any(os.path.exists(os.path.expanduser(d)) for d in p["detect"])


def select_platforms(ids, all_platforms):
    plats = load_platforms()
    known = {p["id"] for p in plats}
    bad = [i for i in ids or [] if i not in known]
    if bad:
        raise SystemExit("unknown platform(s): %s (see: locaility rules list)" % ", ".join(bad))
    if ids:
        return [p for p in plats if p["id"] in ids]
    if all_platforms:
        return plats
    return [p for p in plats if is_detected(p)]


def _rule_target(p, project=None):
    """Return (target_path, fmt) for a platform, or (None, None) when global rules live in app settings."""
    if project:
        if p["id"] == "cursor":
            return os.path.normpath(os.path.join(project, ".cursor", "rules", "local-first.mdc")), "mdc"
        return os.path.normpath(os.path.join(project, "AGENTS.md")), "md"
    if not p.get("target"):
        return None, None
    return os.path.normpath(os.path.expanduser(p["target"])), p.get("format", "md")


def write_rules(plats, dry_run, project=None,
                level=rules_render.DEFAULT_LEVEL, max_rounds=rules_render.DEFAULT_MAX_ROUNDS,
                max_send_backs=rules_render.DEFAULT_MAX_SEND_BACKS):
    text = rules_text(level, max_rounds, max_send_backs)
    results = []
    for p in plats:
        target, fmt = _rule_target(p, project)
        if not target:
            out("  skip  %-12s %s" % (p["id"], p.get("notes", "no global file")))
            continue
        try:
            r = rules_render.write_target(target, text, fmt=fmt, dry_run=dry_run)
        except rules_render.BlockError as e:
            out("  ERROR %-12s %s: %s (fix the markers by hand)" % (p["id"], target, e))
            continue
        results.append(r)
        extra = ("  backup: " + r["backup"]) if r.get("backup") else ""
        out("  %-9s %-12s %s%s" % (("would " if dry_run and r["action"] != "unchanged" else "") + r["action"],
                                   p["id"], target, extra))
        if p["id"] == "aider":
            out("            add to ~/.aider.conf.yml:  read: [%s]" % p["target"])
        if project and p["id"] != "cursor":
            break  # one project AGENTS.md covers every AGENTS.md-aware tool
    return results


def check_rules(plats, project=None,
                level=rules_render.DEFAULT_LEVEL, max_rounds=rules_render.DEFAULT_MAX_ROUNDS,
                max_send_backs=rules_render.DEFAULT_MAX_SEND_BACKS, as_json=False):
    """Check whether rule files match the rendered rules. Returns 0 if up to date, 1 if stale/missing/error."""
    text = rules_text(level, max_rounds, max_send_backs)
    entries = []
    stale = []
    for p in plats:
        target, fmt = _rule_target(p, project)
        if not target:
            entries.append({"id": p["id"], "target": None, "status": "skip",
                            "notes": p.get("notes", "no global file")})
            if not as_json:
                out("  skip    %-12s %s" % (p["id"], p.get("notes", "no global file")))
            continue
        try:
            r = rules_render.write_target(target, text, fmt=fmt, dry_run=True)
            status = {"unchanged": "ok", "create": "missing", "update": "stale"}.get(r["action"], r["action"])
            entry = {"id": p["id"], "target": target, "status": status}
        except rules_render.BlockError as e:
            status = "error"
            entry = {"id": p["id"], "target": target, "status": "error", "error": str(e)}
        entries.append(entry)
        if status != "ok":
            stale.append(entry)
        if not as_json:
            detail = (" (%s)" % entry["error"]) if status == "error" else ""
            out("  %-7s %-12s %s%s" % (status, p["id"], target, detail))
        if project and p["id"] != "cursor":
            break
    ok = not stale
    if as_json:
        out(json.dumps({"ok": ok, "level": level, "max_rounds": max_rounds,
                        "max_send_backs": max_send_backs,
                        "stale": stale, "results": entries}, indent=2))
    else:
        checked = sum(1 for e in entries if e["status"] != "skip")
        if ok:
            out("all %d rule file(s) up to date (level: %s, max_rounds: %d, max_send_backs: %d)"
                % (checked, level, max_rounds, max_send_backs))
        else:
            out("%d rule file(s) need updating; run: locaility rules install" % len(stale))
    return 0 if ok else 1


def remove_rules(plats, dry_run, project=None):
    for p in plats:
        target, _ = _rule_target(p, project)
        if not target or not os.path.exists(target):
            continue
        r = rules_render.remove_target(target, dry_run=dry_run)
        out("  %-9s %-12s %s" % (("would " if dry_run and r["action"] != "unchanged" else "") + r["action"], p["id"], target))


def _level_arg(value):
    """argparse type wrapper so a bad --iteration-level is reported by argparse."""
    try:
        return rules_render.normalize_level(value)
    except ValueError as e:
        raise argparse.ArgumentTypeError(str(e))


def _max_rounds_arg(value):
    """argparse type wrapper: --max-rounds must be a positive integer."""
    try:
        n = int(value)
    except (TypeError, ValueError):
        raise argparse.ArgumentTypeError("--max-rounds must be a positive integer, got %r" % (value,))
    if n < 1:
        raise argparse.ArgumentTypeError("--max-rounds must be a positive integer, got %r" % (value,))
    return n


def _max_send_backs_arg(value):
    """argparse type wrapper: --max-send-backs must be an integer >= 0 (0 disables)."""
    if isinstance(value, bool):
        raise argparse.ArgumentTypeError("--max-send-backs must be >= 0, got %r" % (value,))
    try:
        n = int(value)
    except (TypeError, ValueError):
        raise argparse.ArgumentTypeError("--max-send-backs must be >= 0, got %r" % (value,))
    if n < 0:
        raise argparse.ArgumentTypeError("--max-send-backs must be >= 0, got %r" % (value,))
    return n