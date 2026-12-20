# src/locaility/node_discovery.py
"""Node discovery for the Python backup gateway (issue #1: distribute load
across nodes on separate machines).

Instead of hard-coding machine names, the coordinator learns about nodes
from a JSON file or an environment variable. Sources accept
``{"nodes": {name: NodeConfig}}`` or a bare array of ``{name, ...}``
entries; static config entries win on name collision. Discovered nodes
merge into the live config's "nodes" map, so the scheduler, health monitor,
and controller all see them without further plumbing. Seeds are probed for
liveness through the same ``node_health.probe_node`` path the health monitor
uses. ``refresh_s`` drives an optional background re-merge.

Mirrors gateway/src/node_discovery.rs: same error strings, same merge
precedence, same probe semantics. Tokens, signing keys, and signatures are
never logged or echoed.
"""

import json
import os
import sys
import threading
from typing import Any, Dict, List, Optional, Set, Tuple

from . import events as events_mod, node_health
from .nodes import normalize_nodes

#: Smallest accepted refresh interval (mirrors the Rust 0.25s floor).
MIN_REFRESH_S = 0.25

#: NodeConfig defaults from gateway/src/config.rs.
DEFAULT_TOKEN_ENV = "LOCAILITY_NODE_TOKEN"
DEFAULT_TIMEOUT_S = 900.0
DEFAULT_WEIGHT = 1.0


class DiscoveryOutcome(object):
    """What one discovery run did. Reported by POST /admin/nodes/discover
    and logged (names only, never node credentials)."""

    def __init__(self, mode, added, overridden, total_nodes):
        # type: (str, List[str], List[str], int) -> None
        self.mode = mode
        self.added = added
        self.overridden = overridden
        self.total_nodes = total_nodes

    def to_json(self):
        # type: () -> Dict[str, Any]
        return {
            "mode": self.mode,
            "added": self.added,
            "overridden": self.overridden,
            "total_nodes": self.total_nodes,
        }


def _to_float(field, value):
    # type: (str, Any) -> float
    if isinstance(value, bool) or not isinstance(value, (int, float, str)):
        raise ValueError('"%s" must be a number' % field)
    try:
        return float(value)
    except (TypeError, ValueError):
        raise ValueError('"%s" must be a number' % field)


def _to_str(field, value, required=False):
    # type: (str, Any, bool) -> Optional[str]
    if value is None:
        if required:
            raise ValueError('missing required field "%s"' % field)
        return None
    if not isinstance(value, str):
        raise ValueError('"%s" must be a string' % field)
    return value


def _to_bool(field, value):
    # type: (str, Any) -> bool
    if not isinstance(value, bool):
        raise ValueError('"%s" must be a boolean' % field)
    return value


def parse_node_entry(name, entry):
    # type: (str, Any) -> Dict[str, Any]
    """Validate one node entry and fill every NodeConfig default (mirrors
    serde defaults in gateway/src/config.rs). Raises ValueError with the
    bare inner message; callers add the "node '<name>': ..." prefix."""
    if not isinstance(entry, dict):
        raise ValueError("entry must be an object")
    url = _to_str("url", entry.get("url"), required=True)
    if not url or not url.strip():
        raise ValueError('"url" must be a non-empty string')
    tags = entry.get("tags") or []
    if not isinstance(tags, list) or any(not isinstance(t, str) for t in tags):
        raise ValueError('"tags" must be an array of strings')
    priority = entry.get("priority", 0)
    if isinstance(priority, bool) or not isinstance(priority, int):
        raise ValueError('"priority" must be an integer')
    return {
        "name": name,
        "url": url.strip().rstrip("/"),
        "token_env": _to_str("token_env", entry.get("token_env")) or DEFAULT_TOKEN_ENV,
        "timeout_s": _to_float("timeout_s", entry.get("timeout_s") or DEFAULT_TIMEOUT_S),
        "node_id": _to_str("node_id", entry.get("node_id")),
        "allow_plaintext": _to_bool("allow_plaintext", entry.get("allow_plaintext", False)),
        "ca_cert": _to_str("ca_cert", entry.get("ca_cert")),
        "signing_key_env": _to_str("signing_key_env", entry.get("signing_key_env")),
        "tags": list(tags),
        "weight": _to_float("weight", entry.get("weight") or DEFAULT_WEIGHT),
        "priority": priority,
        "enabled": _to_bool("enabled", entry.get("enabled", True)),
    }


