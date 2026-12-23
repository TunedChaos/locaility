# src/locaility/gateway.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Reference prototype of the locaility gateway.

This is a thin, single-file reference implementation of the gateway
specification in docs/gateway-spec.md. It is intentionally small and
readable; the production gateway is planned as a Rust single binary in
gateway/. Both implementations must pass the same black-box suite in
tests/test_gateway_http.py.

Storage follows the spec split: the queue, in-flight counts, and slot
assignments live only in memory; finished request records go to SQLite
(src/locaility/usage_db.py, same pragmas as the planned Rust gateway).

Run with:  python3 -m locaility.gateway --config config.json [--state-dir DIR]
"""

import argparse
import collections
import datetime
import hmac
import http.client
import json
import os
import re
import signal
import socket
import socketserver
import sys
import threading
import time
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

try:
    from . import events as events_mod
    from . import events_http, live, node_discovery, node_health, protocols
    from . import http_security, node_view, sanitize, sched_nodes, secrets
    from . import selector, slots as slotmod
    from .task_holds import TaskHoldConfig, TaskHolds, TaskRequest
except ImportError:
    import events as events_mod  # type: ignore
    import events_http, live, node_discovery, node_health, protocols  # type: ignore
    import http_security, node_view, sanitize, sched_nodes, secrets  # type: ignore
    import selector, slots as slotmod  # type: ignore
    from task_holds import TaskHoldConfig, TaskHolds, TaskRequest  # type: ignore

VERSION = "0.6.57"

PROXY_PATHS = ("/v1/chat/completions", "/v1/completions", "/v1/embeddings")

GATEWAY_DEFAULTS = {
    "host": "127.0.0.1",
    "port": 18765,
    "queue_timeout_s": 600,
    "max_queue": 64,
    "load_timeout_s": 600,
    "admin_token_env": "LOCAILITY_ADMIN_TOKEN",
    "allow_insecure_lan": False,
    "forward_auth": False,
    # Issue #53: strict Host allowlist for the HTTP surface (loopback, the
    # bind host, and exact entries; wildcards are not accepted) and the
    # webhook/callback target allowlist (exact or *.example.com).
    "allowed_hosts": [],
    "webhook_allowed_hosts": [],
    "secret_guard": "redact",
    # Issue #40: strip foreign provider reasoning/thought signature material
    # from proxied request bodies before forwarding; false forwards unchanged.
    # Mirrors gateway.sanitize_thought_signatures in gateway/src/config.rs.
    "sanitize_thought_signatures": True,
    "idle_timeout_s": 900,
    "idle_check_interval_s": 30,
    # Task holds (issue #16): expiry windows and the fix-round cap, matching
    # the task_* keys in gateway/src/config.rs.
    "task_hold_expiry_s": 1800,
    "task_crash_grace_s": 60,
    "task_heartbeat_expiry_s": 120,
    "task_queue_reconnect_grace_s": 300,
    "max_fix_rounds": 5,
    # Node health and failover (issue #2): probe interval, probe timeout,
    # and consecutive failures before a node is marked down, matching the
    # node_health_* / node_failure_threshold keys in gateway/src/config.rs.
    "node_health_interval_s": 5.0,
    "node_health_timeout_s": 3.0,
    "node_failure_threshold": 2,
    # Event bus plumbing (issue #34): Unix socket path for local NDJSON event
    # consumers ("none" disables), the coordinator event URL for node-style
    # pushes, and the worker credential env var names accepted on
    # /admin/nodes/events.
    "event_socket": None,
    "coordinator_event_url": "",
    "worker_token_env": "LOCAILITY_NODE_TOKEN",
    "worker_signing_key_env": "LOCAILITY_NODE_SIGNING_KEY",
}


# ---------------------------------------------------------------------------
# Errors (spec 3.1)
# ---------------------------------------------------------------------------


class GatewayError(Exception):
    """Base class for errors the gateway itself produces."""

    status = 500
    code = "internal_error"
    retry_after = None

    def __init__(self, message):
        super().__init__(message)
        self.message = message

    def body(self):
        return {"error": {"message": self.message, "type": "gateway", "code": self.code}}


class QueueFull(GatewayError):
    status = 429
    code = "queue_full"
    retry_after = 1


class QueueTimeout(GatewayError):
    status = 503
    code = "queue_timeout"
    retry_after = 1


class LoadFailed(GatewayError):
    status = 502
    code = "backend_error"


class UnknownModel(GatewayError):
    status = 404
    code = "model_not_found"


class TooLarge(GatewayError):
    status = 413
    code = "model_too_large"


class NodeUnavailable(GatewayError):
    """A model fits only on nodes already marked down or disabled in config
    (issues #1 and #2). The request would only queue behind dead nodes until
    the timeout, so it fails immediately. Like the Rust gateway's
    node_unavailable error, the type is "server_error" rather than the base
    "gateway"."""

    status = 503
    code = "node_unavailable"

    def body(self):
        return {
            "error": {
                "message": self.message,
                "type": "server_error",
                "code": self.code,
            }
        }


# ---------------------------------------------------------------------------
# Config (spec 4)
# ---------------------------------------------------------------------------


def load_gateway_config(path):
    """Load the kit config and fill in gateway block defaults."""
    with open(path, "r", encoding="utf-8") as fh:
        cfg = json.load(fh)
    gateway = dict(GATEWAY_DEFAULTS)
    gateway.update(cfg.get("gateway") or {})
    cfg["gateway"] = gateway
    cfg.setdefault("runtime", "static")
    cfg.setdefault("slots", [])
    cfg.setdefault("models", {})
    cfg.setdefault("nodes", {})
    # Node discovery (issue #1): where the coordinator learns about nodes
    # beyond the static config. Mirrors DiscoveryConfig in
    # gateway/src/config.rs; mode "static" (the default) is a no-op, so
    # single-machine installs are untouched.
    discovery = cfg.get("discovery")
    if not isinstance(discovery, dict):
        discovery = {}
    cfg["discovery"] = {
        "mode": discovery.get("mode") or "static",
        "file": discovery.get("file"),
        "env_var": discovery.get("env_var"),
        "seeds": discovery.get("seeds") or [],
        "refresh_s": discovery.get("refresh_s") or 0.0,
    }
    # Event webhooks (issue #34): static hook registrations, top level like
    # nodes/discovery; anything non-list is ignored (the registry validates
    # each hook and rejects bad transports at add time).
    hooks = cfg.get("webhooks")
    cfg["webhooks"] = hooks if isinstance(hooks, list) else []
    # The dashboard block (issue #17): presentation-only settings, all optional.
    # live.py falls back to the loopback-host default when live_content is unset.
    cfg.setdefault("dashboard", {})
    if isinstance(cfg["models"], list):  # list form: [{"name": ..., ...}]
        cfg["models"] = {m["name"]: m for m in cfg["models"] if isinstance(m, dict) and m.get("name")}
    return cfg


def default_state_dir():
    """State directory: locaility.paths.state_dir() when available, else XDG."""
    try:
        from locaility import paths

        return str(paths.state_dir())
    except Exception:
        base = os.environ.get("XDG_DATA_HOME") or os.path.join(
            os.path.expanduser("~"), ".local", "share"
        )
        return os.path.join(base, "locaility")


def default_config_path():
    """Config path: locaility.paths.config_path() when available."""
    try:
        from locaility import paths

        return str(paths.config_path())
    except Exception:
        return os.path.join(default_state_dir(), "config.json")


# ---------------------------------------------------------------------------
# Controllers (spec 2)
# ---------------------------------------------------------------------------


class StaticController:
    """For runtime "static": models already run elsewhere, each has a url."""

    def __init__(self, cfg):
        self.cfg = cfg

    def load(self, model_name, slot):
        model = self.cfg["models"].get(model_name) or {}
        if model.get("fail_load"):
            raise RuntimeError("simulated load failure for model %r" % model_name)
        delay_ms = model.get("load_delay_ms", 0)
        if delay_ms:
            time.sleep(delay_ms / 1000.0)
        return model["url"]

    def unload(self, model_name, slot):
        return None

    def reset(self):
        return None

    def api_model(self, model_name):
        return model_name


class RuntimeController:
    """Drives local backends (via locaility.runtime) or remote locaility-node slots."""

    def __init__(self, cfg):
        self.cfg = cfg
        self._runtime = None
        self._remote_api_models = {}

    def runtime(self):
        if self._runtime is None:
            from locaility import paths, runtime

            rt_cfg = json.loads(json.dumps(self.cfg))  # private copy; models become a list
            self._runtime = runtime.get_runtime(paths.normalize_config(rt_cfg))
        return self._runtime

    def reset(self):
        self._runtime = None  # rebuilt from the new config on next use

    def _remote_client(self, slot_name):
        from locaility import nodes

        node_name = nodes.slot_node(self.cfg, slot_name)
        if node_name == "local":
            return None
        try:
            return nodes.NodeClient(nodes.resolve_node(self.cfg, node_name))
        except ValueError:
            raise RuntimeError("slot %r references unknown node %r" % (slot_name, node_name))

    def load(self, model_name, slot):
        client = self._remote_client(slot)
        if client is not None:
            from locaility import nodes

            res = client.load(
                model_name,
                slot,
                model_spec=nodes.model_spec_for(self.cfg, model_name),
                slot_spec_data=nodes.slot_spec(self.cfg, slot),
            )
            if res.get("api_model"):
                self._remote_api_models[model_name] = res["api_model"]
            return res["url"]
        return self.runtime().load_slot(model_name, slot)

    def unload(self, model_name, slot):
        client = self._remote_client(slot)
        if client is not None:
            client.unload(model_name, slot)
            return
        self.runtime().unload_slot(model_name, slot)

    def api_model(self, model_name):
        if model_name in self._remote_api_models:
            return self._remote_api_models[model_name]
        return self.runtime().api_model(model_name)


def make_controller(cfg):
    if cfg.get("runtime") == "static":
        return StaticController(cfg)
    return RuntimeController(cfg)


# ---------------------------------------------------------------------------
# Usage log (spec 6)
# ---------------------------------------------------------------------------


def utc_now_iso():
    return datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds")


class UsageLog:
    """Finished request records in the kit SQLite database (spec 6 and 7)."""

    def __init__(self, state_dir):
        from locaility import protocols, secrets, usage_db

        self._db = usage_db
        self._conn = usage_db.connect(state_dir)
        try:
            from locaility import history
            history.migrate(self._conn)
            self._history_sampler = history.Sampler(self)
            self._history_sampler.start()
        except Exception:
            pass  # history is optional; the gateway still serves requests

    def append(self, record):
        self._db.record(record, conn=self._conn)

    def append_cloud(self, record):
        """Record one cloud-side usage row (issue #18). Mirrors the Rust
        gateway's UsageDb::append_cloud."""
        self._db.record_cloud(record, conn=self._conn)

    def append_record(self, record):
        """Full recording path: successful local generations also get task
        rounds, ttft fallback and an effort_events row (parity with the Rust
        gateway's UsageDb::append_record). Skips, failures and embeddings
        insert plainly."""
        self._db.record_successful_local(record, self._conn)

    def report(self, since_epoch, group_by):
        since = None
        if since_epoch is not None:
            since = datetime.datetime.fromtimestamp(since_epoch, datetime.timezone.utc)
        return self._db.report(since=since, group_by=group_by, conn=self._conn)


def parse_since(value):
    """since is ISO 8601 or epoch seconds; returns epoch float or None."""
    if value in (None, ""):
        return None
    try:
        return float(value)
    except ValueError:
        pass
    text = str(value).replace("Z", "+00:00")
    try:
        dt = datetime.datetime.fromisoformat(text)
    except ValueError:
        return None
    if dt.tzinfo is None:
        dt = dt.replace(tzinfo=datetime.timezone.utc)
    return dt.timestamp()


def _day_key(ts):
    try:
        return str(ts)[:10]
    except (TypeError, ValueError):
        return "unknown"


# ---------------------------------------------------------------------------
# Scheduler (spec 5)
# ---------------------------------------------------------------------------


class Ticket:
    """One queued request waiting for a slot."""

    __slots__ = ("model", "arrival", "error", "task")

    def __init__(self, model, task=None):
        self.model = model
        self.arrival = time.monotonic()
        self.error = None
        self.task = task  # TaskRequest when the client sent X-LOCAILITY-Task*

    def task_id(self):
        return self.task.id if self.task is not None else None


def _parse_task_headers(headers):
    """Build a TaskRequest from the X-LOCAILITY-Task* headers (issue #16).

    Returns None when the request carries no task id. The id is trimmed and
    capped at 128 chars; the pid, steps count, and step marker are optional
    integers and stay None when absent or unparseable."""
    raw_task = headers.get("X-LOCAILITY-Task")
    if not raw_task:
        return None
    task_id = raw_task.strip()[:128]
    if not task_id:
        return None

    def _int(name):
        raw = headers.get(name)
        if not raw:
            return None
        try:
            return int(str(raw).strip())
        except ValueError:
            return None

    return TaskRequest(
        id=task_id,
        pid=_int("X-LOCAILITY-Task-Pid"),
        steps_declared=_int("X-LOCAILITY-Task-Steps"),
        step=_int("X-LOCAILITY-Task-Step"),
        host=socket.gethostname(),
    )


class Scheduler(node_health.SchedulerFailover):
    """Slot states and per-model FIFO queues guarded by one Condition."""

    def __init__(self, cfg, controller, usage):
        self.cfg = cfg
        self.controller = controller
        self.usage = usage
        self.task_holds = None  # TaskHolds instance, wired by the server (issue #16)
        self.events = None  # EventBus instance, wired by the server (issue #34)
        # Nodes marked down by the health monitor or a mid-request transport
        # failure (issue #2). No slot on a down node may receive a request.
        self.down_nodes = set()
        # Nodes disabled in config ("enabled": false, issue #1): like down
        # nodes, their slots never receive new work.
        self.disabled_nodes = set()
        # Per-node routing metadata (weight, priority) mirrored from the raw
        # config so dispatch ranking never re-reads cfg under the slot lock
        # (issue #1). Rebuilt by sync_node_meta().
        self.node_routing = {}
        self.cond = threading.Condition()
        # Hardware profile detected once at startup (issue #27): steers the
        # default device for slots that do not set one explicitly, matching
        # gateway/src/scheduler.rs hardware_profile.
        from locaility import hardware
        self.hardware_profile = hardware.cached_profile()
        self.slots = collections.OrderedDict()
        for slot_cfg in cfg.get("slots", []):
            self.slots[slot_cfg["name"]] = {
                "name": slot_cfg["name"],
                "role": slot_cfg.get("role", "general"),
                "node": slot_cfg.get("node") or "local",
                "gpus": list(slot_cfg.get("gpus") or []),
                "memory_gib": float(slot_cfg.get("memory_gib", 0)),
                "max_concurrency": int(slot_cfg.get("max_concurrency", 1)),
                # Issue #27: effective device ("gpu"/"cpu"), keep_warm, and the
                # per-slot idle timeout override.
                "device": slotmod.effective_device(slot_cfg, self.hardware_profile),
                "keep_warm": bool(slot_cfg.get("keep_warm", False)),
                "idle_timeout_s": slot_cfg.get("idle_timeout_s"),
                "model": None,
                "state": "empty",
                "in_flight": 0,
                "last_used": None,
                "base_url": None,
                "held_by_task": None,  # task id claiming this slot (issue #16)
            }
        self.queues = {}  # model -> deque of Ticket
        self.model_in_flight = {}  # model -> int
        self._admin_lock = threading.Lock()
        self.sync_node_meta()

    def sync_node_meta(self):
        """Mirror the config's per-node routing metadata (tags, weight,
        priority, enabled) into the scheduler (issue #1): rebuilds the
        node_routing map and the disabled_nodes set, then wakes waiters so
        queued requests re-rank immediately. Reads the raw "nodes" map, not
        nodes.normalize_nodes, which drops those fields. Called at
        construction, after /admin/reload, and after discovery, so routing
        changes take effect without a restart."""
        with self.cond:
            self.node_routing, self.disabled_nodes = sched_nodes.sync_node_meta(self.cfg)
            self.cond.notify_all()

    def _emit(self, event_type, slot=None, model=None, node=None, task_id=None):
        """Emit one bus event when the bus is wired (issue #34). Best effort:
        event delivery must never break scheduling, so failures are dropped."""
        bus = self.events
        if bus is None:
            return
        try:
            bus.emit(event_type, slot=slot, model=model, node=node, task_id=task_id)
        except Exception:
            pass

    # -- helpers; caller holds self.cond ----------------------------------

    def _model_mem(self, model):
        return float((self.cfg["models"].get(model) or {}).get("memory_gib", 0))

    def _allowed_by_pin(self, slot, model):
        """A slot accepts the model when no pin is set, when a pin names the
        slot or its node ("node:<name>"), when a "device:cpu"/"device:gpu" pin
        matches the slot's effective device (issue #27), or when a "tag:<tag>"
        pin matches one of the node's configured tags (issue #1)."""
        pin = (self.cfg["models"].get(model) or {}).get("pin")
        if not pin:
            return True
        pins = [pin] if isinstance(pin, str) else [str(p) for p in pin if p]
        if not pins:
            return True
        node = slot.get("node", "local")
        node_tags = sched_nodes.node_tags(self.cfg.get("nodes") or {}, node)
        for p in pins:
            if p == slot["name"] or p == "node:" + node:
                return True
            if slotmod.pin_targets_device(p, slot.get("device")):
                return True
            if p.startswith("tag:"):
                tag = p[len("tag:"):]
                if tag and tag in node_tags:
                    return True
        return False

    def _max_replicas(self, model):
        raw = (self.cfg["models"].get(model) or {}).get("max_replicas", 1)
        try:
            return max(1, int(raw or 1))
        except (TypeError, ValueError):
            return 1

    def _fits(self, slot, model):
        # Issue #27: the model's target device ("any", "cpu", or "gpu") must be
        # compatible with the slot's effective device, on top of the memory fit.
        spec = self.cfg["models"].get(model) or {}
        return (slot["memory_gib"] >= self._model_mem(model)
                and slotmod.model_fits_device(spec.get("device"), slot.get("device"))
                and self._allowed_by_pin(slot, model))

    def _ready_slots(self, model, exclude=()):
        return [
            slot for slot in self.slots.values()
            if slot["model"] == model and slot["state"] == "ready"
            and self._placeable(slot, exclude)
        ]

    def _loading_slots(self, model):
        return [
            slot for slot in self.slots.values()
            if slot["model"] == model and slot["state"] == "loading"
        ]

    def _ready_slot(self, model):
        # Unfiltered like the Rust ready_slot: admin views and the placement
        # wait check see every ready replica, healthy or not.
        for slot in self.slots.values():
            if slot["model"] == model and slot["state"] == "ready":
                return slot
        return None

    def _loading_slot(self, model):
        slots = self._loading_slots(model)
        return slots[0] if slots else None

    def _evictable(self, slot):
        # A slot is evictable when it has no in-flight work and its model
        # has no waiting requests (spec 5.3).
        return slot["in_flight"] == 0 and not self.queues.get(slot["model"])

    @staticmethod
    def _free_for(slot, task_id):
        """True when the slot is unclaimed or claimed by this very task.
        A held slot is never free for a different task, even while its model
        is unloaded (heavy-job unload or idle reaper), so the claim survives
        until the hold ends (issue #16)."""
        return slot["held_by_task"] is None or slot["held_by_task"] == task_id

    def _pick_slot(self, model, task=None, exclude=()):
        """Smallest empty fitting slot, else least-recently-used evictable.
        Slots claimed by another task are never candidates (issue #16), and
        slots on down, disabled, or explicitly excluded nodes are invisible
        (issues #1 and #2). Empty slots are chosen by the model's replica
        placement policy (issue #1): own-claimed first, then the policy key,
        the node's weighted load ratio, and finally smallest memory, which
        keeps single-node behavior identical."""
        task_id = task.id if task is not None else None
        fits = [slot for slot in self.slots.values()
                if self._fits(slot, model) and self._free_for(slot, task_id)
                and self._placeable(slot, exclude)]
        policy = (self.cfg["models"].get(model) or {}).get("replica_policy") or "spread"

        def own_first(slot):
            # Own-claimed slots sort first so the task keeps its claim
            # (issue #16); unclaimed slots never sort first.
            return 0 if (task_id is not None and slot["held_by_task"] == task_id) else 1

        empty = [slot for slot in fits if slot["state"] == "empty"]
        if empty:
            return min(
                empty,
                key=lambda slot: (
                    own_first(slot),
                    sched_nodes.replica_rank(
                        self.node_routing, self.slots.values(), policy, model, slot
                    ),
                ),
            )
        candidates = [
            slot
            for slot in fits
            if slot["state"] == "ready" and self._evictable(slot)
        ]
        if not candidates:
            return None
        return min(
            candidates,
            key=lambda slot: (
                own_first(slot),
                slot["last_used"] is None,
                slot["last_used"] or 0.0,
            ),
        )

    def _waiting_for_placement(self, model):
        if not self.queues.get(model):
            return False
        if self._ready_slot(model) is not None:
            return False
        return self._loading_slot(model) is None

    def _deferred_by(self, head_ticket, slot):
        """Fairness (spec 5.4): defer when another model's head ticket
        arrived earlier and could also use this very slot."""
        for other, queue in self.queues.items():
            if other == head_ticket.model or not queue:
                continue
            head = queue[0]
            if (
                head.arrival < head_ticket.arrival
                and self._fits(slot, other)
                and self._waiting_for_placement(other)
            ):
                return True
        return False

    def _discard(self, ticket):
        queue = self.queues.get(ticket.model)
        if queue is not None:
            try:
                queue.remove(ticket)
            except ValueError:
                pass
            else:
                if not queue:  # issue #34: no waiters left for this model
                    self._emit("queue.drained", model=ticket.model)

    def _fail_model_waiters(self, model, error):
        queue = self.queues.get(model)
        if not queue:
            return
        while queue:
            queue.popleft().error = error
        self._emit("queue.drained", model=model)  # issue #34

    def _try_dispatch(self, ticket, queue, exclude=()):
        """Return (slot_name, base_url, queue_ms) or None. Caller holds lock.
        Slots claimed by another task are skipped (issue #16), and slots on
        down nodes or explicitly excluded are invisible (issue #2)."""
        model = ticket.model
        ready_free = [
            slot for slot in self.slots.values()
            if (
                slot["model"] == model
                and slot["state"] == "ready"
                and slot["in_flight"] < slot["max_concurrency"]
                and self._free_for(slot, ticket.task_id())
                and self._placeable(slot, exclude)
            )
        ]
        if not ready_free:
            return None
        task_id = ticket.task_id()
        # Weighted dispatch (issue #1): own-claimed slots first, then the
        # node's weighted load ratio, then node priority (higher wins), then
        # least in flight. min keeps the first minimum, so slot order breaks
        # remaining ties and single-node behavior stays identical to the old
        # least-in-flight rule.
        slot = min(
            ready_free,
            key=lambda s: (
                0 if (task_id is not None and s["held_by_task"] == task_id) else 1,
                sched_nodes.dispatch_rank(self.node_routing, s),
                s["in_flight"],
            ),
        )
        slot["in_flight"] += 1
        self.model_in_flight[model] = self.model_in_flight.get(model, 0) + 1
        slot["last_used"] = time.time()
        if queue and queue[0] is ticket:
            queue.popleft()
            if not queue:  # issue #34: last waiter left, queue is drained
                self._emit("queue.drained", model=model)
        queue_ms = int((time.monotonic() - ticket.arrival) * 1000)
        return (slot["name"], slot["base_url"], queue_ms)

    def _try_place(self, head_ticket, exclude=()):
        """Start a load for the head ticket's model if a slot is available.
        Slots claimed by another task are invisible here (issue #16), so a
        second fitting slot can serve a second task in parallel, and slots
        on down nodes or explicitly excluded are invisible too (issue #2)."""
        model = head_ticket.model
        task_id = head_ticket.task_id()
        ready = [s for s in self._ready_slots(model, exclude)
                 if self._free_for(s, task_id)]
        loading = [s for s in self._loading_slots(model)
                   if self._free_for(s, task_id)]
        if not ready:
            if loading:
                return False  # a load for this model is already running
            slot = self._pick_slot(model, head_ticket.task, exclude)
        else:
            # Opt-in scale-out: only expand into an empty slot when all ready
            # replicas are saturated and total replicas < max_replicas.
            if len(ready) + len(loading) >= self._max_replicas(model):
                return False
            if any(s["in_flight"] < s["max_concurrency"] for s in ready):
                return False
            empty = [
                s for s in self.slots.values()
                if s["state"] == "empty" and self._fits(s, model)
                and self._free_for(s, head_ticket.task_id())
                and self._placeable(s, exclude)
            ]
            if not empty:
                return False
            # Replica placement policy (issue #1): own-claimed first, then
            # the policy key, the node's weighted load ratio, and smallest
            # memory last, so single-node behavior is unchanged.
            policy = (self.cfg["models"].get(model) or {}).get("replica_policy") or "spread"
            slot = min(
                empty,
                key=lambda s: (
                    0 if (task_id is not None and s["held_by_task"] == task_id) else 1,
                    sched_nodes.replica_rank(
                        self.node_routing, self.slots.values(), policy, model, s
                    ),
                ),
            )
        if slot is None:
            return False
        if self._deferred_by(head_ticket, slot):
            return False
        # Surplus windows: hold a new model load while generation data shows
        # no surplus, bounded by energy.surplus_max_wait_s.
        try:
            from locaility import energy as _energy
            waited = time.monotonic() - head_ticket.arrival
            if _energy.defer_load_for_surplus(waited):
                return False
        except Exception:
            pass
        self._do_load(slot, model)
        return True

    # -- loads and unloads run with the lock released ---------------------

    def _do_load(self, slot, model):
        """Load model into slot; controller runs outside the lock. Any model
        previously held by the slot is unloaded first (a swap, spec 5.5)."""
        previous = slot["model"]
        slot["state"] = "loading"
        slot["model"] = model
        self.cond.notify_all()
        self.cond.release()
        self._emit("slot.loading", slot=slot["name"], model=model,
                   node=slot.get("node"))  # issue #34
        error = None
        base_url = None
        try:
            if previous is not None and previous != model:
                try:
                    self.controller.unload(previous, slot["name"])
                except Exception:
                    pass  # best effort; the load below still runs
            base_url = self.controller.load(model, slot["name"])
        except Exception as exc:  # any controller failure becomes 502
            error = exc
        self.cond.acquire()
        if error is None:
            slot["state"] = "ready"
            slot["base_url"] = base_url
            self._emit("slot.ready", slot=slot["name"], model=model,
                       node=slot.get("node"))  # issue #34
        else:
            # spec 5.6: state error, then empty; waiters get 502.
            slot["state"] = "error"
            slot["model"] = None
            slot["base_url"] = None
            self._fail_model_waiters(
                model,
                LoadFailed("backend failed to load model %r: %s" % (model, error)),
            )
            slot["state"] = "empty"
            self._emit("slot.error", slot=slot["name"], model=model,
                       node=slot.get("node"))  # issue #34
        self.cond.notify_all()

    def _do_unload(self, slot):
        """Unload whatever slot holds; controller runs outside the lock."""
        model = slot["model"]
        slot["state"] = "unloading"
        self.cond.notify_all()
        self.cond.release()
        try:
            self.controller.unload(model, slot["name"])
        except Exception:
            pass  # best effort; the slot is reset either way
        self.cond.acquire()
        slot["model"] = None
        slot["base_url"] = None
        slot["state"] = "empty"
        self.cond.notify_all()
        self._emit("slot.open", slot=slot["name"], model=model,
                   node=slot.get("node"))  # issue #34: capacity is free again

    # -- public API ---------------------------------------------------------

    def acquire(self, model, timeout, task=None, exclude=()):
        """Queue for model; returns (slot_name, base_url, queue_ms).

        `task` is the TaskRequest the client declared with its
        X-LOCAILITY-Task* headers (issue #16): dispatching binds a persistent
        hold on the slot for the task, and while the task waits for capacity
        it is recorded in the persistent task queue, dequeued when it
        dispatches or times out. `exclude` skips the named slots while
        placing (failover retry: the failed slot of a dead node stays out of
        the way while a healthy sibling is looked for, issue #2).

        When every slot that fits the model sits on a node already marked
        down or disabled in config (issues #1 and #2), the call fails
        immediately with 503 node_unavailable instead of waiting out the
        queue timeout: the request would only time out behind dead nodes."""
        if model not in self.cfg["models"]:
            raise UnknownModel("unknown model %r" % model)
        mem = self._model_mem(model)
        with self.cond:
            # Fit check against the configured slots, split by health: a
            # model that fits only on down or disabled nodes (or only on
            # excluded slots that sit on such nodes) fails fast with
            # node_unavailable instead of queueing behind dead nodes
            # (issues #1 and #2).
            any_fit, down_fit_nodes = self._fits_anywhere(model, exclude)
        if not any_fit:
            raise TooLarge(
                "model %r needs %.1f GiB; no matching slot fits" % (model, mem)
            )
        if down_fit_nodes:
            raise NodeUnavailable(
                "model %r fits only on unavailable node(s): %s"
                % (model, ", ".join(down_fit_nodes))
            )
        max_queue = int(self.cfg["gateway"]["max_queue"])
        ticket = Ticket(model, task)
        holds = self.task_holds
        with self.cond:
            queue = self.queues.setdefault(model, collections.deque())
            if len(queue) >= max_queue:
                raise QueueFull(
                    "queue for model %r holds %d requests (max %d)"
                    % (model, len(queue), max_queue)
                )
            was_empty = not queue
            queue.append(ticket)
            if was_empty:  # issue #34: first waiter means the queue is live
                self._emit("queue.enqueued", model=model,
                           task_id=task.id if task is not None else None)
            deadline = time.monotonic() + float(timeout)
            try:
                while True:
                    if ticket.error is not None:
                        raise ticket.error
                    if queue and queue[0] is ticket:
                        dispatched = self._try_dispatch(ticket, queue, exclude)
                        if dispatched is not None:
                            break
                        self._try_place(ticket, exclude)
                    # Blocked on capacity: record the task in the persistent
                    # queue. Re-recording is idempotent and refreshes
                    # last_seen, so an actively waiting task is not pruned
                    # by the reaper between waits.
                    if task is not None and holds is not None:
                        holds.enqueue(task.id, model)
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        self._discard(ticket)
                        raise QueueTimeout(
                            "waited %.1fs for model %r" % (timeout, model)
                        )
                    self.cond.wait(min(remaining, 0.25))
            finally:
                self._discard(ticket)
                if task is not None and holds is not None:
                    holds.dequeue(task.id)
        if task is not None and holds is not None:
            self._bind_hold(task, dispatched[0], model)
        return dispatched

    def _bind_hold(self, task, slot_name, model):
        """On dispatch (issue #16): record the task's persistent hold on its
        dispatched slot and claim the slot for the task until the hold ends,
        so no other task can take it, even after a heavy-job unload."""
        holds = self.task_holds
        if holds is None:
            return
        holds.bind(task, slot_name, model)
        with self.cond:
            slot = self.slots.get(slot_name)
            if slot is not None:
                slot["held_by_task"] = task.id
            self.cond.notify_all()

    def clear_hold(self, task_id, slot_name):
        """Drop a slot claim after its hold ended elsewhere (auto-release,
        explicit release, or reaper sweep); the slot is free for any task
        again and waiting tasks are woken (issue #16)."""
        with self.cond:
            slot = self.slots.get(slot_name)
            if slot is not None and slot["held_by_task"] == task_id:
                slot["held_by_task"] = None
                self._emit("task.hold.released", slot=slot_name,
                           task_id=task_id)  # issue #34
            self.cond.notify_all()

    def restore_holds(self, pairs):
        """Re-apply persisted slot holds on startup (issue #16): every
        (task, slot) pair claims its slot until the hold expires or is
        released, so another task cannot take it in the meantime."""
        with self.cond:
            for task_id, slot_name in pairs:
                slot = self.slots.get(slot_name)
                if slot is not None:
                    slot["held_by_task"] = task_id
            self.cond.notify_all()

    def release(self, slot_name, task=None):
        """Finish one request that acquire() handed to slot_name. When `task`
        (the request's TaskRequest) is given, count the round on the task's
        hold for that slot and release the slot claim when the hold
        auto-releases (declared steps done or fix-round cap), waking waiting
        tasks (issue #16). Returns the auto-released task id, else None."""
        with self.cond:
            slot = self.slots.get(slot_name)
            if slot is None:
                return None
            slot["in_flight"] = max(0, slot["in_flight"] - 1)
            model = slot["model"]
            node_down = slot.get("node", "local") in self.down_nodes
            # Slots invalidated while requests were in flight (node died
            # mid-request, issue #2) wait in error until the last request
            # finishes; ready slots on down nodes likewise go empty here, so
            # a recovered node reloads clean and a healthy sibling can take
            # over. Task holds (held_by_task) survive either way.
            if slot["in_flight"] == 0 and (
                slot["state"] == "error" or node_down
            ):
                slot["state"] = "empty"
                slot["model"] = None
                slot["base_url"] = None
                self._emit("slot.open", slot=slot["name"], model=model,
                           node=slot.get("node"))  # issue #34
            if (model is not None and slot["in_flight"] == 0
                    and slot["state"] == "ready"):
                self._emit("slot.idle", slot=slot["name"], model=model,
                           node=slot.get("node"))  # issue #34: loaded, no work
            if model is not None:
                self.model_in_flight[model] = max(
                    0, self.model_in_flight.get(model, 0) - 1
                )
            slot["last_used"] = time.time()
            self.cond.notify_all()
        if task is None or self.task_holds is None:
            return None
        released = self.task_holds.finalize(task.id, slot_name)
        if released is None:
            return None
        self.clear_hold(task.id, slot_name)
        return released

    def queued_count(self, model):
        with self.cond:
            return len(self.queues.get(model, ()))

    def total_queued(self):
        with self.cond:
            return sum(len(queue) for queue in self.queues.values())

    def queued_and_running(self):
        """Atomic (queued, running) counts under a single lock so a request
        transitioning from the queue to a slot can never appear in both."""
        with self.cond:
            queued = sum(len(queue) for queue in self.queues.values())
            running = sum(slot["in_flight"] for slot in self.slots.values())
            return (queued, running)

    def total_running(self):
        """In-flight requests across all slots (GET /health "running").
        Complementary to total_queued: every request is either running
        (dispatched, counted here) or waiting (queued), never both."""
        return self.queued_and_running()[1]

    # -- admin operations (spec 3.3) ----------------------------------------

    ADMIN_WAIT_S = 120.0

    def _slot_entry(self, slot):
        last_used = slot["last_used"]
        entry = {
            "name": slot["name"],
            "role": slot["role"],
            "node": slot.get("node", "local"),
            "memory_gib": slot["memory_gib"],
            "max_concurrency": slot["max_concurrency"],
            "model": slot["model"],
            "state": slot["state"],
            "in_flight": slot["in_flight"],
            # Issue #27: expose the effective device and keep_warm so the
            # dashboard and CLI can see which device a slot serves on and
            # whether its model should stay warm.
            "device": slot.get("device", "gpu"),
            "keep_warm": bool(slot.get("keep_warm", False)),
            "last_used": (
                datetime.datetime.fromtimestamp(last_used, datetime.timezone.utc).isoformat(timespec="seconds")
                if last_used
                else None
            ),
        }
        if slot.get("gpus"):
            entry["gpus"] = list(slot["gpus"])
        return entry

    def _slot_idle(self, slot):
        return (
            slot["state"] not in ("loading", "unloading")
            and slot["in_flight"] == 0
            and not self.queues.get(slot["model"])
        )

    def _wait_slot_idle(self, slot, deadline):
        while not self._slot_idle(slot):
            if time.monotonic() >= deadline:
                return False
            self.cond.wait(0.1)
        return True

    def admin_load(self, model, slot_name=None):
        """Load a model now, waiting until the target slot is idle."""
        with self._admin_lock:
            if model not in self.cfg["models"]:
                raise UnknownModel("unknown model %r" % model)
            deadline = time.monotonic() + self.ADMIN_WAIT_S
            with self.cond:
                ready = self._ready_slot(model)
                if ready is not None:
                    return self._slot_entry(ready)
                if slot_name is not None:
                    slot = self.slots.get(slot_name)
                    if slot is None:
                        raise UnknownModel("unknown slot %r" % slot_name)
                    if not self._fits(slot, model):
                        raise TooLarge(
                            "slot %r is too small for model %r" % (slot_name, model)
                        )
                else:
                    slot = self._pick_slot(model)
                    if slot is None:
                        fitting = [s for s in self.slots.values() if self._fits(s, model)]
                        if not fitting:
                            raise TooLarge(
                                "model %r needs %.1f GiB; no slot is large enough"
                                % (model, self._model_mem(model))
                            )
                        slot = min(fitting, key=lambda s: s["memory_gib"])
                if not self._wait_slot_idle(slot, deadline):
                    raise LoadFailed(
                        "slot %r stayed busy; admin load of %r gave up" % (slot["name"], model)
                    )
                self._do_load(slot, model)
                if slot["state"] != "ready":
                    raise LoadFailed("admin load of model %r failed" % model)
                return self._slot_entry(slot)

    def admin_unload(self, model=None, slot_name=None, all_slots=False):
        """Unload once the target slots are idle; queued work stays queued."""
        with self._admin_lock:
            deadline = time.monotonic() + self.ADMIN_WAIT_S
            with self.cond:
                if all_slots:
                    targets = [s for s in self.slots.values() if s["model"] is not None]
                elif slot_name is not None:
                    slot = self.slots.get(slot_name)
                    if slot is None:
                        raise UnknownModel("unknown slot %r" % slot_name)
                    targets = [slot]
                elif model is not None:
                    if model not in self.cfg["models"]:
                        raise UnknownModel("unknown model %r" % model)
                    targets = [
                        s for s in self.slots.values() if s["model"] == model
                    ]
                else:
                    raise InvalidRequest("need model, slot, or all")
                entries = []
                for slot in targets:
                    if slot["model"] is None:
                        entries.append(self._slot_entry(slot))
                        continue
                    if not self._wait_slot_idle(slot, deadline):
                        raise LoadFailed(
                            "slot %r stayed busy; admin unload gave up" % slot["name"]
                        )
                    self._do_unload(slot)
                    entries.append(self._slot_entry(slot))
                return entries

    # -- snapshots ------------------------------------------------------------

    def snapshot_slots(self):
        with self.cond:
            return [self._slot_entry(slot) for slot in self.slots.values()]

    def snapshot_queue(self):
        now = time.monotonic()
        with self.cond:
            models = {}
            for model in self.cfg["models"]:
                queue = self.queues.get(model)
                # Issue #51 multi-node attribution: "nodes" lists the nodes
                # serving this model right now (a ready or loading slot holds
                # it); "eligible_nodes" lists the nodes that could serve it
                # (any slot that fits the model). Both are sorted and unique,
                # with an empty slot node normalized to "local".
                nodes = sorted({
                    slot["node"] or "local"
                    for slot in self.slots.values()
                    if slot["model"] == model and slot["state"] in ("ready", "loading")
                })
                eligible_nodes = sorted({
                    slot["node"] or "local"
                    for slot in self.slots.values()
                    if self._fits(slot, model)
                })
                models[model] = {
                    "waiting": len(queue) if queue else 0,
                    "in_flight": self.model_in_flight.get(model, 0),
                    "oldest_wait_ms": int((now - queue[0].arrival) * 1000) if queue else 0,
                    "nodes": nodes,
                    "eligible_nodes": eligible_nodes,
                }
        # Reserve waiters are process-wide (the CLI load paths share the gate),
        # so the list comes from the gate, not the scheduler state.
        from locaility import resources

        payload = {"models": models, "reserve_waiting": resources.reserve_waiting()}
        holds = self.task_holds
        if holds is not None:
            # Persistent task holds and the FIFO task queue (issue #16), the
            # same listings the dashboard and /admin/queue show. Each hold
            # carries the node its slot lives on (issue #51).
            payload["holds"] = [
                {**hold, "node": self.slot_node(hold.get("slot") or "")}
                for hold in holds.list_holds()
            ]
            payload["task_queue"] = holds.list_queue()
        return payload

    def reap_idle(self, timeout_s):
        """Unload Ready slots idle long enough (issue #27).

        Mirrors idle_reap_due in gateway/src/sched_admin.rs: a slot's own
        idle_timeout_s overrides the gateway-level default, keep_warm slots
        are never reaped, and an effective timeout of 0 disables reaping for
        that slot. Slots with in-flight work or requests queued for their
        model are never touched. Returns the names of the slots unloaded."""
        now = time.time()
        victims = []
        with self.cond:
            for slot in self.slots.values():
                if slot.get("keep_warm"):
                    continue
                idle_timeout = slot.get("idle_timeout_s")
                timeout = timeout_s if idle_timeout is None else idle_timeout
                last_used = slot["last_used"]
                if (timeout and timeout > 0 and slot["state"] == "ready"
                        and slot["model"] and last_used is not None
                        and (now - last_used) >= timeout and self._evictable(slot)):
                    victims.append(slot["name"])
        reaped = []
        for name in victims:
            try:
                self.admin_unload(slot_name=name)
                reaped.append(name)
            except Exception:
                pass
        return reaped

    def model_location(self, model):
        """(loaded, slot_name) for GET /v1/models."""
        with self.cond:
            slot = self._ready_slot(model)
            if slot is None:
                return (False, None)
            return (True, slot["name"])


class TaskReaper(threading.Thread):
    """Periodically sweeps expired task holds and stale queue tickets
    (issue #16) and unloads Ready slots idle past the gateway timeout
    (issue #27). When a hold expires, its slot claim is cleared so waiting
    tasks can dispatch; the sweep interval is the gateway's idle check
    interval, capped so holds are released promptly."""

    def __init__(self, scheduler, holds, interval_s):
        super().__init__(daemon=True, name="locaility-task-reaper")
        self.scheduler = scheduler
        self.holds = holds
        self.interval_s = max(1.0, float(interval_s))
        self.stop_event = threading.Event()

    def run(self):
        while not self.stop_event.wait(self.interval_s):
            try:
                result = self.holds.sweep()
                for task_id, slot_name in result.freed:
                    self.scheduler.clear_hold(task_id, slot_name)
            except Exception:
                pass  # a failed sweep simply retries next tick
            # Idle slot unloading runs every cycle independent of the hold
            # sweep (parity with gateway/src/reaper.rs): the gateway timeout
            # is re-read each cycle so /admin/reload takes effect, and 0
            # disables it. Per-slot idle_timeout_s overrides and keep_warm
            # are applied inside reap_idle.
            idle_timeout_s = (self.scheduler.cfg.get("gateway") or {}).get(
                "idle_timeout_s", 0)
            if not idle_timeout_s or idle_timeout_s <= 0:
                continue
            try:
                self.scheduler.reap_idle(idle_timeout_s)
            except Exception:
                pass

    def stop(self):
        self.stop_event.set()


# ---------------------------------------------------------------------------
# HTTP handler (spec 3)
# ---------------------------------------------------------------------------

FORWARD_TIMEOUT_S = 3600.0
# llama.cpp reports cache hits in "timings" even without a "usage" object,
# so both markers have to open the parse (issue #18).
_USAGE_CHUNK_RE = re.compile(rb'"(usage|timings)"\s*:')


def _take_usage(obj, record):
    """Copy prompt and completion token counts from a parsed reply, plus the
    cached prompt token count when the backend reports it (issue #18): OpenAI
    ``usage.prompt_tokens_details.cached_tokens``, ``usage.cached_tokens``, or
    llama.cpp ``timings.cache_n``. Cached counts are clamped to the prompt
    total. Mirrors gateway/src/proxy.rs take_usage."""
    if not isinstance(obj, dict):
        return
    usage = obj.get("usage")
    if isinstance(usage, dict):
        record["prompt_tokens"] = usage.get("prompt_tokens")
        record["completion_tokens"] = usage.get("completion_tokens")
        details = usage.get("prompt_tokens_details")
        cached = details.get("cached_tokens") if isinstance(details, dict) else None
        if cached is None:
            cached = usage.get("cached_tokens")
        if cached is not None:
            record["cached_prompt_tokens"] = cached
    if record.get("cached_prompt_tokens") is None:
        timings = obj.get("timings")
        if isinstance(timings, dict):
            record["cached_prompt_tokens"] = timings.get("cache_n")
    cached = record.get("cached_prompt_tokens")
    if cached is not None:
        # Negative cache_n means "no cache" in llama.cpp; clamp below the
        # prompt total so a bogus count can never inflate the savings.
        cached = max(int(cached), 0)
        prompt = record.get("prompt_tokens")
        record["cached_prompt_tokens"] = min(cached, prompt) if prompt is not None else cached


def _int_field(body, key):
    """Parse a non-negative integer field; whole-number floats are accepted
    too. Mirrors gateway/src/admin.rs int_field. Returns None when absent,
    negative, or not a whole number."""
    v = body.get(key)
    if isinstance(v, bool):
        return None
    if isinstance(v, int):
        return v if v >= 0 else None
    if isinstance(v, float) and v.is_integer():
        n = int(v)
        return n if n >= 0 else None
    return None
_HOP_BY_HOP = ("connection", "transfer-encoding", "keep-alive", "proxy-connection",
               "upgrade", "te", "trailer")


class InvalidRequest(GatewayError):
    status = 400
    code = "invalid_request"


class SecretDetected(GatewayError):
    status = 400
    code = "secret_detected"


def _dashboard_page():
    """The dashboard page. When the kit checkout is present, serve the same page
    as the Rust gateway (live WebSocket with polling fallback, history graphs).
    Both gateways implement /dashboard/ws (see gw_ws.py), so the page uses live
    updates there too; polling only kicks in while the socket is down. Without
    the kit source, serve the small built-in polling page."""
    try:
        from locaility import paths
        src = str(paths.kit_path("gateway", "src", "dashboard.rs"))
        with open(src, encoding="utf-8") as f:
            text = f.read()
        start = text.index('r##"') + 4
        end = text.index('"##;', start)
        return text[start:end]
    except Exception:
        pass
    return _DASHBOARD_HTML


_DASHBOARD_HTML = """<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>LocAIlity Dashboard</title>
<style>body{font-family:system-ui,sans-serif;max-width:960px;margin:2rem auto;padding:0 1rem;background:#111;color:#eee}
pre{background:#1c1c1c;padding:1rem;border-radius:6px;overflow:auto}
table{border-collapse:collapse;width:100%;margin:.5rem 0 1rem}
th,td{border:1px solid #333;padding:.3rem .5rem;text-align:left;font-size:.85rem}
th{background:#1c1c1c}h2{margin:1.2rem 0 .2rem}
.pill{display:inline-block;padding:0 .45rem;border-radius:9px;font-size:.72rem;background:#333;margin-left:.15rem}
.pill.ready{background:#14532d}.pill.down,.pill.warn{background:#7f1d1d}.pill.empty{background:#3f3f46;color:#aaa}
.pill.sec{background:#1e3a5f}.pill.host{background:#3b2f63}.pill.worker{background:#374151}
.muted{color:#9ca3af}
button{background:#2563eb;color:#fff;border:0;border-radius:5px;padding:.15rem .6rem;cursor:pointer}
button:disabled{background:#374151;cursor:default}</style></head>
<body><h1>LocAIlity Gateway Dashboard</h1>
<h2>Queue</h2>
<h3>Held slots</h3>
<table id="holds"><thead><tr><th>task</th><th>slot</th><th>model</th><th>rounds</th><th>steps</th><th>age_s</th></tr></thead><tbody></tbody></table>
<h3>Queued tasks</h3>
<table id="taskq"><thead><tr><th>task</th><th>model</th><th>wait_s</th></tr></thead><tbody></tbody></table>
<h2>Nodes <button id="nodes-discover" type="button">Discover</button> <span id="nodes-discover-msg" class="muted"></span></h2>
<div id="nodes-host" style="margin:.4rem 0"></div>
<table id="nodes"><thead><tr><th>node</th><th>state</th><th>allowance</th><th>models</th><th>routing</th><th>security</th><th>url</th><th>health</th></tr></thead><tbody></tbody></table>
<pre id="out">Loading...</pre>
<script>
function esc(v){return String(v==null?"":v).replace(/&/g,"&amp;").replace(/</g,"&lt;").replace(/>/g,"&gt;");}
function fill(id,rows,cols){
  var tb=document.querySelector("#"+id+" tbody");
  tb.innerHTML=rows.map(function(r){return "<tr>"+cols.map(function(c){
    var v=typeof c==="function"?c(r):r[c];return "<td>"+esc(v)+"</td>";}).join("")+"</tr>";}).join("");
}
function num(v,d){return typeof v==="number"?v:d;}
function statePill(state){return state==="down"?'<span class="pill down">down</span>':'<span class="pill ready">ready</span>';}
// Slot allowance line shared by the host strip and the worker rows: memory,
// in-flight vs max concurrency, and the slot names when there are any.
function allowance(n,memDefault){
  var s=num(n.memory_gib,memDefault)+" GiB, "+num(n.in_flight,0)+"/"+num(n.max_concurrency,0)+" active";
  if(n.slots&&n.slots.length)s+=", "+esc(n.slots.join(", "));
  return s;
}
// Nodes card (issue #33): the host summary strip plus one enriched row per
// remote worker. The payload carries only non-secret booleans, so rendering
// it leaks nothing.
function renderNodes(n){
  var host=n&&n.host,list=(n&&n.nodes)||[];
  var hEl=document.getElementById("nodes-host");
  if(host){
    hEl.innerHTML='<span class="pill host">host</span> <strong>'+esc(host.name||"local")+"</strong> "+
      statePill(host.state)+' <span class="muted">'+esc(host.url||"")+"</span> "+allowance(host,1)+
      (host.slots&&host.slots.length?' <span class="muted">slots: '+esc(host.slots.join(", "))+"</span>":"")+
      (host.models&&host.models.length?' <span class="muted">models: '+esc(host.models.join(", "))+"</span>":"")+
      ' <span class="pill '+(host.admin_auth?"ready":"empty")+'">'+(host.admin_auth?"admin auth":"open (localhost)")+"</span>"+
      (host.discovery_mode?' <span class="pill sec">discovery: '+esc(host.discovery_mode)+"</span>":"");
  }else{hEl.innerHTML="";}
  var tb=document.querySelector("#nodes tbody");
  if(!list.length){tb.innerHTML='<tr><td colspan="8" class="muted">no remote nodes configured</td></tr>';return;}
  tb.innerHTML=list.map(function(x){
    var t=x.transport||"unknown";
    var tCls=t==="https"?"ready":t==="http"?"warn":"empty";
    var badges='<span class="pill '+tCls+'">'+esc(t)+"</span>"+
      (x.ca_verified?' <span class="pill sec">CA</span>':"")+
      (x.signed?' <span class="pill sec">signed</span>':' <span class="muted">unsigned</span>')+
      (x.identity_pinned?' <span class="pill sec">pinned</span>':"");
    var tags=(x.tags&&x.tags.length)?' <span class="muted">'+esc(x.tags.join(", "))+"</span>":"";
    return "<tr><td>"+esc(x.name)+' <span class="pill worker">worker</span> <span class="pill '+(x.source==="discovered"?"ready":"empty")+'">'+esc(x.source||"static")+"</span>"+(x.enabled===false?' <span class="pill empty">disabled</span>':"")+"</td>"+
      "<td>"+statePill(x.state)+"</td>"+
      "<td>"+allowance(x,0)+"</td>"+
      "<td>"+(x.models&&x.models.length?esc(x.models.join(", ")):'<span class="muted">-</span>')+"</td>"+
      "<td>w"+num(x.weight,1)+" p"+num(x.priority,0)+tags+"</td>"+
      "<td>"+badges+"</td>"+
      "<td>"+esc(x.url||"")+"</td>"+
      "<td>"+num(x.consecutive_failures,0)+(x.last_error?' <span class="muted">'+esc(x.last_error)+"</span>":' <span class="muted">-</span>')+"</td></tr>";
  }).join("");
}
// Issue #33: run a discovery pass on demand. The button stays disabled while
// the pass runs; the result (added/overridden counts, failed probes) or the
// error goes in the compact status span next to the button.
document.getElementById("nodes-discover").addEventListener("click",async function(){
  var btn=this,msg=document.getElementById("nodes-discover-msg");
  btn.disabled=true;msg.textContent="discovering...";
  try{
    var r=await fetch("/admin/nodes/discover",{method:"POST"});
    var j=await r.json().catch(function(){return {};});
    if(!r.ok){var em=j.error&&j.error.message?j.error.message:r.status;msg.textContent="discovery failed ("+em+")";}
    else{var d=j.discovery||{};var added=(d.added||[]).length,over=(d.overridden||[]).length;
      var failed=(j.seeds||[]).filter(function(s){return s.ok===false;}).length;
      msg.textContent="added "+added+", overridden "+over+(failed?", "+failed+" probe(s) failed":"");}
  }catch(e){msg.textContent="discovery failed ("+String(e&&e.message||e)+")";}
  btn.disabled=false;tick();
});
async function tick(){
  try{
    const [h,s,q,u,n]=await Promise.all(["/health","/admin/slots","/admin/queue","/admin/usage","/admin/nodes"].map(p=>fetch(p).then(r=>r.json())));
    fill("holds",q.holds||[],["task","slot","model","rounds",function(r){return (r.steps_done==null?"?":r.steps_done)+"/"+(r.steps_declared==null?"?":r.steps_declared);},function(r){return Math.round(r.age_s||0);}]);
    fill("taskq",q.task_queue||[],["task","model",function(r){return Math.round(r.wait_s||0);}]);
    // Node topology (issue #33): host summary plus enriched worker entries.
    renderNodes(n);
    document.getElementById("out").textContent=JSON.stringify({health:h,slots:s,queue:q,usage:u,host:n.host||null,nodes:n.nodes||[]},null,2);
  }catch(e){document.getElementById("out").textContent=String(e);}
}
tick(); setInterval(tick, 2000);
</script></body></html>"""


MIN_RECOMMENDED_TOKEN_LEN = 16


def _check_bearer(auth_header, expected):
    """Constant-time bearer token check (parity with Rust node::check_bearer)."""
    if not expected:
        return True
    if not auth_header:
        return False
    parts = auth_header.strip().split(" ", 1)
    if len(parts) != 2 or parts[0].lower() != "bearer":
        return False
    return hmac.compare_digest(parts[1].strip().encode("utf-8"), expected.encode("utf-8"))


def validate_gateway_auth(host, token_env, token, allow_insecure_lan=False):
    """Validate gateway bind host and admin auth (parity with Rust
    admin::validate_gateway_auth). Returns (ok, warning_or_error_or_None)."""
    if live.is_loopback_host(host):
        return True, None
    clean = (token or "").strip()
    if clean:
        if len(clean) < MIN_RECOMMENDED_TOKEN_LEN:
            return True, (
                "warning: %s is shorter than %d characters; generate a stronger token for networked use"
                % (token_env, MIN_RECOMMENDED_TOKEN_LEN)
            )
        return True, None
    if allow_insecure_lan:
        return True, (
            "warning: binding locaility-gateway to non-loopback '%s' without an admin token (%s) because allow_insecure_lan is set"
            % (host, token_env)
        )
    return False, (
        "refusing to bind locaility-gateway to non-loopback '%s' without an admin token (%s) or --allow-insecure-lan"
        % (host, token_env)
    )


class GatewayHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "locaility-gateway/" + VERSION

    # cfg, scheduler and usage live on the server object.

    def log_message(self, fmt, *args):
        pass  # keep test output clean

    # -- response helpers ---------------------------------------------------

    def _send_json(self, status, obj, extra_headers=None):
        payload = json.dumps(obj).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Referrer-Policy", "no-referrer")
        self.send_header("Content-Length", str(len(payload)))
        for name, value in (extra_headers or {}).items():
            self.send_header(name, str(value))
        self.end_headers()
        self.wfile.write(payload)

    def _send_error(self, exc):
        headers = {}
        if exc.retry_after is not None:
            headers["Retry-After"] = exc.retry_after
        self._send_json(exc.status, exc.body(), headers)

    def _read_json(self):
        """Read and parse a JSON object body; returns (raw_bytes, obj)."""
        length = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(length) if length else b""
        if not raw:
            raise InvalidRequest("empty request body")
        try:
            body = json.loads(raw.decode("utf-8"))
        except (ValueError, UnicodeDecodeError):
            raise InvalidRequest("request body is not valid JSON")
        if not isinstance(body, dict):
            raise InvalidRequest("request body is not a JSON object")
        return raw, body

    def _admin_authorized(self):
        token_env = self.server.cfg["gateway"]["admin_token_env"]
        expected = (os.environ.get(token_env) or "").strip()
        if not expected:
            return True  # open on localhost only; non-loopback binds require a token
        if _check_bearer(self.headers.get("Authorization"), expected):
            return True
        self._send_json(
            401,
            {"error": {"message": "valid admin token required",
                       "type": "authentication_error", "code": "unauthorized"}},
        )
        return False

    # -- live view helpers (issue #17) ---------------------------------------

    def _live_enabled(self):
        """Whether the live view is on: the effective dashboard.live_content
        setting. Serving is still gated per client at read time by
        live.is_live_allowed."""
        return live.dashboard_live_content_enabled(self.server.cfg)

    def _has_valid_admin_token(self):
        """True only when an admin token is configured AND the caller supplied
        it (the Rust admin::has_valid_admin_token), without sending a response."""
        token_env = self.server.cfg["gateway"]["admin_token_env"]
        expected = (os.environ.get(token_env) or "").strip()
        if not expected:
            return False
        return _check_bearer(self.headers.get("Authorization"), expected)

    # -- event stream auth helpers (issue #34) ------------------------------

    def _events_auth_ok(self):
        """Quiet admin check for the event streams: True when no admin token
        is configured (open on loopback, like _admin_authorized), else when
        the caller supplied the token. Never sends a response."""
        token_env = self.server.cfg["gateway"]["admin_token_env"]
        expected = (os.environ.get(token_env) or "").strip()
        if not expected:
            return True
        return _check_bearer(self.headers.get("Authorization"), expected)

    def _events_expected_token(self):
        """The configured admin token for dashboard-style first-message WS
        auth, or None when no token is configured."""
        token_env = self.server.cfg["gateway"]["admin_token_env"]
        return (os.environ.get(token_env) or "").strip() or None

    def _peer_is_loopback(self):
        """True when the client connected from a loopback address."""
        return live.is_loopback_host(self.client_address[0])

    def _start_live_tracking(self, slot, model, task_req, prompt_text):
        """Begin live-view tracking for a request the backend just accepted
        (issue #17). `prompt_text` was captured before the body was forwarded;
        the task fields and fix-round count come from the task headers and the
        task hold (round 0 when no hold reports one), and the node comes from
        the scheduler (issue #50)."""
        task = task_req.id if task_req is not None else None
        step = task_req.step if task_req is not None else None
        steps_declared = task_req.steps_declared if task_req is not None else None
        round_num = 0
        holds = self.server.task_holds
        if task is not None and holds is not None:
            found = holds.rounds_for(task, slot)
            if found is not None:
                round_num = found
        return self.server.live.start_request(
            slot, model, task=task, step=step,
            steps_declared=steps_declared, round_num=round_num,
            node=self.server.scheduler.slot_node(slot),
            prompt_text=prompt_text,
        )

    def _end_live(self, slot, request_id=None):
        """Finalize a streamed request's live view (issue #17): mark it done
        and keep it visible for DONE_KEEP_S so back-to-back turns update the
        column in place instead of flashing (StreamFinalizer in Rust)."""
        self.server.live.finish_request(slot, None, request_id=request_id)

    def _finish_live(self, slot, final_output, request_id=None):
        """Finalize a non-streamed request's live view (issue #17): record the
        reply's assistant text and keep the slot entry visible (marked done)
        briefly (finish_live_request in Rust)."""
        self.server.live.finish_request(slot, final_output, request_id=request_id)

    # -- routing --------------------------------------------------------------

    def _check_http_security(self):
        """Issue #53: Host allowlist, CSRF, and JSON Content-Type gauntlet for
        every request (mutating methods and WebSocket upgrades additionally
        run the CSRF/Content-Type checks). Returns (host, host_port) when the
        request passes, or None after sending the rejection response."""
        try:
            return http_security.enforce_security(
                self.headers, self.command,
                self.server.cfg["gateway"]["host"],
                self.server.cfg["gateway"]["allowed_hosts"],
            )
        except http_security.SecurityRejection as rej:
            self._send_json(rej.status, {"error": {
                "message": rej.message, "type": "gateway", "code": rej.code}})
            return None

    def do_GET(self):
        if self._check_http_security() is None:
            return
        split = urllib.parse.urlsplit(self.path)
        path, query = split.path, urllib.parse.parse_qs(split.query)
        try:
            if path == "/health":
                self._send_json(200, self._health_payload())
            elif path == "/dashboard":
                payload = _dashboard_page().encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)
            elif path == "/dashboard/ws":
                from locaility import gw_ws
                gw_ws.handle_dashboard_ws(self, self._ws_snapshot)
            elif path == "/v1/models":
                self._models()
            elif path == "/admin/slots":
                if self._admin_authorized():
                    self._send_json(200, {"slots": self.server.scheduler.snapshot_slots()})
            elif path == "/admin/nodes":
                if self._admin_authorized():
                    self._admin_nodes()
            elif path == "/admin/live":
                self._admin_live()
            elif path == "/admin/queue":
                if self._admin_authorized():
                    self._send_json(200, self.server.scheduler.snapshot_queue())
            elif path == "/admin/resources":
                if self._admin_authorized():
                    from locaility import resources
                    self._send_json(200, resources.snapshot())
            elif path == "/admin/usage":
                if self._admin_authorized():
                    self._usage(query)
            elif path == "/admin/history":
                if self._admin_authorized():
                    from locaility import history
                    gw = self.server.cfg.get("gateway", {})
                    rates = (gw.get("cloud_input_usd_per_1m", 3.0), gw.get("cloud_output_usd_per_1m", 15.0))
                    payload = history.build(self.server.usage._conn, (query.get("range") or ["1h"])[0], rates)
                    if payload is None:
                        self._send_json(400, {"error": {"message": "range must be one of 1m, 5m, 15m, 30m, 1h, 24h, 7d, 30d",
                                                        "type": "invalid_request_error"}})
                    else:
                        self._send_json(200, payload)
            elif path == "/admin/monitor":
                if self._admin_authorized():
                    from locaility import monitor
                    cfg_path = getattr(self.server, "config_path", None)
                    cfg = monitor.load_config(cfg_path) if cfg_path else dict(monitor.DEFAULTS)
                    try:
                        payload = monitor.build_payload(
                            self.server.usage._conn, cfg,
                            (query.get("around") or ["latest"])[0],
                            int((query.get("before") or ["300"])[0]),
                            int((query.get("after") or ["60"])[0]),
                            int((query.get("events_limit") or ["20"])[0]),
                            monitor.now_epoch())
                    except ValueError as e:
                        self._send_json(400, {"error": {"message": str(e),
                                                        "type": "invalid_request_error"}})
                    else:
                        self._send_json(200, payload)
            elif path == "/admin/energy":
                if self._admin_authorized():
                    from locaility import energy, paths
                    cfg_path = getattr(self.server, "config_path", None)
                    cfg = energy.load_config(cfg_path) if cfg_path else dict(energy.DEFAULTS)
                    try:
                        payload = energy.build_payload(
                            self.server.usage._conn, cfg,
                            (query.get("range") or ["today"])[0],
                            energy.now_epoch(),
                            paths.state_dir())
                    except ValueError as e:
                        self._send_json(400, {"error": {"message": str(e),
                                                        "type": "invalid_request_error"}})
                    else:
                        self._send_json(200, payload)
            elif path == "/events":
                events_http.handle_events_sse(self, self.server.events, query)
            elif path == "/events/ws":
                events_http.handle_events_ws(
                    self, self.server.events, query,
                    self._events_auth_ok, self._events_expected_token())
            elif path == "/events/wait":
                events_http.handle_events_wait(
                    self, self.server.events, self.server.scheduler, query)
            elif path == "/admin/webhooks":
                if self._admin_authorized():
                    events_http.handle_webhooks_list(self, self.server.webhooks)
            else:
                self._send_json(404, {"error": {"message": "not found: %s" % path,
                                                "type": "invalid_request_error",
                                                "code": "not_found"}})
        except GatewayError as exc:
            self._send_error(exc)

    def do_POST(self):
        if self._check_http_security() is None:
            return
        path = urllib.parse.urlsplit(self.path).path
        try:
            if path in PROXY_PATHS:
                self._proxy(path)
            elif path == "/v1/messages":
                self._proxy_protocol("anthropic")
            elif path == "/v1/responses":
                self._proxy_protocol("responses")
            elif path == "/admin/load":
                if self._admin_authorized():
                    self._admin_load()
            elif path == "/admin/unload":
                if self._admin_authorized():
                    self._admin_unload()
            elif path == "/admin/usage/skip":
                if self._admin_authorized():
                    self._usage_skip()
            elif path == "/admin/usage/cloud":
                if self._admin_authorized():
                    self._usage_cloud()
            elif path == "/admin/reload":
                if self._admin_authorized():
                    self._drain_body()
                    self._send_json(200, self.server.reload())
            elif path == "/admin/nodes/discover":
                if self._admin_authorized():
                    self._drain_body()
                    self._admin_nodes_discover()
            elif path == "/admin/tasks/release-all":
                if self._admin_authorized():
                    self._tasks_release_all()
            elif path.startswith("/admin/tasks/"):
                if self._admin_authorized():
                    self._task_action(path)
            elif path == "/admin/webhooks":
                if self._admin_authorized():
                    events_http.handle_webhooks_add(self, self.server.webhooks)
            elif path == "/admin/nodes/events":
                self._node_events_intake()
            else:
                self._send_json(404, {"error": {"message": "not found: %s" % path,
                                                "type": "invalid_request_error",
                                                "code": "not_found"}})
        except GatewayError as exc:
            self._send_error(exc)
        except (BrokenPipeError, ConnectionResetError):
            self.close_connection = True

    def do_DELETE(self):
        if self._check_http_security() is None:
            return
        path = urllib.parse.urlsplit(self.path).path
        try:
            self._drain_body()
            if path.startswith("/admin/webhooks/"):
                if self._admin_authorized():
                    hook_id = urllib.parse.unquote(
                        path[len("/admin/webhooks/"):])
                    events_http.handle_webhooks_remove(
                        self, self.server.webhooks, hook_id)
            else:
                self._send_json(404, {"error": {"message": "not found: %s" % path,
                                                "type": "invalid_request_error",
                                                "code": "not_found"}})
        except GatewayError as exc:
            self._send_error(exc)
        except (BrokenPipeError, ConnectionResetError):
            self.close_connection = True

    def _node_events_intake(self):
        """POST /admin/nodes/events (issue #34): a worker reports its node
        lifecycle. The admin credential gets through like /admin/slots; when
        a worker token env is configured, a worker bearer or HMAC is also
        accepted. The scheduler (with the failover mixin) receives the
        down/up marking target."""
        gw_cfg = self.server.cfg["gateway"]
        raw, body = self._read_json()
        if not self._events_auth_ok():
            token_env = (gw_cfg.get("worker_token_env") or "").strip()
            if not token_env or not events_http.worker_node_authorized(
                    self, gw_cfg, raw):
                return
        try:
            events_http.handle_node_events_intake(
                self, self.server.events, self.server.scheduler, body)
        except GatewayError as exc:
            self._send_error(exc)

    def _task_done_event(self, task_req, record, status):
        """Emit task.completed/task.failed for a task request (issue #34) and
        fire its one-shot X-LOCAILITY-Callback-Url when set. Never raises:
        event delivery must not break the request path."""
        if task_req is None or self.server.events is None:
            return
        etype = (events_mod.TASK_COMPLETED if status < 400
                 else events_mod.TASK_FAILED)
        try:
            event = self.server.events.emit(
                etype, slot=record.get("slot"), model=record.get("model"),
                task_id=task_req.id)
            callback = self.headers.get("X-LOCAILITY-Callback-Url")
            if callback:
                callback = callback.strip()
                # Issue #53: the one-shot callback must pass the same webhook
                # target rules; rejections log the host only, never the URL.
                allowed = self.server.cfg["gateway"]["webhook_allowed_hosts"]
                try:
                    http_security.validate_webhook_target_url(
                        callback, False, allowed)
                except ValueError:
                    host = http_security.url_host(callback)
                    sys.stderr.write(
                        "locaility-gateway: callback to host '%s' not allowed; "
                        "add it to gateway.webhook_allowed_hosts\n"
                        % (host or "?"))
                else:
                    events_mod.dispatch_one_shot_callback(callback, event)
        except Exception:
            pass

    # -- OpenAI-compatible endpoints ------------------------------------------

    def _models(self):
        data = []
        for name in self.server.cfg["models"]:
            loaded, slot = self.server.scheduler.model_location(name)
            data.append({"id": name, "object": "model", "owned_by": "local",
                         "loaded": loaded, "slot": slot})
        self._send_json(200, {"object": "list", "data": data})

    def _proxy(self, path):
        raw, body = self._read_json()
        mode = self.server.cfg["gateway"].get("secret_guard", "redact")
        body, redacted_count, blocked_kinds = secrets.guard_body(body, mode)
        if blocked_kinds:
            raise SecretDetected("request blocked: detected %s" % ", ".join(blocked_kinds))
        # Issue #40: strip foreign provider reasoning/thought signature
        # material before forwarding so backends never see opaque provider
        # blobs (gateway.sanitize_thought_signatures, default true).
        if self.server.cfg["gateway"].get("sanitize_thought_signatures", True):
            body, stripped_count = sanitize.sanitize_request(body)
            if stripped_count > 0:
                raw = json.dumps(body).encode("utf-8")
        if redacted_count > 0:
            raw = json.dumps(body).encode("utf-8")
        model = body.get("model")
        if not isinstance(model, str) or not model:
            raise InvalidRequest('request body has no "model"')
        auto_parsed = selector.parse_auto_target(model)
        if auto_parsed is not None:
            inline_task, inline_tier = auto_parsed
            try:
                pick = selector.select_model(
                    self.server.cfg,
                    self.server.scheduler.snapshot_slots(),
                    task=inline_task,
                    tier=inline_tier,
                    allow_swap=False,
                    require_downloaded=False,
                )
            except ValueError as exc:
                raise UnknownModel(str(exc)) from None
            model = pick["model"]
            body = dict(body, model=model)
            raw = json.dumps(body).encode("utf-8")
        agent = self.headers.get("X-LOCAILITY-Agent") or body.get("user") or "unknown"
        tag = self.headers.get("X-LOCAILITY-Tag")
        task_req = _parse_task_headers(self.headers)
        task = task_req.id if task_req is not None else None
        stream = bool(body.get("stream"))
        started = time.monotonic()
        record = {
            "ts": utc_now_iso(),
            "kind": "local",
            "agent": agent,
            "tag": tag,
            "model": model,
            "slot": None,
            "endpoint": path,
            "status": None,
            "prompt_tokens": None,
            "completion_tokens": None,
            "cached_prompt_tokens": None,
            "queue_ms": None,
            "latency_ms": None,
            "stream": stream,
            "task_id": task,
        }
        try:
            slot_name, base_url, queue_ms = self.server.scheduler.acquire(
                model, float(self.server.cfg["gateway"]["queue_timeout_s"]),
                task=task_req,
            )
        except GatewayError as exc:
            record["status"] = exc.status
            record["outcome"] = exc.code
            record["latency_ms"] = int((time.monotonic() - started) * 1000)
            self.server.usage.append(record)
            raise
        inference_started = time.monotonic()
        record["slot"] = slot_name
        record["queue_ms"] = queue_ms
        if task is not None:  # issue #34: the task is running on a slot now
            self.server.events.emit(events_mod.TASK_STARTED, slot=slot_name,
                                    model=model, task_id=task)
        try:
            self._forward(raw, body, path, base_url, stream, record, inference_started,
                          redacted_count, task_req)
        except OSError:
            record["status"] = 502
            record["outcome"] = "backend_error"
            record["latency_ms"] = int((time.monotonic() - inference_started) * 1000)
            self.server.usage.append(record)
            raise LoadFailed(
                "backend at %s could not be reached" % base_url
            ) from None
        finally:
            # Release the slot that actually served the request: a failover
            # retry (issue #2) rewrites record["slot"] to the sibling slot,
            # and the failed slot was already released without a task-hold
            # finalize inside fail_send. release(None) is a safe no-op for
            # paths that cleared the slot after recording a failed attempt.
            self.server.scheduler.release(record["slot"], task=task_req)

    def _forward(self, raw, body, path, base_url, stream, record, started,
                 redacted_count=0, task_req=None):
        api_model = self.server.scheduler.controller.api_model(body["model"])
        if api_model != body["model"]:  # e.g. MLX serves a model under its repo id
            raw = json.dumps(dict(body, model=api_model)).encode("utf-8")
        # Live view (issue #17): capture the prompt text before the body is
        # forwarded; tracking itself starts only once the backend accepted the
        # request, so failed sends leave nothing behind.
        tracked = self._live_enabled()
        live_prompt = raw if tracked else None
        headers = {
            "Content-Type": self.headers.get("Content-Type", "application/json"),
            "Accept": "text/event-stream" if stream else "*/*",
            "Content-Length": str(len(raw)),
        }
        if self.server.cfg["gateway"]["forward_auth"]:
            auth = self.headers.get("Authorization")
            if auth:
                headers["Authorization"] = auth
        # Issue #2: a transport failure from a configured remote node marks
        # the node down and retries the request once on a healthy sibling;
        # the local backend keeps the plain 502 behavior (re-raised OSError,
        # recorded by the caller) so single-machine setups are unchanged.
        live_req_id = None
        failed_slot = None
        conn = None
        try:
            try:
                conn, resp = node_health.attempt_backend(
                    base_url, path, raw, headers, stream)
            except OSError:
                failed_slot = record["slot"]
                if not node_health.failover_applies(self.server, failed_slot):
                    raise
                # Issue #2: one retry on a healthy sibling; the failed
                # attempt gets its own 502 row and its slot is cleaned up
                # inside failover_resend, and a retry failure takes the
                # plain 502 path (no cascade, no node marking).
                conn, resp, base_url, raw = node_health.failover_resend(
                    self.server, record, task_req, record["model"], body,
                    raw, headers, base_url, path, stream, failed_slot,
                    started)
        except OSError:
            # Live view (issue #17): drop the slot entry if this request was
            # tracked but never finalized (backend_unreachable cleanup; a
            # no-op when tracking had not started or already finished).
            if conn is not None:
                conn.close()
            self.server.live.remove_slot(record["slot"], request_id=live_req_id)
            record["status"] = 502
            record["outcome"] = "backend_error"
            record["latency_ms"] = int((time.monotonic() - started) * 1000)
            self.server.usage.append(record)
            raise LoadFailed(
                "backend at %s could not be reached" % base_url
            ) from None
        if live_prompt is not None:
            live_req_id = self._start_live_tracking(
                record["slot"], record["model"], task_req, live_prompt
            )
        try:
            record["status"] = resp.status
            record["outcome"] = "ok" if resp.status < 400 else "backend_error"
            self._task_done_event(task_req, record, resp.status)  # issue #34
            self.send_response(resp.status)
            for name, value in resp.getheaders():
                if name.lower() not in _HOP_BY_HOP:
                    self.send_header(name, value)
            self.send_header("X-LOCAILITY-Model", record["model"])
            self.send_header("X-LOCAILITY-Slot", record["slot"])
            self.send_header("X-LOCAILITY-Queue-Ms", str(record["queue_ms"]))
            # Issue #2: a request that failed over to a sibling slot after
            # its first node died shows the client which slot served it.
            if failed_slot is not None:
                for name, value in node_health.failover_headers(
                        failed_slot, record["slot"]).items():
                    self.send_header(name, value)
            if redacted_count > 0:
                self.send_header("X-LOCAILITY-Secrets-Redacted", str(redacted_count))
            if stream:
                self.send_header("Connection", "close")
                self.close_connection = True
            self.end_headers()
            if stream:
                dropped = False
                try:
                    dropped = self._stream_response(resp, record, started,
                                                    record["slot"] if tracked else None)
                finally:
                    # Live view (issue #17): the stream is over; mark it done
                    # (with frozen elapsed/rate) before releasing the slot.
                    if tracked:
                        self._end_live(record["slot"], request_id=live_req_id)
                if not dropped:
                    self._finish_usage(record, started)
            else:
                try:
                    payload = resp.read()
                except OSError:
                    # Issue #2: the connection died after the headers went
                    # out, so no retry is possible. A configured remote node
                    # is marked down and its slot invalidated with the
                    # failure recorded under the status stamped at header
                    # time; the local backend keeps the reference's error
                    # propagation (the caller records the 502 and answers
                    # LoadFailed).
                    dropped = node_health.mid_stream_failure(
                        self.server, record, started, record["slot"])
                    # Live view (issue #17): the reply never landed; drop the
                    # slot entry if it still belongs to this request.
                    if tracked:
                        self.server.live.remove_slot(record["slot"], request_id=live_req_id)
                    if dropped:
                        # The record is already appended and the caller's
                        # finally releases the slot; answer LoadFailed so the
                        # client still gets an error body (a second status
                        # line, which do_POST tolerates post-header).
                        raise LoadFailed(
                            "backend at %s could not be reached" % base_url
                        ) from None
                    raise
                self._absorb_usage(payload, record)
                # Log before the client sees the reply: it may query
                # /admin/usage the moment the response lands.
                self._finish_usage(record, started)
                # Live view (issue #17): finalize before the bytes go out.
                if tracked:
                    self._finish_live(
                        record["slot"], live.extract_response_text(payload), request_id=live_req_id
                    )
                self.wfile.write(payload)
                self.wfile.flush()
            return resp.status
        finally:
            conn.close()

    def _proxy_protocol(self, proto):
        _, body = self._read_json()
        mode = self.server.cfg["gateway"].get("secret_guard", "redact")
        body, redacted_count, blocked_kinds = secrets.guard_body(body, mode)
        if blocked_kinds:
            raise SecretDetected("request blocked: detected %s" % ", ".join(blocked_kinds))
        # Issue #40: sanitize the native body before protocol translation, so
        # reasoning/signature material never reaches the backend (mirrors
        # sanitize_request_if_enabled in the Rust protocol adapters).
        if self.server.cfg["gateway"].get("sanitize_thought_signatures", True):
            body, _ = sanitize.sanitize_request(body)
        model = body.get("model")
        if not isinstance(model, str) or not model:
            raise InvalidRequest('request body has no "model"')
        auto_parsed = selector.parse_auto_target(model)
        if auto_parsed is not None:
            inline_task, inline_tier = auto_parsed
            try:
                pick = selector.select_model(
                    self.server.cfg,
                    self.server.scheduler.snapshot_slots(),
                    task=inline_task,
                    tier=inline_tier,
                    allow_swap=False,
                    require_downloaded=False,
                )
            except ValueError as exc:
                raise UnknownModel(str(exc)) from None
            model = pick["model"]
            body = dict(body, model=model)
        agent = self.headers.get("X-LOCAILITY-Agent") or body.get("user") or "unknown"
        tag = self.headers.get("X-LOCAILITY-Tag")
        task_req = _parse_task_headers(self.headers)
        task = task_req.id if task_req is not None else None
        stream = bool(body.get("stream"))
        openai_body = (
            protocols.anthropic_to_openai(body)
            if proto == "anthropic"
            else protocols.responses_to_openai(body)
        )
        endpoint = "/v1/messages" if proto == "anthropic" else "/v1/responses"
        started = time.monotonic()
        record = {
            "ts": utc_now_iso(),
            "kind": "local",
            "agent": agent,
            "tag": tag,
            "model": model,
            "slot": None,
            "endpoint": endpoint,
            "status": None,
            "prompt_tokens": None,
            "completion_tokens": None,
            "cached_prompt_tokens": None,
            "queue_ms": None,
            "latency_ms": None,
            "stream": stream,
            "task_id": task,
        }
        try:
            slot_name, base_url, queue_ms = self.server.scheduler.acquire(
                model, float(self.server.cfg["gateway"]["queue_timeout_s"]),
                task=task_req,
            )
        except GatewayError as exc:
            record["status"] = exc.status
            record["outcome"] = exc.code
            record["latency_ms"] = int((time.monotonic() - started) * 1000)
            self.server.usage.append(record)
            raise
        inference_started = time.monotonic()
        record["slot"] = slot_name
        record["queue_ms"] = queue_ms
        if task is not None:  # issue #34: the task is running on a slot now
            self.server.events.emit(events_mod.TASK_STARTED, slot=slot_name,
                                    model=model, task_id=task)
        tracked = False  # live view (issue #17); set once the body is ready
        try:
            api_model = self.server.scheduler.controller.api_model(model)
            fwd_body = dict(openai_body, model=api_model)
            raw = json.dumps(fwd_body).encode("utf-8")
            # Live view (issue #17): capture the prompt text before raw is
            # forwarded; tracking starts only once the backend accepted the
            # request, so failed sends leave nothing behind.
            tracked = self._live_enabled()
            live_prompt = raw if tracked else None
            headers = {
                "Content-Type": "application/json",
                "Accept": "text/event-stream" if stream else "*/*",
                "Content-Length": str(len(raw)),
            }
            if self.server.cfg["gateway"]["forward_auth"]:
                auth = self.headers.get("Authorization")
                if auth:
                    headers["Authorization"] = auth
            # Issue #2: a transport failure from a configured remote node
            # marks the node down and retries the request once on a healthy
            # sibling; the local backend keeps the plain 502 behavior so
            # single-machine setups are unchanged.
            live_req_id = None
            failed_slot = None
            try:
                try:
                    conn, resp = node_health.attempt_backend(
                        base_url, "/v1/chat/completions", raw, headers, stream)
                except OSError:
                    failed_slot = record["slot"]
                    if not node_health.failover_applies(self.server, failed_slot):
                        raise
                    conn, resp, base_url, raw = node_health.failover_resend(
                        self.server, record, task_req, model, fwd_body, raw,
                        headers, base_url, "/v1/chat/completions", stream,
                        failed_slot, inference_started)
            except OSError:
                # Live view (issue #17): the reply never landed; drop the
                # slot entry if tracking had started (backend_unreachable
                # cleanup; a no-op when tracking had not started).
                if tracked:
                    self.server.live.remove_slot(record["slot"], request_id=live_req_id)
                record["status"] = 502
                record["outcome"] = "backend_error"
                record["latency_ms"] = int((time.monotonic() - inference_started) * 1000)
                self.server.usage.append(record)
                raise LoadFailed(
                    "backend at %s could not be reached" % base_url) from None
            if live_prompt is not None:
                live_req_id = self._start_live_tracking(record["slot"], model, task_req, live_prompt)
            # After a failover retry (issue #2) the serving slot is the
            # retry's slot; the header, live-view, and queue-time code below
            # all use it. release(record["slot"]) in the finally likewise
            # releases the slot that actually served the request.
            slot_name = record["slot"]
            queue_ms = record["queue_ms"]
            try:
                record["status"] = resp.status
                record["outcome"] = "ok" if resp.status < 400 else "backend_error"
                self._task_done_event(task_req, record, resp.status)  # issue #34
                if resp.status >= 400:
                    payload = resp.read()
                    self._finish_usage(record, inference_started)
                    # Live view (issue #17): the reply is complete even when it
                    # is an error; record its text and mark done.
                    if tracked:
                        self._finish_live(
                            slot_name, live.extract_response_text(payload), request_id=live_req_id
                        )
                    self.send_response(resp.status)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(payload)))
                    self.end_headers()
                    self.wfile.write(payload)
                    return
                if stream:
                    self.send_response(200)
                    self.send_header("Content-Type", "text/event-stream")
                    self.send_header("Cache-Control", "no-cache")
                    self.send_header("X-LOCAILITY-Model", model)
                    self.send_header("X-LOCAILITY-Slot", slot_name)
                    self.send_header("X-LOCAILITY-Queue-Ms", str(queue_ms))
                    # Issue #2: a request that failed over to a sibling slot
                    # after its first node died shows the client which slot
                    # served it.
                    if failed_slot is not None:
                        for name, value in node_health.failover_headers(
                                failed_slot, slot_name).items():
                            self.send_header(name, value)
                    if redacted_count > 0:
                        self.send_header("X-LOCAILITY-Secrets-Redacted", str(redacted_count))
                    self.send_header("Connection", "close")
                    self.close_connection = True
                    self.end_headers()
                    tokens_folded = 0
                    # Issue #2: set when a remote node drops the stream
                    # mid-response; the frame loop stops early and reports the
                    # failure on the stream instead of appending usage again.
                    stream_dropped = False

                    def _lines():
                        nonlocal tokens_folded, stream_dropped
                        buf = b""
                        while True:
                            try:
                                chunk = resp.read1(65536)
                            except OSError:
                                # Issue #2: the backend died mid-stream. A slot
                                # on a configured remote node records the
                                # failure (with the status stamped when the
                                # headers arrived) and stops the generator so
                                # the frame loop reports it on the stream; a
                                # local slot re-raises for the reference's raw
                                # error passthrough.
                                if not node_health.mid_stream_failure(
                                        self.server, record, inference_started,
                                        record["slot"]):
                                    raise
                                stream_dropped = True
                                return
                            if not chunk:
                                break
                            buf += chunk
                            while b"\n" in buf:
                                line, buf = buf.split(b"\n", 1)
                                if tracked:
                                    # Live view (issue #17): tap the backend
                                    # SSE lines pre-translation, so the deltas
                                    # are plain OpenAI chunks. Token counts
                                    # ride the usage chunk when the backend
                                    # sends one; fold them in as they land.
                                    tokens_folded = self.server.live.fold_chunk(
                                        slot_name, line,
                                        record.get("completion_tokens"),
                                        tokens_folded,
                                    )
                                yield line
                        if buf:
                            yield buf
                    gen = (
                        protocols.iter_anthropic_sse(_lines(), model, record, inference_started)
                        if proto == "anthropic"
                        else protocols.iter_responses_sse(_lines(), model, record, inference_started)
                    )
                    try:
                        for frame in gen:
                            # Issue #2: a remote node dropped the stream;
                            # stop before writing the buffered translated
                            # frames (including the done frame) so the failure
                            # is the last thing on the stream.
                            if stream_dropped:
                                break
                            self.wfile.write(frame)
                            self.wfile.flush()
                    finally:
                        # Live view (issue #17): the stream is over; mark done
                        # before releasing the slot.
                        if tracked:
                            self._end_live(slot_name, request_id=live_req_id)
                    if stream_dropped:
                        # Issue #2: the failure is already recorded
                        # (mid_stream_failure appended the usage row); tell
                        # the client on the stream itself and skip the second
                        # usage append.
                        message = "node '%s' dropped mid-stream while serving '%s'" % (
                            self.server.scheduler.slot_node(record["slot"]),
                            record["model"])
                        try:
                            self.wfile.write(
                                node_health.stream_error_event(message).encode("utf-8"))
                            self.wfile.flush()
                        except (BrokenPipeError, ConnectionResetError):
                            self.close_connection = True
                    else:
                        self._finish_usage(record, inference_started)
                else:
                    # Issue #2: the client holds no bytes of a failed body
                    # yet, so a connection that dies mid-response retries once
                    # on a healthy sibling (parity with Rust's
                    # collect_or_failover). A send that already failed over
                    # does not cascade (allow_failover=False), and the local
                    # node never fails over; those keep the plain 502 path in
                    # the outer handler. The retry's response status rides the
                    # record (stamped inside failover_resend), and the reply
                    # is parsed and sent like a first-try 200 either way.
                    payload, collect_failed = node_health.collect_or_failover(
                        self.server, resp, record, task_req, model, fwd_body,
                        raw, headers, base_url, "/v1/chat/completions",
                        inference_started, failed_slot is None)
                    if collect_failed is not None:
                        # The record points at the retry slot now: refresh the
                        # serving-slot locals so the headers below and the
                        # finally's release land on the slot that served.
                        slot_name = record["slot"]
                        queue_ms = record["queue_ms"]
                    self._absorb_usage(payload, record)
                    parsed_resp = json.loads(payload.decode("utf-8"))
                    translated = (
                        protocols.openai_to_anthropic(parsed_resp, model)
                        if proto == "anthropic"
                        else protocols.openai_to_responses(parsed_resp, model)
                    )
                    out_bytes = json.dumps(translated).encode("utf-8")
                    self._finish_usage(record, inference_started)
                    # Live view (issue #17): finalize before the bytes go out.
                    if tracked:
                        self._finish_live(
                            slot_name, live.extract_response_text(payload), request_id=live_req_id
                        )
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(out_bytes)))
                    self.send_header("X-LOCAILITY-Model", model)
                    self.send_header("X-LOCAILITY-Slot", slot_name)
                    self.send_header("X-LOCAILITY-Queue-Ms", str(queue_ms))
                    # Issue #2: a request that failed over to a sibling slot
                    # after its node died shows the client which slot served
                    # it (pre-header send or mid-response collect; at most one
                    # applies, since a collect never cascades).
                    if collect_failed is not None or failed_slot is not None:
                        for name, value in node_health.failover_headers(
                                collect_failed if collect_failed is not None
                                else failed_slot, slot_name).items():
                            self.send_header(name, value)
                    if redacted_count > 0:
                        self.send_header("X-LOCAILITY-Secrets-Redacted", str(redacted_count))
                    self.end_headers()
                    self.wfile.write(out_bytes)
                    self.wfile.flush()
            finally:
                conn.close()
        except OSError:
            # Live view (issue #17): the reply never landed; drop the slot
            # entry if it still belongs to this request.
            # record["slot"] is the serving slot after any failover (and None
            # when a retry send already released and cleared it), so the live
            # cleanup and the release below never touch a stale slot.
            if tracked:
                self.server.live.remove_slot(record["slot"], request_id=live_req_id)
            record["status"] = 502
            record["outcome"] = "backend_error"
            record["latency_ms"] = int((time.monotonic() - inference_started) * 1000)
            self.server.usage.append(record)
            raise LoadFailed("backend at %s could not be reached" % base_url) from None
        finally:
            self.server.scheduler.release(record["slot"], task=task_req)

    def _finish_usage(self, record, started):
        record["latency_ms"] = int((time.monotonic() - started) * 1000)
        self.server.usage.append_record(record)

    def _stream_response(self, resp, record, started, live_slot=None):
        """Pass SSE bytes through as they arrive, watching for usage chunks.
        Returns True when a mid-stream backend failure (issue #2) was
        finalized here: the usage record is already appended with the status
        stamped at header time and an SSE error event told the client, so
        the caller skips its own usage append. A local failure re-raises so
        the caller keeps the reference's raw error passthrough."""
        buf = b""
        tracker = self.server.live if live_slot else None
        tokens_folded = 0
        while True:
            try:
                chunk = resp.read1(65536)
            except OSError:
                # Issue #2: the backend died mid-stream. A slot on a
                # configured remote node is finalized here (record appended,
                # node marked down, slot invalidated) and the client gets an
                # SSE error event before the stream closes cleanly; the slot
                # release and task-hold finalize belong to the caller's
                # finally. A local failure re-raises.
                if not node_health.mid_stream_failure(
                        self.server, record, started, record["slot"]):
                    raise
                message = "node '%s' dropped mid-stream while serving '%s'" % (
                    self.server.scheduler.slot_node(record["slot"]),
                    record["model"])
                try:
                    self.wfile.write(
                        node_health.stream_error_event(message).encode("utf-8"))
                    self.wfile.flush()
                except (BrokenPipeError, ConnectionResetError):
                    self.close_connection = True
                return True
            if not chunk:
                break
            try:
                self.wfile.write(chunk)
                self.wfile.flush()
            except (BrokenPipeError, ConnectionResetError):
                self.close_connection = True
                return False  # client went away; backend connection closes in finally
            buf += chunk
            while b"\n" in buf:
                line, buf = buf.split(b"\n", 1)
                self._scan_usage_line(line, record, started)
                if tracker is not None:
                    # Live view (issue #17): tap the same lines the usage
                    # scanner reads. Token counts ride the usage chunk when
                    # the backend sends one; fold them in as they land.
                    tokens_folded = tracker.fold_chunk(
                        live_slot, line, record.get("completion_tokens"), tokens_folded
                    )
        return False

    def _scan_usage_line(self, line, record, started):
        line = line.strip()
        if not line.startswith(b"data:"):
            return
        payload = line[len(b"data:"):].strip()
        if not payload or payload == b"[DONE]":
            return
        try:
            obj = json.loads(payload.decode("utf-8"))
        except (ValueError, UnicodeDecodeError):
            return
        if record.get("ttft_ms") is None and isinstance(obj, dict) \
                and protocols.chunk_has_content(obj):
            record["ttft_ms"] = int((time.monotonic() - started) * 1000)
        _take_usage(obj, record)

    def _absorb_usage(self, payload, record):
        if not _USAGE_CHUNK_RE.search(payload):
            return
        try:
            obj = json.loads(payload.decode("utf-8"))
        except (ValueError, UnicodeDecodeError):
            return
        _take_usage(obj, record)

    # -- admin endpoints ------------------------------------------------------

    def _admin_live(self):
        """GET /admin/live: the live view of the slots that are running right
        now (issue #17). Admin auth is enforced first (issue #53), then
        dashboard.live_content and the caller rules: a configured admin token
        must be presented even from loopback, otherwise only loopback peers
        get content; everyone else gets 403."""
        if not self._admin_authorized():
            return
        enabled = self._live_enabled()
        token_env = self.server.cfg["gateway"]["admin_token_env"]
        token_required = bool((os.environ.get(token_env) or "").strip())
        allowed = live.is_live_allowed(
            enabled, self._peer_is_loopback(), token_required,
            self._has_valid_admin_token()
        )
        if not allowed:
            self._send_json(
                403,
                {"error": {"message": "live content is disabled or the caller is not allowed to see it",
                           "type": "gateway", "code": "live_forbidden"}},
            )
            return
        self._send_json(200, {"enabled": enabled, "max_lines": self.server.live.max_lines, "slots": self.server.live.snapshot()})

    def _admin_load(self):
        _, body = self._read_json()
        model = body.get("model")
        if not isinstance(model, str) or not model:
            raise InvalidRequest('body has no "model"')
        entry = self.server.scheduler.admin_load(model, body.get("slot"))
        self._send_json(200, entry)

    def _admin_unload(self):
        _, body = self._read_json()
        all_slots = bool(body.get("all"))
        entries = self.server.scheduler.admin_unload(
            model=body.get("model"),
            slot_name=body.get("slot"),
            all_slots=all_slots,
        )
        for entry in entries:
            name = entry.get("name")
            if name:
                self.server.live.remove_slot(name)
        if all_slots:
            self.server.live.clear_done()
        self._send_json(200, {"slots": entries})

    def _admin_nodes(self):
        """GET /admin/nodes (issue #33): the shared node-view payload, a
        `host` summary of the local gateway plus one enriched entry per
        remote worker node (health state, routing metadata, slot allowance,
        transport, and security badges). Secret material never appears: only
        booleans say whether a node's signing key or token env var is
        configured. Same admin auth as /admin/slots."""
        host, entries = node_view.build_nodes_payload(self.server)
        self._send_json(200, {"host": host, "nodes": entries})

    def _admin_nodes_discover(self):
        """POST /admin/nodes/discover: run a discovery pass now (issue #1):
        merge nodes from the configured source into the live config, refresh
        the scheduler's routing metadata and the health monitor, then probe
        the configured seeds for liveness. Same admin auth as /admin/nodes.
        Discovery failures are 400s; a broken source never takes the gateway
        down."""
        try:
            outcome = node_discovery.discover_into(self.server)
        except ValueError as exc:
            self._send_json(400, {"error": {"message": str(exc),
                                            "type": "invalid_request_error"}})
            return
        probes = node_discovery.probe_seeds(self.server)
        self._send_json(200, {"discovery": outcome, "seeds": probes})

    def _drain_body(self):
        """Read and discard any request body so HTTP/1.1 keep-alive stays
        in sync; the task admin routes take no meaningful body."""
        length = int(self.headers.get("Content-Length") or 0)
        if length:
            self.rfile.read(length)

    def _tasks_release_all(self):
        """POST /admin/tasks/release-all: end every task's slot holds so the
        slots free up for waiting tasks (issue #16)."""
        self._drain_body()
        holds = self.server.task_holds
        if holds is None:
            raise InvalidRequest("task holds are not enabled")
        freed = holds.release_all()
        for task_id, slot_name in freed:
            self.server.scheduler.clear_hold(task_id, slot_name)
        self._send_json(200, {"released": len(freed)})

    def _task_action(self, path):
        """POST /admin/tasks/<id>/release and /admin/tasks/<id>/heartbeat
        (issue #16). The trailing segment is the action; anything else 404s."""
        self._drain_body()
        parts = [p for p in path.split("/") if p]  # admin, tasks, <id>, <action>
        task_id = urllib.parse.unquote(parts[2]) if len(parts) > 2 else ""
        action = parts[3] if len(parts) > 3 else ""
        holds = self.server.task_holds
        if holds is None:
            raise InvalidRequest("task holds are not enabled")
        if not task_id:
            self._send_json(404, {"error": {"message": "not found: %s" % path,
                                            "type": "invalid_request_error",
                                            "code": "not_found"}})
            return
        if action == "release":
            freed = holds.release(task_id)
            for freed_task, slot_name in freed:
                self.server.scheduler.clear_hold(freed_task, slot_name)
            self._send_json(200, {"released": len(freed), "task": task_id})
        elif action == "heartbeat":
            if not holds.heartbeat(task_id):
                self._send_json(404, {"error": {"message": "no hold for task %r" % task_id,
                                                "type": "invalid_request_error",
                                                "code": "not_found"}})
                return
            self._send_json(200, {"ok": True, "task": task_id})
        else:
            self._send_json(404, {"error": {"message": "not found: %s" % path,
                                            "type": "invalid_request_error",
                                            "code": "not_found"}})

    def _usage(self, query):
        since = parse_since(query.get("since", [None])[0])
        group_by = query.get("group_by", ["model"])[0]
        self._send_json(200, self.server.usage.report(since, group_by))

    def _health_payload(self):
        gw = self.server.cfg.get("gateway", {})
        queued, running = self.server.scheduler.queued_and_running()
        return {
            "status": "ok",
            "version": VERSION,
            "slots": len(self.server.scheduler.slots),
            "queued": queued,
            "running": running,
            "idle_timeout_s": gw.get("idle_timeout_s", 0),
            "nodes": len(self.server.cfg.get("nodes") or {}),
        }

    def _ws_snapshot(self):
        """The /dashboard/ws snapshot, in the same shapes as the Rust gateway:
        health (the same fields as GET /health: running, idle_timeout_s,
        nodes), slots, queue, the node topology (host summary plus enriched
        worker entries, issue #33), and the model usage report."""
        from locaility import resources

        # Node topology (issue #33): the local host summary plus enriched
        # worker entries, in the same shape as GET /admin/nodes.
        host, nodes = node_view.build_nodes_payload(self.server)
        return json.dumps({
            "type": "snapshot",
            "health": self._health_payload(),
            "slots": {"slots": self.server.scheduler.snapshot_slots()},
            "queue": self.server.scheduler.snapshot_queue(),
            "host": host,
            "nodes": nodes,
            "usage": self.server.usage.report(None, "model"),
            # Reserve preset and the app-guard assessment (issue #22). The
            # assessment quantizes app memory to whole GiB, so it only changes
            # when an app starts/stops or crosses a GiB boundary: no push churn.
            "resources": resources.snapshot(),
        })

    def _usage_skip(self):
        _, body = self._read_json()
        reason = body.get("reason")
        if not isinstance(reason, str) or not reason:
            raise InvalidRequest('body has no "reason"')
        record = {
            "ts": utc_now_iso(),
            "kind": "skip",
            "agent": body.get("agent") or "unknown",
            "tag": body.get("tag"),
            "model": body.get("model"),
            "reason": reason,
        }
        self.server.usage.append(record)
        self._send_json(201, {"recorded": record})

    def _usage_cloud(self):
        """POST /admin/usage/cloud (issue #18): record cloud-side token usage
        for one task, so the dashboard can show recorded cloud tokens alongside
        local ones. Body: {agent?, task_id, tokens_in, tokens_out,
        cached_tokens?, model?, tag?, reason?}. Mirrors gateway/src/admin.rs
        usage_cloud."""
        _, body = self._read_json()
        task_id = body.get("task_id")
        if not isinstance(task_id, str) or not task_id:
            raise InvalidRequest('body has no "task_id"')
        tokens_in = _int_field(body, "tokens_in")
        tokens_out = _int_field(body, "tokens_out")
        if tokens_in is None or tokens_out is None:
            raise InvalidRequest('body has no "tokens_in"/"tokens_out"')
        # Cached tokens are a subset of the input tokens; clamp to keep rows honest.
        cached = (_int_field(body, "cached_tokens") or 0)
        cached = min(cached, tokens_in)
        record = {
            "ts": utc_now_iso(),
            "agent": body.get("agent") or "unknown",
            "task_id": task_id,
            "model": body.get("model"),
            "tag": body.get("tag"),
            "tokens_in": tokens_in,
            "tokens_out": tokens_out,
            "cached_tokens": cached,
            "reason": body.get("reason"),
        }
        self.server.usage.append_cloud(record)
        self._send_json(201, {"recorded": record})


