# src/locaility/monitor.py
"""Local usage monitor and crash forensics, Python backup (parity with
gateway/src/monitor.rs, issue #23).

A background sampler writes one monitor_samples row per interval (default
5 s): CPU from /proc/stat deltas, RAM and swap from /proc/meminfo, VRAM,
GPU utilization and power from /sys/class/drm and /sys/class/hwmon (with an
optional nvidia-smi fallback), plus the top processes by resident memory.
Crash forensics watch the /proc/vmstat oom_kill counter and scan kernel logs
(journalctl, then dmesg) for OOM, segfault, and core-dump lines, recording
them in monitor_events.

Retention: raw samples older than raw_retention_hours are averaged into
60-second buckets (keeping the peak-RAM top_procs_json); everything older
than retention_days is deleted.

Every sensor read is best-effort: a missing sensor is None, never an error,
and non-Linux platforms simply record NULLs. Python 3.9 compatible.
"""
from __future__ import annotations

import datetime
import json
import os
import sqlite3
import subprocess
import sys
import threading
import time

# ---------------------------------------------------------------------------
# Configuration
# ---------------------------------------------------------------------------

# Monitor settings from the optional "monitor" object in config.json. All
# keys are optional; the defaults are the issue #23 values.
DEFAULTS = {
    "enabled": True,
    "interval_s": 5,
    "raw_retention_hours": 24,
    "retention_days": 7,
    "top_procs": 8,
}


def load_config(config_path):
    """Read the "monitor" object from a config.json path. Missing file, bad
    JSON, or missing keys all fall back to the defaults. interval_s and
    top_procs are unsigned (negative values ignored, 0 clamped to 1);
    raw_retention_hours and retention_days are signed and clamped to at
    least 1, matching the Rust loader."""
    cfg = dict(DEFAULTS)
    if not config_path:
        return cfg
    try:
        with open(config_path, encoding="utf-8") as fh:
            raw = json.load(fh)
    except (OSError, ValueError):
        return cfg
    m = raw.get("monitor") if isinstance(raw, dict) else None
    if not isinstance(m, dict):
        return cfg
    if isinstance(m.get("enabled"), bool):
        cfg["enabled"] = m["enabled"]
    for key in ("interval_s", "top_procs"):
        v = m.get(key)
        if isinstance(v, int) and not isinstance(v, bool) and v >= 0:
            cfg[key] = max(1, v)
    for key in ("raw_retention_hours", "retention_days"):
        v = m.get(key)
        if isinstance(v, int) and not isinstance(v, bool):
            cfg[key] = max(1, v)
    return cfg


def summary(cfg):
    return {k: cfg[k] for k in ("enabled", "interval_s", "raw_retention_hours",
                                "retention_days", "top_procs")}


# ---------------------------------------------------------------------------
# Schema
# ---------------------------------------------------------------------------

SCHEMA = """
CREATE TABLE IF NOT EXISTS monitor_samples (
  ts INTEGER PRIMARY KEY,
  resolution_s INTEGER NOT NULL DEFAULT 5,
  cpu_pct REAL,
  ram_total_gib REAL,
  ram_used_gib REAL,
  ram_avail_gib REAL,
  swap_total_gib REAL,
  swap_used_gib REAL,
  vram_total_gib REAL,
  vram_used_gib REAL,
  gpu_util_pct REAL,
  gpu_power_w REAL,
  top_procs_json TEXT
);
CREATE TABLE IF NOT EXISTS monitor_events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  ts INTEGER NOT NULL,
  kind TEXT NOT NULL,
  process TEXT,
  pid INTEGER,
  source TEXT NOT NULL,
  summary TEXT NOT NULL,
  UNIQUE(ts, kind, summary)
);
CREATE INDEX IF NOT EXISTS idx_monitor_events_ts ON monitor_events (ts);
"""


def migrate(conn):
    """Apply the additive monitor migration. Safe to run on every start."""
    conn.executescript(SCHEMA)


# ---------------------------------------------------------------------------
# Sample types
# ---------------------------------------------------------------------------


def now_epoch():
    return int(time.time())


def new_sample():
    """One monitor sample as a dict. Every sensor is optional; a missing
    sensor stays None and is stored as SQL NULL. The resolution is a property
    of the insert, not the sample: raw rows carry the configured interval,
    downsampled rows carry 60."""
    s = {
        "ts": now_epoch(),
        "cpu_pct": None,
        "ram_total_gib": None,
        "ram_used_gib": None,
        "ram_avail_gib": None,
        "swap_total_gib": None,
        "swap_used_gib": None,
        "vram_total_gib": None,
        "vram_used_gib": None,
        "gpu_util_pct": None,
        "gpu_power_w": None,
        "top_procs": [],
    }
    return s


