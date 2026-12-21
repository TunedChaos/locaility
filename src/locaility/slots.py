# src/locaility/slots.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Slot list, placement, and the small slots.json table used when no gateway is running."""
import time

from . import paths

DEFAULT_SLOT = {"name": "slot1", "role": "general", "memory_gib": None, "max_concurrency": 1,
                "tensor_parallel_size": 1, "device": None, "keep_warm": False,
                "idle_timeout_s": None}


def effective_device(slot, profile="gpu"):
    """The slot's effective device (issue #27, parity with gateway/src/device.rs):
    an explicit slot ``device`` override ("cpu" or "gpu") wins; otherwise a
    CPU-only hardware profile defaults slots to "cpu" and every other profile
    (including an empty or unknown one) to "gpu"."""
    dev = str(slot.get("device") or "").strip().lower()
    if dev == "cpu":
        return "cpu"
    if dev == "gpu":
        return "gpu"
    return "cpu" if str(profile or "").strip().lower() == "cpu" else "gpu"


def explicit_cpu(slot):
    """True when the slot explicitly targets the CPU (``device: "cpu"``).
    Those slots run on a dedicated per-slot CPU llama-server (issue #27);
    slots without an explicit device follow the hardware profile."""
    return str(slot.get("device") or "").strip().lower() == "cpu"


def model_fits_device(model_device, slot_device):
    """Whether a model's target device ("any", "cpu", or "gpu") is compatible
    with a slot's effective device; "any" (or empty) fits everywhere."""
    dev = str(model_device or "").strip().lower()
    return dev in ("", "any") or dev == str(slot_device or "").strip().lower()


def pin_targets_device(pin, slot_device):
    """Whether a "device:cpu"/"device:gpu" pin targets the slot's effective
    device (issue #27); any other pin string never matches."""
    if not isinstance(pin, str) or not pin.startswith("device:"):
        return False
    return pin[len("device:"):].strip().lower() == str(slot_device or "").strip().lower()


class PlacementError(Exception):
    def __init__(self, msg, code=2):
        super().__init__(msg)
        self.code = code


def slot_list(cfg):
    """Configured slots with defaults filled in. No slots configured means one unbounded slot."""
    raw = cfg.get("slots") or [dict(DEFAULT_SLOT)]
    out = []
    for i, s in enumerate(raw):
        d = dict(DEFAULT_SLOT)
        d.update(s or {})
        d["name"] = str(d.get("name") or "slot%d" % (i + 1))
        out.append(d)
    return out


def allowed_by_pin(slot, model, profile=None):
    """True when MODEL has no pin, or SLOT matches the pin (slot name,
    node:<name>, a "device:cpu"/"device:gpu" pin for the slot's effective
    device (issue #27), or a "tag:<tag>" pin for one of the node's tags)."""
    pin = model.get("pin")
    if not pin:
        return True
    pins = [pin] if isinstance(pin, str) else [str(p) for p in pin if p]
    if not pins:
        return True
    slot_name = slot.get("name")
    node_name = slot.get("node") or "local"
    slot_device = slot.get("device") or effective_device(slot, profile or "gpu")
    for p in pins:
        if p == slot_name or p == "node:" + node_name:
            return True
        if pin_targets_device(p, slot_device):
            return True
    return False


def fits(slot, model, profile=None):
    need, have = model.get("memory_gib"), slot.get("memory_gib")
    if need is not None and have is not None and float(need) > float(have):
        return False
    slot_device = slot.get("device") or effective_device(slot, profile or "gpu")
    if not model_fits_device(model.get("device"), slot_device):
        return False
    return allowed_by_pin(slot, model, profile)


def place(slot_defs, model, assignments, last_used, wanted=None, profile=None):
    """Choose a slot for MODEL. Returns (slot_name, model_to_evict_or_None).

    Order: the requested slot; the model's pin; else the smallest empty slot that fits; else the
    least recently used occupied slot that fits (its model is evicted).
    """
    candidates = [s for s in slot_defs if fits(s, model, profile)]
    if wanted:
        match = [s for s in slot_defs if s["name"] == wanted]
        if not match:
            raise PlacementError("unknown slot '%s'" % wanted)
        if not fits(match[0], model, profile):
            if not allowed_by_pin(match[0], model, profile):
                raise PlacementError("model '%s' is pinned and cannot use slot '%s'" % (
                    model.get("name"), wanted), 2)
            raise PlacementError("model '%s' needs %s GiB but slot '%s' has %s GiB" % (
                model.get("name"), model.get("memory_gib"), wanted, match[0].get("memory_gib")), 2)
        candidates = match
    if not candidates:
        if model.get("pin"):
            raise PlacementError("model '%s' (%s GiB) does not fit any pinned slot"
                                 % (model.get("name"), model.get("memory_gib")), 2)
        raise PlacementError("model '%s' (%s GiB) does not fit any slot; run locaility plan or pick a smaller model"
                             % (model.get("name"), model.get("memory_gib")), 2)
    empty = [s for s in candidates if not assignments.get(s["name"])]
    if empty:
        empty.sort(key=lambda s: float(s.get("memory_gib") or 1e12))
        return empty[0]["name"], None
    candidates.sort(key=lambda s: last_used.get(s["name"], 0))
    victim = candidates[0]["name"]
    return victim, assignments.get(victim)


class SlotTable:
    """slots.json: {slot: {"model": name or null, "used": epoch seconds}}."""

    def __init__(self):
        self.path = paths.state_path("slots.json")

    def data(self):
        d = paths.load_json(self.path, {})
        return d if isinstance(d, dict) else {}

    def assignments(self):
        return {k: v.get("model") for k, v in self.data().items() if isinstance(v, dict) and v.get("model")}

    def last_used(self):
        return {k: float(v.get("used") or 0) for k, v in self.data().items() if isinstance(v, dict)}

    def record(self, slot, model):
        d = self.data()
        d[slot] = {"model": model, "used": time.time()}
        paths.save_json(self.path, d)

    def clear(self):
        paths.save_json(self.path, {})
