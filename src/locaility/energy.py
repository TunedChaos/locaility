# src/locaility/energy.py
"""Energy tracking: GPU/CPU watts, generation input, net draw, and surplus
scheduling hints, Python backup (parity with gateway/src/energy.rs, issue
#24). A background sampler integrates watts into Wh between samples in
`energy_samples`; the HTTP endpoint and CLI expose the latest reading, a
range summary with cost estimates, and a scheduling hint. GPU via amdgpu
hwmon with an nvidia-smi fallback, CPU via RAPL; missing sensors read as
None. `LOCAILITY_TEST_ENERGY` (JSON) short-circuits sensor reads for tests.
Python 3.9 compatible.
"""
from __future__ import annotations

import datetime
import json
import math
import os
import sys
import threading
import time
import urllib.request

# --- Configuration ---

# Energy settings from the optional "energy" object in config.json.
DEFAULTS = {
    "enabled": True,
    "interval_s": 10,
    "retention_days": 31,
    "cost_per_kwh": None,
    "currency": "USD",
    "generation": None,
    "surplus_threshold_w": 0.0,
    "idle_baseline_w": None,
    "cpu_estimate": True,
    "cpu_tdp_w": None,
    "prefer_surplus_windows": True,
    "surplus_max_wait_s": 300.0,
}


def _num(v):
    """A JSON number as float, or None (bools are not numbers here)."""
    if isinstance(v, bool) or not isinstance(v, (int, float)):
        return None
    return float(v)


def load_config(config_path):
    """Read the "energy" object from a config.json path; missing file, bad
    JSON, or missing keys fall back to the defaults. interval_s clamps to 1."""
    cfg = dict(DEFAULTS)
    if not config_path:
        return cfg
    try:
        with open(config_path, encoding="utf-8") as fh:
            raw = json.load(fh)
    except (OSError, ValueError):
        return cfg
    m = raw.get("energy") if isinstance(raw, dict) else None
    if not isinstance(m, dict):
        return cfg
    if isinstance(m.get("enabled"), bool):
        cfg["enabled"] = m["enabled"]
    v = m.get("interval_s")
    if isinstance(v, int) and not isinstance(v, bool) and v >= 0:
        cfg["interval_s"] = max(1, v)
    v = m.get("retention_days")
    if isinstance(v, int) and not isinstance(v, bool):
        cfg["retention_days"] = max(1, v)
    cfg["cost_per_kwh"] = _num(m.get("cost_per_kwh"))
    if isinstance(m.get("currency"), str) and m["currency"]:
        cfg["currency"] = m["currency"]
    g = m.get("generation")
    if isinstance(g, dict):
        kind = g.get("kind") if isinstance(g.get("kind"), str) else ""
        path = g.get("path") if isinstance(g.get("path"), str) else None
        url = g.get("url") if isinstance(g.get("url"), str) else None
        unit = g.get("unit") if isinstance(g.get("unit"), str) else "w"
        unit = "kw" if unit.lower() == "kw" else "w"
        # A generation source needs both a known kind and its target.
        if (kind == "file" and path) or (kind == "url" and url):
            cfg["generation"] = {"kind": kind, "path": path, "url": url,
                                 "unit": unit}
    cfg["surplus_threshold_w"] = _num(m.get("surplus_threshold_w"))
    if cfg["surplus_threshold_w"] is None:
        cfg["surplus_threshold_w"] = DEFAULTS["surplus_threshold_w"]
    cfg["idle_baseline_w"] = _num(m.get("idle_baseline_w"))
    if isinstance(m.get("cpu_estimate"), bool):
        cfg["cpu_estimate"] = m["cpu_estimate"]
    tdp = _num(m.get("cpu_tdp_w"))
    if tdp is not None and tdp > 0:
        cfg["cpu_tdp_w"] = tdp
    if isinstance(m.get("prefer_surplus_windows"), bool):
        cfg["prefer_surplus_windows"] = m["prefer_surplus_windows"]
    mw = _num(m.get("surplus_max_wait_s"))
    if mw is not None and mw >= 0:
        cfg["surplus_max_wait_s"] = mw
    return cfg


