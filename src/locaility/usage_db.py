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
import uuid

from . import paths

PRAGMAS = (
    "PRAGMA journal_mode = WAL",
    "PRAGMA synchronous = NORMAL",
    "PRAGMA cache_size = -2000",
    "PRAGMA mmap_size = 0",
    "PRAGMA foreign_keys = ON",
    "PRAGMA busy_timeout = 5000",
)

# Persistent task holds and the FIFO task queue (issue #16), mirroring
# gateway/src/usage.rs TASK_TABLE_DDL exactly: same columns, types, primary
# keys, and the task_holds_last_seen index. CREATE TABLE IF NOT EXISTS runs on
# every open, so existing databases pick the tables up as an additive
# migration with no version bump.
TASK_TABLE_DDL = """
CREATE TABLE IF NOT EXISTS task_holds (
  task_id TEXT NOT NULL,
  slot_name TEXT NOT NULL,
  model TEXT,
  owner_pid INTEGER,
  owner_host TEXT NOT NULL DEFAULT '',
  steps_declared INTEGER,
  steps_done INTEGER NOT NULL DEFAULT 0,
  rounds INTEGER NOT NULL DEFAULT 0,
  created_at REAL NOT NULL,
  last_seen REAL NOT NULL,
  PRIMARY KEY (task_id, slot_name)
);
CREATE INDEX IF NOT EXISTS task_holds_last_seen ON task_holds (last_seen);
CREATE TABLE IF NOT EXISTS task_queue (
  task_id TEXT NOT NULL PRIMARY KEY,
  model TEXT NOT NULL,
  queued_at REAL NOT NULL,
  last_seen REAL NOT NULL
);
"""

SCHEMA = TASK_TABLE_DDL + """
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
  reason TEXT,
  ttft_ms INTEGER, rounds INTEGER, task_id TEXT,
  clean_first_pass INTEGER,
  cached_prompt_tokens INTEGER
);
CREATE INDEX IF NOT EXISTS usage_ts ON usage (ts);
CREATE INDEX IF NOT EXISTS usage_model ON usage (model, ts);
CREATE INDEX IF NOT EXISTS usage_agent ON usage (agent, ts);
"""

# Cloud-side usage per task (issue #18), recorded via llm-ask cloud or
# POST /admin/usage/cloud. Additive: also applied by history.migrate().
CLOUD_USAGE_DDL = """
CREATE TABLE IF NOT EXISTS cloud_usage (
  id INTEGER PRIMARY KEY,
  ts TEXT NOT NULL,
  agent TEXT NOT NULL DEFAULT 'unknown',
  task_id TEXT NOT NULL,
  model TEXT, tag TEXT,
  tokens_in INTEGER NOT NULL DEFAULT 0,
  tokens_out INTEGER NOT NULL DEFAULT 0,
  cached_tokens INTEGER NOT NULL DEFAULT 0,
  reason TEXT
);
CREATE INDEX IF NOT EXISTS cloud_usage_ts ON cloud_usage (ts);
CREATE INDEX IF NOT EXISTS cloud_usage_task ON cloud_usage (task_id);
CREATE INDEX IF NOT EXISTS cloud_usage_agent ON cloud_usage (agent);
"""

SCHEMA = SCHEMA + CLOUD_USAGE_DDL

COLUMNS = ("ts", "kind", "agent", "tag", "model", "slot", "endpoint", "status", "outcome", "prompt_tokens",
           "completion_tokens", "queue_ms", "latency_ms", "stream", "reason",
           "ttft_ms", "rounds", "task_id", "clean_first_pass", "cached_prompt_tokens")
CLOUD_COLUMNS = ("ts", "agent", "task_id", "model", "tag", "tokens_in",
                 "tokens_out", "cached_tokens", "reason")
GROUPS = {"model": "model", "agent": "agent", "tag": "COALESCE(tag, '(none)')", "day": "substr(ts, 1, 10)"}

# Reentrant: record_successful_local holds it across the count/insert/effort
# sequence while the helpers it calls (record, _insert) re-acquire it.
_lock = threading.RLock()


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
    try:
        from . import history
        history.migrate(conn)  # additive: ttft/rounds/task_id columns, effort tables
    except Exception:
        pass  # history is optional; usage rows still record without it
    try:
        from . import monitor
        monitor.migrate(conn)  # additive: monitor_samples/monitor_events tables
    except Exception:
        pass  # the monitor is optional; usage rows still record without it
    try:
        from . import energy
        energy.migrate(conn)  # additive: energy_samples table
    except Exception:
        pass  # energy tracking is optional; usage rows still record without it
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


