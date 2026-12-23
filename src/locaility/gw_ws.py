# src/locaility/gw_ws.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""GET /dashboard/ws for the Python backup gateway: live dashboard updates.

A minimal, stdlib-only RFC 6455 server that mirrors gateway/src/dashboard_ws.rs:
the gateway pushes a snapshot of health, slots, queue, task holds, task queue,
usage, and the live view whenever the snapshot changes (checked once per second)
and a heartbeat every 15 seconds.
Auth matches the admin endpoints: when an admin token is configured, the client
must send {"token": "..."} as its first text message within 5 seconds. A
request that already carries a valid Authorization: Bearer header is accepted
directly. The token never travels in the URL. No external dependencies: the
backup gateway stays stdlib-only.

The snapshot also carries a "live" payload (issue #17): the prompt and output
of the slots that are running right now. It is only filled in for clients that
pass live.is_live_allowed (issue #53: a configured admin token must be
presented even from loopback; otherwise loopback peers only, with
dashboard.live_content on); everyone else gets the fixed disabled shape. While
slots are serving, live-view change notifications push {"type": "live", ...}
messages, coalesced to at most one per 100ms (LIVE_THROTTLE).

Reading notes: the socket is never put in timed mode (a timed-out makefile
stream is permanently broken in CPython), so select() drives the tick and frame
reads are transactional: nothing is consumed until a whole frame is buffered, so
a tick mid-frame is safe. The tick is 1 s normally and LIVE_THROTTLE (100ms)
while a client is allowed to see live content, so live pushes can reach 10 Hz
without a flood. Frames are read straight from the raw socket; handler.rfile is
left alone (peeking it would block on an empty buffer, and WebSocket clients
send nothing before the 101 anyway).
"""

import base64
import hashlib
import hmac
import json
import os
import select
import struct
import time

try:
    from . import live
except ImportError:  # pragma: no cover - fallback for flat-module execution
    import live  # type: ignore

WS_MAGIC = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
CHECK_EVERY = 1.0
HEARTBEAT_EVERY = 15.0
AUTH_TIMEOUT = 5.0
# Live-view pushes are coalesced to at most one per this window, so a busy
# stream cannot flood the socket (dashboard_ws.rs LIVE_THROTTLE). The frame
# reader uses the same value as its select() timeout while live content is
# allowed, so a push can actually land within the window.
LIVE_THROTTLE = 0.1
RECV_CHUNK = 65536
MAX_FRAME_BYTES = 65536

OP_CONT = 0x0
OP_TEXT = 0x1
OP_CLOSE = 0x8
OP_PING = 0x9
OP_PONG = 0xA


class _Timeout(Exception):
    """Internal signal: no frame bytes arrived within the tick window."""


def _accept_key(key):
    return base64.b64encode(hashlib.sha1((key + WS_MAGIC).encode("ascii")).digest()).decode("ascii")


def _encode_frame(opcode, payload):
    """One unmasked frame; server-to-client frames are never masked."""
    n = len(payload)
    if n < 126:
        header = struct.pack("!BB", 0x80 | opcode, n)
    elif n < 65536:
        header = struct.pack("!BBH", 0x80 | opcode, 126, n)
    else:
        header = struct.pack("!BBQ", 0x80 | opcode, 127, n)
    return header + payload


def encode_text(text):
    return _encode_frame(OP_TEXT, text.encode("utf-8"))


class _FrameReader:
    """Frame decoder over the raw socket with a leftover-bytes buffer.

    select() with the tick timeout implements the tick; _ensure raises
    _Timeout when nothing arrived, before any buffered bytes are consumed.
    The tick starts at CHECK_EVERY and can be shortened (set_tick) once a
    client is allowed to see live content, so live pushes reach 10 Hz.
    """

    def __init__(self, conn, buffered=b"", tick=CHECK_EVERY):
        self._conn = conn
        self._buf = bytearray(buffered)
        self.tick = tick

    def set_tick(self, tick):
        """Change the select() timeout used for the tick (issue #17)."""
        self.tick = tick

    def _ensure(self, n):
        while len(self._buf) < n:
            ready, _, _ = select.select([self._conn], [], [], self.tick)
            if not ready:
                raise _Timeout()
            chunk = self._conn.recv(RECV_CHUNK)
            if not chunk:
                raise ConnectionError("peer closed the connection")
            self._buf.extend(chunk)

    def read_frame(self):
        """Returns (opcode, payload, fin); raises _Timeout when no data."""
        self._ensure(2)
        b1, b2 = self._buf[0], self._buf[1]
        opcode, masked, length = b1 & 0x0F, b2 & 0x80, b2 & 0x7F
        offset = 2
        if length == 126:
            self._ensure(4)
            length = struct.unpack_from("!H", self._buf, 2)[0]
            offset = 4
        elif length == 127:
            self._ensure(10)
            length = struct.unpack_from("!Q", self._buf, 2)[0]
            offset = 10
        if length > MAX_FRAME_BYTES:
            raise ConnectionError("frame too large")
        mask_at = offset
        offset += 4 if masked else 0
        self._ensure(offset + length)
        payload = bytes(self._buf[offset: offset + length])
        if masked:
            mask = bytes(self._buf[mask_at: mask_at + 4])
            payload = bytes(p ^ mask[i % 4] for i, p in enumerate(payload))
        del self._buf[: offset + length]
        return opcode, payload, bool(b1 & 0x80)


class _MessageReader:
    """One complete message per read(): control frames pass through and
    fragmented text is buffered until FIN."""

    def __init__(self, conn, buffered=b"", tick=CHECK_EVERY):
        self._frames = _FrameReader(conn, buffered, tick)
        self._parts = []
        self._op = OP_TEXT

    def set_tick(self, tick):
        """Shorten/lengthen the select() tick (issue #17); see _FrameReader."""
        self._frames.set_tick(tick)

    def read(self):
        while True:
            opcode, payload, fin = self._frames.read_frame()
            if opcode == OP_CONT:
                self._parts.append(payload)
                if sum(len(p) for p in self._parts) > MAX_FRAME_BYTES:
                    raise ConnectionError("fragmented message too large")
                if fin:
                    return (self._op, b"".join(self._parts).decode("utf-8", "replace"))
            elif opcode == OP_TEXT:
                if fin:
                    return (opcode, payload.decode("utf-8", "replace"))
                self._parts = [payload]
            elif opcode in (OP_CLOSE, OP_PING, OP_PONG):
                return (opcode, payload)
            # Unknown opcodes are ignored per RFC 6455 section 6.5.


def _bearer_valid(handler, expected):
    """Rust admin::has_valid_admin_token: true only when an admin token is
    configured AND the caller supplied a matching Bearer header. Unlike
    gateway._admin_authorized this never short-circuits to True when no token
    is set, so it doubles as the live-view "has_token" input (issue #17)."""
    if not expected:
        return False
    auth = handler.headers.get("Authorization") or ""
    return auth.startswith("Bearer ") and hmac.compare_digest(auth[len("Bearer "):].strip(), expected)


def _first_message_authorized(messages, expected):
    """The first text message within AUTH_TIMEOUT must carry the token."""
    deadline = time.monotonic() + AUTH_TIMEOUT
    while time.monotonic() < deadline:
        try:
            opcode, payload = messages.read()
        except _Timeout:
            continue
        if opcode != OP_TEXT:
            break  # anything else is not a token message
        try:
            obj = json.loads(payload)
        except ValueError:
            break
        token = obj.get("token") if isinstance(obj, dict) else None
        if isinstance(token, str) and hmac.compare_digest(token, expected):
            return True
        break
    return False


def build_snapshot(state):
    """The task-hold part of the /dashboard/ws snapshot (issue #16): the live
    holds and the blocked task queue, in the same shapes as the Rust dashboard.

    `state` is the gateway server object. task_holds may be absent until the
    gateway wires it up, so getattr keeps both listings at empty lists."""
    holds = getattr(state, "task_holds", None)
    return {
        "holds": holds.list_holds() if holds is not None else [],
        "task_queue": holds.list_queue() if holds is not None else [],
    }


def handle_dashboard_ws(handler, snapshot):
    """Serve GET /dashboard/ws. snapshot() returns the JSON string to push.

    handler is a GatewayHandler mid-request: its headers, wfile, connection
    and any already-buffered request bytes are used for the upgraded socket.
    """
    key = handler.headers.get("Sec-WebSocket-Key") or ""
    upgrade = (handler.headers.get("Upgrade") or "").lower()
    connection = (handler.headers.get("Connection") or "").lower()
    if "websocket" not in upgrade or "upgrade" not in connection or not key:
        handler._send_json(400, {"error": {"message": "expected a WebSocket upgrade request",
                                           "type": "invalid_request_error"}})
        handler.close_connection = True
        return

    expected = (os.environ.get(handler.server.cfg["gateway"]["admin_token_env"])
                or "").strip() or None
    has_token = _bearer_valid(handler, expected)
    pre_authed = not expected or has_token
    handler.close_connection = True  # the socket is upgraded; no further HTTP
    handler.wfile.write(
        ("HTTP/1.1 101 Switching Protocols\r\n"
         "Upgrade: websocket\r\n"
         "Connection: Upgrade\r\n"
         "Sec-WebSocket-Accept: %s\r\n\r\n" % _accept_key(key)).encode("ascii"))
    handler.wfile.flush()

    messages = _MessageReader(handler.connection)
    try:
        _serve(handler, messages, pre_authed, has_token, expected, snapshot)
    except (ConnectionError, OSError):
        pass


def _send(handler, text):
    handler.wfile.write(encode_text(text))
    handler.wfile.flush()


def _serve(handler, messages, pre_authed, has_token, expected, snapshot):
    if not pre_authed:
        if not _first_message_authorized(messages, expected):
            _send(handler, json.dumps({"type": "error", "error": "unauthorized"}))
            handler.wfile.write(_encode_frame(OP_CLOSE, b""))
            handler.wfile.flush()
            return
        has_token = True  # first-message auth counts as a valid token (dashboard_ws.rs)

    # Live view (issue #17, dashboard_ws.rs): decide once per connection whether
    # this client may see prompt/output content, then subscribe to change
    # notifications. Everyone else gets the fixed disabled shape that leaks
    # nothing.
    tracker = getattr(handler.server, "live", None)
    enabled = bool(live.dashboard_live_content_enabled(handler.server.cfg))
    peer_loopback = live.is_loopback_host(handler.client_address[0])
    live_allowed = (
        tracker is not None
        and live.is_live_allowed(enabled, peer_loopback, bool(expected), has_token)
    )

    def live_payload():
        if not live_allowed:
            return {"enabled": False, "slots": []}
        return {"enabled": True, "max_lines": tracker.max_lines, "slots": tracker.snapshot()}

    def wrapped():
        try:
            obj = json.loads(snapshot())
        except ValueError:
            obj = {}
        obj.update(build_snapshot(handler.server))
        obj["live"] = live_payload()
        return json.dumps(obj)

    live_dirty = False
    if live_allowed:
        # Shorten the tick so throttled live pushes can land within the
        # LIVE_THROTTLE window, and mark the view dirty on changes.
        messages.set_tick(LIVE_THROTTLE)

        def on_change():
            nonlocal live_dirty
            live_dirty = True

        tracker.subscribe(on_change)
    try:
        last = wrapped()
        _send(handler, last)
        since_beat = 0.0
        snap_count = 0
        # The snapshot cadence stays 1 s (dashboard_ws.rs CHECK_EVERY); with
        # the shortened tick the counter just fires every tenth timeout.
        snap_every = 10 if live_allowed else 1
        while True:
            try:
                opcode, payload = messages.read()
            except _Timeout:
                since_beat += CHECK_EVERY / snap_every
                snap_count += 1
                if snap_count >= snap_every:
                    snap_count = 0
                    now = wrapped()
                    if now != last:
                        last, since_beat = now, 0.0
                        _send(handler, now)
                        continue
                    if since_beat >= HEARTBEAT_EVERY:
                        since_beat = 0.0
                        _send(handler, json.dumps({"type": "heartbeat"}))
                # Live push (issue #17): while live is allowed the tick is
                # LIVE_THROTTLE, so each timeout is one throttle window: push
                # the coalesced live view when a change was signalled.
                if live_allowed and live_dirty:
                    live_dirty = False
                    _send(handler, json.dumps({"type": "live", **live_payload()}))
                continue
            if opcode == OP_CLOSE:
                handler.wfile.write(_encode_frame(OP_CLOSE, b""))
                handler.wfile.flush()
                return
            if opcode == OP_PING:
                handler.wfile.write(_encode_frame(OP_PONG, payload))
                handler.wfile.flush()
            # Other client messages are ignored, matching the Rust handler.
    finally:
        if live_allowed:
            tracker.unsubscribe(on_change)