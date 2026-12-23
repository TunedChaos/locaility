# src/locaility/node_health.py
"""Per-node health monitoring and mid-request failover (issue #2).

Python reference mirror of gateway/src/node_health.rs and
gateway/src/node_failover.rs. Standard library only, Python 3.9 compatible.

A background loop probes each configured remote node's /health endpoint
every gateway.node_health_interval_s seconds (0 or less disables polling).
A node that fails gateway.node_failure_threshold probes in a row is marked
down: the scheduler stops placing new work on its slots, and requests that
only fit there fail immediately with 503 node_unavailable instead of
queueing behind dead nodes. A mid-request transport failure marks the node
down immediately too, and the request is retried exactly once on a healthy
sibling. The implicit "local" node never fails over, so single-machine
setups are unchanged.
"""

import collections
import datetime
import http.client
import json
import sys
import threading
import time
import urllib.parse
from typing import Any, Dict, List, Optional, Tuple

from . import events as events_mod, nodes

FORWARD_TIMEOUT_S = 3600.0
PROBE_SLEEP_MIN_S = 0.25


def emit_node_event(events, event_type, node, detail=None):
    """Announce one node lifecycle event on the bus (issue #34). Shared by the
    health loop and node discovery; best effort, event delivery must never
    break probing or scheduling, so a missing bus or a bus error is silent."""
    if events is None:
        return
    try:
        events.emit(event_type, node=node, detail=detail)
    except Exception:
        pass


def now_iso() -> str:
    """Current time as a UTC ISO 8601 string (second precision), the shape
    the dashboard and /admin/nodes show. Same format as gateway.utc_now_iso
    and the Rust gateway's clock::epoch_to_utc_iso (+00:00 suffix)."""
    return datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds")


class NodeHealth:
    """One monitored node's health state, thread-safe over a small dict.

    A node only goes down after enough consecutive probe failures or a
    mid-request transport failure; it starts healthy.
    """

    def __init__(self):
        self._lock = threading.Lock()
        self._nodes: Dict[str, Dict[str, Any]] = {}

    def _entry(self, name: str, url: str = "") -> Dict[str, Any]:
        entry = self._nodes.get(name)
        if entry is None:
            entry = {
                "name": name,
                "url": url,
                "down": False,
                "consecutive_failures": 0,
                "last_ok_at": None,
                "last_error": None,
                "last_checked_at": None,
                "down_since": None,
            }
            self._nodes[name] = entry
        return entry

    def ensure_node(self, name: str, url: str) -> None:
        """Register a configured node so it shows up in snapshots before its
        first probe completes. Existing entries keep their history."""
        with self._lock:
            if name not in self._nodes:
                self._entry(name, url)

    def prune(self, keep: List[str]) -> None:
        """Drop entries for nodes that are no longer configured, so the
        dashboard stays clean after a node is removed."""
        with self._lock:
            for name in list(self._nodes):
                if name not in keep:
                    del self._nodes[name]

    def sync_config(self, cfg: Dict[str, Any]) -> None:
        """Sync the monitor with the current config (issue #2): register
        every configured remote node so it shows up right away, and drop
        entries for nodes that are no longer configured. Called after
        /admin/reload so /admin/nodes stays accurate even while polling is
        disabled. The implicit "local" node is never registered."""
        keep: List[str] = []
        for name, node in nodes.normalize_nodes(cfg).items():
            if name == "local":
                continue
            self.ensure_node(name, node["url"])
            keep.append(name)
        self.prune(keep)

    def is_node_down(self, name: str) -> bool:
        """True when the node is currently marked down (issue #2)."""
        with self._lock:
            entry = self._nodes.get(name)
            return bool(entry and entry["down"])

    def record_probe_ok(self, name: str) -> bool:
        """Record a successful probe. Returns True on the down -> healthy
        transition so the caller can re-enable the node's slots."""
        with self._lock:
            entry = self._entry(name)
            was_down = entry["down"]
            now = now_iso()
            entry["down"] = False
            entry["consecutive_failures"] = 0
            entry["last_ok_at"] = now
            entry["last_error"] = None
            entry["last_checked_at"] = now
            entry["down_since"] = None
            return was_down

    def record_probe_failure(self, name: str, reason: str, threshold: int) -> bool:
        """Record a failed probe. The node goes down once it has failed at
        least `threshold` probes in a row (threshold <= 0 means immediate).
        Returns True on the healthy -> down transition."""
        with self._lock:
            entry = self._entry(name)
            entry["consecutive_failures"] += 1
            entry["last_error"] = reason
            now = now_iso()
            entry["last_checked_at"] = now
            threshold_reached = entry["consecutive_failures"] >= max(1, int(threshold))
            just_down = threshold_reached and not entry["down"]
            if just_down:
                entry["down"] = True
                entry["down_since"] = now
            return just_down

    def mark_node_down_now(self, name: str, reason: str) -> bool:
        """Mark a node down immediately, ignoring the probe threshold. Used
        by the proxy when a request's transport fails mid-flight (issue #2):
        the node just proved unreachable, so waiting for probes is
        pointless. Returns True when the node was healthy before this call."""
        with self._lock:
            entry = self._entry(name)
            entry["consecutive_failures"] += 1
            entry["last_error"] = reason
            now = now_iso()
            entry["last_checked_at"] = now
            just_down = not entry["down"]
            if just_down:
                entry["down"] = True
                entry["down_since"] = now
            return just_down

    def snapshot(self, slot_pairs: List[Tuple[str, str]]) -> List[Dict[str, Any]]:
        """The entries for GET /admin/nodes and the dashboard snapshot.
        `slot_pairs` is the (slot name, node name) list from the scheduler;
        each node entry carries the slots that live on it."""
        with self._lock:
            out: List[Dict[str, Any]] = []
            for name in sorted(self._nodes):
                entry = self._nodes[name]
                node_slots = sorted(
                    slot for slot, node in slot_pairs if node == name
                )
                out.append(
                    {
                        "name": entry["name"],
                        "url": entry["url"],
                        "state": "down" if entry["down"] else "healthy",
                        "consecutive_failures": entry["consecutive_failures"],
                        "last_ok_at": entry["last_ok_at"],
                        "last_error": entry["last_error"],
                        "last_checked_at": entry["last_checked_at"],
                        "down_since": entry["down_since"],
                        "slots": node_slots,
                    }
                )
            return out