def parse_node_entries(document):
    # type: (Any) -> Dict[str, Dict[str, Any]]
    """Parse a discovery document: {"nodes": {name: cfg}} or a bare array of
    {name, ...} entries. Raises ValueError on anything else, mirroring
    gateway/src/node_discovery.rs error strings."""
    if isinstance(document, dict) and "nodes" in document:
        nodes = document["nodes"]
        if not isinstance(nodes, dict):
            raise ValueError('discovery "nodes" must be an object')
        out = {}
        for name in sorted(nodes):
            entry = nodes[name]
            try:
                out[name] = parse_node_entry(name, entry)
            except ValueError as exc:
                raise ValueError("node '%s': %s" % (name, exc))
        return out
    if isinstance(document, list):
        out = {}
        for i, entry in enumerate(document):
            if not isinstance(entry, dict):
                raise ValueError("discovery entry %d must be an object" % i)
            name = entry.get("name")
            if not isinstance(name, str) or not name:
                raise ValueError('discovery entry %d is missing "name"' % i)
            try:
                out[name] = parse_node_entry(name, entry)
            except ValueError as exc:
                raise ValueError("node '%s': %s" % (name, exc))
        return out
    raise ValueError(
        'discovery document must be {"nodes": {...}} or an array of {name, ...} entries'
    )


def load_file_nodes(path):
    # type: (str) -> Dict[str, Dict[str, Any]]
    """Read and parse a discovery JSON file. Raises ValueError on I/O or
    parse errors, mirroring node_discovery.rs error strings."""
    try:
        with open(path, "r", encoding="utf-8") as handle:
            text = handle.read()
    except OSError as exc:
        raise ValueError("cannot read discovery file '%s': %s" % (path, exc))
    try:
        document = json.loads(text)
    except json.JSONDecodeError as exc:
        raise ValueError("discovery file '%s' is not valid JSON: %s" % (path, exc))
    return parse_node_entries(document)


def parse_env_nodes(env_var):
    # type: (str) -> Dict[str, Dict[str, Any]]
    """Read and parse discovery nodes from an environment variable holding
    JSON. Raises ValueError when unset or malformed, mirroring Rust."""
    raw = os.environ.get(env_var)
    if raw is None:
        raise ValueError("env var '%s' is not set" % env_var)
    try:
        document = json.loads(raw)
    except json.JSONDecodeError as exc:
        raise ValueError("env var '%s' is not valid JSON: %s" % (env_var, exc))
    return parse_node_entries(document)


def discover_from_config(cfg):
    # type: (Dict[str, Any]) -> Dict[str, Dict[str, Any]]
    """Resolve the discovery source into a node map. Mode "static" returns
    an empty map; unknown modes and missing config raise ValueError so
    misconfiguration is loud."""
    discovery = cfg.get("discovery") or {}
    mode = discovery.get("mode") or "static"
    if mode == "static":
        return {}
    if mode == "file":
        path = discovery.get("file")
        if not path:
            raise ValueError('discovery.mode is "file" but discovery.file is unset')
        return load_file_nodes(path)
    if mode == "env":
        env_var = discovery.get("env_var")
        if not env_var:
            raise ValueError('discovery.mode is "env" but discovery.env_var is unset')
        return parse_env_nodes(env_var)
    raise ValueError(
        'unknown discovery.mode "%s" (expected "static", "file", or "env")' % mode
    )


def merge_nodes(static_nodes, discovered):
    # type: (Dict[str, Any], Dict[str, Dict[str, Any]]) -> Tuple[Dict[str, Any], List[str], List[str]]
    """Merge discovered nodes into a copy of the static map. Static entries
    win on name collision (the discovered entry is dropped, not swapped in).
    Returns (merged, added, overridden), names in sorted order like the Rust
    BTreeMap iteration."""
    merged = dict(static_nodes)
    added = []
    overridden = []
    for name in sorted(discovered):
        if name in static_nodes:
            overridden.append(name)
            continue
        merged[name] = discovered[name]
        added.append(name)
    # A Python dict keeps insertion order, so sort the merged map to match
    # Rust's BTreeMap iteration (static entries would otherwise come first).
    return dict(sorted(merged.items())), added, overridden


def discover_into(server, events=None):
    # type: (Any, Optional[Any]) -> Dict[str, Any]
    """Run one discovery pass: read the source, merge into the live config's
    "nodes" map, refresh the scheduler's node routing and the health monitor,
    and record which nodes were discovered (for the source label in
    /admin/nodes). Raises ValueError on a broken source; callers decide
    whether that is a 400 (POST /admin/nodes/discover) or a log line
    (startup, refresh loop). Seeds are not probed here; see probe_seeds.
    ``events`` (default: the server's bus) announces node.discovered."""
    cfg = server.cfg
    mode = (cfg.get("discovery") or {}).get("mode") or "static"
    discovered = discover_from_config(cfg)
    merged, added, overridden = merge_nodes(cfg.get("nodes") or {}, discovered)
    cfg["nodes"] = merged
    server.discovered_nodes = set(added)
    scheduler = getattr(server, "scheduler", None)
    if scheduler is not None:
        scheduler.sync_node_meta()
    monitor = getattr(server, "node_health", None)
    if monitor is not None:
        monitor.sync_config(cfg)
    if events is None:
        events = getattr(server, "events", None)
    for name in added:  # issue #34: announce each newly discovered node
        node_health.emit_node_event(events, events_mod.NODE_DISCOVERED, name)
    outcome = DiscoveryOutcome(mode, added, overridden, len(merged))
    return outcome.to_json()