# ---------------------------------------------------------------------------
# Sensor reads (Linux-first; every read returns None elsewhere)
# ---------------------------------------------------------------------------


def cpu_snapshot():
    """(total jiffies, idle jiffies) from the aggregate "cpu" line of
    /proc/stat, or None when unavailable."""
    try:
        with open("/proc/stat", encoding="utf-8") as fh:
            line = fh.readline()
    except OSError:
        return None
    if not line.startswith("cpu "):
        return None
    nums = []
    for tok in line.split()[1:]:
        try:
            nums.append(int(tok))
        except ValueError:
            continue
    if len(nums) < 5:
        return None
    # idle + iowait both count as idle time.
    return sum(nums), nums[3] + nums[4]


def cpu_pct_between(prev, cur):
    """CPU percent busy between two snapshots, clamped to 0..100. None when
    the snapshots are identical (no measurable delta yet)."""
    dt = float(cur[0] - prev[0])
    if dt <= 0:
        return None
    di = float(cur[1] - prev[1])
    return max(0.0, min(100.0, (1.0 - di / dt) * 100.0))


def _meminfo_gib(text, key):
    for line in text.splitlines():
        if line.startswith(key):
            parts = line.split()
            if len(parts) >= 2:
                try:
                    return float(parts[1]) / 1024.0 / 1024.0
                except ValueError:
                    return None
    return None


def sample_mem():
    """(ram_total, ram_used, ram_avail, swap_total, swap_used) in GiB from
    /proc/meminfo. None when /proc/meminfo is unavailable (non-Linux)."""
    try:
        with open("/proc/meminfo", encoding="utf-8") as fh:
            text = fh.read()
    except OSError:
        return None
    total = _meminfo_gib(text, "MemTotal:")
    if total is None:
        return None
    avail = _meminfo_gib(text, "MemAvailable:") or 0.0
    swap_total = _meminfo_gib(text, "SwapTotal:") or 0.0
    swap_free = _meminfo_gib(text, "SwapFree:") or 0.0
    return total, total - avail, avail, swap_total, swap_total - swap_free


def _read_gib_file(path):
    try:
        with open(path, encoding="utf-8") as fh:
            return float(fh.read().strip()) / 1024.0 / 1024.0 / 1024.0
    except (OSError, ValueError):
        return None


def gpu_sysfs():
    """AMD sysfs GPU sensors under /sys/class/drm/cardN/device. VRAM is
    summed across cards; utilization comes from the first card that reports
    it. Dict of vram_total_gib/vram_used_gib/util_pct/power_w or None."""
    try:
        names = os.listdir("/sys/class/drm")
    except OSError:
        return None
    total = 0.0
    used = 0.0
    any_card = False
    util = None
    for name in names:
        if not name.startswith("card") or len(name) <= 4:
            continue
        if not name[4:].isdigit():
            continue
        dev = os.path.join("/sys/class/drm", name, "device")
        v = _read_gib_file(os.path.join(dev, "mem_info_vram_total"))
        if v is not None:
            total += v
            any_card = True
        v = _read_gib_file(os.path.join(dev, "mem_info_vram_used"))
        if v is not None:
            used += v
            any_card = True
        if util is None:
            try:
                with open(os.path.join(dev, "gpu_busy_percent"), encoding="utf-8") as fh:
                    util = float(fh.read().strip())
            except (OSError, ValueError):
                pass
    if not any_card:
        return None
    return {"vram_total_gib": total, "vram_used_gib": used,
            "util_pct": util, "power_w": None}


def gpu_power_w():
    """GPU power from amdgpu hwmon sensors (power1_average is in
    microwatts), summed across matching hwmon entries, or None."""
    try:
        names = os.listdir("/sys/class/hwmon")
    except OSError:
        return None
    total = 0.0
    any_hw = False
    for name in names:
        d = os.path.join("/sys/class/hwmon", name)
        try:
            with open(os.path.join(d, "name"), encoding="utf-8") as fh:
                if fh.read().strip() != "amdgpu":
                    continue
        except OSError:
            continue
        try:
            with open(os.path.join(d, "power1_average"), encoding="utf-8") as fh:
                total += float(fh.read().strip()) / 1000000.0
            any_hw = True
        except (OSError, ValueError):
            pass
    return total if any_hw else None