def config_summary(cfg):
    """Config summary for the payload (no secrets)."""
    g = cfg.get("generation")
    return {
        "enabled": cfg["enabled"],
        "interval_s": cfg["interval_s"],
        "retention_days": cfg["retention_days"],
        "cost_per_kwh": cfg["cost_per_kwh"],
        "currency": cfg["currency"],
        "generation": ({"kind": g["kind"], "unit": g["unit"]} if g else None),
        "surplus_threshold_w": cfg["surplus_threshold_w"],
        "idle_baseline_w": cfg["idle_baseline_w"],
        "cpu_estimate": cfg.get("cpu_estimate", True),
        "cpu_tdp_w": cfg.get("cpu_tdp_w"),
        "prefer_surplus_windows": cfg.get("prefer_surplus_windows", True),
        "surplus_max_wait_s": cfg.get("surplus_max_wait_s", 300.0),
    }


# --- Schema ---

SCHEMA = """
CREATE TABLE IF NOT EXISTS energy_samples (
  ts INTEGER PRIMARY KEY, gpu_w REAL, cpu_w REAL, total_w REAL,
  generation_w REAL, net_w REAL, interval_s REAL, gpu_wh REAL, cpu_wh REAL,
  generation_wh REAL,
  cpu_estimated INTEGER NOT NULL DEFAULT 0
);
"""


def migrate(conn):
    """Apply the additive energy migration. Safe to run on every start."""
    conn.executescript(SCHEMA)
    cols = [r[1] for r in conn.execute("PRAGMA table_info(energy_samples)")]
    if "cpu_estimated" not in cols:
        conn.execute("ALTER TABLE energy_samples ADD COLUMN cpu_estimated INTEGER NOT NULL DEFAULT 0")


# --- Sensors ---


def now_epoch():
    return int(time.time())


def test_override():
    """`LOCAILITY_TEST_ENERGY` JSON override `{"gpu_w":..,"cpu_w":..,
    "generation_w":..}`; garbage falls through to the real sensors."""
    raw = os.environ.get("LOCAILITY_TEST_ENERGY")
    if raw is None:
        return None
    try:
        v = json.loads(raw)
    except ValueError:
        return None
    if not isinstance(v, dict):
        return None
    return (_num(v.get("gpu_w")), _num(v.get("cpu_w")), _num(v.get("generation_w")))


_nvidia_missing = False


def nvidia_smi_available():
    """True when `nvidia-smi` is on PATH; the miss is cached."""
    global _nvidia_missing
    if _nvidia_missing:
        return False
    found = False
    for d in os.environ.get("PATH", "").split(os.pathsep):
        if d and os.path.isfile(os.path.join(d, "nvidia-smi")):
            found = True
            break
    if not found:
        _nvidia_missing = True
    return found


def gpu_power_w():
    """GPU watts: amdgpu hwmon `power1_average`, then nvidia-smi `power.draw`
    fallback; None when no GPU sensor is readable."""
    from . import monitor
    w = monitor.gpu_power_w()
    if w is not None:
        return w
    if not nvidia_smi_available():
        return None
    g = monitor.gpu_nvidia_smi()
    return g.get("power_w") if g else None


def rapl_delta(prev, cur, range_uj):
    """RAPL `energy_uj` delta in joules, handling wraparound at
    `max_energy_range_uj` (wrapped with no known range reads as 0 J)."""
    delta = cur - prev
    if delta < 0.0:
        if range_uj is None:
            return 0.0
        delta += range_uj
    return delta / 1000000.0


