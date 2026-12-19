"""Dashboard history for the Python backup gateway (parity with gateway/src/history.rs).

Same additive migration (schema_version 2), same resource_samples and
effort_events tables, and the same GET /admin/history payload. The Python
dashboard page itself polls; it does not open a WebSocket.
"""

import calendar
import datetime
import os
import threading
import time

from locaility import resources

SCHEMA_VERSION = 2
SAMPLE_EVERY_S = 10
KEEP_DAYS = 31
MAX_POINTS = 240
RANGES = {
    "1m": (60, 1),
    "5m": (300, 5),
    "15m": (900, 10),
    "30m": (1800, 15),
    "1h": (3600, 30),
    "24h": (86400, 600),
    "7d": (604800, 3600),
    "30d": (2592000, 21600),
}


def _has_column(conn, table, column):
    return any(row[1] == column for row in conn.execute("PRAGMA table_info(%s)" % table))


def migrate(conn):
    for col, typ in (("ttft_ms", "INTEGER"), ("rounds", "INTEGER"), ("task_id", "TEXT"),
                     ("clean_first_pass", "INTEGER"), ("cached_prompt_tokens", "INTEGER")):
        if not _has_column(conn, "usage", col):
            conn.execute("ALTER TABLE usage ADD COLUMN %s %s" % (col, typ))
    # Cloud-side usage table (issue #18): additive, no version bump, same as
    # the Rust migrate().
    from locaility import usage_db
    conn.executescript(usage_db.CLOUD_USAGE_DDL)
    conn.executescript("""
CREATE TABLE IF NOT EXISTS resource_samples (
  ts INTEGER PRIMARY KEY,
  queue_depth INTEGER NOT NULL DEFAULT 0,
  in_flight INTEGER NOT NULL DEFAULT 0,
  ram_total_gib REAL, ram_avail_gib REAL,
  vram_total_gib REAL, vram_free_gib REAL,
  cpu_pct REAL
);
CREATE TABLE IF NOT EXISTS effort_events (
  id INTEGER PRIMARY KEY,
  ts TEXT NOT NULL,
  task_id TEXT,
  agent TEXT,
  rounds INTEGER,
  clean_first_pass INTEGER,
  tokens INTEGER,
  wall_ms INTEGER
);
CREATE INDEX IF NOT EXISTS effort_ts ON effort_events (ts);
""")
    row = conn.execute("SELECT COALESCE(MAX(version), 0) FROM schema_version").fetchone()
    if (row[0] or 0) < SCHEMA_VERSION:
        conn.execute("DELETE FROM schema_version")
        conn.execute("INSERT INTO schema_version (version) VALUES (?)", (SCHEMA_VERSION,))
    conn.commit()


def _meminfo_gib(key):
    try:
        with open("/proc/meminfo", encoding="utf-8") as f:
            for line in f:
                if line.startswith(key):
                    return float(line.split()[1]) / 1024.0 / 1024.0
    except (OSError, ValueError, IndexError):
        return None
    return None


def _cpu_totals():
    try:
        with open("/proc/stat", encoding="utf-8") as f:
            vals = [int(v) for v in f.readline().split()[1:]]
    except (OSError, ValueError):
        return None
    if len(vals) < 4:
        return None
    return sum(vals), vals[3] + (vals[4] if len(vals) > 4 else 0)


def _iso(epoch):
    return datetime.datetime.fromtimestamp(epoch, datetime.timezone.utc).isoformat(timespec="seconds")


def _epoch(ts):
    try:
        d = datetime.datetime.fromisoformat(str(ts).replace("Z", "+00:00"))
        if d.tzinfo is None:
            d = d.replace(tzinfo=datetime.timezone.utc)
        return int(calendar.timegm(d.utctimetuple()))
    except ValueError:
        return None


