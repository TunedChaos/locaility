# src/locaility/resources.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""User-configurable resource reserves (parity with gateway/src/resources.rs).

The ``resources`` config section keeps RAM, VRAM, CPU threads and disk free for
the rest of the system. Each reserve is a number of GiB (or a thread count), a
percentage string such as "15%", or an object {"fraction": 0.15, "min_gib": 2}.
Presets: dedicated (minimal reserve), shared (default, the historical values),
and light (leaves more for other work). Explicit keys override the preset.

A load that would break the reserve queues behind a FIFO gate (issue #10,
parity with gateway/src/reserve_gate.rs) instead of being refused right away.
"""
import json
import os
import sys
import threading
import time

from locaility import paths

PRESETS = {
    "dedicated": {"fraction": 0.05, "min_gib": 0.5, "disk_fraction": 0.02, "disk_min_gib": 5.0, "cpu": 0},
    "shared": {"fraction": 0.15, "min_gib": 2.0, "disk_fraction": 0.10, "disk_min_gib": 20.0, "cpu": 0},
    "light": {"fraction": 0.30, "min_gib": 4.0, "disk_fraction": 0.20, "disk_min_gib": 40.0, "cpu": 2},
}


def _num(x):
    return isinstance(x, (int, float)) and not isinstance(x, bool)


def _parse(v, base_fraction, base_min):
    if _num(v):
        return (0.0, float(v)) if v >= 0 else None
    if isinstance(v, str):
        t = v.strip()
        try:
            if t.endswith("%"):
                p = float(t[:-1].strip())
                return (p / 100.0, 0.0) if 0.0 <= p <= 100.0 else None
            for suffix in ("gib", "gb", "g"):
                if t.lower().endswith(suffix):
                    t = t[: -len(suffix)].strip()
                    break
            g = float(t)
            return (0.0, g) if g >= 0 else None
        except ValueError:
            return None
    if isinstance(v, dict):
        f, m = base_fraction, base_min
        if _num(v.get("fraction")):
            f = min(1.0, max(0.0, float(v["fraction"])))
        if _num(v.get("min_gib")):
            m = max(0.0, float(v["min_gib"]))
        return (f, m)
    return None


def from_config(cfg):
    cfg = cfg if isinstance(cfg, dict) else {}
    res = cfg.get("resources")
    res = res if isinstance(res, dict) else None
    name = (res or {}).get("preset", "shared")
    if name not in PRESETS:
        name = "shared"
    p = PRESETS[name]
    out = {
        "preset": name,
        "ram": (p["fraction"], p["min_gib"]),
        "vram": (p["fraction"], p["min_gib"]),
        "disk": (p["disk_fraction"], p["disk_min_gib"]),
        "cpu_threads": p["cpu"],
    }
    if res is None:
        return out
    for key, slot in (("reserved_ram", "ram"), ("reserved_vram", "vram"), ("reserved_disk", "disk")):
        if key in res:
            parsed = _parse(res[key], out[slot][0], out[slot][1])
            if parsed is not None:
                out[slot] = parsed
    c = res.get("reserved_cpu_threads")
    if isinstance(c, int) and not isinstance(c, bool) and c >= 0:
        out["cpu_threads"] = c
    return out


def load():
    try:
        with open(os.path.join(paths.state_dir(), "config.json"), encoding="utf-8") as f:
            return from_config(json.load(f))
    except (OSError, ValueError):
        return from_config({})


def reserve_gib(reserve, total_gib):
    fraction, min_gib = reserve
    return max(total_gib * fraction, min_gib)


def _meminfo_gib(key):
    try:
        with open("/proc/meminfo", encoding="utf-8") as f:
            for line in f:
                if line.startswith(key):
                    return float(line.split()[1]) / 1024.0 / 1024.0
    except (OSError, ValueError, IndexError):
        return None
    return None


def check_load(need_gib):
    """Return None when a load may proceed, else a refusal reason (parity with Rust).

    App-aware (issue #22): when heavy creative or game-dev apps are running
    (app_guard), the memory they hold counts as part of the load's cost, and
    the failure reason names them."""
    return check_load_for_device(need_gib, "gpu")


def check_load_for_device(need_gib, device):
    """Like check_load but device-aware (issue #27): a "cpu" load runs only
    the RAM reserve check (CPU slots never wait on VRAM headroom); any other
    device keeps the full RAM + VRAM check."""
    if os.environ.get("LOCAILITY_SKIP_RESERVE_CHECK") is not None:
        return None
    from locaility import app_guard, hardware
    r = load()
    assessment = app_guard.assess_from_state()
    extra_ram = assessment.extra_ram_gib
    extra_vram = assessment.extra_vram_gib
    app_suffix = "; app guard: %s" % assessment.reason if assessment.reason else ""
    need = float(need_gib or 0.0)
    avail = _meminfo_gib("MemAvailable:")
    if avail is not None:
        total = _meminfo_gib("MemTotal:") or avail
        reserve = reserve_gib(r["ram"], total)
        if avail - (need + extra_ram) < reserve:
            held = " (+%.1f GiB held by apps)" % extra_ram if extra_ram > 0.0 else ""
            return ("resource reserve: loading needs about %.1f GiB RAM%s, %.1f GiB free,"
                    " reserve %.1f GiB (resources preset %s)%s"
                    % (need, held, avail, reserve, r["preset"], app_suffix))
    if str(device or "").strip().lower() == "cpu":
        return None
    try:
        info = hardware.detect()
    except Exception:
        return None
    profile = info.get("profile") or "cpu"
    if profile != "cpu":
        accel = [g for g in info.get("gpus") or [] if g.get("vendor") in ("nvidia", "amd")]
        total = sum((g.get("vram_total_mib") or 0) / 1024.0 for g in accel)
        free = sum((g.get("vram_free_mib") or 0) / 1024.0 for g in accel)
        if total > 0.0:
            reserve = reserve_gib(r["vram"], total)
            if free - (need + extra_vram) < reserve:
                held = " (+%.1f GiB held by apps)" % extra_vram if extra_vram > 0.0 else ""
                return ("resource reserve: loading needs about %.1f GiB VRAM%s, %.1f GiB free,"
                        " reserve %.1f GiB (resources preset %s)%s"
                        % (need, held, free, reserve, r["preset"], app_suffix))
    return None


def snapshot():
    """The /admin/resources payload: preset, the resolved reserves in GiB, and
    the app-guard assessment (detected apps, extra RAM/VRAM, slot cap, reason).
    Cheap and deterministic enough for the dashboard's 1 s snapshot compare
    (parity with Rust resources::snapshot)."""
    from locaility import app_guard, hardware
    r = load()
    assessment = app_guard.assess_from_state()
    ram_total = _meminfo_gib("MemTotal:")
    ram_reserve_gib = (round(reserve_gib(r["ram"], ram_total) * 100.0) / 100.0
                       if ram_total is not None else None)
    vram_reserve_gib = None
    try:
        info = hardware.detect()
    except Exception:
        info = None
    if info is not None and (info.get("profile") or "cpu") != "cpu":
        accel = [g for g in info.get("gpus") or [] if g.get("vendor") in ("nvidia", "amd")]
        total = sum((g.get("vram_total_mib") or 0) / 1024.0 for g in accel)
        if total > 0.0:
            vram_reserve_gib = round(reserve_gib(r["vram"], total) * 100.0) / 100.0
    return {
        "preset": r["preset"],
        "ram_reserve_gib": ram_reserve_gib,
        "vram_reserve_gib": vram_reserve_gib,
        "app_assessment": assessment.to_dict(),
    }


def load_queue_timeout_s(state_dir=None):
    """``resources.load_queue_timeout_s`` from the state config; None when unset
    or unreadable. Bounds how long a load waits for the resource reserve; the
    gateway ``queue_timeout_s`` is the default when this is None (issue #10)."""
    try:
        directory = state_dir if state_dir is not None else paths.state_dir()
        with open(os.path.join(directory, "config.json"), encoding="utf-8") as f:
            cfg = json.load(f)
    except (OSError, ValueError, TypeError):
        return None
    res = cfg.get("resources") if isinstance(cfg, dict) else None
    if not isinstance(res, dict):
        return None
    v = res.get("load_queue_timeout_s")
    if isinstance(v, (int, float)) and not isinstance(v, bool):
        return float(v)
    return None


def _default_load_queue_timeout_s():
    """The gateway ``queue_timeout_s`` from the state config, else the same
    default the gateway itself uses (GATEWAY_DEFAULTS)."""
    try:
        cfg = paths.load_config()
    except Exception:
        cfg = {}
    g = cfg.get("gateway") if isinstance(cfg, dict) else None
    v = g.get("queue_timeout_s") if isinstance(g, dict) else None
    if isinstance(v, (int, float)) and not isinstance(v, bool) and v > 0:
        return float(v)
    from locaility import gateway  # lazy: gateway must not import this at top level

    return float(gateway.GATEWAY_DEFAULTS["queue_timeout_s"])


def _log_reserve(msg):
    print("locaility: %s" % msg, file=sys.stderr)


def _device_idx(device):
    """Queue lane index: 0 = GPU, 1 = CPU (issue #27, parity with Rust)."""
    return 1 if str(device or "").strip().lower() == "cpu" else 0


class ReserveGate:
    """FIFO queue in front of the resource-reserve check (parity with
    gateway/src/reserve_gate.rs). One lane per device (issue #27): index 0 is
    GPU, index 1 is CPU, each an independent FIFO, so a CPU load never waits
    behind GPU VRAM waiters. Only the head ticket of a lane re-runs the check
    about once per second until it passes, so loads proceed in arrival order.
    ``timeout_s <= 0`` keeps the old behavior: check once, refuse right away."""

    def __init__(self):
        self._cond = threading.Condition()
        self._queues = [[], []]  # per device: dicts with keys model, since, reason

    def acquire(self, model, timeout_s, check, poll=1.0, device="gpu"):
        """Wait for the resource reserve in FIFO order, then return None when
        ``check`` passes; else the refusal reason (a string). ``device`` picks
        the FIFO lane ("cpu" or anything else, which is treated as GPU)."""
        if not timeout_s or timeout_s <= 0:
            return check()
        idx = _device_idx(device)
        deadline = time.monotonic() + timeout_s
        with self._cond:
            entry = {"model": model, "since": time.monotonic(), "reason": None}
            position = len(self._queues[idx])
            self._queues[idx].append(entry)
        logged_queue = position > 0
        if logged_queue:
            _log_reserve("model '%s' queued for the resource reserve (position %d)"
                         % (model, position + 1))
        try:
            while True:
                with self._cond:
                    is_head = bool(self._queues[idx]) and self._queues[idx][0] is entry
                if is_head:
                    # The check runs outside the lock; the head stays queued while
                    # it runs, so no other ticket can become the head meanwhile.
                    reason = check()
                    with self._cond:
                        if reason is None:
                            waited = time.monotonic() - entry["since"]
                            if entry in self._queues[idx]:
                                self._queues[idx].remove(entry)
                            self._cond.notify_all()
                        else:
                            entry["reason"] = reason
                    if reason is None:
                        if logged_queue:
                            _log_reserve("model '%s' started after %.0fs waiting for the "
                                         "resource reserve" % (model, waited))
                        return None
                    if not logged_queue:
                        _log_reserve("model '%s' queued for the resource reserve (%s)"
                                     % (model, reason))
                        logged_queue = True
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    with self._cond:
                        waited = time.monotonic() - entry["since"]
                        reason = entry["reason"]
                        if entry in self._queues[idx]:
                            self._queues[idx].remove(entry)
                        self._cond.notify_all()
                    last = reason if reason else "no check attempted yet"
                    msg = ("resource reserve: '%s' waited %.0fs for the reserve and timed "
                           "out (last: %s)" % (model, waited, last))
                    _log_reserve(msg)
                    return msg
                with self._cond:
                    self._cond.wait(min(poll, remaining))
        finally:
            with self._cond:
                if entry in self._queues[idx]:
                    self._queues[idx].remove(entry)
                    self._cond.notify_all()

    def waiting(self):
        """Loads currently waiting for the resource reserve, merged across both
        device lanes and ordered by arrival time (issue #27)."""
        with self._cond:
            now = time.monotonic()
            entries = [e for q in self._queues for e in q]
            entries.sort(key=lambda e: e["since"])
            return [{"model": e["model"],
                     "waited_s": round(now - e["since"], 1),
                     "reason": e["reason"]} for e in entries]


_GATE = ReserveGate()


def check_load_gated(model, need_gib, poll=1.0, check=None, device="gpu"):
    """Wait for the resource reserve in FIFO order, then run check_load.

    The timeout comes from resources.load_queue_timeout_s in the state
    config; the gateway queue_timeout_s is the default. poll is the
    re-check interval; check overrides check_load for deterministic tests.
    ``device`` selects the reserve lane and the check (issue #27): "cpu" runs
    only the RAM check and queues in its own lane."""
    timeout = load_queue_timeout_s()
    if timeout is None:
        timeout = _default_load_queue_timeout_s()
    fn = check if check is not None else (lambda: check_load_for_device(need_gib, device))
    return _GATE.acquire(model, timeout, fn, poll=poll, device=device)


def reserve_waiting():
    """Loads waiting for the resource reserve (GET /admin/queue shows them)."""
    return _GATE.waiting()


def thread_limit(cpus, reserved):
    """Threads llama-server may use once reserved threads are kept free, or None."""
    if not reserved or not cpus:
        return None
    return max(1, int(cpus) - int(reserved))


def threads_set(args):
    """True when the user already set llama-server threads in server_args."""
    for a in args or []:
        a = str(a)
        if a in ("-t", "--threads", "-tb", "--threads-batch") or a.startswith(("--threads=", "--threads-batch=")):
            return True
    return False