def probe_node(name: str, node: Dict[str, Any], timeout_s: float) -> None:
    """One health probe (issue #2): GET `<node url>/health` with the same
    transport rules as every other coordinator request (URL validation,
    bearer + HMAC signing, private-CA bundle, and the worker identity echo)
    via nodes.NodeClient. Raises RuntimeError with the reason when the node
    did not answer 200 with a matching identity."""
    client = nodes.NodeClient(node)
    client.request("/health", timeout=timeout_s)


class NodeHealthLoop(threading.Thread):
    """Background health loop, mirroring node_health::spawn in the Rust
    gateway. Probes every configured remote node, drives the scheduler's
    down-node failover, and keeps the NodeHealth snapshots in sync. The
    config is re-read every cycle, so /admin/reload changes (interval,
    threshold, node list) take effect without a restart. Remote nodes only:
    the implicit "local" node is never probed."""

    def __init__(self, config_path: Optional[str], cfg_getter, scheduler, health,
                 events=None):
        super().__init__(daemon=True, name="locaility-node-health")
        self.config_path = config_path
        self.cfg_getter = cfg_getter
        self.scheduler = scheduler
        self.health = health
        self.events = events  # optional EventBus; announces node.down/up (issue #34)
        self.stop_event = threading.Event()

    def stop(self):
        self.stop_event.set()

    def _read_cfg(self) -> Optional[Dict[str, Any]]:
        """Fresh config from disk when a path is known, else the live cfg.
        Falls back to the live cfg on any read error."""
        if self.config_path:
            try:
                from .gateway import load_gateway_config

                return load_gateway_config(self.config_path)
            except Exception:
                pass
        try:
            return self.cfg_getter()
        except Exception:
            return None

    def run(self):
        while not self.stop_event.is_set():
            cfg = self._read_cfg()
            interval_s = 0.0
            timeout_s = 3.0
            threshold = 2
            if cfg is not None:
                gw = cfg.get("gateway") or {}
                interval_s = float(gw.get("node_health_interval_s", 0) or 0)
                timeout_s = float(gw.get("node_health_timeout_s", 3) or 3)
                threshold = int(gw.get("node_failure_threshold", 2) or 0)
            if interval_s > 0 and cfg is not None:
                self._probe_cycle(cfg, timeout_s, threshold)
            # Polling disabled (interval <= 0): idle instead of busy-spinning;
            # /admin/reload can turn polling back on.
            sleep_s = interval_s if interval_s > 0 else 30.0
            self.stop_event.wait(max(PROBE_SLEEP_MIN_S, sleep_s))

    def _probe_cycle(self, cfg: Dict[str, Any], timeout_s: float, threshold: int):
        node_map = nodes.normalize_nodes(cfg)
        remote = [(name, node) for name, node in node_map.items() if name != "local"]
        for name, node in remote:
            self.health.ensure_node(name, node["url"])
        for name, node in remote:
            if self.stop_event.is_set():
                return
            try:
                probe_node(name, node, timeout_s)
            except Exception as exc:
                if self.health.record_probe_failure(name, str(exc), threshold):
                    self.scheduler.mark_node_down(name)
                    emit_node_event(self.events, events_mod.NODE_DOWN, name,
                                    {"reason": str(exc)})  # issue #34
                    print(
                        "locaility-gateway: node '%s' marked down (%s)" % (name, exc),
                        file=sys.stderr,
                        flush=True,
                    )
            else:
                if self.health.record_probe_ok(name):
                    self.scheduler.mark_node_up(name)
                    emit_node_event(self.events, events_mod.NODE_UP, name)  # issue #34
                    print(
                        "locaility-gateway: node '%s' recovered (healthy)" % name,
                        file=sys.stderr,
                        flush=True,
                    )
        self.health.prune([name for name, _ in remote])


