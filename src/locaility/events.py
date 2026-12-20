# src/locaility/events.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Gateway event bus (issue #34): fan-out, replay, webhooks, one-shot
callbacks, worker push, unix socket NDJSON stream. Python 3.9 stdlib only."""

import collections
import contextlib
import json
import os
import queue
import socket
import ssl
import stat
import threading
import time
import urllib.error
import urllib.request
from typing import Any, Dict, List, Optional, Tuple

from . import node_transport

# --- event type constants -------------------------------------------------
SLOT_OPEN, SLOT_IDLE, SLOT_READY = "slot.open", "slot.idle", "slot.ready"
SLOT_LOADING, SLOT_ERROR = "slot.loading", "slot.error"
QUEUE_ENQUEUED, QUEUE_DRAINED = "queue.enqueued", "queue.drained"
TASK_STARTED, TASK_COMPLETED, TASK_FAILED = (
    "task.started", "task.completed", "task.failed")
TASK_HOLD_RELEASED = "task.hold.released"
NODE_READY, NODE_UP, NODE_DOWN = "node.ready", "node.up", "node.down"
NODE_DRAINING, NODE_DISCOVERED = "node.draining", "node.discovered"
GATEWAY_READY, GATEWAY_RELOADED, GATEWAY_STOPPING = (
    "gateway.ready", "gateway.reloaded", "gateway.stopping")

EVENT_CAP = 256  # ring buffer capacity for replay
WORKER_FORWARD_PREFIXES = ("slot.", "task.")  # forwarded to coordinator
WORKER_FORWARD_EXACT = (NODE_READY, NODE_DRAINING)

_SUB_QUEUE_MAX = 256  # subscriber bound; slow consumers drop, never block
_ACCEPT_POLL_S = 0.2  # poll interval for queues, accepts, and stream ticks
_FILTER_READ_S = 0.2  # client filter read window on the unix socket
_WORKER_JOIN_S = 5.0  # grace for background threads to finish on stop()

_TYPE_ALIASES: Dict[str, List[str]] = {
    "open": [SLOT_OPEN], "idle": [SLOT_IDLE], "ready": [SLOT_READY],
    "loading": [SLOT_LOADING], "error": [SLOT_ERROR],
    "drained": [QUEUE_DRAINED], "completed": [TASK_COMPLETED],
    "failed": [TASK_FAILED], "done": [TASK_COMPLETED, TASK_FAILED],
    "draining": [NODE_DRAINING],
}


def expand_type(raw: str) -> List[str]:
    """Expand a short alias into concrete event type(s)."""
    return list(_TYPE_ALIASES.get(raw.strip(), [raw.strip()]))


def type_matches(pattern: str, event_type: str) -> bool:
    """Exact match, or a trailing `*` prefix wildcard (a bare `*` matches all)."""
    if pattern == event_type:
        return True
    return pattern.endswith("*") and event_type.startswith(pattern[:-1])


def types_match(patterns: List[str], event_type: str) -> bool:
    """True when any pattern matches the event type."""
    return any(type_matches(p, event_type) for p in patterns)


def _event_stream(bus: "EventBus", stop_event: threading.Event):
    """Yield bus events until stop_event is set, then unsubscribe the queue."""
    sub: queue.Queue = bus.subscribe()
    try:
        while not stop_event.is_set():
            try:
                yield sub.get(timeout=_ACCEPT_POLL_S)
            except queue.Empty:
                continue
            if stop_event.is_set():
                return
    finally:
        bus.unsubscribe(sub)


class EventFilter:
    """Filter over emitted event dicts. Empty `types` matches all events."""

    def __init__(self, types: Optional[List[str]] = None, model: Optional[str] = None,
                 slot: Optional[str] = None, node: Optional[str] = None,
                 task_id: Optional[str] = None) -> None:
        self.types: List[str] = list(types) if types else []
        self.model, self.slot = model, slot
        self.node, self.task_id = node, task_id

    @classmethod
    def from_query(cls, types_str: Optional[str] = None, model: Optional[str] = None,
                   slot: Optional[str] = None, node: Optional[str] = None,
                   task_id: Optional[str] = None) -> "EventFilter":
        """Build from a query string: comma-separated type aliases/patterns."""
        types: List[str] = []
        for part in (types_str or "").split(","):
            for token in part.split():
                types.extend(expand_type(token))
        return cls(types=types, model=model, slot=slot, node=node, task_id=task_id)

    def matches(self, event: Dict[str, Any]) -> bool:
        """True when the event passes every set dimension."""
        if self.types and not types_match(self.types, str(event.get("type", ""))):
            return False
        for want, key in (
            (self.model, "model"), (self.slot, "slot"),
            (self.node, "node"), (self.task_id, "task_id"),
        ):
            if want is not None and event.get(key) != want:
                return False
        return True


class EventBus:
    """Thread-safe event ring, subscriber fan-out, replay, and reactive wait."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._cond = threading.Condition(self._lock)
        self._ring: collections.deque = collections.deque(maxlen=EVENT_CAP)
        self._seq = 0
        self._subs: List[queue.Queue] = []

    def emit(self, event_type: str, slot: Optional[str] = None, node: Optional[str] = None,
             model: Optional[str] = None, task_id: Optional[str] = None,
             request_id: Optional[str] = None, free_slots: int = 0, queued: int = 0,
             detail: Optional[Dict[str, Any]] = None) -> Dict[str, Any]:
        """Assign a monotonic seq, record in the ring, fan out to subscribers,
        and notify waiters. Returns the event dict."""
        event: Dict[str, Any] = {
            "seq": 0, "type": event_type,
            "ts": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "slot": slot, "node": node, "model": model,
            "free_slots": int(free_slots), "queued": int(queued),
            "detail": dict(detail) if detail else {},
        }
        if task_id:
            event["task_id"] = task_id
        if request_id:
            event["request_id"] = request_id
        with self._cond:
            self._seq += 1
            event["seq"] = self._seq
            self._ring.append(event)
            for sub in list(self._subs):
                try:
                    sub.put_nowait(dict(event))
                except queue.Full:
                    pass  # slow subscriber: drop rather than block the emitter
            self._cond.notify_all()
        return event

    def latest_seq(self) -> int:
        """Highest seq emitted so far."""
        with self._lock:
            return self._seq

    def replay_since(self, since_seq: int, flt: EventFilter) -> List[Dict[str, Any]]:
        """Ring events with seq > since_seq that pass the filter, oldest first."""
        with self._lock:
            return [
                dict(ev) for ev in self._ring
                if ev["seq"] > since_seq and flt.matches(ev)
            ]

    def subscribe(self) -> queue.Queue:
        """Register a bounded subscriber queue; caller must unsubscribe."""
        sub: queue.Queue = queue.Queue(maxsize=_SUB_QUEUE_MAX)
        with self._lock:
            self._subs.append(sub)
        return sub

    def unsubscribe(self, q: queue.Queue) -> None:
        """Remove a subscriber queue (no-op when already gone)."""
        with self._lock:
            try:
                self._subs.remove(q)
            except ValueError:
                pass

    def wait_for(self, flt: EventFilter, since_seq: Optional[int] = None,
                 timeout_s: float = 0.0) -> Optional[Dict[str, Any]]:
        """Replay matches for since_seq when given, else await new matches;
        first match wins, None on timeout."""
        deadline = time.monotonic() + max(0.0, timeout_s)
        with self._cond:
            if since_seq is not None:
                for ev in self._ring:
                    if ev["seq"] > since_seq and flt.matches(ev):
                        return dict(ev)
            checked = self._seq
            while True:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    return None
                self._cond.wait(remaining)
                for ev in self._ring:
                    if ev["seq"] > checked and flt.matches(ev):
                        return dict(ev)
                checked = self._seq


