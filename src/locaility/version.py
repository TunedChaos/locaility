"""LocAIlity version: one source of truth (the VERSION file in the repo root).

The installed version is recorded in the state directory (installed-version)
by locaility install, and the date of the last daily update check is kept in
update-check.json there. Neither is stored in the repository.
"""
import datetime
import json
import os
import shutil

from . import paths

FALLBACK = "0.0.0"


def parse(text):
    """(major, minor, patch) from a version string, or None."""
    parts = (text or "").strip().split(".")
    if len(parts) != 3 or not all(p.isdigit() for p in parts):
        return None
    return tuple(int(p) for p in parts)


def kit_version():
    """Version of this checkout, from VERSION."""
    try:
        with open(paths.kit_path("VERSION"), encoding="utf-8") as f:
            return f.read().strip() or FALLBACK
    except OSError:
        # No VERSION file next to this module: use the constant kept in sync by bump-version.
        try:
            from locaility.gateway import VERSION as synced

            return synced.strip() or FALLBACK
        except Exception:
            return FALLBACK


def installed_version():
    """Version recorded by the last install or update, or None."""
    try:
        with open(paths.state_path("installed-version"), encoding="utf-8") as f:
            return f.read().strip() or None
    except OSError:
        return None


def record_installed(ver):
    os.makedirs(paths.state_dir(), exist_ok=True)
    with open(paths.state_path("installed-version"), "w", encoding="utf-8") as f:
        f.write(ver + "\n")


def is_newer(candidate, current):
    a, b = parse(candidate), parse(current)
    if a is None:
        return False
    return b is None or a > b


def version_text():
    inst = installed_version()
    return "locaility %s (installed: %s)" % (kit_version(), inst or "not installed")


def backup_config():
    """Copy config.json next to itself with a timestamp before it changes."""
    src = paths.config_path()
    if not os.path.isfile(src):
        return None
    stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
    dst = src + ".locaility-bak-" + stamp
    n = 1
    while os.path.exists(dst):
        dst = src + ".locaility-bak-" + stamp + "-%d" % n
        n += 1
    shutil.copy2(src, dst)
    return dst


def _check_path():
    return paths.state_path("update-check.json")


def update_check(today=None, force=False):
    """Daily update check. Returns a dict with status and a message.

    status: skipped (already checked today), not-installed, current,
    update-available, or newer-installed. Records today's date in the state
    directory. Reads local files only; never downloads anything.
    """
    today = today or datetime.date.today().isoformat()
    last = None
    try:
        with open(_check_path(), encoding="utf-8") as f:
            last = (json.load(f) or {}).get("date")
    except (OSError, ValueError):
        last = None
    kit, inst = kit_version(), installed_version()
    if last == today and not force:
        return {"status": "skipped", "kit": kit, "installed": inst, "last_check": last,
                "message": "already checked today (%s); skipping" % today}
    os.makedirs(paths.state_dir(), exist_ok=True)
    paths.save_json(_check_path(), {"date": today})
    if inst is None:
        status, msg = "not-installed", "LocAIlity is not installed; run locaility install"
    elif is_newer(kit, inst):
        status, msg = "update-available", "update available: installed %s, repository %s; ask the user before updating" % (inst, kit)
    elif is_newer(inst, kit):
        status, msg = "newer-installed", "installed %s is newer than this checkout %s" % (inst, kit)
    else:
        status, msg = "current", "LocAIlity is up to date (%s)" % kit
    return {"status": status, "kit": kit, "installed": inst, "last_check": today, "message": msg}