def gpu_nvidia_smi():
    """NVIDIA fallback via nvidia-smi (query values are MiB, percent,
    watts). Dict of readings or None when nvidia-smi is missing or fails."""
    try:
        out = subprocess.run(
            ["nvidia-smi",
             "--query-gpu=memory.total,memory.used,utilization.gpu,power.draw",
             "--format=csv,noheader,nounits"],
            capture_output=True, timeout=10)
    except (OSError, subprocess.TimeoutExpired):
        return None
    if out.returncode != 0:
        return None
    acc = {"vram_total_gib": 0.0, "vram_used_gib": 0.0,
           "util_pct": 0.0, "power_w": 0.0}
    n = 0
    for line in out.stdout.decode("utf-8", "replace").splitlines():
        fields = [f.strip() for f in line.split(",")]
        if len(fields) < 4:
            continue
        try:
            vals = [float(f) for f in fields[:4]]
        except ValueError:
            return None
        acc["vram_total_gib"] += vals[0] / 1024.0
        acc["vram_used_gib"] += vals[1] / 1024.0
        acc["util_pct"] += vals[2]
        acc["power_w"] += vals[3]
        n += 1
    return acc if n > 0 else None


def read_top_procs(limit):
    """Top processes by resident memory from /proc/<pid>/statm and comm.
    Linux only; empty elsewhere. Page size is assumed 4 KiB (x86_64
    standard); this only feeds a display list, so exactness does not
    matter."""
    limit = max(1, limit)
    try:
        entries = os.listdir("/proc")
    except OSError:
        return []
    procs = []
    for name in entries:
        if not name.isdigit():
            continue
        pid = int(name)
        try:
            with open(os.path.join("/proc", name, "statm"), encoding="utf-8") as fh:
                parts = fh.read().split()
            pages = int(parts[1])
        except (OSError, ValueError, IndexError):
            continue
        try:
            with open(os.path.join("/proc", name, "comm"), encoding="utf-8") as fh:
                comm = fh.read().strip()
        except OSError:
            comm = ""
        procs.append({
            "name": comm if comm else "pid-%d" % pid,
            "pid": pid,
            "rss_mib": pages * 4096 / 1048576.0,
        })
    procs.sort(key=lambda p: -p["rss_mib"])
    return procs[:limit]


def oom_kill_count():
    """oom_kill counter from /proc/vmstat, or None when unavailable."""
    try:
        with open("/proc/vmstat", encoding="utf-8") as fh:
            text = fh.read()
    except OSError:
        return None
    for line in text.splitlines():
        if line.startswith("oom_kill "):
            try:
                return int(line.split()[1])
            except (ValueError, IndexError):
                return None
    return None


# ---------------------------------------------------------------------------
# Sampling and insert
# ---------------------------------------------------------------------------


def sample_once(cpu_prev, top_procs):
    """Take one sample. cpu_prev is the previous CPU snapshot (the first
    sample has no delta, so cpu_pct is None). Returns (sample, current CPU
    snapshot) to feed the next call."""
    cur = cpu_snapshot()
    cpu_pct = None
    if cpu_prev is not None and cur is not None:
        cpu_pct = cpu_pct_between(cpu_prev, cur)
    s = new_sample()
    s["cpu_pct"] = cpu_pct
    mem = sample_mem()
    if mem is not None:
        s["ram_total_gib"], s["ram_used_gib"], s["ram_avail_gib"], \
            s["swap_total_gib"], s["swap_used_gib"] = mem
    # sysfs first (AMD), nvidia-smi as fallback, hwmon power if still missing.
    gpu = gpu_sysfs()
    if gpu is None:
        gpu = gpu_nvidia_smi()
    if gpu is None or gpu.get("power_w") is None:
        w = gpu_power_w()
        if w is not None:
            if gpu is None:
                gpu = {"vram_total_gib": None, "vram_used_gib": None,
                       "util_pct": None, "power_w": None}
            gpu["power_w"] = w
    if gpu is not None:
        s["vram_total_gib"] = gpu["vram_total_gib"]
        s["vram_used_gib"] = gpu["vram_used_gib"]
        s["gpu_util_pct"] = gpu["util_pct"]
        s["gpu_power_w"] = gpu["power_w"]
    s["top_procs"] = read_top_procs(top_procs)
    return s, cur


_INSERT_SAMPLE_SQL = (
    "INSERT OR REPLACE INTO monitor_samples (ts, resolution_s, cpu_pct,"
    " ram_total_gib, ram_used_gib, ram_avail_gib, swap_total_gib,"
    " swap_used_gib, vram_total_gib, vram_used_gib, gpu_util_pct,"
    " gpu_power_w, top_procs_json) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)")


def insert_sample(conn, s, resolution_s):
    """Insert one sample. resolution_s is the configured sample interval, so
    downsampled 60 s buckets are told apart from raw rows."""
    conn.execute(_INSERT_SAMPLE_SQL, (
        s["ts"], resolution_s, s["cpu_pct"], s["ram_total_gib"],
        s["ram_used_gib"], s["ram_avail_gib"], s["swap_total_gib"],
        s["swap_used_gib"], s["vram_total_gib"], s["vram_used_gib"],
        s["gpu_util_pct"], s["gpu_power_w"],
        json.dumps(s["top_procs"])))