class Rapl:
    """Per-domain `(ts, energy_uj)` state for the RAPL package domains."""

    def __init__(self):
        self.last = {}

    def read(self, now):
        """Watts since the previous call across readable package domains, or
        None on the first call or when nothing is readable."""
        try:
            entries = os.listdir("/sys/class/powercap")
        except OSError:
            return None
        total = 0.0
        any_domain = False
        for name in entries:
            d = os.path.join("/sys/class/powercap", name)
            try:
                with open(os.path.join(d, "name"), encoding="utf-8") as fh:
                    domain = fh.read().strip()
            except OSError:
                continue
            # Package domains only: cores/uncores/DRAM are excluded.
            if not domain.startswith("package"):
                continue
            try:
                with open(os.path.join(d, "energy_uj"), encoding="utf-8") as fh:
                    energy = float(fh.read().strip())
            except (OSError, ValueError):
                return None
            range_uj = None
            try:
                with open(os.path.join(d, "max_energy_range_uj"),
                          encoding="utf-8") as fh:
                    r = float(fh.read().strip())
                    if r > 0.0:
                        range_uj = r
            except (OSError, ValueError):
                pass
            prev = self.last.get(name)
            if prev is not None:
                prev_ts, prev_uj = prev
                dt = now - prev_ts
                if dt > 0:
                    total += rapl_delta(prev_uj, energy, range_uj) / dt
                    any_domain = True
            self.last[name] = (now, energy)
        return total if any_domain else None


def read_sensors(rapl, now):
    """GPU + CPU watts (generation may need the network); test override wins."""
    ov = test_override()
    if ov is not None:
        gpu, cpu, _gen = ov
        return {"gpu_w": gpu, "cpu_w": cpu, "generation_w": None}
    return {"gpu_w": gpu_power_w(), "cpu_w": rapl.read(now),
            "generation_w": None}


# --- Generation sources ---


def parse_generation_value(v, unit):
    """Parse a generation payload: bare numbers are watts, JSON may carry
    `watts` or `kw`; unit "kw" scales up. None when invalid or non-finite."""
    if isinstance(v, bool):
        raw = None
    elif isinstance(v, (int, float)):
        raw = float(v)
    elif isinstance(v, dict):
        raw = _num(v.get("watts"))
        if raw is None:
            kw = _num(v.get("kw"))
            raw = kw * 1000.0 if kw is not None else None
    else:
        raw = None
    if raw is None or not math.isfinite(raw) or raw < 0.0:
        return None
    if isinstance(unit, str) and unit.lower() == "kw":
        return raw * 1000.0
    return raw


def read_generation(cfg):
    """Read the configured generation source (file or url) and return watts.
    Unreachable, invalid, or unconfigured sources read as None."""
    ov = test_override()
    if ov is not None:
        return ov[2]
    g = cfg.get("generation")
    if not g:
        return None
    kind = g.get("kind")
    if kind == "file":
        path = g.get("path")
        if not path:
            return None
        try:
            with open(path, encoding="utf-8") as fh:
                text = fh.read().strip()
        except OSError:
            return None
        try:
            v = json.loads(text)
        except ValueError:
            v = None
        return parse_generation_value(v, g.get("unit"))
    if kind == "url":
        url = g.get("url")
        if not url or not (url.startswith("http://") or url.startswith("https://")):
            return None
        try:
            req = urllib.request.Request(url, headers={"User-Agent": "locaility"})
            with urllib.request.urlopen(req, timeout=3) as resp:
                status = getattr(resp, "status", 200)
                if not 200 <= int(status) < 300:
                    return None
                body = resp.read().decode("utf-8", "replace")
        except Exception:
            return None
        try:
            v = json.loads(body)
        except ValueError:
            v = None
        return parse_generation_value(v, g.get("unit"))
    return None


DEFAULT_CPU_TDP_W = 65.0
CPU_IDLE_SHARE = 0.15
_CPU_PREV = [None]


def estimate_cpu_watts(cpu_pct, tdp_w):
    """Linear estimate: idle share of the budget plus the rest scaled by
    CPU utilization (parity with estimate_cpu_watts in energy.rs)."""
    load = min(1.0, max(0.0, cpu_pct / 100.0))
    return tdp_w * (CPU_IDLE_SHARE + (1.0 - CPU_IDLE_SHARE) * load)


