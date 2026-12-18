# src/locaility/nodes.py
"""Remote node configuration, HTTP client, and multi-node cluster planner.

Standard library only, Python 3.9+ compatible.
"""

import json
import os
import urllib.error
import urllib.request
from typing import Any, Dict, List, Optional

from . import planner

DEFAULT_NODE_PORT = 18770
DEFAULT_TOKEN_ENV = "LOCAILITY_NODE_TOKEN"
DEFAULT_TIMEOUT_S = 900.0


def normalize_nodes(cfg: Dict[str, Any]) -> Dict[str, Dict[str, Any]]:
    """Return {name: {name, url, token_env, timeout_s}} from cfg['nodes']."""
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
        out[str(name)] = {
            "name": str(name),
            "url": url,
            "token_env": str(spec.get("token_env") or DEFAULT_TOKEN_ENV),
            "timeout_s": float(spec.get("timeout_s") or DEFAULT_TIMEOUT_S),
        }
    return out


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

    def headers(self) -> Dict[str, str]:
        hdrs = {"Content-Type": "application/json"}
        token = os.environ.get(self.token_env)
        if token:
            hdrs["Authorization"] = "Bearer " + token
        return hdrs

    def request(
        self,
        path: str,
        data: Optional[Dict[str, Any]] = None,
        timeout: Optional[float] = None,
    ) -> Dict[str, Any]:
        body = None if data is None else json.dumps(data).encode("utf-8")
        req = urllib.request.Request(
            self.url + path,
            data=body,
            method="GET" if data is None else "POST",
            headers=self.headers(),
        )
        try:
            with urllib.request.urlopen(req, timeout=timeout or self.timeout_s) as resp:
                text = resp.read().decode("utf-8", "replace")
            return json.loads(text) if text.strip() else {}
        except urllib.error.HTTPError as exc:
            detail = exc.read(300).decode("utf-8", "replace")
            raise RuntimeError("node '%s' HTTP %d: %s" % (self.name, exc.code, detail)) from exc
        except (urllib.error.URLError, OSError, ValueError) as exc:
            raise RuntimeError("node '%s' error: %s" % (self.name, exc)) from exc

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