# ---------------------------------------------------------------------------
# Crash and OOM capture
# ---------------------------------------------------------------------------


def _tdiv(a, b):
    """Integer division truncating toward zero, like Rust's / operator."""
    q = abs(a) // abs(b)
    return q if (a >= 0) == (b >= 0) else -q


def iso_prefix_epoch(line):
    """Epoch seconds from a leading "YYYY-MM-DDTHH:MM:SS" (or space
    separated) timestamp, or None when the line does not start with one."""
    if len(line) < 19:
        return None
    try:
        year = int(line[0:4])
        month = int(line[5:7])
        day = int(line[8:10])
        sep = line[10]
        if sep not in ("T", "t", " "):
            return None
        hour = int(line[11:13])
        minute = int(line[14:16])
        second = int(line[17:19])
    except ValueError:
        return None
    return days_from_civil(year, month, day) * 86400 + hour * 3600 + minute * 60 + second


def days_from_civil(y, m, d):
    """Days since the Unix epoch (Howard Hinnant's algorithm, same as
    clock.rs in the Rust gateway)."""
    y = y - 1 if m <= 2 else y
    era = _tdiv(y if y >= 0 else y - 399, 400)
    yoe = y - era * 400
    mp = m - 3 if m > 2 else m + 9
    doy = (153 * mp + 2) // 5 + d - 1
    doe = yoe * 365 + yoe // 4 - yoe // 100 + doy
    return era * 146097 + doe - 719468


def extract_process(line):
    """Pull "(name, pid)" out of a kernel log line. Handles the two shapes
    the kernel emits: "Killed process 1234 (name)" and "name[1234]: ..."."""
    idx = line.lower().find("killed process ")
    if idx >= 0:
        rest = line[idx + len("killed process "):]
        pid_s = ""
        for ch in rest:
            if not (ch.isascii() and ch.isdigit()):
                break
            pid_s += ch
        if pid_s:
            try:
                pid = int(pid_s)
            except ValueError:
                pid = None
            if pid is not None:
                name = None
                o = rest.find("(")
                if o >= 0:
                    e = rest.find(")", o + 1)
                    if e >= 0:
                        name = rest[o + 1:e]
                return name, pid
    rb = line.find("]:")
    if rb >= 0:
        lb = line[:rb].rfind("[")
        if lb >= 0:
            pid_s = line[lb + 1:rb]
            # isdigit() alone accepts non-ASCII digits that int() rejects,
            # so require ASCII like the Rust is_ascii_digit check.
            if pid_s and pid_s.isascii() and pid_s.isdigit():
                head = line[:lb].rstrip()
                parts = head.rsplit(None, 1)
                name = parts[-1] if len(parts) == 2 else head
                if name:
                    return name, int(pid_s)
    return None, None


_OOM_PATTERNS = ("out of memory", "oom-kill", "killed process")
_CRASH_PATTERNS = ("segfault at", "core dumped", "general protection", "traps:")


def parse_crash_lines(text, source, fallback_ts):
    """Pure parser over kernel-log text: OOM ("Out of memory", "oom-kill",
    "Killed process"), crashes ("segfault at", "core dumped", "traps:").
    Deterministic and platform-independent, so tests can feed it fixtures.
    Lines with a leading "YYYY-MM-DDTHH:MM:SS" (journalctl short-iso) get
    that timestamp; everything else gets fallback_ts."""
    out = []
    for line in text.splitlines():
        lower = line.lower()
        if any(p in lower for p in _OOM_PATTERNS):
            kind = "oom"
        elif any(p in lower for p in _CRASH_PATTERNS):
            # Breakpoint traps (int3) are routine, not crashes.
            if "traps:" in lower and ("trap int3" in lower or "trap bp" in lower):
                continue
            kind = "crash"
        else:
            continue
        ts = iso_prefix_epoch(line)
        if ts is None:
            ts = fallback_ts
        process, pid = extract_process(line)
        out.append({
            "ts": ts,
            "kind": kind,
            "process": process,
            "pid": pid,
            "source": source,
            "summary": line.strip()[:300],
        })
    return out


def scan_crash_sources(now_ts):
    """Scan kernel logs without root: journalctl's kernel ring first (ISO
    timestamps), dmesg as fallback when journalctl is missing or fails."""
    try:
        out = subprocess.run(["journalctl", "-k", "--no-pager", "-n", "400",
                              "-o", "short-iso"],
                             capture_output=True, timeout=15)
        if out.returncode == 0:
            return parse_crash_lines(out.stdout.decode("utf-8", "replace"),
                                     "journal", now_ts)
    except (OSError, subprocess.TimeoutExpired):
        pass
    try:
        out = subprocess.run(["dmesg"], capture_output=True, timeout=10)
        if out.returncode == 0:
            return parse_crash_lines(out.stdout.decode("utf-8", "replace"),
                                     "dmesg", now_ts)
    except (OSError, subprocess.TimeoutExpired):
        pass
    return []


