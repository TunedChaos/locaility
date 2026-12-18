"""Usage history in SQLite (standard library sqlite3), shared by llm-ask and the gateway.

Same settings and usage table as the planned Rust gateway (docs/gateway-spec.md, section 7):
WAL, synchronous NORMAL, a 2 MB page cache cap, and no memory mapping. Only finished requests
and skips are stored, never prompt or response text. The active queue is never stored.
An older usage.jsonl in the state directory is imported once, then renamed.
"""
import datetime
import json
import os
import sqlite3
import threading

from . import paths

PRAGMAS = (
    "PRAGMA journal_mode = WAL",
    "PRAGMA synchronous = NORMAL",
    "PRAGMA cache_size = -2000",
    "PRAGMA mmap_size = 0",
    "PRAGMA foreign_keys = ON",
    "PRAGMA busy_timeout = 5000",
)

SCHEMA = """
CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS usage (
  id INTEGER PRIMARY KEY,
  ts TEXT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('local', 'skip')),
  agent TEXT NOT NULL DEFAULT 'unknown',
  tag TEXT, model TEXT, slot TEXT, endpoint TEXT,
  status INTEGER, outcome TEXT,
  prompt_tokens INTEGER, completion_tokens INTEGER,
  queue_ms INTEGER, latency_ms INTEGER,
  stream INTEGER NOT NULL DEFAULT 0,
  reason TEXT
);
CREATE INDEX IF NOT EXISTS usage_ts ON usage (ts);
CREATE INDEX IF NOT EXISTS usage_model ON usage (model, ts);
CREATE INDEX IF NOT EXISTS usage_agent ON usage (agent, ts);
"""

COLUMNS = ("ts", "kind", "agent", "tag", "model", "slot", "endpoint", "status", "outcome", "prompt_tokens",
           "completion_tokens", "queue_ms", "latency_ms", "stream", "reason")
GROUPS = {"model": "model", "agent": "agent", "tag": "COALESCE(tag, '(none)')", "day": "substr(ts, 1, 10)"}

_lock = threading.Lock()


def db_path(state_dir=None):
    return os.path.join(state_dir or paths.state_dir(), "locaility.db")


def utc_now():
    return datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds")


def to_utc(ts):
    d = datetime.datetime.fromisoformat(str(ts).replace("Z", "+00:00"))
    if d.tzinfo is None:
        d = d.astimezone()
    return d.astimezone(datetime.timezone.utc).isoformat(timespec="seconds")


def connect(state_dir=None):
    path = db_path(state_dir)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    conn = sqlite3.connect(path, timeout=5, check_same_thread=False)
    for p in PRAGMAS:
        conn.execute(p)
    conn.executescript(SCHEMA)
    if conn.execute("SELECT COUNT(*) FROM schema_version").fetchone()[0] == 0:
        conn.execute("INSERT INTO schema_version (version) VALUES (1)")
        conn.commit()
    _import_jsonl(conn, os.path.dirname(path))
    return conn


def _import_jsonl(conn, state_dir):
    src = os.path.join(state_dir, "usage.jsonl")
    if not os.path.exists(src):
        return
    rows = []
    with open(src, encoding="utf-8") as f:
        for line in f:
            try:
                r = json.loads(line)
                r["ts"] = to_utc(r["ts"])
            except (ValueError, KeyError, TypeError):
                continue
            if "kind" not in r:
                r["kind"] = "local" if r.get("local") is not False else "skip"
            if r.get("seconds") is not None and r.get("latency_ms") is None:
                r["latency_ms"] = int(float(r["seconds"]) * 1000)
            rows.append(r)
    _insert(conn, rows)
    os.replace(src, src + ".imported")


def _insert(conn, rows):
    with _lock:
        conn.executemany("INSERT INTO usage (%s) VALUES (%s)" % (", ".join(COLUMNS), ", ".join("?" * len(COLUMNS))),
                         [tuple(_value(r, c) for c in COLUMNS) for r in rows])
        conn.commit()