def record_cloud(row, conn=None, state_dir=None):
    """Insert one cloud-side usage row (issue #18). Mirrors gateway's
    UsageDb::append_cloud: fills ts, defaults agent, clamps cached tokens to
    tokens_in. Never raises; returns True on success."""
    row = dict(row)
    row.setdefault("ts", utc_now())
    row.setdefault("agent", "unknown")
    if not row.get("agent"):
        row["agent"] = "unknown"
    tokens_in = int(row.get("tokens_in") or 0)
    row["tokens_in"] = tokens_in
    row["tokens_out"] = int(row.get("tokens_out") or 0)
    # Cached tokens are a subset of the input tokens; clamp to keep rows honest.
    row["cached_tokens"] = min(int(row.get("cached_tokens") or 0), tokens_in)
    own = conn is None
    try:
        conn = conn or connect(state_dir)
        with _lock:
            conn.execute(
                "INSERT INTO cloud_usage (%s) VALUES (%s)"
                % (", ".join(CLOUD_COLUMNS), ", ".join("?" * len(CLOUD_COLUMNS))),
                tuple(row.get(c) for c in CLOUD_COLUMNS),
            )
            conn.commit()
        return True
    except (sqlite3.Error, OSError):
        return False
    finally:
        if own and conn is not None:
            conn.close()


# A successful local generation row: not a skip, and not a failed outcome.
# The same definition the reports and the rounds counter use.
OK_LOCAL = "kind = 'local' AND (outcome IS NULL OR outcome = 'ok')"


def _count_task_rounds(conn, task_id):
    """The number of earlier successful local rows with the same task_id.
    The caller adds 1 for the row that is about to be inserted."""
    try:
        return conn.execute(
            "SELECT COUNT(*) FROM usage WHERE task_id = ? AND " + OK_LOCAL, (task_id,)
        ).fetchone()[0]
    except sqlite3.Error:
        return 0


def record_successful_local(row, conn):
    """Record a finished successful local generation: fill task_id (a generated
    per-request id when the client sent no X-LOCAILITY-Task), rounds and
    clean_first_pass, insert the usage row, then upsert the task's effort row
    so the dashboard effort graph has real data. Skips, failed outcomes and
    embedding requests take the plain path (no rounds, no effort row).
    Mirrors gateway/src/usage.rs record_successful_local. Never raises;
    returns False only when the insert fails."""
    with _lock:
        row = dict(row)
        row.setdefault("ts", utc_now())
        row.setdefault("kind", "local")
        outcome = row.get("outcome")
        if row["kind"] == "skip" or (outcome is not None and outcome != "ok") \
                or row.get("endpoint") == "/v1/embeddings":
            return record(row, conn=conn)
        if row.get("ttft_ms") is None:
            # Non-stream and streams with no content chunk: ttft is the latency.
            row["ttft_ms"] = row.get("latency_ms")
        if not row.get("task_id"):
            row["task_id"] = "req_" + uuid.uuid4().hex
        task_id = row["task_id"]
        rounds = _count_task_rounds(conn, task_id) + 1
        row["rounds"] = rounds
        row["clean_first_pass"] = 1 if rounds == 1 else 0
        if not record(row, conn=conn):
            return False
        _upsert_effort(conn, task_id, rounds)
        return True


