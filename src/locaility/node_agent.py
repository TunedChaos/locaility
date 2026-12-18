# src/locaility/node_agent.py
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
import sys
import threading
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any, Callable, Dict, List, Optional

from . import hardware, paths, runtime

DEFAULT_PORT = 18770
DEFAULT_TOKEN_ENV = "LOCAILITY_NODE_TOKEN"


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


def check_bearer(auth_header: Optional[str], expected_token: Optional[str]) -> bool:
    """Constant-time bearer token check. Open when expected_token is empty."""
    if not expected_token:
        return True
    if not auth_header:
        return False
    scheme, _, token = auth_header.strip().partition(" ")
    if scheme.lower() != "bearer" or not token:
        return False
    return hmac.compare_digest(token.strip(), expected_token)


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
    ):
        self._base_cfg = cfg
        self._config_path = config_path
        self._runtime_factory = runtime_factory or runtime.get_runtime
        self._detect_fn = detect_fn or hardware.detect
        self.advertise_host = advertise_host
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
        raw = json.dumps(body).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def _authorized(self) -> bool:
        expected = getattr(self.server, "expected_token", None)
        if check_bearer(self.headers.get("Authorization"), expected):
            return True
        self._send_json(401, {"error": {"message": "unauthorized", "code": "unauthorized"}})
        return False

    def _read_json(self) -> Dict[str, Any]:
        length = int(self.headers.get("Content-Length") or "0")
        raw = self.rfile.read(length) if length > 0 else b"{}"
        data = json.loads(raw.decode("utf-8", "replace"))
        if not isinstance(data, dict):
            raise ValueError("JSON body must be an object")
        return data

    def do_GET(self):
        svc: NodeService = self.server.service  # type: ignore[attr-defined]
        path = urllib.parse.urlsplit(self.path).path
        if path == "/health":
            return self._send_json(200, svc.handle_health())
        if not self._authorized():
            return
        if path == "/hardware":
            return self._send_json(200, svc.handle_hardware())
        if path == "/slots":
            return self._send_json(200, svc.handle_slots())
        self._send_json(404, {"error": {"message": "not found", "code": "not_found"}})

    def do_POST(self):
        if not self._authorized():
            return
        svc: NodeService = self.server.service  # type: ignore[attr-defined]
        path = urllib.parse.urlsplit(self.path).path
        try:
            payload = self._read_json()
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


def build_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(prog="locaility-node", description="Worker node agent for LocAIlity")
    ap.add_argument("--host", default="127.0.0.1", help="bind host (default 127.0.0.1)")
    ap.add_argument("--port", type=int, default=DEFAULT_PORT, help="listen port (default %d)" % DEFAULT_PORT)
    ap.add_argument("--advertise-host", help="host/IP returned to coordinator gateway")
    ap.add_argument("--config", help="optional path to local config.json")
    ap.add_argument("--token-env", default=DEFAULT_TOKEN_ENV, help="env var holding bearer token")
    ap.add_argument("--allow-insecure-lan", action="store_true", help="allow non-loopback bind without token")
    return ap


def main(argv: Optional[List[str]] = None) -> int:
    args = build_parser().parse_args(argv)
    token = os.environ.get(args.token_env)
    try:
        validate_auth_config(args.host, token, args.allow_insecure_lan)
    except ValueError as exc:
        print("locaility-node: %s" % exc, file=sys.stderr)
        return 2

    advertise = args.advertise_host or (None if is_loopback_host(args.host) else args.host)
    service = NodeService(config_path=args.config, advertise_host=advertise)
    server = ThreadingHTTPServer((args.host, args.port), NodeHTTPHandler)
    server.service = service  # type: ignore[attr-defined]
    server.expected_token = token  # type: ignore[attr-defined]
    print("locaility-node listening on http://%s:%d" % (args.host, args.port), flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