def _value(r, c):
    v = r.get(c)
    if c == "agent" and not v:
        return "unknown"
    if c == "stream":
        return 1 if v else 0
    return v


def record(row, conn=None, state_dir=None):
    """Insert one finished request or skip. Fills ts. Never raises; returns True on success."""
    row = dict(row)
    row.setdefault("ts", utc_now())
    row.setdefault("kind", "local")
    own = conn is None
    try:
        conn = conn or connect(state_dir)
        _insert(conn, [row])
        return True
    except (sqlite3.Error, OSError):
        return False
    finally:
        if own and conn is not None:
            conn.close()


def rows(since=None, conn=None, state_dir=None):
    """All usage rows (dicts) with ts at or after SINCE (datetime or ISO string)."""
    own = conn is None
    conn = conn or connect(state_dir)
    try:
        q, args = "SELECT %s FROM usage" % ", ".join(COLUMNS), ()
        if since is not None:
            q += " WHERE ts >= ?"
            args = (to_utc(since.isoformat() if hasattr(since, "isoformat") else since),)
        with _lock:
            return [dict(zip(COLUMNS, r)) for r in conn.execute(q + " ORDER BY ts", args).fetchall()]
    finally:
        if own:
            conn.close()


def report(since=None, group_by="model", conn=None, state_dir=None):
    """Summary in the GET /admin/usage shape."""
    key = GROUPS.get(group_by, "model")
    own = conn is None
    conn = conn or connect(state_dir)
    try:
        where, args = "", ()
        if since is not None:
            where, args = " AND ts >= ?", (to_utc(since.isoformat() if hasattr(since, "isoformat") else since),)
        _lock.acquire()
        row = conn.execute(
            "SELECT COUNT(*), COALESCE(SUM(prompt_tokens), 0), COALESCE(SUM(completion_tokens), 0), "
            "COALESCE(SUM(latency_ms), 0), SUM(CASE WHEN COALESCE(queue_ms, 0) = 0 THEN 1 ELSE 0 END) "
            "FROM usage WHERE kind = 'local' AND (outcome IS NULL OR outcome = 'ok')" + where,
            args,
        ).fetchone()
        local, prompt_tokens, completion_tokens, total_latency_ms, warm_hits = (
            row[0], row[1] or 0, row[2] or 0, row[3] or 0, row[4] or 0
        )
        skipped = conn.execute("SELECT COUNT(*) FROM usage WHERE kind = 'skip'" + where, args).fetchone()[0]
        groups = [{"key": k, "requests": n, "prompt_tokens": p or 0, "completion_tokens": c or 0,
                   "avg_queue_ms": round(qm or 0), "avg_latency_ms": round(lm or 0)}
                  for k, n, p, c, qm, lm in conn.execute(
                      "SELECT %s, COUNT(*), SUM(prompt_tokens), SUM(completion_tokens), AVG(queue_ms), AVG(latency_ms) "
                      "FROM usage WHERE kind = 'local' AND (outcome IS NULL OR outcome = 'ok')%s GROUP BY 1 ORDER BY 1" % (key, where), args).fetchall()]
        _lock.release()
        total = local + skipped
        avg_tok_s = round((completion_tokens / (total_latency_ms / 1000.0)), 2) if total_latency_ms > 0 else 0.0
        warm_hit_pct = round((100.0 * warm_hits / local), 1) if local > 0 else 0.0
        est_cloud_saved_usd = round((prompt_tokens * 3.0 + completion_tokens * 15.0) / 1_000_000.0, 4)
        return {
            "local_requests": local,
            "skipped": skipped,
            "local_ratio": (local / total) if total else 0.0,
            "local_pct": round(100.0 * local / total, 1) if total else 0.0,
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens,
            "avg_tok_s": avg_tok_s,
            "warm_hit_pct": warm_hit_pct,
            "est_cloud_saved_usd": est_cloud_saved_usd,
            "groups": groups,
        }
    finally:
        if own:
            conn.close()