class WebhookRegistry:
    """Static and runtime hooks with cooldown coalescing; secrets referenced
    by env var name only, never stored, listed, or logged."""

    def __init__(self, static_hooks: Optional[List[Dict[str, Any]]] = None) -> None:
        self._lock = threading.Lock()
        self._static: Dict[str, Dict[str, Any]] = {}
        self._runtime: Dict[str, Dict[str, Any]] = {}
        self._disabled_static: set = set()
        self._last_sent: Dict[str, float] = {}
        for cfg in static_hooks or []:
            normalized = self._normalize(cfg, source="static")
            if normalized["id"]:
                self._static[normalized["id"]] = normalized

    @staticmethod
    def _normalize(cfg: Dict[str, Any], source: str) -> Dict[str, Any]:
        """Canonical hook shape: event aliases expanded, cooldown >= 0."""
        events: List[str] = []
        for entry in cfg.get("events") or []:
            events.extend(expand_type(str(entry)))
        try:
            cooldown_ms = max(0, int(cfg.get("cooldown_ms", 0) or 0))
        except (TypeError, ValueError):
            cooldown_ms = 0
        return {
            "id": str(cfg.get("id", "") or "").strip(),
            "url": str(cfg.get("url", "") or "").strip(),
            "events": events, "cooldown_ms": cooldown_ms,
            "allow_plaintext": bool(cfg.get("allow_plaintext", False)),
            "token_env": str(cfg.get("token_env", "") or ""),
            "signing_key_env": str(cfg.get("signing_key_env", "") or ""),
            "source": source, "enabled": True,
        }

    def _hooks_locked(self) -> List[Dict[str, Any]]:
        """Enabled hooks, static first; a runtime hook shadows a same-id static."""
        out: List[Dict[str, Any]] = []
        for hook in self._static.values():
            if hook["id"] in self._disabled_static or hook["id"] in self._runtime:
                continue
            out.append(dict(hook))
        out.extend(dict(hook) for hook in self._runtime.values())
        return out

    def list_hooks(self) -> List[Dict[str, Any]]:
        """Safe hook copies: env var NAMES only, never secret values."""
        with self._lock:
            return self._hooks_locked()

    def add(self, cfg: Dict[str, Any]) -> Dict[str, Any]:
        """Register a runtime hook; ValueError on empty id/url or bad transport."""
        hook_id = str(cfg.get("id", "") or "").strip()
        url = str(cfg.get("url", "") or "").strip()
        if not hook_id:
            raise ValueError("webhook requires a non-empty id")
        if not url:
            raise ValueError("webhook '%s' requires a non-empty url" % hook_id)
        err = node_transport.validate_node_transport_url(url, bool(cfg.get("allow_plaintext", False)))
        if err:
            raise ValueError(err)
        normalized = self._normalize(cfg, source="runtime")
        normalized["id"] = hook_id
        normalized["url"] = url
        with self._lock:
            self._runtime[hook_id] = normalized
        return dict(normalized)

    def remove(self, hook_id: str) -> bool:
        """Delete a runtime hook or disable a static hook; True when known."""
        with self._lock:
            if hook_id in self._runtime:
                del self._runtime[hook_id]
                self._last_sent.pop(hook_id, None)
                return True
            if hook_id in self._static:
                self._disabled_static.add(hook_id)
                return True
            return False

    def matching_due(self, event: Dict[str, Any], now: Optional[float] = None) -> List[Dict[str, Any]]:
        """Enabled hooks whose filter matches (empty events matches all) and
        whose cooldown elapsed; returned hooks get their timestamp updated."""
        when = time.time() if now is None else now
        due: List[Dict[str, Any]] = []
        with self._lock:
            for hook in self._hooks_locked():
                etype = str(event.get("type", ""))
                if hook["events"] and not types_match(hook["events"], etype):
                    continue
                last = self._last_sent.get(hook["id"])
                if last is not None and (when - last) * 1000.0 < hook["cooldown_ms"]:
                    continue
                self._last_sent[hook["id"]] = when
                due.append(hook)
        return due