# ---------------------------------------------------------------------------
# Server and entry point
# ---------------------------------------------------------------------------


class GatewayServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def server_bind(self):
        # Skip HTTPServer's socket.getfqdn() lookup, which can stall for many seconds
        # on machines without working reverse DNS (seen on macOS CI runners).
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address[:2]

    def __init__(self, addr, cfg, scheduler, usage):
        super().__init__(addr, GatewayHandler)
        self.cfg = cfg
        self.scheduler = scheduler
        self.usage = usage
        self.task_holds = None  # TaskHolds instance, wired by main() (issue #16)
        self.live = live.LiveTracker()  # live-view tracker (issue #17)
        # Node health monitor (issue #2): per-node probe state and the
        # /admin/nodes + dashboard snapshot source. The background probe loop
        # (node_health.NodeHealthLoop) is started by main() and wired here.
        self.node_health = node_health.NodeHealth()
        # Nodes added by discovery (issue #1): only the names merged from the
        # discovery source (static collisions are not "discovered"), for the
        # /admin/nodes source label. Managed by node_discovery.discover_into.
        self.discovered_nodes = set()
        # Event bus plumbing (issue #34): the bus fans out slot/queue/task and
        # node events to SSE/WS/wait consumers, webhooks, and the Unix socket.
        # main() starts the dispatcher and socket server and stops them on
        # shutdown; the scheduler emits through bus via Scheduler._emit.
        self.events = events_mod.EventBus()
        self.webhooks = events_mod.WebhookRegistry(static_hooks=cfg.get("webhooks") or [])
        self.event_dispatcher = None
        self.event_socket_server = None
        dash = cfg.get("dashboard") if isinstance(cfg, dict) else None
        if isinstance(dash, dict) and dash.get("live_max_lines") is not None:
            self.live.set_max_lines(dash.get("live_max_lines"))
        self.config_path = None

    def reload(self):
        """Re-read the config file and apply model changes without a restart (spec 3.3).

        New and changed models take effect at once. Removed models stop accepting requests;
        if one is loaded it stays in its slot until it is evicted or unloaded. Slot and port
        changes need a restart and are reported, not applied."""
        if not self.config_path:
            raise InvalidRequest("gateway was started without a config file")
        new = load_gateway_config(self.config_path)
        sched = self.scheduler
        with sched.cond:
            old_models = dict(self.cfg["models"])
            self.cfg["models"].clear()
            self.cfg["models"].update(new["models"])
            for gkey in ("secret_guard", "idle_timeout_s", "idle_check_interval_s",
                         "node_health_interval_s", "node_health_timeout_s",
                         "node_failure_threshold", "sanitize_thought_signatures",
                         "allowed_hosts", "webhook_allowed_hosts"):
                if gkey in new.get("gateway", {}):
                    self.cfg["gateway"][gkey] = new["gateway"][gkey]
            for key in ("defaults", "server_args", "server_bin", "python", "threads", "load_timeout", "dashboard", "nodes", "discovery"):
                if key in new:
                    self.cfg[key] = new[key]
            sched.controller.reset()
            sched.cond.notify_all()
        # Node health (issue #2): register nodes added by the reload and drop
        # entries for removed ones, so /admin/nodes is accurate right away
        # even with polling disabled. Mirrors admin::reload in the Rust
        # gateway.
        self.node_health.sync_config(self.cfg)
        # Node discovery (issue #1): the reload may have changed the
        # discovery settings. When the new mode is not "static", re-run
        # discovery (merges nodes, refreshes the scheduler's routing
        # metadata, re-syncs the health monitor); otherwise just refresh the
        # mirrored node routing from the copied config.
        if (self.cfg.get("discovery") or {}).get("mode") != "static":
            try:
                node_discovery.discover_into(self)
            except ValueError as exc:
                sys.stderr.write(
                    "locaility-gateway: post-reload discovery failed: %s\n" % exc
                )
        else:
            sched.sync_node_meta()
        old_slots = [(s["name"], float(s.get("memory_gib") or 0)) for s in self.cfg.get("slots", [])]
        new_slots = [(s["name"], float(s.get("memory_gib") or 0)) for s in new.get("slots", [])]
        return {
            "added": sorted(set(new["models"]) - set(old_models)),
            "removed": sorted(set(old_models) - set(new["models"])),
            "changed": sorted(k for k in new["models"] if k in old_models and new["models"][k] != old_models[k]),
            "restart_needed": old_slots != new_slots or new["gateway"].get("port") != self.cfg["gateway"].get("port"),
        }