class SchedulerFailover:
    """Mixin adding the issue #2 scheduler methods to gateway.Scheduler:
    down-node tracking, slot invalidation, and exclude-aware placement.
    Lives here so gateway.py (already over the line cap) stays focused;
    the methods follow the same rules as the Scheduler impl block in
    gateway/src/node_health.rs."""

    #: Nodes disabled in config ("enabled": false, issue #1): like down
    #: nodes, their slots never receive new work. Class default so the mixin
    #: works even when the owner has not initialized it; gateway.Scheduler
    #: replaces it with a per-instance set via sync_node_meta().
    disabled_nodes = frozenset()

    # -- health-driven state (issue #2) -------------------------------------

    def slot_node(self, slot_name: str) -> str:
        """The node a slot belongs to; "local" when the slot has no node or is
        unknown to the scheduler (issue #51: also used for task-hold
        attribution in GET /admin/queue and the dashboard snapshot)."""
        with self.cond:
            slot = self.slots.get(slot_name)
            return str(slot["node"] or "local") if slot else "local"

    def mark_node_down(self, node: str) -> None:
        """Mark a node down: no slot on it receives new work, and every idle
        slot on it is emptied so a recovered node reloads clean and a
        healthy sibling can take over. Slots with in-flight requests keep
        serving until those requests finish; release() empties them then.
        Task holds (held_by_task) survive: the claim outlives the node."""
        with self.cond:
            self.down_nodes.add(node)
            for slot in self.slots.values():
                if slot["node"] != node or slot["in_flight"] > 0:
                    continue
                if slot["state"] == "empty":
                    continue
                slot["state"] = "empty"
                slot["model"] = None
                slot["base_url"] = None
            self.cond.notify_all()

    def mark_node_up(self, node: str) -> None:
        """Mark a node healthy again after probes succeed: its slots become
        placeable once more (they are empty, so they reload on demand)."""
        with self.cond:
            changed = node in self.down_nodes
            self.down_nodes.discard(node)
            if changed:
                self.cond.notify_all()

    def invalidate_slot(self, slot_name: str) -> None:
        """Invalidate one slot after a transport failure (issue #2). With no
        in-flight work the slot goes empty immediately; with in-flight work
        it waits in error until the last request releases, then release()
        empties it. The model is cleared either way so a healthy sibling can
        reload it. The task hold (held_by_task) is kept: invalidating a slot
        never releases its claim."""
        with self.cond:
            slot = self.slots.get(slot_name)
            if slot is None:
                return
            if slot["in_flight"] == 0:
                slot["state"] = "empty"
                slot["model"] = None
                slot["base_url"] = None
            else:
                slot["state"] = "error"
            self.cond.notify_all()

    def health_slot_pairs(self) -> List[Tuple[str, str]]:
        """(slot name, node name) pairs for the health snapshot."""
        with self.cond:
            return [(slot["name"], str(slot["node"])) for slot in self.slots.values()]

    # -- placement helpers (issue #2) ----------------------------------------

    def _placeable(self, slot: Dict[str, Any], exclude) -> bool:
        """True when a slot may receive new work (issues #1 and #2): it is
        not on a down node, not on a disabled node ("enabled": false), and
        not explicitly excluded. Failover retries exclude the slot that just
        failed on top of its node being marked down."""
        return (
            slot["node"] not in self.down_nodes
            and slot["node"] not in self.disabled_nodes
            and slot["name"] not in set(exclude or ())
        )

    def _fits_anywhere(self, model: str, exclude=()) -> Tuple[bool, List[str]]:
        """(any_fit, unavailable_fit_nodes) for the fit pre-check in
        acquire(): a model that fits only on down or disabled nodes (or only
        on excluded slots that sit on such nodes) fails fast with
        node_unavailable instead of queueing behind dead nodes until the
        timeout (issues #1 and #2)."""
        any_fit = False
        fits_elsewhere = False
        down_fit_nodes: List[str] = []
        for slot in self.slots.values():
            if not self._fits(slot, model):
                continue
            any_fit = True
            if self._placeable(slot, exclude):
                fits_elsewhere = True
            elif (
                (slot["node"] in self.down_nodes or slot["node"] in self.disabled_nodes)
                and slot["node"] not in down_fit_nodes
            ):
                down_fit_nodes.append(slot["node"])
        return (any_fit, down_fit_nodes if not fits_elsewhere else [])