def post_event_json(url: str, event: Dict[str, Any], timeout_s: float = 5.0,
                    ca_cert: Optional[str] = None, token_env: Optional[str] = None,
                    signing_key_env: Optional[str] = None, node_id: Optional[str] = None) -> Tuple[int, str]:
    """POST one event as JSON. Returns (status_code, body_snippet); status 0
    means a transport error. Secrets are referenced by env var name only."""
    payload = dict(event)
    if node_id and not payload.get("node"):
        payload["node"] = node_id
    body = json.dumps(payload).encode("utf-8")
    headers = {"Content-Type": "application/json", "Content-Length": str(len(body))}
    if token_env:
        for name, value in node_transport.coordinator_headers(
            token_env, signing_key_env, "POST", url, body
        ):
            headers[name] = value
    ctx = ssl.create_default_context(cafile=ca_cert) if ca_cert else None
    req = urllib.request.Request(url, data=body, headers=headers, method="POST")
    try:
        with urllib.request.urlopen(req, timeout=timeout_s, context=ctx) as resp:
            return int(resp.status), resp.read(4096).decode("utf-8", "replace")
    except urllib.error.HTTPError as exc:
        return int(exc.code), exc.read(4096).decode("utf-8", "replace")
    except (urllib.error.URLError, OSError) as exc:
        return 0, "%s" % exc


