# src/locaility/node_agent.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Lightweight worker node agent (locaility-node) for Mode A multi-machine pooling.

Runs on each remote worker machine and exposes hardware detection, local slot
load/unload, and backend URL advertisement over HTTP JSON with bearer auth.
Standard library only, Python 3.9+ compatible.
"""

import argparse
import hmac
import ipaddress
import json
import os
import signal
import socketserver
import sys
import threading
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any, Callable, Dict, List, Optional

from . import events as events_mod, events_http, hardware, http_security, paths, runtime
from .node_transport import (
    DEFAULT_MAX_SKEW_S,
    ReplayCache,
    default_require_signed,
    has_any_signature_header,
    now_unix_s,
    validate_node_transport_url,
    verify_request_signature,
)

DEFAULT_PORT = 18770
DEFAULT_TOKEN_ENV = "LOCAILITY_NODE_TOKEN"
NODE_ID_ENV = "LOCAILITY_NODE_ID"
NODE_ID_HEADER = "X-Locaility-Node-Id"


def is_loopback_host(host: str) -> bool:
    """True when host binds only to a loopback address."""
    text = (host or "").strip().lower()
    if text in ("localhost", "127.0.0.1", "::1"):
        return True
    try:
        return ipaddress.ip_address(text).is_loopback
    except ValueError:
        return False


def validate_auth_config(
    host: str,
    token: Optional[str],
    allow_insecure_lan: bool = False,
) -> None:
    """Refuse to bind non-loopback without a bearer token unless opted in."""
    if is_loopback_host(host):
        return
    if token or allow_insecure_lan:
        return
    raise ValueError(
        "refusing to bind locaility-node to non-loopback '%s' without a bearer "
        "token (%s) or --allow-insecure-lan" % (host, DEFAULT_TOKEN_ENV)
    )


def parse_tokens(raw: str) -> List[str]:
    """Split a comma-separated token string into non-empty trimmed tokens.

    Supports zero-downtime key rotation: a worker may hold "old,new" while
    both coordinators switch over, then drop "old".
    """
    return [part.strip() for part in (raw or "").split(",") if part.strip()]


def check_bearer(auth_header: Optional[str], expected_token: Optional[str]) -> bool:
    """Constant-time bearer check against ALL comma-separated tokens in
    expected_token (rotation support). Open when expected_token is empty.
    Never short-circuits on a mismatch, so the comparison pattern does not
    reveal which token position matched."""
    tokens = parse_tokens(expected_token or "")
    if not tokens:
        return True
    if not auth_header:
        return False
    scheme, _, token = auth_header.strip().partition(" ")
    if scheme.lower() != "bearer" or not token:
        return False
    got = token.strip()
    ok = False
    for want in tokens:
        ok |= hmac.compare_digest(got, want)
    return bool(ok)


def check_bearer_reason(
    auth_header: Optional[str], expected_token: Optional[str]
) -> tuple:
    """Bearer check that reports WHY it failed, for 401 messages and stderr
    logs. Returns (True, None) on success or (False, reason) on failure.
    Reasons never contain token values."""
    tokens = parse_tokens(expected_token or "")
    if not tokens:
        return (True, None)
    if not auth_header:
        return (False, "missing authorization header")
    scheme, sep, token = auth_header.strip().partition(" ")
    if not sep or scheme.lower() != "bearer" or not token:
        return (False, "invalid authorization scheme")
    if check_bearer(auth_header, expected_token):
        return (True, None)
    return (False, "invalid bearer token")


def verify_worker_identity(
    expected_node_id: Optional[str],
    header_id: Optional[str],
    body_id: Optional[str],
    node_name: str,
) -> None:
    """Verify a worker's identity against the configured node_id for that
    node. The worker sends its identity in the "X-Locaility-Node-Id" response
    header or the "node_id" response body field. When expected_node_id is
    None or empty the check is skipped (identity is optional). Raises
    ValueError on mismatch; comparison is constant time."""
    exp = (expected_node_id or "").strip()
    if not exp:
        return
    actual = None
    for candidate in (header_id, body_id):
        text = (candidate or "").strip()
        if text:
            actual = text
            break
    if actual is not None and hmac.compare_digest(actual, exp):
        return
    raise ValueError(
        "node '%s' identity mismatch: expected '%s', got '%s'"
        % (node_name, exp, actual or "")
    )


def rewrite_advertise_url(url: str, advertise_host: Optional[str]) -> str:
    """Replace loopback host in backend URL with advertise_host when provided."""
    if not advertise_host or is_loopback_host(advertise_host):
        return url
    parts = urllib.parse.urlsplit(url)
    if not is_loopback_host(parts.hostname or ""):
        return url
    host_part = advertise_host
    if ":" in host_part and not host_part.startswith("["):
        host_part = "[%s]" % host_part
    netloc = "%s:%d" % (host_part, parts.port) if parts.port else host_part
    return urllib.parse.urlunsplit((parts.scheme, netloc, parts.path, parts.query, parts.fragment))


class NodeService:
    """In-process node agent controller for testing and HTTP serving."""

    def __init__(
        self,
        cfg: Optional[Dict[str, Any]] = None,
        config_path: Optional[str] = None,
        runtime_factory: Optional[Callable[[Dict[str, Any]], Any]] = None,
        detect_fn: Optional[Callable[[], Dict[str, Any]]] = None,
        advertise_host: Optional[str] = None,
        node_id: Optional[str] = None,
    ):
        self._base_cfg = cfg
        self._config_path = config_path
        self._runtime_factory = runtime_factory or runtime.get_runtime
        self._detect_fn = detect_fn or hardware.detect
        self.advertise_host = advertise_host
        self.node_id = (node_id or "").strip() or None
        self._lock = threading.Lock()
        self._rt: Any = None

    def _load_cfg(self) -> Dict[str, Any]:
        if self._base_cfg is not None:
            raw = json.loads(json.dumps(self._base_cfg))
        elif self._config_path:
            with open(self._config_path, "r", encoding="utf-8") as fh:
                raw = json.load(fh)
        else:
            raw = paths.load_config()
        return paths.normalize_config(raw)

    def runtime(self):
        if self._rt is None:
            self._rt = self._runtime_factory(self._load_cfg())
        return self._rt

    def _ensure_slot_and_model(
        self,
        rt: Any,
        model: str,
        slot: str,
        model_spec: Optional[Dict[str, Any]],
        slot_spec: Optional[Dict[str, Any]],
    ) -> None:
        if slot_spec and not any(s.get("name") == slot for s in rt.slots):
            entry = dict(slot_spec)
            entry["name"] = slot
            rt.slots.append(entry)
        if model_spec:
            models = rt.cfg.setdefault("models", [])
            existing = next((m for m in models if m.get("name") == model), None)
            if existing is None:
                entry = dict(model_spec)
                entry["name"] = model
                models.append(entry)

    def handle_health(self) -> Dict[str, Any]:
        with self._lock:
            rt = self.runtime()
            return {"status": "ok", "runtime": rt.name, "slots": len(rt.slots)}

    def handle_hardware(self) -> Dict[str, Any]:
        return self._detect_fn()

    def handle_slots(self) -> Dict[str, Any]:
        with self._lock:
            rt = self.runtime()
            return {"slots": list(rt.slots), "assignments": rt.assignments()}

    def handle_load(self, payload: Dict[str, Any]) -> Dict[str, Any]:
        model = str(payload.get("model") or "").strip()
        slot = str(payload.get("slot") or "").strip()
        if not model or not slot:
            raise ValueError("load requires 'model' and 'slot'")
        with self._lock:
            rt = self.runtime()
            self._ensure_slot_and_model(
                rt,
                model,
                slot,
                payload.get("model_spec"),
                payload.get("slot_spec"),
            )
            url = rt.load_slot(model, slot)
            return {
                "url": rewrite_advertise_url(url, self.advertise_host),
                "api_model": rt.api_model(model),
                "model": model,
                "slot": slot,
            }

    def handle_unload(self, payload: Dict[str, Any]) -> Dict[str, Any]:
        model = payload.get("model")
        slot = payload.get("slot")
        with self._lock:
            rt = self.runtime()
            rt.unload_slot(model, slot)
            return {"ok": True}

    def handle_down(self) -> Dict[str, Any]:
        with self._lock:
            rt = self.runtime()
            rt.down()
            return {"ok": True}


class NodeHTTPHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        pass

    def _send_json(self, status: int, body: Dict[str, Any]) -> None:
        node_id = getattr(self.server, "node_id", None)
        if node_id and isinstance(body, dict):
            body["node_id"] = node_id
        raw = json.dumps(body).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        if node_id:
            self.send_header(NODE_ID_HEADER, node_id)
        self.end_headers()
        self.wfile.write(raw)

    def _authorized(self, path: str = "/") -> bool:
        expected = getattr(self.server, "expected_token", None)
        ok, reason = check_bearer_reason(self.headers.get("Authorization"), expected)
        if ok:
            return True
        # Log the rejection reason and path only; never the token value.
        print(
            "locaility-node: auth rejected on %s: %s" % (path, reason),
            file=sys.stderr,
            flush=True,
        )
        self._send_json(
            401, {"error": {"message": reason, "code": "unauthorized"}}
        )
        return False

    def _signature_ok(self, path: str, body: bytes) -> bool:
        """Verify the HMAC signature on a coordinator request (issue #5).
        `body` must be the exact request bytes (empty for bodyless endpoints).
        Returns True when the request may proceed; sends 401 and returns False
        otherwise. Logs the endpoint path and reason only; never keys, nonces,
        or signature values."""
        if not has_any_signature_header(self.headers):
            if getattr(self.server, "require_signed", False):
                reason = "signed request required"
                print(
                    "locaility-node: signature rejected on %s: %s" % (path, reason),
                    file=sys.stderr,
                    flush=True,
                )
                self._send_json(
                    401, {"error": {"message": reason, "code": "unauthorized"}}
                )
                return False
            return True
        keys = getattr(self.server, "signing_keys", None) or []
        max_skew = getattr(self.server, "max_skew_s", DEFAULT_MAX_SKEW_S)
        replay = getattr(self.server, "replay_cache", None)
        if replay is None:
            replay = ReplayCache()
            self.server.replay_cache = replay  # type: ignore[attr-defined]
        parts = urllib.parse.urlsplit(self.path)
        path_and_query = parts.path or "/"
        if parts.query:
            path_and_query += "?" + parts.query
        reason = verify_request_signature(
            self.command,
            path_and_query,
            body,
            self.headers,
            keys,
            max_skew,
            now_unix_s(),
            replay,
        )
        if reason is None:
            return True
        print(
            "locaility-node: signature rejected on %s: %s" % (path, reason),
            file=sys.stderr,
            flush=True,
        )
        self._send_json(
            401, {"error": {"message": reason, "code": "unauthorized"}}
        )
        return False

    def _read_body(self) -> bytes:
        length = int(self.headers.get("Content-Length") or "0")
        return self.rfile.read(length) if length > 0 else b""

    def _check_http_security(self) -> bool:
        """Issue #53: strict Host allowlist plus the CSRF/Content-Type
        gauntlet for mutating requests and WebSocket upgrades. The node agent
        has no allowed_hosts config, so only loopback and the bind host pass
        (IP literals when bound to a wildcard address). Returns False after
        sending the rejection response."""
        try:
            bind_host = getattr(self.server, "bind_host",
                                str(self.server.server_address[0]))
            http_security.enforce_security(
                self.headers, self.command, bind_host, [])
        except http_security.SecurityRejection as rej:
            self._send_json(rej.status,
                            {"error": {"message": rej.message, "code": rej.code}})
            return False
        return True

    def _payload_from(self, raw: bytes) -> Dict[str, Any]:
        data = json.loads(raw.decode("utf-8", "replace") or "{}")
        if not isinstance(data, dict):
            raise ValueError("JSON body must be an object")
        return data

    def do_GET(self):
        if not self._check_http_security():
            return
        svc: NodeService = self.server.service  # type: ignore[attr-defined]
        path = urllib.parse.urlsplit(self.path).path
        if path == "/health":
            return self._send_json(200, svc.handle_health())
        if not self._authorized(path):
            return
        if not self._signature_ok(path, b""):
            return
        if path == "/hardware":
            return self._send_json(200, svc.handle_hardware())
        if path == "/slots":
            return self._send_json(200, svc.handle_slots())
        if path == "/events" or path == "/events/wait":
            # Event bus surface (issue #34): SSE stream and long-poll wait.
            # The worker has no scheduler, so /events/wait passes sched=None.
            bus = getattr(self.server, "events", None)
            if bus is None:
                return self._send_json(503, {"error": {
                    "message": "event bus unavailable", "code": "unavailable"}})
            query = urllib.parse.parse_qs(urllib.parse.urlsplit(self.path).query)
            if path == "/events":
                return events_http.handle_events_sse(self, bus, query)
            return events_http.handle_events_wait(self, bus, None, query)
        self._send_json(404, {"error": {"message": "not found", "code": "not_found"}})

    def do_POST(self):
        if not self._check_http_security():
            return
        path = urllib.parse.urlsplit(self.path).path
        if not self._authorized(path):
            return
        svc: NodeService = self.server.service  # type: ignore[attr-defined]
        # Read the raw body BEFORE parsing so the signature covers the exact
        # bytes on the wire.
        raw = self._read_body()
        if not self._signature_ok(path, raw):
            return
        try:
            payload = self._payload_from(raw)
            if path == "/load":
                return self._send_json(200, svc.handle_load(payload))
            if path == "/unload":
                return self._send_json(200, svc.handle_unload(payload))
            if path == "/down":
                return self._send_json(200, svc.handle_down())
            self._send_json(404, {"error": {"message": "not found", "code": "not_found"}})
        except ValueError as exc:
            self._send_json(400, {"error": {"message": str(exc), "code": "invalid_request"}})
        except Exception as exc:
            self._send_json(502, {"error": {"message": str(exc), "code": "backend_error"}})


class NodeServer(ThreadingHTTPServer):
    """The node agent's HTTP server (mirrors gateway.py GatewayServer)."""

    daemon_threads = True
    allow_reuse_address = True

    def server_bind(self):
        # Skip HTTPServer's socket.getfqdn() lookup, which can stall for many seconds
        # on machines without working reverse DNS (seen on macOS CI runners).
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address[:2]


def build_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(prog="locaility-node", description="Worker node agent for LocAIlity")
    ap.add_argument("--host", default="127.0.0.1", help="bind host (default 127.0.0.1)")
    ap.add_argument("--port", type=int, default=DEFAULT_PORT, help="listen port (default %d)" % DEFAULT_PORT)
    ap.add_argument("--advertise-host", help="host/IP returned to coordinator gateway")
    ap.add_argument("--config", help="optional path to local config.json")
    ap.add_argument("--token-env", default=DEFAULT_TOKEN_ENV, help="env var holding bearer token(s); comma-separated for rotation")
    ap.add_argument("--node-id", help="stable worker identity echoed to the coordinator (default: $%s)" % NODE_ID_ENV)
    ap.add_argument("--allow-insecure-lan", action="store_true", help="allow non-loopback bind without token")
    ap.add_argument("--allow-plaintext", action="store_true", help="allow plaintext http for --coordinator-event-url on non-loopback hosts")
    ap.add_argument("--require-signed", action="store_true", help="reject requests without a valid HMAC signature")
    ap.add_argument("--allow-unsigned", action="store_true", help="accept unsigned requests (conflicts with --require-signed)")
    ap.add_argument("--signing-key-env", help="env var holding HMAC signing key(s); comma-separated for rotation (default: token-env)")
    ap.add_argument("--max-skew-s", type=int, default=DEFAULT_MAX_SKEW_S, help="max clock skew for signatures in seconds (default %d)" % DEFAULT_MAX_SKEW_S)
    ap.add_argument("--coordinator-event-url", default="", help="coordinator base URL to push node/slot/task events to; enables the worker event pusher (issue #34)")
    return ap


def main(argv: Optional[List[str]] = None) -> int:
    args = build_parser().parse_args(argv)
    if args.require_signed and args.allow_unsigned:
        print(
            "locaility-node: --require-signed and --allow-unsigned cannot be combined",
            file=sys.stderr,
        )
        return 2
    if args.max_skew_s < 0:
        print("locaility-node: --max-skew-s must not be negative", file=sys.stderr)
        return 2
    token = os.environ.get(args.token_env)
    try:
        validate_auth_config(args.host, token, args.allow_insecure_lan)
    except ValueError as exc:
        print("locaility-node: %s" % exc, file=sys.stderr)
        return 2
    # Coordinator event URL transport check (issue #34): plaintext http on a
    # non-loopback coordinator needs an explicit opt-in (--allow-plaintext);
    # request auth stays governed by --allow-insecure-lan alone.
    coordinator_url = (args.coordinator_event_url or "").strip()
    if coordinator_url:
        reason = validate_node_transport_url(
            coordinator_url,
            allow_plaintext=args.allow_plaintext or args.allow_insecure_lan,
        )
        if reason:
            print("locaility-node: %s" % reason, file=sys.stderr)
            return 2
    # Signing keys (issue #5): --signing-key-env when set and non-empty, else
    # the bearer token env. Comma-separated values support zero-downtime
    # rotation; any key may have signed a given request.
    key_env = (args.signing_key_env or "").strip() or args.token_env
    signing_keys = parse_tokens(os.environ.get(key_env) or "")
    has_keys = bool(signing_keys)
    if args.require_signed and not has_keys:
        print(
            "locaility-node: --require-signed needs signing keys; set %s or --signing-key-env"
            % args.token_env,
            file=sys.stderr,
        )
        return 2
    require_signed = args.require_signed or default_require_signed(
        args.host, args.allow_insecure_lan, args.allow_unsigned, has_keys
    )

    node_id = (args.node_id or "").strip() or (os.environ.get(NODE_ID_ENV) or "").strip() or None
    advertise = args.advertise_host or (None if is_loopback_host(args.host) else args.host)
    service = NodeService(config_path=args.config, advertise_host=advertise, node_id=node_id)
    server = NodeServer((args.host, args.port), NodeHTTPHandler)
    server.bind_host = args.host  # type: ignore[attr-defined]
    server.service = service  # type: ignore[attr-defined]
    server.expected_token = token  # type: ignore[attr-defined]
    server.node_id = node_id  # type: ignore[attr-defined]
    server.require_signed = require_signed  # type: ignore[attr-defined]
    server.signing_keys = signing_keys  # type: ignore[attr-defined]
    server.max_skew_s = args.max_skew_s  # type: ignore[attr-defined]
    server.replay_cache = ReplayCache()  # type: ignore[attr-defined]
    # Event bus plumbing (issue #34): the local bus backs GET /events and
    # /events/wait; when a coordinator event URL is set, a pusher forwards
    # node/slot/task events to the coordinator's /admin/nodes/events.
    server.events = events_mod.EventBus()  # type: ignore[attr-defined]
    pusher = None
    if coordinator_url:
        pusher = events_mod.WorkerEventPusher(
            server.events, coordinator_url, node_id or "",
            token_env=args.token_env, signing_key_env=key_env)
        pusher.start()

    def _on_signal(signum, frame):
        """SIGTERM/SIGINT (issue #34): announce node.draining, then stop."""
        try:
            server.events.emit(events_mod.NODE_DRAINING, node=node_id)
        except Exception:
            pass
        threading.Thread(target=server.shutdown, daemon=True).start()

    server.events.emit(events_mod.NODE_READY, node=node_id)  # issue #34
    print("locaility-node listening on http://%s:%d" % (args.host, args.port), flush=True)
    signal.signal(signal.SIGTERM, _on_signal)
    signal.signal(signal.SIGINT, _on_signal)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        if pusher is not None:
            pusher.stop()
        server.server_close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