class Sampler(threading.Thread):
    def __init__(self, usage_log):
        super().__init__(daemon=True, name="locaility-history-sampler")
        self.usage_log = usage_log
        self.scheduler = None
        self.stop_event = threading.Event()

    def run(self):
        prev = _cpu_totals()
        n = 0
        vram = None
        while not self.stop_event.wait(SAMPLE_EVERY_S):
            cur = _cpu_totals()
            cpu = None
            if prev and cur and cur[0] > prev[0]:
                cpu = max(0.0, min(100.0, (1.0 - (cur[1] - prev[1]) / (cur[0] - prev[0])) * 100.0))
            prev = cur
            depth = inflight = 0
            try:
                for m in ((self.scheduler.snapshot_queue().get("models") or {}).values() if self.scheduler else []):
                    depth += int(m.get("waiting") or 0)
                    inflight += int(m.get("in_flight") or 0)
            except Exception:
                pass
            if n % 6 == 0:
                try:
                    from locaility import hardware
                    info = hardware.detect()
                    accel = [g for g in info.get("gpus") or [] if g.get("vendor") in ("nvidia", "amd")]
                    vram = ((sum(g.get("vram_total_mib") or 0 for g in accel) / 1024.0,
                             sum(g.get("vram_free_mib") or 0 for g in accel) / 1024.0) if accel else None)
                except Exception:
                    vram = None
            n += 1
            ts = int(time.time())
            try:
                conn = self.usage_log._conn
                conn.execute(
                    "INSERT OR REPLACE INTO resource_samples (ts, queue_depth, in_flight, ram_total_gib,"
                    " ram_avail_gib, vram_total_gib, vram_free_gib, cpu_pct) VALUES (?,?,?,?,?,?,?,?)",
                    (ts, depth, inflight, _meminfo_gib("MemTotal:"), _meminfo_gib("MemAvailable:"),
                     vram[0] if vram else None, vram[1] if vram else None, cpu))
                if ts % 3600 < SAMPLE_EVERY_S:
                    conn.execute("DELETE FROM resource_samples WHERE ts < ?", (ts - KEEP_DAYS * 86400,))
                    conn.execute("DELETE FROM effort_events WHERE ts < ?", (_iso(ts - KEEP_DAYS * 86400),))
                conn.commit()
            except Exception:
                pass


def _round2(v):
    return round(v * 100.0) / 100.0