# -- proxy failover helpers (issue #2) ---------------------------------------
# These mirror node_failover.rs; the proxy (_forward, _proxy_protocol) and
# the stream relays route their backend sends through them so the behavior
# is not duplicated.


def failover_applies(server, slot_name: str) -> bool:
    """True when the slot's node is a configured remote node (issue #2):
    only those fail over. The implicit "local" node keeps single-machine
    behavior, and a slot whose node vanished from the config does not fail
    over either."""
    node = server.scheduler.slot_node(slot_name)
    if node == "local":
        return False
    return node in nodes.normalize_nodes(server.cfg)


def mark_failed_slot(server, slot_name: str, reason: str) -> None:
    """Mark a failed slot's node down and invalidate the slot (issue #2). A
    mid-request transport failure proves the node unreachable, so the probe
    threshold would only delay what already happened. Best-effort: the node
    may already be marked down by the health monitor."""
    node = server.scheduler.slot_node(slot_name)
    if node == "local":
        return
    health = getattr(server, "node_health", None)
    if health is not None and health.mark_node_down_now(node, reason):
        print(
            "locaility-gateway: node '%s' marked down (%s)" % (node, reason),
            file=sys.stderr,
            flush=True,
        )
    server.scheduler.mark_node_down(node)
    server.scheduler.invalidate_slot(slot_name)


def stream_error_event(message: str) -> str:
    """The SSE error event for a mid-stream backend failure (issue #2): the
    client already holds the 200 header, so the failure can only be reported
    on the stream itself. Shaped like an OpenAI error chunk."""
    payload = {
        "error": {
            "message": message,
            "type": "server_error",
            "code": "node_unavailable",
        }
    }
    return "data: %s\n\n" % json.dumps(payload)


def attempt_backend(base_url: str, path: str, raw: bytes, headers: Dict[str, str],
                    stream: bool) -> Tuple[http.client.HTTPConnection, Any]:
    """The pure send step (issue #2 failover): open the connection and send
    the backend POST, with no record or slot side effects, so a caller can
    retry on another slot before any bookkeeping happens. Raises OSError on
    a transport failure."""
    parsed = urllib.parse.urlsplit(base_url)
    conn_cls = (
        http.client.HTTPSConnection if parsed.scheme == "https"
        else http.client.HTTPConnection
    )
    conn = conn_cls(parsed.hostname, parsed.port, timeout=FORWARD_TIMEOUT_S)
    conn.request("POST", path, body=raw, headers=headers)
    resp = conn.getresponse()
    return conn, resp