def _match_seed(node_map, seed):
    # type: (Dict[str, Dict[str, Any]], str) -> Optional[str]
    """Match a seed to a node by name or URL (trailing slashes trimmed)."""
    if seed in node_map:
        return seed
    target = seed.rstrip("/")
    for name, node in node_map.items():
        url = node.get("url") or ""
        if url and url.rstrip("/") == target:
            return name
    return None


def probe_seeds(server, events=None):
    # type: (Any, Optional[Any]) -> List[Dict[str, Any]]
    """Probe each configured seed for liveness so the coordinator knows which
    nodes are alive before routing work to them. A seed matches a node by
    name or URL (trailing slashes trimmed); unmatched seeds are reported
    without probing. Results feed the health monitor's failure counters with
    the configured threshold, exactly like a background probe cycle, and
    down/up transitions drive the scheduler's failover state. Returns one
    {"seed", "node", "ok", "error"} dict per seed. ``events`` (default: the
    server's bus) announces node.down/node.up transitions."""
    cfg = server.cfg
    seeds = (cfg.get("discovery") or {}).get("seeds") or []
    gw = cfg.get("gateway") or {}
    timeout_s = float(gw.get("node_health_timeout_s", 3.0) or 3.0)
    threshold = int(gw.get("node_failure_threshold", 2) or 0)
    monitor = getattr(server, "node_health", None)
    scheduler = getattr(server, "scheduler", None)
    if events is None:
        events = getattr(server, "events", None)
    results = []  # type: List[Dict[str, Any]]
    if monitor is None:
        return results
    node_map = normalize_nodes(cfg)
    for seed in seeds:
        result = {"seed": seed, "node": None, "ok": False, "error": None}
        name = _match_seed(node_map, seed)
        if name is None:
            result["error"] = "no configured node matches this seed"
            results.append(result)
            continue
        result["node"] = name
        node = node_map.get(name) or {}
        monitor.ensure_node(name, node.get("url", ""))
        try:
            node_health.probe_node(name, node, timeout_s)
        except (RuntimeError, ValueError) as exc:
            result["error"] = str(exc)
            if monitor.record_probe_failure(name, str(exc), threshold):
                if scheduler is not None:
                    scheduler.mark_node_down(name)
                node_health.emit_node_event(  # issue #34
                    events, events_mod.NODE_DOWN, name, {"reason": str(exc)})
            results.append(result)
            continue
        if monitor.record_probe_ok(name):
            if scheduler is not None:
                scheduler.mark_node_up(name)
            node_health.emit_node_event(  # issue #34
                events, events_mod.NODE_UP, name)
        result["ok"] = True
        results.append(result)
    return results


def run_startup(server):
    # type: (Any) -> None
    """Startup discovery: when discovery.mode is not "static", merge
    discovered nodes into the live config before the first request is served.
    Static mode is a no-op, so single-machine installs are untouched.
    Best-effort: a broken discovery source is logged and the static config
    keeps serving."""
    cfg = server.cfg
    mode = (cfg.get("discovery") or {}).get("mode") or "static"
    if mode == "static":
        return
    try:
        outcome = discover_into(server)
    except ValueError as exc:
        sys.stderr.write("locaility-gateway: node discovery failed: %s\n" % exc)
        return
    if outcome["added"]:
        sys.stderr.write(
            "locaility-gateway: discovery (mode %s) added node(s): %s\n"
            % (mode, ", ".join(outcome["added"]))
        )


def discovered_names(server):
    # type: (Any) -> Set[str]
    """The discovered-node set of the server, for the /admin/nodes source
    label. Copied so callers never hold server state across requests."""
    return set(getattr(server, "discovered_nodes", None) or ())


class DiscoveryRefreshLoop(threading.Thread):
    """Background discovery refresh (discovery.refresh_s > 0): re-runs
    discover_into on an interval so nodes added to the source file or env var
    are picked up without a manual /admin/nodes/discover. Mirrors
    node_health.NodeHealthLoop: daemon thread, stop() sets an event, errors
    are logged and never fatal, config re-read each cycle."""

    def __init__(self, server):
        # type: (Any) -> None
        super().__init__(daemon=True, name="locaility-discovery-refresh")
        self._server = server
        self.stop_event = threading.Event()

    def stop(self):
        # type: () -> None
        self.stop_event.set()

    def run(self):
        # type: () -> None
        while not self.stop_event.is_set():
            cfg = self._server.cfg
            interval_s = float((cfg.get("discovery") or {}).get("refresh_s") or 0)
            self.stop_event.wait(max(MIN_REFRESH_S, interval_s))
            if self.stop_event.is_set():
                break
            try:
                outcome = discover_into(self._server)
            except ValueError as exc:
                sys.stderr.write(
                    "locaility-gateway: discovery refresh failed: %s\n" % exc
                )
                continue
            if outcome["added"]:
                sys.stderr.write(
                    "locaility-gateway: discovery refresh added node(s): %s\n"
                    % ", ".join(outcome["added"])
                )