def dispatch_one_shot_callback(url: str, event: Dict[str, Any],
                               ca_cert: Optional[str] = None, token_env: Optional[str] = None,
                               signing_key_env: Optional[str] = None) -> bool:
    """Fire-and-forget POST of one event on a daemon thread; False when the
    url fails transport validation, True when dispatch started."""
    if node_transport.validate_node_transport_url(url, False):
        return False

    def target() -> None:
        try:
            post_event_json(url, event, ca_cert=ca_cert, token_env=token_env,
                            signing_key_env=signing_key_env)
        except Exception:
            pass  # background callback must never raise into the caller

    threading.Thread(target=target, name="one-shot-callback", daemon=True).start()
    return True


def _forwardable(event_type: str) -> bool:
    """True when a worker should forward this event type to its coordinator."""
    if event_type in WORKER_FORWARD_EXACT:
        return True
    return any(event_type.startswith(p) for p in WORKER_FORWARD_PREFIXES)


class WorkerEventPusher(threading.Thread):
    """Forwards slot.*/task.* events plus node.ready and node.draining to the
    coordinator, stamping `node` with node_id."""

    def __init__(self, bus: EventBus, coordinator_url: str, node_id: str,
                 token_env: Optional[str] = None, signing_key_env: Optional[str] = None,
                 ca_cert: Optional[str] = None) -> None:
        super().__init__(name="worker-event-pusher", daemon=True)
        self._bus, self._url, self._node_id = bus, coordinator_url, node_id
        self._token_env = token_env
        self._signing_key_env = signing_key_env
        self._ca_cert = ca_cert
        self.stop_event = threading.Event()

    def run(self) -> None:
        for event in _event_stream(self._bus, self.stop_event):
            if not _forwardable(str(event.get("type", ""))):
                continue
            try:
                post_event_json(self._url, event, ca_cert=self._ca_cert, token_env=self._token_env,
                                signing_key_env=self._signing_key_env, node_id=self._node_id)
            except Exception:
                pass

    def stop(self) -> None:
        """Signal the pusher to exit its loop."""
        self.stop_event.set()


class WebhookDispatcher(threading.Thread):
    """Delivers due webhooks on a small pool of bounded worker threads."""

    def __init__(self, bus: EventBus, registry: WebhookRegistry) -> None:
        super().__init__(name="webhook-dispatcher", daemon=True)
        self._bus, self._registry = bus, registry
        self.stop_event = threading.Event()
        self._work: "queue.Queue" = queue.Queue(maxsize=_SUB_QUEUE_MAX)
        self._workers: List[threading.Thread] = []

    def _handle(self, event: Dict[str, Any]) -> None:
        for hook in self._registry.matching_due(event):
            try:
                post_event_json(hook["url"], event, token_env=hook.get("token_env") or None,
                                signing_key_env=hook.get("signing_key_env") or None)
            except Exception:
                pass  # a dead webhook must never take down the dispatcher

    def _worker_loop(self) -> None:
        while True:
            item = self._work.get()
            if item is None:
                return  # sentinel: stop this worker
            self._handle(item)

    def run(self) -> None:
        self._workers = [
            threading.Thread(target=self._worker_loop, name="webhook-worker", daemon=True)
            for _ in range(2)
        ]
        for worker in self._workers:
            worker.start()
        try:
            for event in _event_stream(self._bus, self.stop_event):
                try:
                    self._work.put_nowait(event)
                except queue.Full:
                    pass  # webhook backlog: drop rather than block the bus
        finally:
            self.stop_event.set()
            for _ in self._workers:
                try:
                    self._work.put_nowait(None)
                except queue.Full:
                    pass
            for worker in self._workers:
                worker.join(timeout=_WORKER_JOIN_S)

    def stop(self) -> None:
        """Signal the dispatcher to exit and drain its workers."""
        self.stop_event.set()