def record_failed_attempt(server, record: Dict[str, Any], started: float) -> None:
    """Record the failed attempt as its own 502 backend_error usage row
    (issue #2), mirroring retry_on_sibling in node_failover.rs."""
    record["status"] = 502
    record["outcome"] = "backend_error"
    record["latency_ms"] = int((time.monotonic() - started) * 1000)
    server.usage.append_record(record)


def reset_record(record: Dict[str, Any]) -> None:
    """Reset the record for a failover retry: the failed attempt has its own
    row, so the retry starts from a clean slate."""
    record["status"] = None
    record["outcome"] = None
    record["latency_ms"] = None
    record["slot"] = None
    record["queue_ms"] = None


def fail_send(server, record: Dict[str, Any], started: float,
              failed_slot: str) -> None:
    """One failed send (issue #2): record the failed attempt, release its
    slot, drop its live entry, and mark the node down plus invalidate the
    slot. The record is reset for the retry, which the caller performs.
    The release carries no task (mirroring node_failover.rs's
    retry_on_sibling): a failed attempt does not count a round on the
    failed slot's task hold; the slot that serves the retry does."""
    record_failed_attempt(server, record, started)
    server.scheduler.release(failed_slot)
    server.live.remove_slot(failed_slot)
    mark_failed_slot(server, failed_slot, "transport failure")
    reset_record(record)


def failover_retry(server, record: Dict[str, Any], task_req, model: str,
                   body: Dict[str, Any], raw: bytes,
                   exclude: List[str]) -> Tuple[str, str, bytes]:
    """Re-acquire a healthy sibling after a failed send (issue #2): the
    failed slot is excluded on top of its node being marked down. Rewrites
    the record's slot/queue_ms, and the body's model field when the retry
    slot serves the model under a different name (hook runtimes), exactly
    like the first attempt. Returns (new_slot_name, new_base_url, raw).
    When no sibling can take the model, the acquire error is recorded like
    the first attempt's is and re-raised for the caller's error handler."""
    timeout = float(server.cfg["gateway"]["queue_timeout_s"])
    # Lazy import: gateway.py imports this module at load time, so a top-level
    # import here would be circular.
    from .gateway import GatewayError

    acquire_started = time.monotonic()
    try:
        slot_name, base_url, queue_ms = server.scheduler.acquire(
            model, timeout, task=task_req, exclude=exclude
        )
    except GatewayError as exc:
        record["status"] = exc.status
        record["outcome"] = exc.code
        record["latency_ms"] = int((time.monotonic() - acquire_started) * 1000)
        server.usage.append(record)
        raise
    record["slot"] = slot_name
    record["queue_ms"] = queue_ms
    api_model = server.scheduler.controller.api_model(model)
    raw = rewrite_body_model(raw, body, api_model, model)
    return slot_name, base_url, raw


def rewrite_body_model(raw: bytes, body: Dict[str, Any], api_model: Optional[str],
                       model: str) -> bytes:
    """Rewrite the body's "model" field to the name the backend knows
    (spec 3.1): a hook runtime may serve the model under a different name.
    Returns the re-serialized bytes when a rewrite happened, else the
    original raw."""
    if not api_model or api_model == model:
        return raw
    return json.dumps(dict(body, model=api_model)).encode("utf-8")


def mid_stream_failure(server, record: Dict[str, Any], started: float,
                       slot_name: str) -> bool:
    """A mid-stream transport failure (issue #2): finalize the usage record
    with the status stamped when the backend headers arrived (the client
    already holds that status, so it stays), mark the node down, and
    invalidate the slot. The slot release and task-hold finalize belong to
    the caller's finally, which releases the record's slot exactly once.
    Returns True when the failure was reported on the stream (remote node);
    False when it is a local failure that keeps the reference's raw error
    passthrough."""
    if not failover_applies(server, slot_name):
        return False
    record["latency_ms"] = int((time.monotonic() - started) * 1000)
    server.usage.append_record(record)
    mark_failed_slot(server, slot_name, "mid-stream failure")
    return True