def _upsert_effort(conn, task_id, rounds):
    """Insert or update the effort_events row of a task after one of its rounds
    finished. Rounds is the request count in the task, tokens the task's
    prompt+completion total, wall_ms the single request's latency on the first
    round and first-to-last request time afterwards, agent the task's agent.
    SQL errors are swallowed, like the Rust upsert_effort."""
    try:
        existing = conn.execute(
            "SELECT id FROM effort_events WHERE task_id = ? ORDER BY id LIMIT 1", (task_id,)
        ).fetchone()
        agent = conn.execute(
            "SELECT agent FROM usage WHERE task_id = ? AND " + OK_LOCAL + " ORDER BY id DESC LIMIT 1",
            (task_id,),
        ).fetchone()
        tokens = conn.execute(
            "SELECT COALESCE(SUM(COALESCE(prompt_tokens, 0) + COALESCE(completion_tokens, 0)), 0) "
            "FROM usage WHERE task_id = ? AND " + OK_LOCAL, (task_id,),
        ).fetchone()[0]
        if rounds <= 1:
            wall_ms = conn.execute(
                "SELECT COALESCE(latency_ms, 0) FROM usage WHERE task_id = ? AND " + OK_LOCAL
                + " ORDER BY id DESC LIMIT 1", (task_id,),
            ).fetchone()[0]
        else:
            # First round's start to now, in milliseconds.
            wall_ms = conn.execute(
                "SELECT COALESCE((strftime('%s', 'now') - strftime('%s', MIN(ts))) * 1000, 0) "
                "FROM usage WHERE task_id = ? AND " + OK_LOCAL, (task_id,),
            ).fetchone()[0]
        clean = 1 if rounds == 1 else 0
        ts = utc_now()
        if existing:
            conn.execute(
                "UPDATE effort_events SET ts = ?, agent = ?, rounds = ?, clean_first_pass = ?, "
                "tokens = ?, wall_ms = ? WHERE id = ?",
                (ts, agent[0] if agent else None, rounds, clean, tokens, wall_ms, existing[0]),
            )
        else:
            conn.execute(
                "INSERT INTO effort_events (ts, task_id, agent, rounds, clean_first_pass, tokens, wall_ms) "
                "VALUES (?, ?, ?, ?, ?, ?, ?)",
                (ts, task_id, agent[0] if agent else None, rounds, clean, tokens, wall_ms),
            )
        conn.commit()
    except sqlite3.Error:
        pass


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
            "COALESCE(SUM(latency_ms), 0), SUM(CASE WHEN COALESCE(queue_ms, 0) = 0 THEN 1 ELSE 0 END), "
            "COALESCE(SUM(cached_prompt_tokens), 0) "
            "FROM usage WHERE kind = 'local' AND (outcome IS NULL OR outcome = 'ok')" + where,
            args,
        ).fetchone()
        local, prompt_tokens, completion_tokens, total_latency_ms, warm_hits, cached_total = (
            row[0], row[1] or 0, row[2] or 0, row[3] or 0, row[4] or 0, row[5] or 0
        )
        skipped = conn.execute("SELECT COUNT(*) FROM usage WHERE kind = 'skip'" + where, args).fetchone()[0]
        groups = [{"key": k, "requests": n, "prompt_tokens": p or 0, "completion_tokens": c or 0,
                   "avg_queue_ms": round(qm or 0), "avg_latency_ms": round(lm or 0)}
                  for k, n, p, c, qm, lm in conn.execute(
                      "SELECT %s, COUNT(*), SUM(prompt_tokens), SUM(completion_tokens), AVG(queue_ms), AVG(latency_ms) "
                      "FROM usage WHERE kind = 'local' AND (outcome IS NULL OR outcome = 'ok')%s GROUP BY 1 ORDER BY 1" % (key, where), args).fetchall()]
        # Recorded cloud-side usage in the same range (issue #18).
        try:
            crow = conn.execute(
                "SELECT COUNT(*), COALESCE(SUM(tokens_in), 0), COALESCE(SUM(tokens_out), 0), "
                "COALESCE(SUM(cached_tokens), 0) FROM cloud_usage WHERE 1=1" + where,
                args,
            ).fetchone()
            cloud_requests, cloud_tokens_in, cloud_tokens_out, cloud_cached = (
                crow[0], crow[1] or 0, crow[2] or 0, crow[3] or 0
            )
        except sqlite3.Error:
            cloud_requests = cloud_tokens_in = cloud_tokens_out = cloud_cached = 0
        _lock.release()
        total = local + skipped
        avg_tok_s = round((completion_tokens / (total_latency_ms / 1000.0)), 2) if total_latency_ms > 0 else 0.0
        warm_hit_pct = round((100.0 * warm_hits / local), 1) if local > 0 else 0.0
        # One shared savings calc (issue #18): cached prompt tokens priced at
        # 10% of the input rate, everything else at the full rates.
        cached = min(cached_total, max(prompt_tokens, 0))
        new_prompt = max(prompt_tokens - cached, 0)
        est_cloud_saved_usd = round(
            (new_prompt * 3.0 + cached * 3.0 * 0.1 + completion_tokens * 15.0) / 1_000_000.0, 4
        )
        return {
            "local_requests": local,
            "skipped": skipped,
            "local_ratio": (local / total) if total else 0.0,
            "local_pct": round(100.0 * local / total, 1) if total else 0.0,
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens,
            "new_prompt_tokens": new_prompt,
            "cached_prompt_tokens": cached,
            "avg_tok_s": avg_tok_s,
            "warm_hit_pct": warm_hit_pct,
            "est_cloud_saved_usd": est_cloud_saved_usd,
            "is_estimate": True,
            "cloud_requests": cloud_requests,
            "cloud_tokens_in": cloud_tokens_in,
            "cloud_tokens_out": cloud_tokens_out,
            "cloud_cached_tokens": cloud_cached,
            "groups": groups,
        }
    finally:
        if own:
            conn.close()