def cpu_budget_w(cfg):
    """Configured cpu_tdp_w, else a readable RAPL package power limit, else
    the default."""
    if cfg.get("cpu_tdp_w"):
        return cfg["cpu_tdp_w"]
    try:
        names = os.listdir("/sys/class/powercap")
    except OSError:
        names = []
    for n in names:
        d = os.path.join("/sys/class/powercap", n)
        try:
            with open(os.path.join(d, "name"), encoding="utf-8") as fh:
                if not fh.read().strip().startswith("package"):
                    continue
            with open(os.path.join(d, "constraint_0_power_limit_uw"), encoding="utf-8") as fh:
                uw = float(fh.read().strip())
            if uw > 0:
                return uw / 1000000.0
        except (OSError, ValueError):
            continue
    return DEFAULT_CPU_TDP_W


def estimated_cpu_w(cfg):
    """Estimated CPU watts from utilization since the previous call."""
    try:
        from locaility import monitor
    except ImportError:  # pragma: no cover
        import monitor
    cur = monitor.cpu_snapshot()
    if cur is None:
        return None
    prev = _CPU_PREV[0]
    _CPU_PREV[0] = cur
    if prev is None:
        return None
    pct = monitor.cpu_pct_between(prev, cur)
    if pct is None:
        return None
    return estimate_cpu_watts(pct, cpu_budget_w(cfg))


def read_reading(cfg, rapl, now):
    """Full reading including generation; honours the test override. When
    RAPL is unreadable, CPU watts are estimated from utilization."""
    r = read_sensors(rapl, now)
    r["cpu_estimated"] = False
    if r.get("cpu_w") is None and cfg.get("cpu_estimate", True) and test_override() is None:
        w = estimated_cpu_w(cfg)
        if w is not None:
            r["cpu_w"] = w
            r["cpu_estimated"] = True
    r["generation_w"] = read_generation(cfg)
    return r


# --- Storage ---


def prune(conn, now, retention_days):
    """Delete samples older than the retention window; returns the count."""
    cutoff = now - max(1, retention_days) * 86400
    cur = conn.execute("DELETE FROM energy_samples WHERE ts < ?", (cutoff,))
    return cur.rowcount if cur.rowcount and cur.rowcount > 0 else 0


def integrate(prev, ts, cur, interval_s):
    """Integrate a reading into cumulative Wh state; `prev` is the prior
    `(ts, reading, wh)`. Gaps over 10x the interval skip accumulation, the
    first reading only seeds. Returns `(wh, elapsed_seconds)`."""
    if prev is None:
        return {"gpu_wh": 0.0, "cpu_wh": 0.0, "generation_wh": 0.0}, float(interval_s)
    prev_ts, prev_r, wh = prev
    elapsed = max(0, ts - prev_ts)
    gap = elapsed > max(1, interval_s) * 10.0
    hours = elapsed / 3600.0
    if not gap and elapsed > 0:
        for sensor in ("gpu", "cpu", "generation"):
            a, b = prev_r.get(sensor + "_w"), cur.get(sensor + "_w")
            if a is not None and b is not None:
                wh[sensor + "_wh"] += (a + b) / 2.0 * hours
    return wh, float(elapsed)


def _sum_known(a, b):
    """Sum of the known values, or None when both are unknown."""
    if a is not None and b is not None:
        return a + b
    return a if a is not None else b


def build_sample(ts, r, wh, interval_s):
    """Build the stored row (and net fields) from a reading plus integrated
    counters."""
    gpu, cpu = r.get("gpu_w"), r.get("cpu_w")
    total_w = _sum_known(gpu, cpu)
    gen = r.get("generation_w")
    net_w = (total_w - gen) if (total_w is not None and gen is not None) else None
    return {
        "ts": ts,
        "gpu_w": gpu,
        "cpu_w": cpu,
        "total_w": total_w,
        "generation_w": gen,
        "net_w": net_w,
        "interval_s": float(interval_s),
        "gpu_wh": wh["gpu_wh"],
        "cpu_wh": wh["cpu_wh"],
        "generation_wh": wh["generation_wh"],
        "cpu_estimated": bool(r.get("cpu_estimated")),
    }


