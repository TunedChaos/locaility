# src/locaility/nodes.py
"""Remote node configuration, HTTP client, and multi-node cluster planner.

Standard library only, Python 3.9+ compatible.
"""

import json
import os
import ssl
import sys
import urllib.error
import urllib.request
from typing import Any, Dict, List, Optional

from . import planner
from .node_agent import NODE_ID_HEADER, parse_tokens, verify_worker_identity
from .node_transport import signed_request_headers, validate_node_transport_url

DEFAULT_NODE_PORT = 18770
DEFAULT_TOKEN_ENV = "LOCAILITY_NODE_TOKEN"
DEFAULT_TIMEOUT_S = 900.0


def normalize_nodes(cfg: Dict[str, Any]) -> Dict[str, Dict[str, Any]]:
    """Return {name: {name, url, token_env, timeout_s, node_id, allow_plaintext,
    ca_cert, signing_key_env}} from cfg['nodes']."""
    raw = cfg.get("nodes")
    if not isinstance(raw, dict):
        return {}
    out: Dict[str, Dict[str, Any]] = {}
    for name, spec in raw.items():
        if not isinstance(spec, dict):
            continue
        url = str(spec.get("url") or "").strip().rstrip("/")
        if not url:
            continue
        node_id = str(spec.get("node_id") or "").strip()
        out[str(name)] = {
            "name": str(name),
            "url": url,
            "token_env": str(spec.get("token_env") or DEFAULT_TOKEN_ENV),
            "timeout_s": float(spec.get("timeout_s") or DEFAULT_TIMEOUT_S),
            "node_id": node_id or None,
            "allow_plaintext": bool(spec.get("allow_plaintext") or False),
            "ca_cert": str(spec.get("ca_cert") or "").strip() or None,
            "signing_key_env": str(spec.get("signing_key_env") or "").strip() or None,
        }
    return out


def resolve_node(cfg: Dict[str, Any], node_name: str) -> Dict[str, Any]:
    """Return the normalized node entry for node_name.

    Raises ValueError("unknown node '<name>'") when the name is not in
    cfg['nodes'] or has no usable url.
    """
    node_map = normalize_nodes(cfg)
    if node_name not in node_map:
        raise ValueError("unknown node '%s'" % node_name)
    return node_map[node_name]


def slot_spec(cfg: Dict[str, Any], slot_name: str) -> Dict[str, Any]:
    """Return the configured slot dict for slot_name, or {}."""
    slots = cfg.get("slots") or []
    if isinstance(slots, dict):
        return dict(slots.get(slot_name) or {})
    for s in slots:
        if isinstance(s, dict) and s.get("name") == slot_name:
            return dict(s)
    return {}


def slot_node(cfg: Dict[str, Any], slot_name: str) -> str:
    """Return the node name for slot_name (defaults to 'local')."""
    return str(slot_spec(cfg, slot_name).get("node") or "local")


def model_spec_for(cfg: Dict[str, Any], model_name: str) -> Dict[str, Any]:
    """Return the model spec dict from either list or dict config form."""
    models = cfg.get("models")
    if isinstance(models, dict):
        return dict(models.get(model_name) or {})
    if isinstance(models, list):
        for m in models:
            if isinstance(m, dict) and m.get("name") == model_name:
                return dict(m)
    return {}


