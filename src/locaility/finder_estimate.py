# src/locaility/finder_estimate.py
"""Memory estimation for the model finder. Pure arithmetic, no I/O.

Given a model's parameter count (or just its file size) and a quantization,
estimate the resident memory a server needs (weights plus runtime overhead
plus one KV cache) and whether the machine's slots can hold it, including
the MoE case where the expert weights can live in system RAM.

Uses the kit planner's math (weight_gib, kv_gib, OVERHEAD_*) so the finder
agrees with "locaility plan". Standard library only, Python 3.9+ compatible.
"""

import re
from typing import Any, Dict, List, Optional

from locaility import planner

# Bits per weight for GGUF quantization labels and safetensors dtypes.
QUANT_BPW = {
    # GGUF quants
    "Q2_K": 2.6,
    "Q3_K_S": 3.5,
    "Q3_K_M": 3.9,
    "Q3_K_L": 4.3,
    "IQ3_XS": 3.3,
    "IQ4_XS": 4.25,
    "Q4_0": 4.5,
    "Q4_K_S": 4.6,
    "Q4_K_M": 4.85,
    "UD-Q4_K_XL": 5.0,
    "Q5_K_S": 5.5,
    "Q5_K_M": 5.7,
    "UD-Q5_K_XL": 5.9,
    "Q6_K": 6.6,
    "Q8_0": 8.5,
    "BF16": 16.0,
    "F16": 16.0,
    "F32": 32.0,
    # safetensors dtypes
    "FP8": 8.0,
    "INT8": 8.0,
    "INT4": 4.25,
    "AWQ": 4.25,
    "GPTQ": 4.25,
}

# Parameter count in a repo name: "7B", "0.5B", "235B-A22B", "8x7B".
_SIZE_RE = re.compile(r"(\d+(?:\.\d+)?)\s*[Bb]\b")
_MULT_RE = re.compile(r"(\d+)\s*[xX]\s*(\d+(?:\.\d+)?)\s*[Bb]\b")
_ACTIVE_RE = re.compile(r"[Aa](\d+(?:\.\d+)?)\s*[Bb]\b")

# When the parameter count is unknown, KV is estimated for an 8B model.
_DEFAULT_PARAMS_B = 8.0

# MoE offload: besides the active experts, keep this share of every expert
# resident, and add the usual runtime overhead and KV cache.
OFFLOAD_RESIDENT_FRACTION = 0.10


def bpw_for(label: Optional[str]) -> Optional[float]:
    """Bits per weight for a quant label or dtype name, case-insensitive."""
    if not label:
        return None
    return QUANT_BPW.get(str(label).strip().upper())


def _b_from_str(value: Any) -> Optional[float]:
    """Parse a parameter count: "35.90B" or "35900000000" -> billions."""
    if value is None:
        return None
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        return float(value)
    text = str(value).strip().upper().rstrip("B")
    try:
        return float(text)
    except ValueError:
        return None


def _total_from_meta(meta: Dict[str, Any]) -> Optional[float]:
    """Total params in billions from HF API metadata (gguf.total or safetensors.total)."""
    gguf = (meta.get("gguf") or {}) if isinstance(meta.get("gguf"), dict) else {}
    total = _b_from_str(gguf.get("total"))
    if total is not None and total > 0:
        # The Hub reports gguf.total as a raw parameter count (for example 596049920).
        return total / 1e9 if total > 1e5 else total
    st = meta.get("safetensors")
    if isinstance(st, dict):
        count = st.get("total")
        if isinstance(count, (int, float)) and count > 0:
            return float(count) / 1e9
    return None


def _total_from_name(repo_id: str) -> Optional[float]:
    """Total params in billions from the repo name: 7B, 0.5B; 8x7B means 56B (MoE)."""
    name = (repo_id or "").rsplit("/", 1)[-1]
    mult = _MULT_RE.search(name)
    if mult:
        count, size = float(mult.group(1)), float(mult.group(2))
        if size > 0:
            return count * size
    match = _SIZE_RE.search(name)
    if match:
        size = float(match.group(1))
        if size > 0:
            return size
    return None


def _active_from_name(repo_id: str) -> Optional[float]:
    """Active params in billions from a name like "30B-A3B" or "A22B"."""
    name = (repo_id or "").rsplit("/", 1)[-1]
    match = _ACTIVE_RE.search(name)
    if match:
        active = float(match.group(1))
        if active > 0:
            return active
    return None


