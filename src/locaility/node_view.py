# src/locaility/node_view.py
"""The shared node-view payload for the dashboard Nodes card and
GET /admin/nodes (issue #33): a compact `host` summary for the local
gateway plus one enriched entry per remote worker node. Secret material
never appears in the payload: only booleans that say whether a node's
signing key or token env var is configured, never their values.

Python reference mirror of gateway/src/node_view.rs. Standard library
only, Python 3.9 compatible.
"""

import math
import os
from typing import Any, Dict, List, Set, Tuple

try:
    from . import node_agent, node_discovery, nodes, sched_nodes
except ImportError:  # pragma: no cover - fallback for flat-module execution
    import node_agent, node_discovery, nodes, sched_nodes  # type: ignore


def classify_transport(url: str) -> str:
    """Classify a node URL's transport for the security badge: "https" for
    any https:// URL (case-insensitive), "http-loopback" for http:// on a
    loopback host, and "http" for everything else (plaintext off-host)."""
    lower = url.lower()
    if lower.startswith("https://"):
        return "https"
    if lower.startswith("http://"):
        # Host part of the authority: up to the first path/query/fragment
        # separator, then strip the port (or the brackets around IPv6).
        rest = lower[len("http://"):]
        authority = rest.split("/", 1)[0].split("?", 1)[0].split("#", 1)[0]
        if authority.startswith("["):
            host = authority[1:].split("]", 1)[0]
        else:
            host = authority.split(":", 1)[0]
        if node_agent.is_loopback_host(host):
            return "http-loopback"
    return "http"


def node_has_signing_key(node: Dict[str, Any]) -> bool:
    """True when the node's HMAC signing key (or the fallback bearer token)
    env var is set and parses to at least one token. Reads the env value
    only to decide; never returns or logs token material."""
    var = (node.get("signing_key_env") or "").strip()
    if not var:
        var = node.get("token_env") or ""
    return bool(node_agent.parse_tokens(os.environ.get(var, "")))


def round_1(v: float) -> float:
    """Round to one decimal place so GiB sums stay readable in the payload.
    Half away from zero, matching Rust f64::round (Python's built-in round
    is banker's rounding)."""
    scaled = v * 10.0
    if scaled < 0:
        return -_round_half_away(math, -scaled) / 10.0
    return _round_half_away(math, scaled) / 10.0


def _round_half_away(math, x: float) -> float:
    """Round a non-negative float half away from zero (Rust f64::round)."""
    floor = math.floor(x)
    return floor + 1.0 if x - floor >= 0.5 else floor


def slot_rollup(
    slots: List[Dict[str, Any]], node_name: str
) -> Tuple[List[str], float, int, int, List[str]]:
    """Roll up the scheduler slot entries that belong to one node: the slot
    names, total memory in GiB (one decimal), total max concurrency, total
    in-flight requests, and the sorted unique loaded model names. A slot
    with no "node" key counts as "local"."""
    names: List[str] = []
    memory = 0.0
    concurrency = 0
    in_flight = 0
    models: Set[str] = set()
    for slot in slots:
        if not isinstance(slot, dict):
            continue
        # A slot with no "node" key (or a non-string value) counts as
        # "local", matching Rust slot["node"].as_str().unwrap_or("local").
        owner = slot.get("node")
        if not isinstance(owner, str):
            owner = "local"
        if owner != node_name:
            continue
        name = slot.get("name")
        if isinstance(name, str):
            names.append(name)
        mem = slot.get("memory_gib")
        if isinstance(mem, (int, float)) and not isinstance(mem, bool):
            memory += float(mem)
        conc = slot.get("max_concurrency")
        if isinstance(conc, int) and not isinstance(conc, bool) and conc > 0:
            concurrency += conc
        inflight = slot.get("in_flight")
        if isinstance(inflight, int) and not isinstance(inflight, bool) and inflight > 0:
            in_flight += inflight
        model = slot.get("model")
        if isinstance(model, str):
            models.add(model)
    return (names, round_1(memory), concurrency, in_flight, sorted(models))


def _admin_token_required(cfg: Dict[str, Any]) -> bool:
    """True when an admin token is configured (gateway.admin_token_env is
    set and non-empty). Mirrors admin::token_required in gateway/src/admin.rs."""
    gw = cfg.get("gateway") or {}
    env_name = gw.get("admin_token_env") or "LOCAILITY_ADMIN_TOKEN"
    return bool((os.environ.get(env_name) or "").strip())


def build_nodes_payload(
    server: Any,
) -> Tuple[Dict[str, Any], List[Dict[str, Any]]]:
    """Build the shared payload for GET /admin/nodes and the dashboard
    snapshot: `(host, entries)` where `host` is the local gateway summary
    and `entries` are the remote worker entries from the health monitor,
    enriched with the routing metadata, slot allowance, transport, and
    security badges. The health monitor's own keys (url, state, failures,
    last_error, slots, ...) are preserved untouched."""
    cfg = server.cfg
    gw = cfg.get("gateway") or {}
    host = gw.get("host") or "127.0.0.1"
    port = gw.get("port") or 18765
    discovery_mode = (cfg.get("discovery") or {}).get("mode") or "static"
    nodes_cfg = cfg.get("nodes") or {}
    discovered = node_discovery.discovered_names(server)
    slots = server.scheduler.snapshot_slots()
    admin_auth = _admin_token_required(cfg)
    # IPv6 literals need brackets so the URL stays parseable.
    if ":" in host and not host.startswith("["):
        host_shown = "[%s]" % host
    else:
        host_shown = host
    host_slots, host_mem, host_conc, host_inflight, host_models = slot_rollup(
        slots, "local"
    )
    host_entry = {
        "name": "local",
        "role": "host",
        "state": "healthy",
        "url": "http://%s:%s" % (host_shown, port),
        "slots": host_slots,
        "memory_gib": host_mem,
        "max_concurrency": host_conc,
        "in_flight": host_inflight,
        "models": host_models,
        "admin_auth": admin_auth,
        "discovery_mode": discovery_mode,
    }
    entries = server.node_health.snapshot(server.scheduler.health_slot_pairs())
    # Normalized config entries (defaults filled) for the security badges;
    # the raw map keeps tags/weight/priority/enabled for the routing fields.
    normalized = nodes.normalize_nodes(cfg)
    for entry in entries:
        if not isinstance(entry, dict):
            continue
        name = entry.get("name") or ""
        entry["role"] = "worker"
        entry["source"] = "discovered" if name in discovered else "static"
        node = normalized.get(name)
        if node is not None:
            entry.update(sched_nodes.node_admin_fields(nodes_cfg, name))
            entry["signed"] = node_has_signing_key(node)
            entry["identity_pinned"] = bool((node.get("node_id") or "").strip())
        else:
            # A health entry without a config entry (pruned between probe
            # and render) reports no key and no pin rather than failing.
            entry["signed"] = False
            entry["identity_pinned"] = False
        _names, mem, conc, inflight, models = slot_rollup(slots, name)
        entry["memory_gib"] = mem
        entry["max_concurrency"] = conc
        entry["in_flight"] = inflight
        entry["models"] = models
        transport = classify_transport(entry.get("url") or "")
        entry["transport"] = transport
        # https means the certificate is verified, either against the system
        # trust store or the node's configured private CA bundle.
        entry["ca_verified"] = transport == "https"
    return (host_entry, entries)