class NodeClient:
    """HTTP JSON client for a remote locaility-node agent."""

    def __init__(self, node_cfg: Dict[str, Any]):
        self.name = str(node_cfg.get("name") or "remote")
        self.url = str(node_cfg.get("url") or "").rstrip("/")
        if not self.url:
            raise ValueError("node '%s' has no url" % self.name)
        self.token_env = str(node_cfg.get("token_env") or DEFAULT_TOKEN_ENV)
        self.timeout_s = float(node_cfg.get("timeout_s") or DEFAULT_TIMEOUT_S)
        self.node_id = str(node_cfg.get("node_id") or "").strip() or None
        # Transport security (issue #5): plaintext opt-in, CA bundle for https,
        # and a dedicated signing-key env (falls back to token_env).
        self.allow_plaintext = bool(node_cfg.get("allow_plaintext") or False)
        self.ca_cert = str(node_cfg.get("ca_cert") or "").strip() or None
        self.signing_key_env = str(node_cfg.get("signing_key_env") or "").strip() or None

    def headers(self) -> Dict[str, str]:
        hdrs = {"Content-Type": "application/json"}
        # When the env var holds a comma-separated token list (rotation), send
        # only the FIRST non-empty token; the worker accepts any of them.
        tokens = parse_tokens(os.environ.get(self.token_env) or "")
        if tokens:
            hdrs["Authorization"] = "Bearer " + tokens[0]
        return hdrs

    def _signing_keys(self) -> List[str]:
        """Signing keys for outgoing requests: --signing-key-env equivalent when
        set and non-empty, else the bearer token env. Comma-separated for
        rotation; the first key signs."""
        key_env = self.signing_key_env or self.token_env
        return parse_tokens(os.environ.get(key_env) or "")

    def request(
        self,
        path: str,
        data: Optional[Dict[str, Any]] = None,
        timeout: Optional[float] = None,
    ) -> Dict[str, Any]:
        # Transport validation first (guard clause): refuse plaintext http on
        # non-loopback hosts unless allow_plaintext is set.
        refused = validate_node_transport_url(self.url, self.allow_plaintext)
        if refused:
            raise RuntimeError("node '%s': %s" % (self.name, refused))
        body = None if data is None else json.dumps(data).encode("utf-8")
        method = "GET" if data is None else "POST"
        full_url = self.url + path
        hdrs = self.headers()
        # Sign EVERY request (even loopback) with the first signing key so
        # workers enforcing signatures accept it. Never log keys or signatures.
        keys = self._signing_keys()
        if keys:
            hdrs.update(
                dict(signed_request_headers(method, full_url, body or b"", keys[0]))
            )
        req = urllib.request.Request(full_url, data=body, method=method, headers=hdrs)
        context = None
        if full_url.startswith("https://") and self.ca_cert:
            context = ssl.create_default_context(cafile=self.ca_cert)
        try:
            with urllib.request.urlopen(
                req, timeout=timeout or self.timeout_s, context=context
            ) as resp:
                text = resp.read().decode("utf-8", "replace")
                header_id = resp.headers.get(NODE_ID_HEADER)
            parsed = json.loads(text) if text.strip() else {}
        except urllib.error.HTTPError as exc:
            try:
                detail = exc.read(300).decode("utf-8", "replace")
            finally:
                exc.close()
            if exc.code in (401, 403):
                # Log the rejection with node name only; never token values.
                print(
                    "locaility: node '%s' rejected %s (HTTP %d)" % (self.name, path, exc.code),
                    file=sys.stderr,
                    flush=True,
                )
            raise RuntimeError("node '%s' HTTP %d: %s" % (self.name, exc.code, detail)) from exc
        except (urllib.error.URLError, OSError, ValueError) as exc:
            raise RuntimeError("node '%s' error: %s" % (self.name, exc)) from exc
        # Mutual identity verification: reject workers that do not echo the
        # configured node_id (header or body). Never log token values.
        body_id = parsed.get("node_id") if isinstance(parsed, dict) else None
        try:
            verify_worker_identity(self.node_id, header_id, body_id, self.name)
        except ValueError as exc:
            print("locaility: %s" % exc, file=sys.stderr, flush=True)
            raise RuntimeError(str(exc)) from exc
        return parsed

    def health(self) -> Dict[str, Any]:
        return self.request("/health", timeout=5.0)

    def hardware(self) -> Dict[str, Any]:
        return self.request("/hardware", timeout=10.0)

    def slots(self) -> Dict[str, Any]:
        return self.request("/slots", timeout=10.0)

    def load(
        self,
        model: str,
        slot: str,
        model_spec: Optional[Dict[str, Any]] = None,
        slot_spec_data: Optional[Dict[str, Any]] = None,
    ) -> Dict[str, Any]:
        payload: Dict[str, Any] = {"model": model, "slot": slot}
        if model_spec:
            payload["model_spec"] = model_spec
        if slot_spec_data:
            payload["slot_spec"] = slot_spec_data
        return self.request("/load", data=payload)

    def unload(self, model: Optional[str], slot: Optional[str]) -> Dict[str, Any]:
        return self.request("/unload", data={"model": model, "slot": slot}, timeout=120.0)

    def down(self) -> Dict[str, Any]:
        return self.request("/down", data={}, timeout=120.0)


def plan_cluster(
    node_infos: Dict[str, Dict[str, Any]],
    context: int = planner.DEFAULT_CONTEXT,
    node_layouts: Optional[Dict[str, str]] = None,
) -> Dict[str, Any]:
    """Build a combined slot list across multiple detected nodes.

    ``node_infos`` maps node name (e.g. 'local', 'workstation', 'mac') to a
    ``hardware.detect()``-shaped dict. Returns ``{slots, nodes, slot_count,
    total_memory_gib}``.
    """
    node_layouts = node_layouts or {}
    all_slots: List[Dict[str, Any]] = []
    node_summary: Dict[str, Any] = {}
    slot_idx = 1

    for node_name, info in node_infos.items():
        options = planner.plan_layouts(info, context=context)
        if not options:
            continue
        wanted = node_layouts.get(node_name)
        if wanted:
            option = planner.choose_layout(options, wanted)
        else:
            option = next((o for o in options if o.get("recommended")), options[0])
        built = planner.build_slots(option)
        for slot in built:
            slot["name"] = "slot{}".format(slot_idx)
            slot["node"] = node_name
            slot["runtime"] = option["runtime"]
            all_slots.append(slot)
            slot_idx += 1
        node_summary[node_name] = {
            "profile": option["profile"],
            "runtime": option["runtime"],
            "layout_id": option["id"],
            "slots": len(built),
            "memory_gib": round(sum(float(s["memory_gib"]) for s in built), 1),
        }

    return {
        "slots": all_slots,
        "nodes": node_summary,
        "slot_count": len(all_slots),
        "total_memory_gib": round(sum(float(s["memory_gib"]) for s in all_slots), 1),
    }