def failover_headers(failed_slot: str, new_slot: str) -> Dict[str, str]:
    """The X-LOCAILITY-Failover header set for a request that failed over
    (issue #2): "<old>-><new>" so the client can see which slot served it
    after the first node died."""
    return {"X-LOCAILITY-Failover": "%s->%s" % (failed_slot, new_slot)}


def failover_resend(server, record: Dict[str, Any], task_req, model: str,
                    body: Dict[str, Any], raw: bytes, headers: Dict[str, str],
                    base_url: str, path: str, stream: bool,
                    failed_slot: str, started: float
                    ) -> Tuple[http.client.HTTPConnection, Any, str, bytes]:
    """One failover retry (issue #2), shared by the OpenAI proxy and the
    native-protocol adapter: record the failed attempt and clean its slot
    up, re-acquire a healthy sibling (the failed slot excluded on top of its
    node being marked down), rewrite the body's model field when the retry
    slot serves the model under a different name, and resend the backend
    POST. Returns (conn, resp, new_base_url, new_raw). When the retry
    cannot be dispatched, the acquire error (recorded like the first
    attempt's is) is re-raised. When its send fails, the plain 502 path
    runs and LoadFailed is raised: the retry slot is released without a
    task-hold finalize (a failed attempt counts no round), the record's
    slot is cleared, and the retry's node is not marked down (no
    cascade)."""
    fail_send(server, record, started, failed_slot)
    retry_slot, base_url, raw = failover_retry(
        server, record, task_req, model, body, raw, exclude=[failed_slot])
    # A rewritten body may differ in length and http.client trusts an
    # explicit Content-Length header, so refresh it to match.
    headers["Content-Length"] = str(len(raw))
    retry_started = time.monotonic()
    try:
        conn, resp = attempt_backend(base_url, path, raw, headers, stream)
    except OSError:
        from .gateway import LoadFailed

        server.live.remove_slot(record["slot"])
        record_failed_attempt(server, record, retry_started)
        server.scheduler.release(record["slot"])
        record["slot"] = None
        raise LoadFailed(
            "backend at %s could not be reached" % base_url) from None
    # Stamp the record from the retry's response, mirroring
    # retry_on_sibling's stamp_record in node_failover.rs: the failed
    # attempt has its own 502 row, so this row follows the retry's
    # outcome. The collect path relies on this stamp; the send-failover
    # callers stamp the same fields again, which is harmless.
    record["status"] = resp.status
    record["outcome"] = "ok" if resp.status < 400 else "backend_error"
    return conn, resp, base_url, raw


def collect_or_failover(server, resp, record, task_req, model, body, raw,
                        headers, base_url, path, started, allow_failover):
    """Collect a non-stream backend body, retrying once on a healthy sibling
    when the connection dies mid-response (issue #2). The client holds no
    bytes of the failed body yet, so a resend is safe. Returns
    (payload, failed_slot_or_None): on a failover the record's slot and
    queue_ms point at the retry, so the caller refreshes its serving-slot
    headers and stamps X-LOCAILITY-Failover. `allow_failover` is false when
    the send already failed over, so the retry never cascades. When no
    failover applies (the local node, an unconfigured slot, or a send that
    already failed over) the OSError is re-raised for the caller's plain 502
    path; when the retry's body also dies the plain 502 runs here (the
    retry's failed attempt is recorded and its slot released without a
    task-hold finalize, no cascade) and LoadFailed is raised."""
    try:
        return resp.read(), None
    except OSError:
        failed_slot = record["slot"]
        if not allow_failover or not failover_applies(server, failed_slot):
            raise
    conn, resp, base_url, raw = failover_resend(
        server, record, task_req, model, body, raw, headers,
        base_url, path, False, failed_slot, started)
    retry_started = time.monotonic()
    try:
        return resp.read(), failed_slot
    except OSError:
        # The retry's body died mid-transfer too: no further failover,
        # plain 502 (mirrors collect_or_failover in node_failover.rs).
        from .gateway import LoadFailed

        server.live.remove_slot(record["slot"])
        record_failed_attempt(server, record, retry_started)
        server.scheduler.release(record["slot"])
        record["slot"] = None
        raise LoadFailed(
            "backend at %s could not be reached" % base_url) from None
    finally:
        conn.close()