def insert_sample(conn, s):
    """Insert one sample row (latest-wins on the ts primary key)."""
    conn.execute(
        "INSERT INTO energy_samples"
        " (ts, gpu_w, cpu_w, total_w, generation_w, net_w, interval_s,"
        "  gpu_wh, cpu_wh, generation_wh, cpu_estimated)"
        " VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
        " ON CONFLICT(ts) DO UPDATE SET"
        " gpu_w=excluded.gpu_w, cpu_w=excluded.cpu_w, total_w=excluded.total_w,"
        " generation_w=excluded.generation_w, net_w=excluded.net_w,"
        " interval_s=excluded.interval_s, gpu_wh=excluded.gpu_wh,"
        " cpu_wh=excluded.cpu_wh, generation_wh=excluded.generation_wh,"
        " cpu_estimated=excluded.cpu_estimated",
        (s["ts"], s["gpu_w"], s["cpu_w"], s["total_w"], s["generation_w"],
         s["net_w"], s["interval_s"], s["gpu_wh"], s["cpu_wh"],
         s["generation_wh"], 1 if s.get("cpu_estimated") else 0))


_COLS = ("ts, gpu_w, cpu_w, total_w, generation_w, net_w, interval_s,"
         " gpu_wh, cpu_wh, generation_wh, cpu_estimated")


def _sample_row(row):
    if row is None:
        return None
    return {"ts": row[0], "gpu_w": row[1], "cpu_w": row[2], "total_w": row[3],
            "generation_w": row[4], "net_w": row[5], "interval_s": row[6],
            "gpu_wh": row[7], "cpu_wh": row[8], "generation_wh": row[9],
            "cpu_estimated": bool(row[10]) if len(row) > 10 else False}


def latest_sample(conn):
    """Latest stored row, or None."""
    row = conn.execute(
        "SELECT %s FROM energy_samples ORDER BY ts DESC LIMIT 1" % _COLS
    ).fetchone()
    return _sample_row(row)


def samples_in_range(conn, ts_from, ts_to, limit=None):
    """Rows in `[ts_from, ts_to]`, oldest first."""
    sql = ("SELECT %s FROM energy_samples WHERE ts >= ? AND ts <= ?"
           " ORDER BY ts ASC" % _COLS)
    if limit is not None:
        sql += " LIMIT %d" % int(limit)
    return [_sample_row(r) for r in conn.execute(sql, (ts_from, ts_to))]


def sample_before(conn, ts):
    """Last row at or before `ts` (the integration baseline for a range
    summary), or None."""
    row = conn.execute(
        "SELECT %s FROM energy_samples WHERE ts <= ? ORDER BY ts DESC LIMIT 1"
        % _COLS, (ts,)).fetchone()
    return _sample_row(row)


# --- Ranges, summaries, and the scheduling hint ---

# Valid `?range=` values, oldest first.
RANGES = ("today", "24h", "7d", "30d")


def local_day_start(now):
    local = datetime.datetime.fromtimestamp(now).astimezone()
    midnight = local.replace(hour=0, minute=0, second=0, microsecond=0)
    return int(midnight.timestamp())


def range_start(name, now):
    """Start epoch of a named range, or None for an unknown name."""
    if name == "today":
        return local_day_start(now)
    offsets = {"24h": 86400, "7d": 7 * 86400, "30d": 30 * 86400}
    return now - offsets[name] if name in offsets else None


def _wh_delta_kwh(prev, cur):
    """kWh delta between two cumulative Wh counters (None-aware)."""
    if prev is None or cur is None or cur < prev:
        return None
    return (cur - prev) / 1000.0


def _segment_kwh(baseline, rows, key):
    """kWh accumulated by one cumulative Wh counter across rows (parity with
    segment_kwh in gateway/src/energy.rs). A decrease means a restart."""
    if not rows:
        return None
    prev = baseline if baseline is not None else 0.0
    total_wh = 0.0
    for r in rows:
        v = r[key]
        total_wh += (v - prev) if v >= prev else v
        prev = v
    return total_wh / 1000.0


