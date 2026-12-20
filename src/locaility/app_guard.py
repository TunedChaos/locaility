# src/locaility/app_guard.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""App-aware resource reservation (issue #22; parity with gateway/src/app_guard.rs).

Heavy creative and game-dev apps (Blender, Godot, Unity, Krita, Resolve, ...)
hold RAM/VRAM that is not visible in any config: the machine can look "free"
while the next model load would compete with an active export. This module
scans the running processes for known app profiles, computes how much extra
RAM/VRAM they imply, and folds that into the reserve gate and the model
selector.

Profiles come from resources.app_profiles in the state config; user entries
merge by name over the built-in defaults. Everything is deterministic: the
process scan reads /proc on Linux and nothing on other platforms, so tests
inject a fixed process list through LOCAILITY_TEST_PROCESSES. Standard library
only, Python 3.9+ compatible.
"""
import json
import math
import os
import sys
from dataclasses import dataclass, field
from typing import List, Optional, Tuple

from locaility import app_identity, paths

# How much extra VRAM counts as "serious": at or above this a GUI export defers
# heavy jobs (and caps slots) because loading a model would compete with the
# render.
VRAM_DEFER_GIB = 8.0

_GUI_EXPORT_MULTIPLIER = 1.5


@dataclass
class AppProfile:
    """One app profile: what to look for and what it costs."""

    name: str
    enabled: bool = True
    # Lowercase token-boundary prefixes matched against the process name.
    match_names: List[str] = field(default_factory=list)
    ram_gib: float = 0.0
    vram_gib: float = 0.0
    export_ram_gib: float = 0.0
    export_vram_gib: float = 0.0
    # GUI exports hold roughly this much more than headless ones.
    gui_export_multiplier: float = _GUI_EXPORT_MULTIPLIER
    # cmdline tokens that mark an export/render/bake.
    export_args: List[str] = field(default_factory=list)
    # cmdline tokens that mark a headless/CLI run.
    cli_flags: List[str] = field(default_factory=list)

    def matches(self, proc):
        """Match against one process. Returns (phase, ram_gib, vram_gib) or
        None when the process does not match or is a system service."""
        if not self.enabled or not self.match_names:
            return None
        if proc.exe_path and app_identity.is_system_service_path(proc.exe_path):
            return None
        if not any(app_identity.matches_process_name(proc.name, m) for m in self.match_names):
            return None
        cmdline = proc.cmdline.lower()
        is_export = bool(self.export_args) and any(tok in cmdline for tok in self.export_args)
        if is_export:
            is_cli = any(tok in cmdline for tok in self.cli_flags)
            if is_cli:
                # Headless: the documented export numbers, no multiplier.
                return ("cli_export", self.export_ram_gib, self.export_vram_gib)
            mult = self.gui_export_multiplier
            return ("gui_export", self.export_ram_gib * mult, self.export_vram_gib * mult)
        # Active: the base reservation, but never less than what it really
        # holds right now. The observed RSS is rounded up to whole GiB so
        # small fluctuations do not churn the dashboard snapshot.
        return ("active", max(self.ram_gib, math.ceil(proc.rss_gib)), self.vram_gib)


def builtin_profiles():
    """Built-in profiles for the common heavy apps. Numbers are conservative
    single-user working-set estimates (RAM GiB / VRAM GiB)."""
    def profile(name, match_names, ram_gib, vram_gib, export_ram_gib, export_vram_gib,
                export_args, cli_flags):
        return AppProfile(
            name=name,
            match_names=list(match_names),
            ram_gib=ram_gib,
            vram_gib=vram_gib,
            export_ram_gib=export_ram_gib,
            export_vram_gib=export_vram_gib,
            export_args=list(export_args),
            cli_flags=list(cli_flags),
        )

    return [
        profile("blender", ["blender"], 4.0, 2.0, 10.0, 6.0,
                ["--export", "--export-", "--render"],
                ["-b", "--background", "--headless", "--cli"]),
        profile("godot", ["godot"], 2.0, 1.0, 6.0, 4.0,
                ["--export", "--export-release", "--export-debug"],
                ["-b", "--background", "--headless", "--no-window"]),
        profile("unity", ["unity"], 8.0, 4.0, 16.0, 10.0,
                ["-batchmode", "cook", "buildcookrun"],
                ["-batchmode", "-nographics", "-nullrhi"]),
        profile("unreal", ["unreal", "ue4editor", "ue5editor"], 10.0, 6.0, 20.0, 12.0,
                ["cook", "buildcookrun", "--run=cook"],
                ["-nullrhi", "-unattended", "-nosound"]),
        profile("krita", ["krita"], 3.0, 1.0, 6.0, 3.0,
                ["--batch", "--script"],
                ["--batch", "--headless"]),
        profile("gimp", ["gimp"], 1.5, 0.5, 4.0, 2.0,
                ["--batch", "-i", "-b"],
                ["-i", "-no-interface", "--batch"]),
        profile("davinci-resolve", ["resolve", "davinci"], 6.0, 4.0, 12.0, 8.0,
                ["--render", "--export"],
                ["--headless", "--nogui"]),
        profile("houdini", ["houdini", "hbatch"], 6.0, 3.0, 14.0, 8.0,
                ["-render", "--render"],
                ["-command", "hbatch"]),
        profile("obs", ["obs"], 1.5, 1.0, 3.0, 2.0,
                ["--startrecord", "--startstreaming", "--collection"],
                ["--minimize-to-tray", "--startreplaybuffer"]),
        profile("kdenlive", ["kdenlive"], 3.0, 1.5, 8.0, 5.0,
                ["--render", "--export"],
                ["--background", "--nogui"]),
        profile("inkscape", ["inkscape"], 1.5, 0.5, 3.0, 1.0,
                ["--export", "--export-type"],
                ["--batch", "--no-gui"]),
        profile("darktable", ["darktable"], 3.0, 1.5, 7.0, 4.0,
                ["--export", "--batch"],
                ["--batch", "-n", "-d"]),
    ]

_PROFILE_KEYS = {"name", "enabled", "match_names", "ram_gib", "vram_gib", "export_ram_gib",
                 "export_vram_gib", "gui_export_multiplier", "export_args", "cli_flags"}


def _parse_profile(entry):
    """Parse one user profile entry; None when malformed (parity with the Rust
    deny_unknown_fields serde: the entry is skipped, the builtin kept)."""
    if not isinstance(entry, dict):
        return None
    if any(k not in _PROFILE_KEYS for k in entry):
        return None
    name = entry.get("name")
    if not isinstance(name, str):
        return None
    enabled = entry.get("enabled", True)
    if not isinstance(enabled, bool):
        return None

    def _strs(key):
        v = entry.get(key, [])
        if not isinstance(v, list) or any(not isinstance(s, str) for s in v):
            return None
        return list(v)

    def _num(key, default):
        v = entry.get(key, default)
        if isinstance(v, bool) or not isinstance(v, (int, float)):
            return None
        return float(v)

    match_names = _strs("match_names")
    export_args = _strs("export_args")
    cli_flags = _strs("cli_flags")
    ram_gib = _num("ram_gib", 0.0)
    vram_gib = _num("vram_gib", 0.0)
    export_ram_gib = _num("export_ram_gib", 0.0)
    export_vram_gib = _num("export_vram_gib", 0.0)
    mult = _num("gui_export_multiplier", _GUI_EXPORT_MULTIPLIER)
    if None in (match_names, export_args, cli_flags, ram_gib, vram_gib,
                export_ram_gib, export_vram_gib, mult):
        return None
    return AppProfile(name=name, enabled=enabled, match_names=match_names,
                      ram_gib=ram_gib, vram_gib=vram_gib,
                      export_ram_gib=export_ram_gib, export_vram_gib=export_vram_gib,
                      gui_export_multiplier=mult, export_args=export_args,
                      cli_flags=cli_flags)


def effective_profiles(builtin, user):
    """Merge user profiles over the defaults: same name replaces, otherwise it
    is added. ``enabled: False`` disables a built-in."""
    out = list(builtin)
    if not isinstance(user, list):
        return out
    for entry in user:
        parsed = _parse_profile(entry)
        if parsed is None:
            continue
        for i, p in enumerate(out):
            if p.name == parsed.name:
                out[i] = parsed
                break
        else:
            out.append(parsed)
    return out


@dataclass
class ProcInfo:
    """One running process as seen by the scanner."""

    # Process id. Part of the scan and LOCAILITY_TEST_PROCESSES schema, but
    # the reserve logic keys off name/cmdline/rss, so it is not read here.
    pid: int
    name: str
    cmdline: str
    rss_gib: float
    exe_path: Optional[str] = None


def scan_processes():
    """Scan running processes. Linux reads /proc; other platforms return empty
    (the reserve gate still applies its preset reserve). Tests (and anyone
    else who needs determinism) set LOCAILITY_TEST_PROCESSES to a JSON array
    of {pid, name, cmdline, rss_gib} objects."""
    raw = os.environ.get("LOCAILITY_TEST_PROCESSES")
    if raw:
        try:
            procs = json.loads(raw)
        except ValueError:
            procs = None
        if isinstance(procs, list):
            out = []
            for p in procs:
                if not isinstance(p, dict):
                    continue
                pid = p.get("pid")
                name = p.get("name")
                cmdline = p.get("cmdline")
                if isinstance(pid, bool) or not isinstance(pid, (int, float)):
                    continue
                if not isinstance(name, str) or not isinstance(cmdline, str):
                    continue
                rss = p.get("rss_gib")
                if isinstance(rss, bool) or not isinstance(rss, (int, float)):
                    rss = 0.0
                exe_raw = p.get("exe_path")
                exe_path = exe_raw if isinstance(exe_raw, str) and exe_raw else None
                out.append(ProcInfo(pid=int(pid), name=name, cmdline=cmdline,
                                    rss_gib=float(rss), exe_path=exe_path))
            return out
    if sys.platform.startswith("linux"):
        return _scan_proc()
    return []


def _scan_proc():
    """Linux /proc scan: comm + cmdline per pid, RSS from statm. Unreadable
    pids (permission, raced exit) are skipped silently; no root needed."""
    page_kib = 4
    try:
        with open("/proc/meminfo", encoding="utf-8", errors="replace") as f:
            for line in f:
                if line.startswith("PageSize:"):
                    rest = line[len("PageSize:"):].split()
                    if rest:
                        try:
                            page_kib = int(rest[0])
                        except ValueError:
                            pass
                    break
    except OSError:
        pass
    out = []
    try:
        entries = os.listdir("/proc")
    except OSError:
        return out
    pids = []
    for e in entries:
        try:
            pids.append(int(e))
        except ValueError:
            continue
    pids.sort()
    for pid in pids:
        base = "/proc/%d" % pid
        try:
            with open(base + "/comm", encoding="utf-8", errors="replace") as f:
                name = f.read().strip()
        except OSError:
            continue
        cmdline = ""
        try:
            with open(base + "/cmdline", "rb") as f:
                parts = [s for s in f.read().split(b"\0") if s]
            cmdline = " ".join(s.decode("utf-8", "replace") for s in parts)
        except OSError:
            pass
        rss_gib = 0.0
        try:
            with open(base + "/statm", encoding="utf-8", errors="replace") as f:
                pages = float(f.read().split()[1])
            rss_gib = pages * page_kib / 1024.0 / 1024.0
        except (OSError, ValueError, IndexError):
            pass
        exe_path = None
        try:
            target = os.readlink(base + "/exe")
            if target.endswith(" (deleted)"):
                target = target[:-len(" (deleted)")]
            if target:
                exe_path = target
        except OSError:
            pass
        out.append(ProcInfo(pid=pid, name=name, cmdline=cmdline,
                            rss_gib=rss_gib, exe_path=exe_path))
    return out


@dataclass
class DetectedApp:
    """One detected app with its phase and the reservation it implies."""

    name: str
    # "active" | "cli_export" | "gui_export"
    phase: str
    ram_gib: float
    vram_gib: float
    version: Optional[str] = None
    app_name: Optional[str] = None
    exe_path: Optional[str] = None
    identity_source: Optional[str] = None

    def to_dict(self):
        out = {
            "name": self.name,
            "phase": self.phase,
            "ram_gib": self.ram_gib,
            "vram_gib": self.vram_gib,
        }
        if self.version is not None:
            out["version"] = self.version
        if self.app_name is not None:
            out["app_name"] = self.app_name
        if self.exe_path is not None:
            out["exe_path"] = self.exe_path
        if self.identity_source is not None:
            out["identity_source"] = self.identity_source
        return out


@dataclass
class AppAssessment:
    """What the app scan concluded."""

    # Whether app-aware reservation is on for this state config.
    app_aware: bool = True
    # The heavy apps currently running (empty when none or app_aware=False).
    detected: List[DetectedApp] = field(default_factory=list)
    # Summed extra RAM/VRAM across detected apps.
    extra_ram_gib: float = 0.0
    extra_vram_gib: float = 0.0
    # When set, heavy jobs (builds, tests, large downloads) should not run
    # while the guard says so: 1 for a heavy app, 0 when a GUI export or a big
    # VRAM hold means "defer, do not load".
    max_slots_cap: Optional[int] = None
    # Whether heavy jobs should defer entirely (GUI exports, >= 8 GiB VRAM).
    defer_heavy_jobs: bool = False
    # Human-readable reason for the gate, e.g.
    # "blender (gui_export: +10.0 GiB RAM, +8.5 GiB VRAM)".
    reason: Optional[str] = None

    @staticmethod
    def idle():
        """The idle assessment (nothing detected)."""
        return AppAssessment()

    def to_dict(self):
        """The JSON shape shared by /admin/resources and the WS snapshot."""
        return {
            "app_aware": self.app_aware,
            "reason": self.reason,
            "detected": [d.to_dict() for d in self.detected],
            "extra_ram_gib": self.extra_ram_gib,
            "extra_vram_gib": self.extra_vram_gib,
            "max_slots_cap": self.max_slots_cap,
            "defer_heavy_jobs": self.defer_heavy_jobs,
        }


def assess_with(profiles, procs, app_aware):
    """Assess the machine against the given process list (the pure core; the
    public entry points scan /proc first)."""
    return assess_with_cache(profiles, procs, app_aware, cache=None)


def assess_with_cache(profiles, procs, app_aware, cache=None):
    """Assess with an optional persistent IdentityCache for OS reference
    verification and version reporting."""
    if not app_aware:
        # App-aware reservation is off for this state config: report it as
        # disabled with nothing detected.
        return AppAssessment(app_aware=False)
    if not profiles or not procs:
        return AppAssessment.idle()
    detected = []
    # One profile match per process; the first profile that matches wins
    # (profiles are ordered, and a user override replaces its builtin).
    for proc in procs:
        for profile in profiles:
            m = profile.matches(proc)
            if m is None:
                continue
            identity = cache.lookup(proc.exe_path) if (cache is not None and proc.exe_path) else None
            if identity is not None and not app_identity.identity_allows_profile(
                identity, profile.name, profile.match_names
            ):
                continue
            phase, ram, vram = m
            detected.append(DetectedApp(
                name=profile.name,
                phase=phase,
                ram_gib=ram,
                vram_gib=vram,
                version=identity.version if identity is not None else None,
                app_name=identity.app_name if identity is not None else None,
                exe_path=proc.exe_path,
                identity_source=identity.source if identity is not None else None,
            ))
            break
    if not detected:
        return AppAssessment.idle()
    extra_ram = sum(d.ram_gib for d in detected)
    extra_vram = sum(d.vram_gib for d in detected)
    defer_heavy = any(d.phase == "gui_export" or d.vram_gib >= VRAM_DEFER_GIB
                      for d in detected)
    parts = []
    for d in detected:
        if d.version:
            parts.append("%s (%s, v%s: +%.1f GiB RAM, +%.1f GiB VRAM)"
                         % (d.name, d.phase, d.version, d.ram_gib, d.vram_gib))
        else:
            parts.append("%s (%s: +%.1f GiB RAM, +%.1f GiB VRAM)"
                         % (d.name, d.phase, d.ram_gib, d.vram_gib))
    reason = ", ".join(parts)
    return AppAssessment(
        app_aware=True,
        detected=detected,
        extra_ram_gib=extra_ram,
        extra_vram_gib=extra_vram,
        max_slots_cap=0 if defer_heavy else 1,
        defer_heavy_jobs=defer_heavy,
        reason=reason,
    )


def assess_from_state(state_dir=None):
    """Assess against a live process scan, using the state config's profiles,
    app_aware flag, and local software-identity cache."""
    directory = state_dir if state_dir is not None else paths.state_dir()
    try:
        with open(os.path.join(directory, "config.json"), encoding="utf-8") as f:
            cfg = json.load(f)
    except (OSError, ValueError, TypeError):
        cfg = None
    res = cfg.get("resources") if isinstance(cfg, dict) else None
    res = res if isinstance(res, dict) else None
    app_aware = True
    user_profiles = None
    if res is not None:
        v = res.get("app_aware")
        if isinstance(v, bool):
            app_aware = v
        user_profiles = res.get("app_profiles")
    profiles = effective_profiles(builtin_profiles(), user_profiles)
    cache = app_identity.IdentityCache.open(directory)
    return assess_with_cache(profiles, scan_processes(), app_aware, cache=cache)