_INSERT_EVENT_SQL = ("INSERT OR IGNORE INTO monitor_events (ts, kind, process,"
                     " pid, source, summary) VALUES (?,?,?,?,?,?)")


def insert_events(conn, events):
    """Insert events, ignoring duplicates (UNIQUE(ts, kind, summary)).
    Returns the number of rows actually inserted."""
    n = 0
    for e in events:
        cur = conn.execute(_INSERT_EVENT_SQL, (
            e["ts"], e["kind"], e["process"], e["pid"], e["source"],
            e["summary"]))
        n += cur.rowcount if cur.rowcount > 0 else 0
    return n


def record_oom_delta(conn, now_ts, delta, top):
    """Record an oom_kill counter increase, tagging the top memory process."""
    conn.execute(_INSERT_EVENT_SQL, (
        now_ts, "oom",
        top["name"] if top else None,
        top["pid"] if top else None,
        "proc",
        "oom_kill counter increased by %d" % delta))


# ---------------------------------------------------------------------------
# Retention: prune and downsample
# ---------------------------------------------------------------------------

# Metric columns in table order (cpu, ram_total, ram_used, ram_avail,
# swap_total, swap_used, vram_total, vram_used, gpu_util, gpu_power).
METRICS = (
    "cpu_pct",
    "ram_total_gib",
    "ram_used_gib",
    "ram_avail_gib",
    "swap_total_gib",
    "swap_used_gib",
    "vram_total_gib",
    "vram_used_gib",
    "gpu_util_pct",
    "gpu_power_w",
)


def _new_bucket():
    return {"sums": [0.0] * len(METRICS), "counts": [0] * len(METRICS),
            "peak_ram": None, "peak_procs": None}


def prune_and_downsample(conn, now_ts, raw_retention_hours, retention_days):
    """Prune and downsample in one pass:
    1. delete samples and events older than retention_days;
    2. average raw samples (resolution_s < 60) older than raw_retention_hours
       into 60-second buckets, keeping the peak-RAM top_procs_json;
    3. delete the raw rows that were folded into buckets."""
    hard_cut = now_ts - max(1, retention_days) * 86400
    raw_cut = now_ts - max(1, raw_retention_hours) * 3600

    # Materialize the raw rows so the cursor is not open while inserting.
    rows = conn.execute(
        "SELECT ts, %s, top_procs_json FROM monitor_samples"
        " WHERE ts < ? AND resolution_s < 60 ORDER BY ts"
        % ", ".join(METRICS), (raw_cut,)).fetchall()
    buckets = {}
    for row in rows:
        key = row[0] // 60 * 60
        b = buckets.setdefault(key, _new_bucket())
        for i in range(len(METRICS)):
            v = row[i + 1]
            if v is not None:
                b["sums"][i] += v
                b["counts"][i] += 1
        ram = row[3]  # vals[2] is ram_used_gib (METRICS index 2).
        if ram is not None and (b["peak_ram"] is None or ram > b["peak_ram"]):
            b["peak_ram"] = ram
            b["peak_procs"] = row[len(METRICS) + 1]

    for bucket_ts, b in sorted(buckets.items()):
        avgs = tuple(
            (b["sums"][i] / b["counts"][i]) if b["counts"][i] > 0 else None
            for i in range(len(METRICS)))
        conn.execute(
            "INSERT OR REPLACE INTO monitor_samples (ts, resolution_s,"
            " cpu_pct, ram_total_gib, ram_used_gib, ram_avail_gib,"
            " swap_total_gib, swap_used_gib, vram_total_gib, vram_used_gib,"
            " gpu_util_pct, gpu_power_w, top_procs_json)"
            " VALUES (?,60,?,?,?,?,?,?,?,?,?,?,?)",
            (bucket_ts,) + avgs + (b["peak_procs"],))
    conn.execute("DELETE FROM monitor_samples WHERE ts < ? AND resolution_s < 60",
                 (raw_cut,))
    conn.execute("DELETE FROM monitor_samples WHERE ts < ?", (hard_cut,))
    conn.execute("DELETE FROM monitor_events WHERE ts < ?", (hard_cut,))


# ---------------------------------------------------------------------------
# Time specs and queries
# ---------------------------------------------------------------------------


