"""Slot list, placement, and the small slots.json table used when no gateway is running."""
import time

from . import paths

DEFAULT_SLOT = {"name": "slot1", "role": "general", "memory_gib": None, "max_concurrency": 1,
                "tensor_parallel_size": 1}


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


def allowed_by_pin(slot, model):
    """True when MODEL has no pin, or SLOT matches the pin (slot name or node:<name>)."""
    pin = model.get("pin")
    if not pin:
        return True
    pins = [pin] if isinstance(pin, str) else [str(p) for p in pin if p]
    if not pins:
        return True
    slot_name = slot.get("name")
    node_name = slot.get("node") or "local"
    return slot_name in pins or ("node:" + node_name) in pins


def fits(slot, model):
    need, have = model.get("memory_gib"), slot.get("memory_gib")
    if need is not None and have is not None and float(need) > float(have):
        return False
    return allowed_by_pin(slot, model)


def place(slot_defs, model, assignments, last_used, wanted=None):
    """Choose a slot for MODEL. Returns (slot_name, model_to_evict_or_None).

    Order: the requested slot; the model's pin; else the smallest empty slot that fits; else the
    least recently used occupied slot that fits (its model is evicted).
    """
    candidates = [s for s in slot_defs if fits(s, model)]
    if wanted:
        match = [s for s in slot_defs if s["name"] == wanted]
        if not match:
            raise PlacementError("unknown slot '%s'" % wanted)
        if not fits(match[0], model):
            if not allowed_by_pin(match[0], model):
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