class UnixEventSocketServer(threading.Thread):
    """POSIX unix socket server streaming matching events as NDJSON. Clients
    may send one optional JSON filter line (types plus model/slot/node/task_id)
    within a short window; matching events stream until disconnect or stop()."""

    def __init__(self, bus: EventBus, sock_path: str) -> None:
        super().__init__(name="unix-event-socket", daemon=True)
        if not hasattr(socket, "AF_UNIX"):
            raise OSError("AF_UNIX sockets are not supported on this platform")
        self._bus, self._path = bus, sock_path
        self.stop_event = threading.Event()
        self._listener: Optional[socket.socket] = None

    def _build_listener(self) -> socket.socket:
        parent = os.path.dirname(self._path)
        if parent:
            os.makedirs(parent, exist_ok=True)
        if os.path.exists(self._path):
            if not stat.S_ISSOCK(os.stat(self._path).st_mode):
                raise OSError("refusing to replace non-socket file at %s" % self._path)
            os.unlink(self._path)
        listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        listener.bind(self._path)
        os.chmod(self._path, 0o600)
        listener.listen(8)
        listener.settimeout(_ACCEPT_POLL_S)
        return listener

    def _read_filter(self, conn: socket.socket) -> Optional[EventFilter]:
        """One optional JSON filter line within a short window; None means no
        filter (stream everything)."""
        conn.settimeout(_FILTER_READ_S)
        buf = b""
        try:
            while b"\n" not in buf and len(buf) < 65536:
                chunk = conn.recv(4096)
                if not chunk:
                    break
                buf += chunk
        except OSError:
            return None
        line = buf.split(b"\n", 1)[0].strip()
        if not line:
            return None
        try:
            payload = json.loads(line.decode("utf-8"))
        except (ValueError, UnicodeDecodeError):
            return EventFilter()  # undecodable filter: stream nothing
        if not isinstance(payload, dict):
            return EventFilter()
        return EventFilter.from_query(
            types_str=payload.get("types"), model=payload.get("model"),
            slot=payload.get("slot"), node=payload.get("node"),
            task_id=payload.get("task_id"),
        )

    def _serve_client(self, conn: socket.socket) -> None:
        flt = self._read_filter(conn)
        effective = flt if flt is not None else EventFilter()
        seq = 0  # stream ring history first, then live events
        conn.settimeout(None)
        try:
            while not self.stop_event.is_set():
                for ev in self._bus.replay_since(seq, effective):
                    conn.sendall((json.dumps(ev) + "\n").encode("utf-8"))
                seq = self._bus.latest_seq()
                if self.stop_event.is_set():
                    break
                time.sleep(_ACCEPT_POLL_S)
        except OSError:
            pass  # client gone
        finally:
            with contextlib.suppress(OSError):
                conn.close()

    def run(self) -> None:
        try:
            self._listener = self._build_listener()
        except OSError:
            return
        try:
            while not self.stop_event.is_set():
                try:
                    conn, _ = self._listener.accept()
                except socket.timeout:
                    continue
                except OSError:
                    break
                if self.stop_event.is_set():
                    conn.close()
                    break
                self._serve_client(conn)
        finally:
            self._cleanup()

    def _cleanup(self) -> None:
        listener, self._listener = self._listener, None
        if listener is not None:
            with contextlib.suppress(OSError):
                listener.close()
        with contextlib.suppress(OSError):
            os.unlink(self._path)

    def stop(self) -> None:
        """Close the listener, unlink the socket, and wait for exit."""
        self.stop_event.set()
        self.join(timeout=_WORKER_JOIN_S)
        self._cleanup()