def parse_time_spec(spec, now_ts, latest_event_ts):
    """Parse a time spec into epoch seconds:
    - "now": the current time;
    - "latest": the latest crash/OOM event time (caller passes now when
      there are no events, which is the fallback);
    - relative offsets: "-10m", "-2h", "-30s", "5m" (all mean "ago");
    - unix epoch seconds;
    - ISO 8601: "YYYY-MM-DDTHH:MM:SS" or "YYYY-MM-DD HH:MM:SS" (UTC).
    Raises ValueError on anything else."""
    s = spec.strip()
    if not s:
        raise ValueError("empty time spec")
    if s == "now":
        return now_ts
    if s == "latest":
        return latest_event_ts
    # Relative: optional leading "-", digits, unit s/m/h/d.
    rest = s[1:] if s.startswith("-") else s
    if len(rest) >= 2:
        num_s, unit = rest[:-1], rest[-1]
        mult = {"s": 1, "m": 60, "h": 3600, "d": 86400}.get(unit, 0)
        if mult > 0:
            try:
                return now_ts - int(num_s) * mult
            except ValueError:
                pass
    try:
        return int(s)
    except ValueError:
        pass
    epoch = iso_prefix_epoch(s)
    if epoch is not None:
        return epoch
    raise ValueError(
        "bad time spec '%s' (use now, latest, -10m, 5m, 1700000000,"
        " or 2026-12-19T12:00:00)" % spec)


SAMPLE_COLS = ("ts, resolution_s, cpu_pct, ram_total_gib, ram_used_gib,"
               " ram_avail_gib, swap_total_gib, swap_used_gib, vram_total_gib,"
               " vram_used_gib, gpu_util_pct, gpu_power_w, top_procs_json")


def _sample_dict(row):
    try:
        procs = json.loads(row[12]) if row[12] else []
    except ValueError:
        procs = []
    if not isinstance(procs, list):
        procs = []
    return {
        "ts": row[0],
        "resolution_s": row[1],
        "cpu_pct": row[2],
        "ram_total_gib": row[3],
        "ram_used_gib": row[4],
        "ram_avail_gib": row[5],
        "swap_total_gib": row[6],
        "swap_used_gib": row[7],
        "vram_total_gib": row[8],
        "vram_used_gib": row[9],
        "gpu_util_pct": row[10],
        "gpu_power_w": row[11],
        "top_procs": procs,
    }


def _event_dict(row):
    return {
        "id": row[0],
        "ts": row[1],
        "kind": row[2],
        "process": row[3],
        "pid": row[4],
        "source": row[5],
        "summary": row[6],
    }


_EVENT_COLS = "id, ts, kind, process, pid, source, summary"


def query_around(conn, target_ts, before_s, after_s):
    """Samples, events, and peak summary in [target - before, target + after]."""
    frm = target_ts - max(0, before_s)
    to = target_ts + max(0, after_s)
    samples = [_sample_dict(r) for r in conn.execute(
        "SELECT %s FROM monitor_samples WHERE ts >= ? AND ts <= ? ORDER BY ts"
        % SAMPLE_COLS, (frm, to))]
    events = [_event_dict(r) for r in conn.execute(
        "SELECT %s FROM monitor_events WHERE ts >= ? AND ts <= ? AND NOT (lower(summary) LIKE '%%traps:%%' AND (lower(summary) LIKE '%%trap int3%%' OR lower(summary) LIKE '%%trap bp%%')) ORDER BY ts"
        % _EVENT_COLS, (frm, to))]
    peak_row = conn.execute(
        "SELECT MAX(ram_used_gib), MAX(swap_used_gib), MAX(vram_used_gib),"
        " MAX(cpu_pct), MAX(gpu_power_w) FROM monitor_samples"
        " WHERE ts >= ? AND ts <= ?", (frm, to)).fetchone()
    peak = {
        "max_ram_used_gib": peak_row[0],
        "max_swap_used_gib": peak_row[1],
        "max_vram_used_gib": peak_row[2],
        "max_cpu_pct": peak_row[3],
        "max_gpu_power_w": peak_row[4],
    }
    return {"from": frm, "to": to, "target": target_ts,
            "samples": samples, "events": events, "peak": peak}


def latest_sample(conn):
    """The most recent sample overall, or None when no samples exist."""
    row = conn.execute(
        "SELECT %s FROM monitor_samples ORDER BY ts DESC LIMIT 1" % SAMPLE_COLS
    ).fetchone()
    return _sample_dict(row) if row is not None else None


def recent_events(conn, limit):
    """The most recent events, newest first."""
    return [_event_dict(r) for r in conn.execute(
        "SELECT %s FROM monitor_events WHERE NOT (lower(summary) LIKE '%%traps:%%' AND (lower(summary) LIKE '%%trap int3%%' OR lower(summary) LIKE '%%trap bp%%')) ORDER BY ts DESC, id DESC LIMIT ?"
        % _EVENT_COLS, (max(1, limit),))]


