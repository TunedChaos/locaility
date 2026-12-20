# src/locaility/sched_nodes.py
"""Node routing metadata and load-aware ranking helpers for the Python
backup gateway (issue #1: distribute load across nodes on separate machines).

Python mirror of gateway/src/sched_nodes.rs. Per-node routing metadata
(weight, priority) is mirrored into the scheduler so ranking never re-reads
the config under the slot lock. Weighted dispatch ranks candidate slots by
the slot's weighted load ratio (slot in-flight divided by max_concurrency *
node weight, 0 or negative weights treated as 1.0), then node priority, then
slot in-flight count. Replica placement policies ("spread" default, "pack",
"prefer_local") decide which node receives a new replica when a model scales
out. Single-node and loopback installs keep their exact old behavior: one
node means every ratio and policy key ties, so the old smallest-memory /
least-in-flight tie-breakers decide.

Tokens, signing keys, and signatures are never logged or echoed."""

from typing import Any, Dict, Iterable, List, Set, Tuple


def effective_weight(weight):
    # type: (Any) -> float
    """Weight <= 0 falls back to 1.0 so a missing or bogus value never
    starves a node of work."""
    if isinstance(weight, bool) or not isinstance(weight, (int, float)):
        return 1.0
    return float(weight) if float(weight) > 0.0 else 1.0


def _int_field(value, default):
    # type: (Any, int) -> int
    if isinstance(value, bool) or not isinstance(value, int):
        return default
    return value


def _float_field(value, default):
    # type: (Any, float) -> float
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return default
    return float(value)


def node_routing_map(nodes_cfg):
    # type: (Dict[str, Any]) -> Dict[str, Dict[str, Any]]
    """Build the routing map {name: {weight, priority}} from the raw config
    "nodes" map. Non-dict entries are skipped (mirrors normalize_nodes'
    tolerance for malformed entries)."""
    routing = {}  # type: Dict[str, Dict[str, Any]]
    for name, entry in (nodes_cfg or {}).items():
        if not isinstance(entry, dict):
            continue
        routing[name] = {
            "weight": _float_field(entry.get("weight"), 1.0),
            "priority": _int_field(entry.get("priority"), 0),
        }
    return routing


def node_tags(nodes_cfg, node):
    # type: (Dict[str, Any], str) -> List[str]
    """The configured tags of one node; empty when the node is unknown or has
    none. Backs "tag:<tag>" pins."""
    entry = (nodes_cfg or {}).get(node)
    if not isinstance(entry, dict):
        return []
    tags = entry.get("tags")
    if not isinstance(tags, list):
        return []
    return [t for t in tags if isinstance(t, str)]


def sync_node_meta(cfg):
    # type: (Dict[str, Any]) -> Tuple[Dict[str, Dict[str, Any]], Set[str]]
    """Build (node_routing, disabled_nodes) from the live config. Reads the
    raw "nodes" map (not nodes.normalize_nodes, which drops tags, weight,
    priority, and enabled). Called at construction, after /admin/reload, and
    after discovery so weight, priority, tags, and enabled changes take
    effect without a restart."""
    nodes_cfg = cfg.get("nodes") or {}
    routing = node_routing_map(nodes_cfg)
    disabled = set()  # type: Set[str]
    for name, entry in nodes_cfg.items():
        if not isinstance(entry, dict):
            continue
        enabled = entry.get("enabled", True)
        if not isinstance(enabled, bool):
            enabled = True
        if not enabled:
            disabled.add(name)
    return routing, disabled


def node_admin_fields(nodes_cfg, name):
    # type: (Dict[str, Any], str) -> Dict[str, Any]
    """The routing fields GET /admin/nodes adds to a health snapshot entry
    (issue #1): tags, weight, priority, enabled, with config defaults for
    missing fields. Empty when the node is not configured."""
    entry = (nodes_cfg or {}).get(name)
    if not isinstance(entry, dict):
        return {}
    tags = entry.get("tags")
    return {
        "tags": [t for t in tags if isinstance(t, str)] if isinstance(tags, list) else [],
        "weight": _float_field(entry.get("weight"), 1.0),
        "priority": _int_field(entry.get("priority"), 0),
        "enabled": entry.get("enabled", True)
        if isinstance(entry.get("enabled", True), bool)
        else True,
    }


def node_load(slots, node):
    # type: (Iterable[Dict[str, Any]], str) -> float
    """Total in-flight requests on one node."""
    return float(sum(int(s.get("in_flight", 0)) for s in slots if s.get("node") == node))


def load_ratio(node_routing, slots, node):
    # type: (Dict[str, Dict[str, Any]], Iterable[Dict[str, Any]], str) -> float
    """Weighted load ratio of a node: total in-flight divided by weight.
    Unknown nodes get the neutral weight 1.0."""
    routing = node_routing.get(node)
    weight = effective_weight(routing["weight"]) if routing else 1.0
    return node_load(slots, node) / weight


def dispatch_rank(node_routing, slot):
    # type: (Dict[str, Dict[str, Any]], Dict[str, Any]) -> Tuple[float, int]
    """Dispatch rank of one candidate slot (issue #1); lower sorts first. The
    slot's weighted load ratio comes first (in-flight divided by max_concurrency
    * node weight), then the node priority negated so higher priority wins
    ties. Slot in-flight count and slot order stay as the later tie-breakers in
    the caller's sort key, which keeps single-node behavior identical to the
    old least-in-flight rule."""
    routing = node_routing.get(slot.get("node"))
    weight = effective_weight(routing["weight"]) if routing else 1.0
    priority = _int_field(routing["priority"] if routing else 0, 0)
    try:
        max_conc = max(1, int(slot.get("max_concurrency") or 1))
    except (TypeError, ValueError):
        max_conc = 1
    in_flight = float(slot.get("in_flight", 0))
    return (in_flight / (max_conc * weight), -priority)


def node_has_replica(slots, model, node):
    # type: (Iterable[Dict[str, Any]], str, str) -> bool
    """True when the node already runs a replica of the model (a Ready or
    Loading slot carrying it). A different model's Ready slot does not count."""
    for s in slots:
        if (
            s.get("node") == node
            and s.get("model") == model
            and s.get("state") in ("ready", "loading")
        ):
            return True
    return False


def replica_rank(node_routing, slots, policy, model, slot):
    # type: (Dict[str, Dict[str, Any]], Iterable[Dict[str, Any]], str, str, Dict[str, Any]) -> Tuple[Any, float, float]
    """Replica placement sort key (issue #1); lower sorts first. `policy` is
    the model's replica_policy:
    - "spread" (default): prefer nodes without an existing replica, then the
      least loaded node.
    - "pack": prefer the node that already runs a replica, then the least
      loaded node.
    - "prefer_local": prefer the local node, then the least loaded node.

    Unknown policy strings fall back to spread. The node load ratio, then
    memory size, are the final tie-breakers (mirroring replica_rank in
    gateway/src/sched_nodes.rs: remaining ties keep slot order), so
    single-node installs keep the old smallest-memory choice."""
    node = slot.get("node")
    has_replica = node_has_replica(slots, model, node)
    if policy == "pack":
        first = 0 if has_replica else 1
    elif policy == "prefer_local":
        first = 0 if node == "local" else 1
    else:  # spread (default and unknown-policy fallback)
        first = 1 if has_replica else 0
    try:
        mem = float(slot.get("memory_gib", 0))
    except (TypeError, ValueError):
        mem = 0.0
    return (first, load_ratio(node_routing, slots, node), mem)