def main(argv=None):
    parser = argparse.ArgumentParser(
        prog="locaility.gateway", description="locaility gateway reference prototype"
    )
    parser.add_argument("--config", default=None,
                        help="path to config.json (default: locaility.paths.config_path())")
    parser.add_argument("--state-dir", default=None,
                        help="directory for the usage database locaility.db (default: $LOCAILITY_STATE or locaility.paths.state_dir())")
    parser.add_argument("--host", default=None, help="override gateway host")
    parser.add_argument("--port", type=int, default=None, help="override gateway port")
    parser.add_argument("--allow-insecure-lan", action="store_true",
                        help="allow non-loopback bind without an admin token (not recommended)")
    args = parser.parse_args(argv)

    config_path = args.config or default_config_path()
    cfg = load_gateway_config(config_path)
    state_dir = args.state_dir or os.environ.get("LOCAILITY_STATE") or default_state_dir()
    host = args.host or cfg["gateway"]["host"]
    # Issue #53: Host allowlist guard reads cfg["gateway"]["host"], so a
    # --host CLI override must be reflected there (mirrors gateway/src/main.rs).
    cfg["gateway"]["host"] = host
    port = args.port if args.port is not None else int(cfg["gateway"]["port"])
    allow_insecure = bool(args.allow_insecure_lan or cfg["gateway"].get("allow_insecure_lan", False))
    token_env = cfg["gateway"]["admin_token_env"]
    ok, msg = validate_gateway_auth(host, token_env, os.environ.get(token_env), allow_insecure)
    if not ok:
        sys.stderr.write("locaility-gateway: %s\n" % msg)
        return 2
    if msg:
        sys.stderr.write("locaility-gateway: %s\n" % msg)

    controller = make_controller(cfg)
    usage = UsageLog(state_dir)
    try:
        from locaility import history
        sampler = getattr(usage, "_history_sampler", None)
    except Exception:
        sampler = None
    scheduler = Scheduler(cfg, controller, usage)
    if sampler is not None:
        sampler.scheduler = scheduler
    server = GatewayServer((host, port), cfg, scheduler, usage)
    server.config_path = config_path

    # Node discovery (issue #1): merge nodes from the configured source once
    # at startup when the mode is not "static". Best effort like the Rust
    # gateway's run_startup: a broken source is logged, never fatal, and the
    # gateway keeps serving with whatever nodes the config already had.
    if (cfg.get("discovery") or {}).get("mode") != "static":
        node_discovery.run_startup(server)

    # Probe the configured seeds once so the first requests see current
    # liveness (issue #1), mirroring the Rust gateway's startup probe.
    # Failures feed the same thresholds as the background health loop.
    seed_probes = node_discovery.probe_seeds(server)
    if seed_probes:
        healthy = sum(1 for probe in seed_probes if probe["ok"])
        print("locaility gateway: discovery seeds: %d/%d healthy"
              % (healthy, len(seed_probes)), file=sys.stderr, flush=True)

    # Monitor sampler (issue #23): background CPU/RAM/VRAM samples plus
    # crash/OOM capture, mirroring monitor::spawn_sampler in the Rust
    # gateway. Config is re-read each tick, so "monitor.enabled": false
    # pauses sampling until the file changes again.
    try:
        from locaility import monitor as monitor_mod
        monitor_sampler = monitor_mod.Sampler(usage, config_path)
        monitor_sampler.start()
    except Exception:
        monitor_sampler = None  # the monitor is optional; the gateway still serves

    # Energy sampler (issue #24): background GPU/CPU watts, generation input,
    # and Wh integration, mirroring energy::spawn_sampler in the Rust gateway.
    # Config is re-read each tick, so "energy.enabled": false pauses sampling.
    try:
        from locaility import energy as energy_mod
        energy_sampler = energy_mod.Sampler(usage, config_path)
        energy_sampler.start()
    except Exception:
        energy_sampler = None  # energy tracking is optional; the gateway still serves

    # Task holds (issue #16): persistent per-slot claims backed by the usage
    # database, restored on startup so a restart does not hand a held slot to
    # another task, and swept periodically to free expired holds.
    from locaility import usage_db
    gw_cfg = cfg.get("gateway", {})
    holds = TaskHolds(
        usage_db.db_path(state_dir),
        TaskHoldConfig(
            hold_expiry_s=int(gw_cfg.get("task_hold_expiry_s", 1800)),
            crash_grace_s=int(gw_cfg.get("task_crash_grace_s", 60)),
            heartbeat_expiry_s=int(gw_cfg.get("task_heartbeat_expiry_s", 120)),
            queue_reconnect_grace_s=int(gw_cfg.get("task_queue_reconnect_grace_s", 300)),
            max_fix_rounds=int(gw_cfg.get("max_fix_rounds", 5)),
        ),
    )
    scheduler.task_holds = holds
    server.task_holds = holds
    scheduler.restore_holds(holds.restore())
    reaper = TaskReaper(scheduler, holds, gw_cfg.get("idle_check_interval_s", 30))
    reaper.start()

    # Event bus plumbing (issue #34): the scheduler emits slot/queue/task
    # transitions through this bus; the dispatcher delivers due webhooks and
    # the unix socket streams NDJSON to local consumers ("none" or "" in
    # gateway.event_socket disables the socket).
    scheduler.events = server.events
    server.event_dispatcher = events_mod.WebhookDispatcher(
        server.events, server.webhooks)
    server.event_dispatcher.start()
    raw_sock = gw_cfg.get("event_socket")
    if raw_sock is None:
        sock_path = os.path.join(state_dir, "events.sock")
    else:
        sock_path = str(raw_sock).strip()
    if sock_path and sock_path.lower() != "none":
        try:
            server.event_socket_server = events_mod.UnixEventSocketServer(
                server.events, sock_path)
            server.event_socket_server.start()
        except OSError as exc:
            sys.stderr.write(
                "locaility-gateway: event socket %s unavailable: %s\n"
                % (sock_path, exc))
            server.event_socket_server = None

    # Node health monitor (issue #2): probes remote nodes and drives the
    # scheduler's down-node failover. Re-reads the config each cycle, so
    # /admin/reload changes (interval, threshold, node list) take effect
    # without a restart. Stopped with the reaper on shutdown.
    node_health_loop = node_health.NodeHealthLoop(
        config_path, lambda: cfg, scheduler, server.node_health,
        events=server.events  # issue #34: announce node.down/up on the bus
    )
    node_health_loop.start()

    # Node discovery refresh (issue #1): periodic re-discovery when the
    # config sets "refresh_s" above 0. Like the health loop, errors are
    # logged and retried on the next tick, never fatal.
    try:
        discovery_loop = node_discovery.DiscoveryRefreshLoop(server)
        discovery_loop.start()
    except Exception:
        discovery_loop = None  # discovery is optional; the gateway still serves

    def shutdown(signum, frame):
        server.events.emit(events_mod.GATEWAY_STOPPING)  # issue #34
        threading.Thread(target=server.shutdown, daemon=True).start()

    def reload_config(signum, frame):
        """SIGHUP (issue #34): re-read the config and announce gateway.reloaded."""
        try:
            server.reload()
        except Exception as exc:
            sys.stderr.write("locaility-gateway: SIGHUP reload failed: %s\n" % exc)
            return
        server.events.emit(events_mod.GATEWAY_RELOADED)

    signal.signal(signal.SIGTERM, shutdown)
    signal.signal(signal.SIGINT, shutdown)
    if hasattr(signal, "SIGHUP"):
        signal.signal(signal.SIGHUP, reload_config)

    server.events.emit(events_mod.GATEWAY_READY,
                       detail={"host": host, "port": port, "version": VERSION})
    print("locaility gateway listening on http://%s:%d" % (host, port), flush=True)
    try:
        server.serve_forever(poll_interval=0.2)
    finally:
        node_health_loop.stop()
        if discovery_loop is not None:
            discovery_loop.stop()
        reaper.stop()
        if monitor_sampler is not None:
            monitor_sampler.stop()
        if energy_sampler is not None:
            energy_sampler.stop()
        if server.event_dispatcher is not None:
            server.event_dispatcher.stop()
        if server.event_socket_server is not None:
            server.event_socket_server.stop()
        holds.close()
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())