def latest_event_ts(conn):
    """Latest crash/OOM event time, or None when no events exist."""
    return conn.execute("SELECT MAX(ts) FROM monitor_events WHERE NOT (lower(summary) LIKE '%%traps:%%' AND (lower(summary) LIKE '%%trap int3%%' OR lower(summary) LIKE '%%trap bp%%'))").fetchone()[0]


def build_payload(conn, cfg, around, before_s, after_s, events_limit, now_ts):
    """Full GET /admin/monitor payload. Raises ValueError on a bad time spec."""
    latest_event = latest_event_ts(conn)
    if latest_event is None:
        latest_event = now_ts
    target = parse_time_spec(around, now_ts, latest_event)
    return {
        "config": summary(cfg),
        "now": now_ts,
        "latest_sample": latest_sample(conn),
        "events": recent_events(conn, events_limit),
        "window": query_around(conn, target, before_s, after_s),
    }


# ---------------------------------------------------------------------------
# Background sampler
# ---------------------------------------------------------------------------


class Sampler(threading.Thread):
    """Background monitor sampler (parity with monitor::spawn_sampler in the
    Rust gateway). Samples every interval_s, checks crash/OOM sources about
    every 30 s, and prunes/downsamples about every 600 s. Config is re-read
    each tick, so "monitor.enabled": false pauses sampling until the file
    changes again."""

    def __init__(self, usage_log, config_path):
        super().__init__(daemon=True, name="locaility-monitor-sampler")
        self.usage_log = usage_log
        self.config_path = config_path
        self.stop_event = threading.Event()

    def stop(self):
        self.stop_event.set()

    def run(self):
        cpu_prev = None
        oom_prev = None
        last_crash = 0
        last_prune = 0
        while not self.stop_event.wait(2):
            cfg = load_config(self.config_path)
            if not cfg["enabled"]:
                continue
            self.stop_event.wait(max(1, cfg["interval_s"]))
            if self.stop_event.is_set():
                break
            conn = self.usage_log._conn
            try:
                sample, cpu_prev = sample_once(cpu_prev, cfg["top_procs"])
            except Exception:
                continue
            top = sample["top_procs"][0] if sample["top_procs"] else None
            try:
                insert_sample(conn, sample, cfg["interval_s"])
                conn.commit()
            except Exception:
                pass
            now = now_epoch()
            if now - last_crash >= 30:
                last_crash = now
                cur_oom = oom_kill_count()
                oom_delta = None
                if cur_oom is not None and oom_prev is not None and cur_oom > oom_prev:
                    oom_delta = cur_oom - oom_prev
                if cur_oom is not None:
                    oom_prev = cur_oom
                try:
                    events = scan_crash_sources(now)
                    insert_events(conn, events)
                    if oom_delta:
                        record_oom_delta(conn, now, oom_delta, top)
                    conn.commit()
                except Exception:
                    pass
            if now - last_prune >= 600:
                last_prune = now
                try:
                    prune_and_downsample(conn, now, cfg["raw_retention_hours"],
                                         cfg["retention_days"])
                    conn.commit()
                except Exception:
                    pass


# ---------------------------------------------------------------------------
# CLI helpers (used by locaility.cli)
# ---------------------------------------------------------------------------

USAGE_MONITOR = """usage: locaility monitor <command> [options]

Commands:
  around <time> [--before SECS] [--after SECS] [--json]
          samples, events, and peaks around a time
          (time: now, latest, -10m, -2h, 5m, epoch seconds, or ISO 8601)
  events [--limit N] [--json]        recent OOM/crash events, newest first
  status [--json]                    latest sample, latest event, and config
  help | -h | --help                show this help"""


def _iso(epoch):
    return datetime.datetime.fromtimestamp(
        epoch, datetime.timezone.utc).isoformat(timespec="seconds")


def _fmt_opt(v, unit):
    return ("%.1f%s" % (v, unit)) if v is not None else "-"


def _event_line(e):
    return "  %s [%s] %s %s" % (
        _iso(e.get("ts") or 0), e.get("kind") or "?",
        e.get("process") or "?", e.get("summary") or "")


def _print_json(obj):
    print(json.dumps(obj, indent=2))


def _fmt_vram(v):
    return _fmt_opt(v, " GiB")


def _first_positional(argv, flags):
    """First argument that is not a long flag or a flag value, mirroring
    first_positional in the Rust CLI. Single-dash time specs like "-10m"
    count as positionals."""
    skip_next = False
    for a in argv:
        if skip_next:
            skip_next = False
            continue
        if a in flags:
            skip_next = True
            continue
        if a.startswith("--"):
            continue
        return a
    return None


def _arg_value(argv, key):
    """Value following an exact flag match, like arg_value in the Rust CLI."""
    for i, a in enumerate(argv):
        if a == key and i + 1 < len(argv):
            return argv[i + 1]
    return None