def summarize(conn, cfg, range_name, now):
    """Summarise one range; the baseline is the last row at or before the
    range start (deltas are None without one). ValueError on unknown range."""
    start = range_start(range_name, now)
    if start is None:
        raise ValueError("unknown range '%s'" % range_name)
    baseline = sample_before(conn, start)
    rows = samples_in_range(conn, start, now)
    surplus_seconds = 0.0
    covered = 0.0
    for r in rows:
        covered += max(0.0, r["interval_s"])
        if r["net_w"] is not None and r["net_w"] <= cfg["surplus_threshold_w"]:
            surplus_seconds += max(0.0, r["interval_s"])
    base = baseline if baseline else {"gpu_wh": None, "cpu_wh": None,
                                      "generation_wh": None}
    last = rows[-1] if rows else {"gpu_wh": None, "cpu_wh": None,
                                  "generation_wh": None}
    gpu_kwh = _segment_kwh(base["gpu_wh"], rows, "gpu_wh")
    cpu_kwh = _segment_kwh(base["cpu_wh"], rows, "cpu_wh")
    # Generation is only reported when a generation reading was seen.
    generation_seen = any(r["generation_w"] is not None for r in rows) or (
        bool(baseline) and baseline.get("generation_w") is not None)
    generation_kwh = (_segment_kwh(base["generation_wh"], rows, "generation_wh")
                      if generation_seen else None)
    total_kwh = _sum_known(gpu_kwh, cpu_kwh)
    net_kwh = (total_kwh - generation_kwh) if (total_kwh is not None
                                               and generation_kwh is not None) else None
    rate = cfg.get("cost_per_kwh")
    cost = (total_kwh * rate) if (rate is not None and total_kwh is not None) else None
    net_cost = (net_kwh * rate) if (rate is not None and net_kwh is not None) else None
    surplus_share = (surplus_seconds / covered) if covered > 0 else None
    return {
        "range": range_name,
        "samples": len(rows),
        "covered_seconds": covered,
        "gpu_kwh": gpu_kwh,
        "cpu_kwh": cpu_kwh,
        "total_kwh": total_kwh,
        "generation_kwh": generation_kwh,
        "net_kwh": net_kwh,
        "cost": cost,
        "net_cost": net_cost,
        "currency": cfg["currency"],
        "surplus_seconds": surplus_seconds,
        "surplus_share": surplus_share,
    }


# Scheduling hint: `hint` is exactly one of three strings; `heavy_jobs_preferred`
# is True/False only when generation is configured and the net draw is known.
# The app-guard (#22) defer is a separate flag so the hint text stays exact.
HINT_SURPLUS = "surplus window: good time for heavy jobs"
HINT_DEFER = "drawing more than local generation: prefer deferring heavy jobs"
HINT_NO_GEN = "no generation source configured"


def scheduling_hint(cfg, latest, defer):
    if not cfg.get("generation"):
        return {"heavy_jobs_preferred": None, "hint": HINT_NO_GEN,
                "defer_heavy_jobs": defer}
    net = latest.get("net_w") if latest else None
    if net is None:
        preferred = None
    else:
        preferred = net <= cfg["surplus_threshold_w"]
    # Generation configured but the latest net draw is unknown: do not
    # recommend heavy jobs.
    hint = HINT_SURPLUS if preferred else HINT_DEFER
    return {"heavy_jobs_preferred": preferred, "hint": hint,
            "defer_heavy_jobs": defer}


def app_guard_defer(state_dir):
    """Whether the app guard says to defer heavy jobs (never raises)."""
    try:
        from . import app_guard
        return bool(app_guard.assess_from_state(state_dir).defer_heavy_jobs)
    except Exception:
        return False


def build_payload(conn, cfg, range_name, now, state_dir):
    """The `/admin/energy` payload: latest, range summary, config summary,
    and scheduling hint. ValueError on an unknown range name."""
    if range_start(range_name, now) is None:
        raise ValueError("unknown range '%s' (expected one of: %s)"
                         % (range_name, ", ".join(RANGES)))
    latest = latest_sample(conn)
    summary = summarize(conn, cfg, range_name, now)
    hint = scheduling_hint(cfg, latest, app_guard_defer(state_dir))
    return {
        "now": now,
        "range": range_name,
        "latest": latest,
        "summary": summary,
        "config": config_summary(cfg),
        "hint": {
            "heavy_jobs_preferred": hint["heavy_jobs_preferred"],
            "hint": hint["hint"],
            "defer_heavy_jobs": hint["defer_heavy_jobs"],
        },
    }