def build(conn, rng, rates):
    if rng not in RANGES:
        return None
    span, bucket = RANGES[rng]
    while span // bucket > MAX_POINTS:
        bucket *= 2
    end = int(time.time())
    start = end - span
    n = span // bucket

    def idx(ts):
        if ts is None or ts < start or ts > end:
            return None
        return min(int((ts - start) // bucket), n - 1)

    local_req, skip_req = [0] * n, [0] * n
    local_tok, skip_tok = [0] * n, [0] * n
    wait_sum, wait_n = [0] * n, [0] * n
    # Range-level splits for the shared savings calc (issue #18).
    local_prompt = local_completion = local_cached = 0
    rows_seen = 0
    for ts, kind, prompt, completion, cached, q in conn.execute(
            "SELECT ts, kind, COALESCE(prompt_tokens, 0), COALESCE(completion_tokens, 0),"
            " COALESCE(cached_prompt_tokens, 0), queue_ms"
            " FROM usage WHERE ts >= ? ORDER BY ts", (_iso(start),)):
        i = idx(_epoch(ts))
        if i is None:
            continue
        rows_seen += 1
        if kind == "skip":
            skip_req[i] += 1
            skip_tok[i] += prompt + completion
        else:
            local_req[i] += 1
            local_tok[i] += prompt + completion
            local_prompt += prompt
            local_completion += completion
            local_cached += cached
        if q is not None:
            wait_sum[i] += q
            wait_n[i] += 1
    local_cached = min(local_cached, max(local_prompt, 0))

    models = []
    for model, reqs, comp, lat, ttft in conn.execute(
            "SELECT COALESCE(model, '(unknown)'), COUNT(*), COALESCE(SUM(completion_tokens), 0),"
            " COALESCE(SUM(latency_ms), 0), AVG(ttft_ms) FROM usage WHERE ts >= ? AND kind = 'local'"
            " GROUP BY 1 ORDER BY 2 DESC LIMIT 20", (_iso(start),)):
        models.append({"model": model, "requests": reqs, "completion_tokens": comp,
                       "tok_s": _round2(comp / (lat / 1000.0)) if lat > 0 else 0.0,
                       "ttft_ms": _round2(ttft) if ttft is not None else None})

    tasks, rounds, clean, tokens, wall = conn.execute(
        "SELECT COUNT(*), AVG(rounds), AVG(clean_first_pass), AVG(tokens), AVG(wall_ms)"
        " FROM effort_events WHERE ts >= ?", (_iso(start),)).fetchone()
    effort = {"tasks": tasks, "avg_rounds": _round2(rounds) if rounds is not None else None,
              "clean_first_pass_pct": _round2(clean * 100.0) if clean is not None else None,
              "avg_tokens": _round2(tokens) if tokens is not None else None,
              "avg_wall_ms": _round2(wall) if wall is not None else None}

    qd, ru, vu, cp = ([[] for _ in range(n)] for _ in range(4))
    samples = 0
    ram_total = vram_total = None
    for ts, depth, rt, ra, vt, vf, c in conn.execute(
            "SELECT ts, queue_depth, ram_total_gib, ram_avail_gib, vram_total_gib, vram_free_gib, cpu_pct"
            " FROM resource_samples WHERE ts >= ? ORDER BY ts", (start,)):
        i = idx(ts)
        if i is None:
            continue
        samples += 1
        qd[i].append(depth)
        if rt is not None and ra is not None:
            ru[i].append(rt - ra)
            ram_total = rt
        if vt is not None and vf is not None:
            vu[i].append(vt - vf)
            vram_total = vt
        if c is not None:
            cp[i].append(c)

    def avg(v):
        return _round2(sum(v) / len(v)) if v else None

    # Recorded cloud-side usage in this range (issue #18).
    try:
        cloud_req, cloud_in, cloud_out, cloud_cached = conn.execute(
            "SELECT COUNT(*), COALESCE(SUM(tokens_in), 0), COALESCE(SUM(tokens_out), 0),"
            " COALESCE(SUM(cached_tokens), 0) FROM cloud_usage WHERE ts >= ?",
            (_iso(start),)).fetchone()
    except Exception:
        cloud_req = cloud_in = cloud_out = cloud_cached = 0
    # One shared savings calc (issue #18): cached prompt tokens priced at
    # 10% of the input rate, everything else at the full rates.
    new_prompt = max(local_prompt - local_cached, 0)
    saved = (new_prompt * rates[0] + local_cached * rates[0] * 0.1
             + local_completion * rates[1]) / 1_000_000.0
    res = resources.load()
    from locaility import app_guard
    guard = app_guard.assess_from_state()
    return {
        "range": rng, "bucket_s": bucket, "start": start, "end": end,
        "enough": rows_seen + samples >= 2,
        "t": [start + i * bucket for i in range(n)],
        "cloud_share": {"local_requests": local_req, "cloud_requests": skip_req,
                        "local_tokens": local_tok, "cloud_tokens": skip_tok},
        "models": models,
        "effort": effort,
        "queue": {"depth": [avg(v) for v in qd],
                  "avg_wait_ms": [int(wait_sum[i] / wait_n[i]) if wait_n[i] else None for i in range(n)]},
        "resources": {"ram_used_gib": [avg(v) for v in ru], "vram_used_gib": [avg(v) for v in vu],
                      "cpu_pct": [avg(v) for v in cp], "ram_total_gib": ram_total,
                      "vram_total_gib": vram_total,
                      "ram_reserve_gib": _round2(resources.reserve_gib(res["ram"], ram_total)) if ram_total else None,
                      "vram_reserve_gib": _round2(resources.reserve_gib(res["vram"], vram_total)) if vram_total else None,
                      "preset": res["preset"],
                      "app_reason": guard.reason,
                      "app_extra_ram_gib": guard.extra_ram_gib,
                      "app_extra_vram_gib": guard.extra_vram_gib},
        "savings": {"cloud_tokens_avoided": sum(local_tok),
                    "new_prompt_tokens": new_prompt,
                    "cached_prompt_tokens": local_cached,
                    "est_cloud_saved_usd": round(saved, 4),
                    "is_estimate": True,
                    "cloud_requests": cloud_req,
                    "cloud_tokens_in": cloud_in,
                    "cloud_tokens_out": cloud_out,
                    "cloud_cached_tokens": cloud_cached,
                    "note": "local tokens served instead of a cloud model; est_cloud_saved_usd is an estimate"},
        "rates": {"input_usd_per_1m": rates[0], "output_usd_per_1m": rates[1]},
    }