def _active_from_config(meta: Dict[str, Any], total_b: Optional[float]) -> Optional[float]:
    """Approximate active params from num_experts and num_experts_per_tok:
    total * per_tok / experts, plus 10 percent for shared layers, capped at total."""
    cfg = meta.get("config") if isinstance(meta.get("config"), dict) else meta
    if not isinstance(cfg, dict) or total_b is None or total_b <= 0:
        return None
    experts = cfg.get("num_experts") or cfg.get("n_routed_experts")
    per_tok = cfg.get("num_experts_per_tok") or cfg.get("num_experts_selected")
    if not experts or not per_tok:
        return None
    try:
        experts, per_tok = float(experts), float(per_tok)
    except (TypeError, ValueError):
        return None
    if experts <= 0 or per_tok <= 0:
        return None
    active = total_b * per_tok / experts * 1.10
    return min(active, total_b)


def parse_params(repo_id: str, meta: Optional[Dict[str, Any]]) -> Dict[str, Any]:
    """{"total_b", "active_b", "moe"} from HF API metadata and the repo name.

    total comes from meta["gguf"]["total"] or meta["safetensors"]["total"],
    else from the name (8x7B means 56B total and MoE). active comes from a
    name pattern ("30B-A3B", "A22B") or from config fields num_experts and
    num_experts_per_tok. moe is True when active is known and smaller than
    total. Any field may be None.
    """
    meta = meta if isinstance(meta, dict) else {}
    total_b = _total_from_meta(meta)
    moe_hint = False
    if total_b is None:
        total_b = _total_from_name(repo_id)
        name = (repo_id or "").rsplit("/", 1)[-1]
        moe_hint = bool(_MULT_RE.search(name))

    active_b = _active_from_name(repo_id)
    if active_b is None:
        active_b = _active_from_config(meta, total_b)

    moe = False
    if active_b is not None and total_b is not None and active_b < total_b:
        moe = True
    elif moe_hint:
        moe = True
    return {"total_b": total_b, "active_b": active_b, "moe": moe}


def estimate(
    total_b: Optional[float],
    bpw: float,
    context: int,
    active_b: Optional[float] = None,
    kv_factor: float = 1.0,
    file_bytes: Optional[int] = None,
) -> Dict[str, Any]:
    """Resident memory estimate in GiB.

    Weights come from params x bpw when total_b is known, else from
    file_bytes (method "file-size"). total = weights * (1 + OVERHEAD_FRACTION)
    + OVERHEAD_GIB + kv. For a MoE (active_b smaller than total_b),
    offload_vram_gib is the memory needed when the expert weights live in
    system RAM: active weights plus a share of the rest, plus overhead and
    kv; otherwise it equals total_gib.
    """
    if total_b and total_b > 0:
        weights = planner.weight_gib(total_b, bpw)
        kv = planner.kv_gib(total_b, context, kv_factor)
        method = "params"
    elif file_bytes and file_bytes > 0:
        weights = file_bytes / 2 ** 30
        kv = planner.kv_gib(_DEFAULT_PARAMS_B, context, kv_factor)
        method = "file-size"
    else:
        raise ValueError("estimate needs total_b or file_bytes")

    total_gib = weights * (1 + planner.OVERHEAD_FRACTION) + planner.OVERHEAD_GIB + kv
    offload_vram_gib = total_gib
    if active_b is not None and total_b is not None and active_b < total_b:
        offload_weights = (
            planner.weight_gib(active_b, bpw)
            + OFFLOAD_RESIDENT_FRACTION * weights
        )
        offload_vram_gib = offload_weights * (1 + planner.OVERHEAD_FRACTION) + planner.OVERHEAD_GIB + kv
    return {
        "weights_gib": weights,
        "kv_gib": kv,
        "total_gib": total_gib,
        "offload_vram_gib": offload_vram_gib,
        "method": method,
    }


def fit(
    est: Dict[str, Any],
    slots: List[Dict[str, Any]],
    ram_free_gib: float,
) -> Dict[str, Any]:
    """{"slot", "role", "fits"} against the machine's slots.

    The smallest slot whose memory_gib holds total_gib wins; a slot with
    memory_gib None is unbounded. For a MoE, "offload" when the offload
    memory fits a slot and the rest fits in free system RAM; else "no".
    """
    total_gib = float(est["total_gib"])
    fitting = [
        s for s in slots
        if s.get("memory_gib") is None or float(s["memory_gib"]) >= total_gib
    ]
    if fitting:
        slot = min(fitting, key=lambda s: float(s.get("memory_gib") or 0.0))
        return {"slot": slot.get("name"), "role": slot.get("role"), "fits": "slot"}

    offload_gib = float(est.get("offload_vram_gib") or 0.0)
    if offload_gib and offload_gib < total_gib:
        offload_slots = [
            s for s in slots
            if s.get("memory_gib") is None or float(s["memory_gib"]) >= offload_gib
        ]
        rest_gib = total_gib - offload_gib
        if offload_slots and rest_gib <= float(ram_free_gib or 0.0):
            slot = min(offload_slots, key=lambda s: float(s.get("memory_gib") or 0.0))
            return {"slot": slot.get("name"), "role": slot.get("role"), "fits": "offload"}
    return {"slot": None, "role": None, "fits": "no"}