# --- Surplus-window scheduling ---

_LATEST_NET = [None]


def publish_latest(s):
    """Remember the latest sample for the scheduler (parity with Rust)."""
    _LATEST_NET[0] = (s["ts"], s.get("generation_w"), s.get("net_w"))


def surplus_hold(cfg, latest, now, waited_s):
    """Pure decision: hold a new model load when surplus scheduling is on,
    the latest sample has generation data and shows no surplus, the sample
    is fresh, and the load has waited less than the max-wait cap."""
    if not cfg.get("enabled", True) or not cfg.get("prefer_surplus_windows", True):
        return False
    if not cfg.get("generation"):
        return False
    if waited_s >= cfg.get("surplus_max_wait_s", 300.0):
        return False
    if latest is None:
        return False
    ts, generation_w, net_w = latest
    if now - ts > max(1, cfg.get("interval_s", 10)) * 3:
        return False
    if generation_w is None or net_w is None:
        return False
    return net_w > cfg.get("surplus_threshold_w", 0.0)


def defer_load_for_surplus(waited_s):
    """Whether the scheduler should hold a new model load to wait for a
    surplus window."""
    try:
        from locaility import paths
        cfg = load_config(paths.config_path())
    except Exception:
        return False
    if not cfg.get("prefer_surplus_windows", True) or not cfg.get("generation"):
        return False
    hold = surplus_hold(cfg, _LATEST_NET[0], now_epoch(), waited_s)
    if hold:
        sys.stderr.write(
            "locaility: holding a model load for a surplus window (waited %.0fs of max %.0fs)\n"
            % (waited_s, cfg.get("surplus_max_wait_s", 300.0)))
    return hold


# --- Background sampler ---


class Sampler(threading.Thread):
    """Background energy sampler (parity with energy::spawn_sampler). Samples
    every interval_s, prunes about every 600 s, and re-reads config each
    tick, so "energy.enabled": false pauses sampling."""

    def __init__(self, usage_log, config_path):
        super().__init__(daemon=True, name="locaility-energy-sampler")
        self.usage_log = usage_log
        self.config_path = config_path
        self.stop_event = threading.Event()

    def stop(self):
        self.stop_event.set()

    def run(self):
        rapl = Rapl()
        prev = None
        last_prune = 0
        while not self.stop_event.wait(2):
            cfg = load_config(self.config_path)
            if not cfg["enabled"]:
                continue
            interval = max(1, cfg["interval_s"])
            self.stop_event.wait(interval)
            if self.stop_event.is_set():
                break
            now = now_epoch()
            try:
                reading = read_reading(cfg, rapl, now)
            except Exception:
                continue
            wh, elapsed = integrate(prev, now, reading, interval)
            prev = (now, reading, wh)
            sample = build_sample(now, reading, wh, max(0.0, elapsed))
            publish_latest(sample)
            try:
                conn = self.usage_log._conn
                insert_sample(conn, sample)
                conn.commit()
            except Exception:
                pass
            if now - last_prune >= 600:
                last_prune = now
                try:
                    conn = self.usage_log._conn
                    prune(conn, now, cfg["retention_days"])
                    conn.commit()
                except Exception:
                    pass


# --- CLI: locaility energy ---

USAGE_ENERGY = """usage: locaility energy [command] [options]

Commands:
  status [--range RANGE] [--json]     latest reading and range summary
  history [--range RANGE] [--json]   stored energy samples, newest first
  help | -h | --help                 show this help

Ranges: today (default), 24h, 7d, 30d"""


def _arg_value(argv, key):
    """Value following an exact flag match."""
    for i, a in enumerate(argv):
        if a == key and i + 1 < len(argv):
            return argv[i + 1]
    return None


def _parse_range(argv):
    return _arg_value(argv, "--range") or "today"


def _fmt_w(v):
    return ("%.1f W" % v) if v is not None else "-"


def _fmt_kwh(v):
    return ("%.3f kWh" % v) if v is not None else "-"