def _cmd_around(conn, argv, now):
    """monitor around <time> [--before SECS] [--after SECS] [--json]."""
    as_json = "--json" in argv
    spec = _first_positional(argv, ("--before", "--after"))
    if spec is None:
        print("locaility monitor around: missing <time>\n%s" % USAGE_MONITOR,
              file=sys.stderr)
        return 2
    before = _arg_value(argv, "--before")
    try:
        before = int(before) if before else 300
    except ValueError:
        before = 300
    after = _arg_value(argv, "--after")
    try:
        after = int(after) if after else 60
    except ValueError:
        after = 60
    latest = latest_event_ts(conn)
    if latest is None:
        latest = now
    try:
        target = parse_time_spec(spec, now, latest)
    except ValueError as e:
        print("locaility monitor around: %s" % e, file=sys.stderr)
        return 2
    window = query_around(conn, target, before, after)
    if as_json:
        _print_json(window)
        return 0
    print("window: %s .. %s (%d samples, %d events)" % (
        _iso(window["from"]), _iso(window["to"]),
        len(window["samples"]), len(window["events"])))
    peak = window["peak"]
    print("peaks: ram %s swap %s vram %s cpu %s gpu power %s" % (
        _fmt_vram(peak["max_ram_used_gib"]),
        _fmt_vram(peak["max_swap_used_gib"]),
        _fmt_vram(peak["max_vram_used_gib"]),
        _fmt_opt(peak["max_cpu_pct"], "%"),
        _fmt_opt(peak["max_gpu_power_w"], " W")))
    for e in window["events"]:
        print(_event_line(e))
    return 0


def _cmd_events(conn, argv):
    """monitor events [--limit N] [--json]."""
    as_json = "--json" in argv
    limit = _arg_value(argv, "--limit")
    try:
        limit = int(limit) if limit else 20
    except ValueError:
        limit = 20
    events = recent_events(conn, limit)
    if as_json:
        _print_json({"events": events})
        return 0
    if not events:
        print("no events recorded")
        return 0
    for e in events:
        print(_event_line(e))
    return 0


def _cmd_status(conn, cfg, argv, now):
    """monitor status [--json]."""
    as_json = "--json" in argv
    latest = latest_sample(conn)
    latest_event = latest_event_ts(conn)
    events = recent_events(conn, 5)
    if as_json:
        _print_json({
            "now": now,
            "config": summary(cfg),
            "latest_sample": latest,
            "latest_event_ts": latest_event,
            "recent_events": events,
        })
        return 0
    if latest is None:
        print("no samples recorded yet")
    else:
        print("latest sample: %s (%ds resolution)" % (
            _iso(latest["ts"]), latest["resolution_s"]))
        print("  cpu %s   ram %s/%s   swap %s" % (
            _fmt_opt(latest["cpu_pct"], "%"),
            _fmt_vram(latest["ram_used_gib"]),
            _fmt_vram(latest["ram_total_gib"]),
            _fmt_vram(latest["swap_used_gib"])))
        print("  vram %s/%s   gpu util %s   gpu power %s" % (
            _fmt_vram(latest["vram_used_gib"]),
            _fmt_vram(latest["vram_total_gib"]),
            _fmt_opt(latest["gpu_util_pct"], "%"),
            _fmt_opt(latest["gpu_power_w"], " W")))
        for p in latest["top_procs"][:5]:
            print("    %-20s %6d  %.0f" % (
                p.get("name") or "?", p.get("pid") or 0, p.get("rss_mib") or 0.0))
    print("latest event: %s" % (_iso(latest_event) if latest_event else "none"))
    for e in events:
        print(_event_line(e))
    return 0


def cmd_monitor(argv):
    """Entry point for `locaility monitor ...` from cli.py. Takes the argv
    after the subcommand name (parity with cmd_monitor in the Rust CLI) and
    returns the process exit code."""
    from . import paths, usage_db

    if not argv:
        print(USAGE_MONITOR)
        return 0
    sub = argv[0]
    if sub in ("help", "-h", "--help"):
        print(USAGE_MONITOR)
        return 0
    cfg = load_config(paths.config_path())
    try:
        conn = usage_db.connect()
    except Exception as e:  # pragma: no cover - defensive
        print("locaility: %s" % e, file=sys.stderr)
        return 2
    now = now_epoch()
    try:
        if sub == "around":
            return _cmd_around(conn, argv[1:], now)
        if sub == "events":
            return _cmd_events(conn, argv[1:])
        if sub == "status":
            return _cmd_status(conn, cfg, argv[1:], now)
    finally:
        conn.close()
    print("locaility monitor: unknown command '%s'\n%s" % (sub, USAGE_MONITOR),
          file=sys.stderr)
    return 2