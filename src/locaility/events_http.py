# src/locaility/events_http.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""HTTP/WebSocket surface of the gateway event bus (issue #34, Pass B1b).

Routes wired into the gateway and node agent request handlers:

- GET /events                 SSE stream with replay (``since`` / Last-Event-ID).
- GET /events/ws              WebSocket stream; runtime filter updates.
- GET /events/wait            Long-poll for one matching event.
- GET/POST /admin/webhooks, DELETE /admin/webhooks/<id>   Hook CRUD.
- POST /admin/nodes/events    Worker node lifecycle intake.

Handlers run synchronously in the request thread (ThreadingHTTPServer): a
stream holds its thread until the client goes away, detected by write
errors. Python 3.9 stdlib only. Secrets are referenced by env var name
only, never logged or returned.
"""

import hmac
import json
import os
import queue
import urllib.parse
from typing import Any, Dict, List, Optional

try:
    from . import events as bus_mod
    from . import gw_ws
    from . import http_security
    from . import node_transport
except ImportError:  # pragma: no cover - flat-module fallback
    import events as bus_mod  # type: ignore
    import gw_ws  # type: ignore
    import http_security  # type: ignore
    import node_transport  # type: ignore

# SSE keepalive comment interval, in seconds (spec: 30s ": keepalive\n\n").
SSE_KEEPALIVE_S = 30.0

# /events/wait defaults: the types an idle-watching agent cares about, the
# clamp window for timeout_s, and the default wait.
WAIT_DEFAULT_TYPES = "slot.open,slot.idle,queue.drained"
WAIT_TIMEOUT_DEFAULT = 60.0
WAIT_TIMEOUT_MAX = 300.0

# Worker-reported node lifecycle types (events.py constants).
_NODE_DOWN_TYPES = (bus_mod.NODE_DRAINING, bus_mod.NODE_DOWN)
_NODE_UP_TYPES = (bus_mod.NODE_READY, bus_mod.NODE_UP)


def _q(query: Dict[str, List[str]], key: str) -> Optional[str]:
    """First value of a parse_qs dict entry, or None."""
    values = query.get(key)
    if not values:
        return None
    return values[0]


def _parse_int(raw: Optional[str]) -> Optional[int]:
    try:
        return int(str(raw))
    except (TypeError, ValueError):
        return None


def _parse_float(raw: Optional[str], default: float) -> float:
    try:
        return float(str(raw))
    except (TypeError, ValueError):
        return default


def _parse_bool(raw: Optional[str], default: bool) -> bool:
    if raw is None:
        return default
    text = str(raw).strip().lower()
    if text in ("1", "true", "yes", "on"):
        return True
    if text in ("0", "false", "no", "off"):
        return False
    return default


def _filter_from_query(
    query: Dict[str, List[str]],
    default_types: Optional[str] = None,
) -> bus_mod.EventFilter:
    """Build an EventFilter from a parse_qs query dict; unset dimensions stay
    None (match all) and ``default_types`` fills an absent ``types`` param."""
    types_str = _q(query, "types")
    if types_str is None:
        types_str = default_types
    return bus_mod.EventFilter.from_query(
        types_str,
        model=_q(query, "model"),
        slot=_q(query, "slot"),
        node=_q(query, "node"),
        task_id=_q(query, "task_id"),
    )


def _since_from(handler, query: Dict[str, List[str]]) -> Optional[int]:
    """Replay anchor: the ``since`` query param, else the Last-Event-ID
    header. None when neither is present or parseable."""
    raw = _q(query, "since")
    if raw is None:
        raw = handler.headers.get("Last-Event-ID")
    return _parse_int(raw)


def _sse_write(handler, event: Dict[str, Any]) -> None:
    frame = "id: %s\nevent: %s\ndata: %s\n\n" % (
        event.get("seq"), event.get("type"), json.dumps(event))
    handler.wfile.write(frame.encode("utf-8"))
    handler.wfile.flush()


def handle_events_sse(handler, bus: bus_mod.EventBus,
                      query: Dict[str, List[str]]) -> None:
    """Serve GET /events: replay matching ring events (``since`` or
    Last-Event-ID), then stream live frames until the client disconnects.
    Runs in the request thread; write errors end the stream."""
    flt = _filter_from_query(query)
    since = _since_from(handler, query)
    handler.send_response(200)
    handler.send_header("Content-Type", "text/event-stream")
    handler.send_header("Cache-Control", "no-store")
    handler.send_header("X-Accel-Buffering", "no")
    handler.end_headers()
    sub = bus.subscribe()
    try:
        if since is not None:
            for event in bus.replay_since(since, flt):
                _sse_write(handler, event)
        while True:
            try:
                event = sub.get(timeout=SSE_KEEPALIVE_S)
            except queue.Empty:
                handler.wfile.write(b": keepalive\n\n")
                handler.wfile.flush()
                continue
            if flt.matches(event):
                _sse_write(handler, event)
    except (BrokenPipeError, ConnectionResetError, OSError):
        pass  # client went away; the request thread ends here
    finally:
        bus.unsubscribe(sub)


def _drain_events(handler, sub: queue.Queue,
                  flt: bus_mod.EventFilter) -> int:
    """Send every buffered subscriber event that passes the filter; returns
    how many frames went out. Write errors propagate to the caller."""
    sent = 0
    while True:
        try:
            event = sub.get_nowait()
        except queue.Empty:
            return sent
        if flt.matches(event):
            gw_ws._send(handler, json.dumps(event))
            sent += 1


def handle_events_ws(handler, bus: bus_mod.EventBus,
                     query: Dict[str, List[str]], auth_ok,
                     expected_token: Optional[str]) -> None:
    """Serve GET /events/ws: upgrade like /dashboard/ws, then stream matching
    events as JSON text frames. ``auth_ok()`` is the quiet admin check; when
    it fails but ``expected_token`` is set, the upgrade proceeds and the
    client must send {"token": ...} first (dashboard style). ``{"types": ...}``
    / ``{"subscribe": ...}`` frames refine the filter; ``since`` replays first."""
    key = handler.headers.get("Sec-WebSocket-Key") or ""
    upgrade = (handler.headers.get("Upgrade") or "").lower()
    connection = (handler.headers.get("Connection") or "").lower()
    if "websocket" not in upgrade or "upgrade" not in connection or not key:
        handler._send_json(400, {"error": {
            "message": "expected a WebSocket upgrade request",
            "type": "invalid_request_error"}})
        handler.close_connection = True
        return
    pre_authed = bool(auth_ok())
    if not pre_authed and not expected_token:
        handler._send_json(401, {"error": {
            "message": "valid admin token required",
            "type": "authentication_error", "code": "unauthorized"}})
        handler.close_connection = True
        return
    handler.close_connection = True  # the socket is upgraded; no further HTTP
    handler.wfile.write((
        "HTTP/1.1 101 Switching Protocols\r\n"
        "Upgrade: websocket\r\n"
        "Connection: Upgrade\r\n"
        "Sec-WebSocket-Accept: %s\r\n\r\n" % gw_ws._accept_key(key)).encode("ascii"))
    handler.wfile.flush()

    messages = gw_ws._MessageReader(handler.connection)
    sub = bus.subscribe()
    try:
        if not pre_authed:
            if not gw_ws._first_message_authorized(messages, expected_token or ""):
                gw_ws._send(handler, json.dumps(
                    {"type": "error", "error": "unauthorized"}))
                handler.wfile.write(gw_ws._encode_frame(gw_ws.OP_CLOSE, b""))
                handler.wfile.flush()
                return
        flt = _filter_from_query(query)
        since = _parse_int(_q(query, "since"))
        if since is not None:
            for event in bus.replay_since(since, flt):
                gw_ws._send(handler, json.dumps(event))
        since_beat = 0.0
        while True:
            try:
                opcode, payload = messages.read()
            except gw_ws._Timeout:
                sent = _drain_events(handler, sub, flt)
                since_beat += gw_ws.CHECK_EVERY
                if not sent and since_beat >= gw_ws.HEARTBEAT_EVERY:
                    since_beat = 0.0
                    gw_ws._send(handler, json.dumps({"type": "heartbeat"}))
                continue
            if opcode == gw_ws.OP_CLOSE:
                handler.wfile.write(gw_ws._encode_frame(gw_ws.OP_CLOSE, b""))
                handler.wfile.flush()
                return
            if opcode == gw_ws.OP_PING:
                handler.wfile.write(gw_ws._encode_frame(gw_ws.OP_PONG, payload))
                handler.wfile.flush()
                continue
            if opcode != gw_ws.OP_TEXT:
                continue
            try:
                obj = json.loads(payload)
            except ValueError:
                continue
            if isinstance(obj, dict):
                flt = _filter_from_update(flt, obj)
                _drain_events(handler, sub, flt)
    except (ConnectionError, OSError):
        pass  # client went away mid-stream
    finally:
        bus.unsubscribe(sub)


def _filter_from_update(flt: bus_mod.EventFilter,
                        obj: Dict[str, Any]) -> bus_mod.EventFilter:
    """Rebuild the filter from a client text frame. ``types`` or ``subscribe``
    (comma-separated aliases/patterns) replaces the type set; other frames
    leave the filter untouched."""
    raw = obj.get("types")
    if not isinstance(raw, str):
        raw = obj.get("subscribe")
    if not isinstance(raw, str):
        return flt
    return bus_mod.EventFilter.from_query(raw)


def _sched_extras(sched) -> Dict[str, Any]:
    """Current queue depth and free-slot count from the scheduler, for the
    wait envelope. Best effort: any scheduler shape without these methods
    simply leaves them out."""
    extras: Dict[str, Any] = {}
    if sched is None:
        return extras
    try:
        extras["queued"] = int(sched.total_queued())
    except Exception:
        pass
    try:
        slots = sched.snapshot_slots()
        extras["free_slots"] = sum(
            1 for slot in slots if slot.get("state") == "empty")
    except Exception:
        pass
    return extras


def handle_events_wait(handler, bus: bus_mod.EventBus, sched,
                       query: Dict[str, List[str]]) -> None:
    """Serve GET /events/wait: one matching event, immediately from the ring
    when ``immediate`` (default) finds a match, otherwise reactive until
    ``timeout_s`` (clamped 0..300, default 60). Envelope: matched/immediate/
    timeout plus ``seq``, ``event``, and best-effort queued/free_slots."""
    flt = _filter_from_query(query, WAIT_DEFAULT_TYPES)
    since = _parse_int(_q(query, "since"))
    timeout_s = max(0.0, min(WAIT_TIMEOUT_MAX,
                             _parse_float(_q(query, "timeout_s"),
                                          WAIT_TIMEOUT_DEFAULT)))
    extras = _sched_extras(sched)
    if _parse_bool(_q(query, "immediate"), True):
        ring = bus.replay_since(since if since is not None else 0, flt)
        if ring:
            event = ring[-1]
            payload = {"matched": True, "immediate": True,
                       "seq": event["seq"], "event": event}
            payload.update(extras)
            handler._send_json(200, payload)
            return
    event = bus.wait_for(flt, since, timeout_s)
    if event is not None:
        payload = {"matched": True, "immediate": False,
                   "seq": event["seq"], "event": event}
    else:
        payload = {"matched": False, "timeout": True, "seq": bus.latest_seq()}
    payload.update(extras)
    handler._send_json(200, payload)


def handle_webhooks_list(handler, registry) -> None:
    """Serve GET /admin/webhooks: safe hook copies (env var names only)."""
    handler._send_json(200, {"webhooks": registry.list_hooks()})


def handle_webhooks_add(handler, registry) -> None:
    """Serve POST /admin/webhooks: register a runtime hook from the JSON
    body. The registry is the single source of truth: empty id/url or a bad
    transport raises ValueError, answered with 400. Malformed bodies raise
    the caller's InvalidRequest, turned into its standard 400.

    Issue #53: runtime hooks additionally face the webhook lockdown before
    registration: secret env vars must be namespaced under
    LOCAILITY_WEBHOOK_, ca_cert is rejected, and the target host must be
    loopback or listed in gateway.webhook_allowed_hosts. Static config
    webhooks are unaffected."""
    _, body = handler._read_json()

    def reject(exc: ValueError) -> None:
        handler._send_json(400, {"error": {
            "message": str(exc), "type": "invalid_request_error"}})

    try:
        http_security.validate_runtime_webhook_fields(
            body.get("token_env"), body.get("signing_key_env"),
            body.get("ca_cert"))
    except ValueError as exc:
        reject(exc)
        return
    url = str(body.get("url") or "").strip()
    if url:
        allowed = handler.server.cfg["gateway"]["webhook_allowed_hosts"]
        try:
            http_security.validate_webhook_target_url(
                url, bool(body.get("allow_plaintext", False)), allowed)
        except ValueError as exc:
            reject(exc)
            return
    try:
        hook = registry.add(body)
    except ValueError as exc:
        reject(exc)
        return
    handler._send_json(201, {"added": hook["id"], "webhook": hook})


def handle_webhooks_remove(handler, registry, hook_id: str) -> None:
    """Serve DELETE /admin/webhooks/<id>: 200 when the hook was known,
    404 otherwise."""
    if registry.remove(hook_id):
        handler._send_json(200, {"removed": True, "id": hook_id})
    else:
        handler._send_json(404, {"error": {
            "message": "no webhook with id %r" % hook_id,
            "type": "invalid_request_error", "code": "not_found"}})


def _intake_error(handler, message: str) -> None:
    handler._send_json(400, {"error": {
        "message": message, "type": "invalid_request_error"}})


def _mark_node(target, node: str, down: bool, reason: str) -> None:
    """Mark a node down/up: scheduler mixin first
    (``mark_node_down``/``mark_node_up``), else health monitor."""
    if down:
        mark = getattr(target, "mark_node_down", None)
        if callable(mark):
            mark(node)
            return
        now = getattr(target, "mark_node_down_now", None)
        if callable(now):
            now(node, reason or "worker reported down")
        return
    mark = getattr(target, "mark_node_up", None)
    if callable(mark):
        mark(node)
        return
    ok = getattr(target, "record_probe_ok", None)
    if callable(ok):
        ok(node)


def handle_node_events_intake(handler, bus: bus_mod.EventBus,
                              node_health, body: Any) -> None:
    """Serve POST /admin/nodes/events: a worker reports its lifecycle.
    Validates ``node``/``type``; NODE_DRAINING/NODE_DOWN mark it down,
    NODE_READY/NODE_UP mark it healthy (scheduler mixin or health monitor),
    and the transition is rebroadcast. Returns 200 {"accepted": true,
    "seq": N}. The caller owns authentication."""
    if not isinstance(body, dict):
        _intake_error(handler, "body must be a JSON object")
        return
    node = str(body.get("node") or "").strip()
    event_type = str(body.get("type") or "").strip()
    if not node:
        _intake_error(handler, 'body has no "node"')
        return
    if not event_type:
        _intake_error(handler, 'body has no "type"')
        return
    reason = str(body.get("reason") or "")
    if event_type in _NODE_DOWN_TYPES:
        _mark_node(node_health, node, True, reason)
        event = bus.emit(bus_mod.NODE_DOWN, node=node,
                         detail={"reported": event_type, "reason": reason})
    elif event_type in _NODE_UP_TYPES:
        _mark_node(node_health, node, False, "")
        event = bus.emit(bus_mod.NODE_UP, node=node,
                         detail={"reported": event_type})
    elif event_type.startswith(("slot.", "task.")):
        event = bus.emit(
            event_type,
            slot=body.get("slot") or None,
            node=node,
            model=body.get("model") or None,
            task_id=body.get("task_id") or None,
            request_id=body.get("request_id") or None,
            detail=body.get("detail"),
        )
    else:
        _intake_error(handler, "unsupported node event type %r" % event_type)
        return
    handler._send_json(200, {
        "accepted": True, "seq": event["seq"], "type": event["type"],
    })


def _unauthorized(handler, message: str = "valid admin token required") -> None:
    handler._send_json(401, {"error": {
        "message": message, "type": "authentication_error",
        "code": "unauthorized"}})


def worker_node_authorized(handler, gw_cfg: Dict[str, Any],
                           raw: bytes) -> bool:
    """True when the caller presents a configured worker credential: bearer
    token from ``gateway.worker_token_env`` (comma-separated ok) or a valid
    HMAC (``worker_signing_key_env``, else ``worker_token_env``). Sends 401
    and returns False on failure; no worker token env means always reject."""
    token_env = (gw_cfg.get("worker_token_env") or "").strip()
    if not token_env:
        _unauthorized(handler)
        return False
    tokens = node_transport.parse_tokens(os.environ.get(token_env) or "")
    auth = handler.headers.get("Authorization") or ""
    parts = auth.strip().split(" ", 1)
    if (len(parts) == 2 and parts[0].lower() == "bearer"
            and any(hmac.compare_digest(parts[1].strip(), token)
                    for token in tokens)):
        return True
    key_env = (gw_cfg.get("worker_signing_key_env") or "").strip() or token_env
    keys = node_transport.parse_tokens(os.environ.get(key_env) or "")
    if keys:
        split = urllib.parse.urlsplit(handler.path)
        path_and_query = split.path or "/"
        if split.query:
            path_and_query += "?" + split.query
        replay = getattr(handler.server, "worker_replay_cache", None)
        if replay is None:
            replay = node_transport.ReplayCache()
            handler.server.worker_replay_cache = replay
        reason = node_transport.verify_request_signature(
            handler.command, path_and_query, raw, handler.headers, keys,
            node_transport.DEFAULT_MAX_SKEW_S, node_transport.now_unix_s(),
            replay)
        if reason is None:
            return True
        _unauthorized(handler, reason)
        return False
    _unauthorized(handler)
    return False