def _iso(epoch):
    return datetime.datetime.fromtimestamp(
        epoch, datetime.timezone.utc).isoformat(timespec="seconds")


def _cmd_energy_status(conn, cfg, argv, now, state_dir):
    """`energy status [--range R] [--json]`."""
    range_name = _parse_range(argv)
    as_json = "--json" in argv
    try:
        payload = build_payload(conn, cfg, range_name, now, state_dir)
    except ValueError as e:
        print("locaility energy: %s" % e, file=sys.stderr)
        return 2
    if as_json:
        print(json.dumps(payload, indent=2))
        return 0
    print("energy range: %s" % payload["range"])
    l = payload["latest"]
    if l:
        print("latest sample: %s (%ss resolution)"
              % (_iso(l["ts"] or 0), "%g" % (l["interval_s"] or 0.0)))
        print("  gpu %s   cpu %s   total %s"
              % (_fmt_w(l["gpu_w"]), _fmt_w(l["cpu_w"]), _fmt_w(l["total_w"])))
        if l.get("cpu_estimated"):
            print("  cpu watts are estimated from CPU utilization (RAPL not readable)")
        print("  generation %s   net %s"
              % (_fmt_w(l["generation_w"]), _fmt_w(l["net_w"])))
    else:
        print("no energy samples recorded yet")
    s = payload["summary"]
    print("  %s total %s   generation %s   net %s"
          % (s["range"], _fmt_kwh(s["total_kwh"]), _fmt_kwh(s["generation_kwh"]),
             _fmt_kwh(s["net_kwh"])))
    if s["cost"] is not None:
        print("  cost %.2f %s" % (s["cost"], s["currency"] or "USD"))
    h = payload["hint"].get("hint")
    if h:
        line = "hint: %s" % h
        if payload["hint"].get("defer_heavy_jobs"):
            line += " (app guard: defer heavy jobs)"
        print(line)
    return 0


def _cmd_energy_history(conn, argv, _now):
    """`energy history [--range R] [--json]`."""
    range_name = _parse_range(argv)
    as_json = "--json" in argv
    now = now_epoch()
    start = range_start(range_name, now)
    if start is None:
        print("locaility energy history: unknown range '%s'" % range_name,
              file=sys.stderr)
        return 2
    rows = samples_in_range(conn, start, now, 500)
    rows.reverse()
    if as_json:
        print(json.dumps(rows, indent=2))
        return 0
    if not rows:
        print("no energy samples in range '%s'" % range_name)
        return 0
    for r in rows:
        print("%s  gpu %7s  cpu %7s  total %7s  gen %7s  net %7s"
              % (_iso(r["ts"]), _fmt_w(r["gpu_w"]), _fmt_w(r["cpu_w"]),
                 _fmt_w(r["total_w"]), _fmt_w(r["generation_w"]),
                 _fmt_w(r["net_w"])))
    return 0


def cmd_energy(argv, state_dir=None):
    """Entry point for `locaility energy ...` from cli.py. Takes the argv
    after the subcommand name (parity with cmd_energy in the Rust CLI) and
    returns the process exit code."""
    from . import paths, usage_db

    sub = argv[0] if argv else "status"
    if sub in ("help", "-h", "--help"):
        print(USAGE_ENERGY)
        return 0
    # Bare `locaility energy [--json]` defaults to status; only "history"
    # is a real subcommand.
    if sub in ("history", "status"):
        rest = argv[1:]
    elif sub.startswith("--"):
        rest = argv
    else:
        print("locaility energy: unknown command '%s'\n%s" % (sub, USAGE_ENERGY),
              file=sys.stderr)
        return 2
    sd = state_dir or paths.state_dir()
    try:
        conn = usage_db.connect(sd)
    except Exception as e:
        print("locaility: %s" % e, file=sys.stderr)
        return 2
    try:
        cfg = load_config(os.path.join(sd, "config.json"))
        now = now_epoch()
        if sub == "history":
            return _cmd_energy_history(conn, rest, now)
        return _cmd_energy_status(conn, cfg, rest, now, sd)
    finally:
        conn.close()