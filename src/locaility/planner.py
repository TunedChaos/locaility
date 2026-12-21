# src/locaility/planner.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Install-time capacity planner.

Given detected hardware, offers a few model-slot layouts that fit with
headroom (for example 1 large model, 2 medium, 3 or 4 small), each with
example maximum model sizes and quantizations. Pure arithmetic plus
``hardware`` budgeting; standard library only, Python 3.9+ compatible.
"""

import json
import sys
from typing import Any, Dict, List, Optional

from locaility import hardware

# Runtime engine used by each hardware profile.
PROFILE_RUNTIME = {
    "llamacpp-single": "llamacpp",
    "cpu": "llamacpp",
    "multi-gpu": "vllm",
    "mlx-apple": "mlx",
}

# Quantizations per runtime as (name, bits per weight).
QUANTS = {
    "llamacpp": [
        ("Q8_0", 8.5),
        ("Q6_K", 6.6),
        ("Q5_K_M", 5.7),
        ("Q4_K_M", 4.85),
        ("IQ3_XS", 3.3),
    ],
    "vllm": [
        ("BF16", 16.0),
        ("FP8", 8.0),
        ("INT4 (AWQ or GPTQ)", 4.25),
    ],
    "sglang": [
        ("BF16", 16.0),
        ("FP8", 8.0),
        ("INT4 (AWQ or GPTQ)", 4.25),
    ],
    "mlx": [
        ("8bit", 8.5),
        ("6bit", 6.5),
        ("4bit", 4.5),
    ],
}

# Runtime buffers: a fixed GiB plus a fraction of the weight size.
OVERHEAD_GIB = 1.0
OVERHEAD_FRACTION = 0.05

# Rough fp16 KV cache per token for grouped-query-attention models, in
# MiB: about 0.09 MiB at 8B and about 0.31 MiB at 70B.
KV_BASE_MIB_PER_TOKEN = 0.0625
KV_MIB_PER_TOKEN_PER_B = 0.0035

# KV cache factor per runtime; the llama.cpp profile uses a q8_0 KV cache.
KV_FACTOR = {"llamacpp": 0.5, "vllm": 1.0, "sglang": 1.0, "mlx": 1.0}

# Default maximum concurrent requests per slot.
CONCURRENCY = {"llamacpp": 1, "vllm": 8, "sglang": 8, "mlx": 1}

DEFAULT_CONTEXT = 32768

# Common model parameter counts, in billions.
SIZE_STEPS = [
    0.5, 1, 1.5, 3, 4, 7, 8, 12, 14, 24, 27, 32, 35, 49, 70, 72,
    110, 123, 235, 405, 480, 671,
]

# Slot-count candidates per profile family.
_SINGLE_SLOT_COUNTS = [1, 2, 3, 4]
_MULTI_SLOT_COUNTS = [1, 2, 4, 8, 16]

# Issue #27: the hybrid layout needs at least this much spare system RAM
# (RAM beyond the RAM reserve) to be worth offering a dedicated CPU slot.
HYBRID_MIN_SPARE_GIB = 3.0


# ---------------------------------------------------------------------------
# Memory math
# ---------------------------------------------------------------------------

def weight_gib(params_b: float, bpw: float) -> float:
    """Weight memory in GiB for ``params_b`` billion parameters at
    ``bpw`` bits per weight."""
    return params_b * 1e9 * bpw / 8 / 2 ** 30


def kv_gib(params_b: float, context: int, kv_factor: float = 1.0) -> float:
    """KV cache memory in GiB for one sequence of ``context`` tokens."""
    mib = context * (KV_BASE_MIB_PER_TOKEN + KV_MIB_PER_TOKEN_PER_B * params_b)
    return mib * kv_factor / 1024


def model_memory_gib(
    params_b: float,
    bpw: float,
    context: int = DEFAULT_CONTEXT,
    kv_factor: float = 1.0,
) -> float:
    """Total resident memory in GiB: weights plus runtime overhead plus
    one KV cache."""
    weights = weight_gib(params_b, bpw)
    return (
        weights * (1 + OVERHEAD_FRACTION)
        + OVERHEAD_GIB
        + kv_gib(params_b, context, kv_factor)
    )


def max_params_b(
    budget_gib: float,
    bpw: float,
    context: int = DEFAULT_CONTEXT,
    kv_factor: float = 1.0,
) -> float:
    """Largest parameter count (in billions) whose ``model_memory_gib``
    fits in ``budget_gib``. ``model_memory_gib`` is linear in ``params_b``,
    so solve in closed form."""
    per_b = (
        1e9 * bpw / 8 / 2 ** 30 * (1 + OVERHEAD_FRACTION)
        + context * KV_MIB_PER_TOKEN_PER_B * kv_factor / 1024
    )
    fixed = OVERHEAD_GIB + context * KV_BASE_MIB_PER_TOKEN * kv_factor / 1024
    return max(0.0, (budget_gib - fixed) / per_b)


def nice_size(params_b: float) -> float:
    """Largest value in SIZE_STEPS that is <= ``params_b``, or 0."""
    size = 0.0
    for step in SIZE_STEPS:
        if step <= params_b:
            size = step
    return size


# ---------------------------------------------------------------------------
# Layout planning
# ---------------------------------------------------------------------------

def _option_name(profile: str, slots: int) -> str:
    if profile == "multi-gpu":
        return ""
    if slots == 1:
        return "1 large model"
    if slots == 2:
        return "2 medium models"
    return "{} small models".format(slots)


def _summary(
    slots: int,
    slot_memory: float,
    context: int,
    examples: List[Dict[str, Any]],
) -> str:
    # Highlight the two most useful examples: the largest model that fits
    # and the highest quality quantization that fits.
    biggest = max(examples, key=lambda ex: ex["example_size_b"])
    best_quality = examples[0]
    slot_word = "slot" if slots == 1 else "slots"
    text = "{} {} x {:.1f} GiB: up to about {}B at {}".format(
        slots, slot_word, slot_memory, biggest["example_size_b"],
        biggest["quant"],
    )
    if best_quality is not biggest:
        text += " or {}B at {}".format(
            best_quality["example_size_b"], best_quality["quant"]
        )
    return text + ", {}K context".format(context // 1024)


def _is_power_of_two(n: int) -> bool:
    return n > 0 and (n & (n - 1)) == 0


def _accel_gpus(info: Dict[str, Any]) -> List[Dict[str, Any]]:
    return [
        gpu for gpu in (info.get("gpus") or [])
        if gpu.get("vendor") in ("nvidia", "amd")
    ]


def _gpu_budget_gib(gpu: Dict[str, Any], headroom_fraction: float = 0.15,
                    min_headroom_gib: float = 2.0) -> float:
    total = (gpu.get("vram_total_mib") or 0) / 1024.0
    if total <= 0:
        return 0.0
    headroom = min(total, max(total * headroom_fraction, min_headroom_gib))
    return max(0.0, total - headroom)


def _spare_ram_gib(info: Dict[str, Any], reserves: Dict[str, Any]) -> float:
    """Spare system RAM in GiB beyond the configured RAM reserve: what a CPU
    slot can use without touching the reserve the desktop keeps free (issue
    #27, parity with spare_ram_gib in gateway/src/planner.rs)."""
    from locaility import resources
    ram_total_gib = (info.get("ram_total_bytes") or 0) / 2 ** 30
    reserve = resources.reserve_gib(reserves["ram"], ram_total_gib)
    return max(0.0, ram_total_gib - reserve)


def _slot_counts(profile: str, gpu_count: int) -> List[int]:
    if profile == "multi-gpu":
        counts = [
            n for n in _MULTI_SLOT_COUNTS
            if n <= gpu_count and gpu_count % n == 0
        ]
        if gpu_count > 1 and gpu_count not in counts:
            counts.append(gpu_count)
        return sorted(set(counts))
    return list(_SINGLE_SLOT_COUNTS)


def _examples_for_budget(
    slot_memory: float,
    runtime: str,
    context: int,
    kvf: float,
) -> List[Dict[str, Any]]:
    examples: List[Dict[str, Any]] = []
    for quant, bpw in QUANTS[runtime]:
        params = max_params_b(slot_memory, bpw, context, kvf)
        size = nice_size(params)
        if size <= 0:
            continue
        examples.append({
            "quant": quant,
            "bits_per_weight": bpw,
            "max_params_b": round(params, 1),
            "example_size_b": size,
            "est_memory_gib": round(
                model_memory_gib(size, bpw, context, kvf), 1
            ),
        })
    return examples


def plan_layouts(
    info: Dict[str, Any],
    profile: Optional[str] = None,
    context: int = DEFAULT_CONTEXT,
) -> List[Dict[str, Any]]:
    """Plan slot layouts that fit the detected hardware with headroom.

    Returns one option dict per viable slot count. ``info`` has the same
    keys ``hardware.detect()`` returns. ``profile`` defaults to the
    profile ``hardware.choose_profile`` would pick.
    """
    if profile is None:
        profile = hardware.choose_profile(info)[0]
    bud = hardware.budgets(info, profile)
    memory = bud["memory_budget_gib"]
    disk_budget = bud["disk_budget_gib"]
    gpu_count = bud["gpu_count"]

    runtime = PROFILE_RUNTIME[profile]
    kvf = KV_FACTOR[runtime]
    conc = CONCURRENCY[runtime]

    accel = _accel_gpus(info)
    vram_set = {gpu.get("vram_total_mib") or 0 for gpu in accel}
    heterogeneous = profile == "multi-gpu" and len(vram_set) > 1

    options: List[Dict[str, Any]] = []
    for n in _slot_counts(profile, gpu_count):
        if profile == "multi-gpu":
            group = gpu_count // n
            if group == 1 or _is_power_of_two(group):
                tp, pp = group, 1
            else:
                tp, pp = 1, group
            slot_specs = None
            notes_extra: List[str] = []
            if heterogeneous and n == gpu_count:
                slot_specs = []
                for gpu in accel:
                    g_mem = round(_gpu_budget_gib(gpu), 1)
                    slot_specs.append({
                        "gpus": [gpu.get("index", len(slot_specs))],
                        "memory_gib": g_mem,
                        "tensor_parallel_size": 1,
                        "pipeline_parallel_size": 1,
                    })
                slot_memory = max(s["memory_gib"] for s in slot_specs)
                per_gpu_desc = ", ".join(
                    "GPU {}: {:.1f} GiB".format(s["gpus"][0], s["memory_gib"])
                    for s in slot_specs
                )
                notes_extra.append(
                    "Heterogeneous GPUs isolated per slot ({}).".format(per_gpu_desc)
                )
            else:
                slot_memory = memory * group / gpu_count
                if pp > 1:
                    notes_extra.append(
                        "Uses pipeline_parallel_size={} because {} GPUs do not "
                        "split attention heads evenly for tensor parallelism."
                        .format(pp, group)
                    )
                if heterogeneous and n < gpu_count:
                    notes_extra.append(
                        "GPUs have differing VRAM; uneven tensor parallel may "
                        "cap memory at the smallest card unless using pipeline "
                        "parallel or llama.cpp --tensor-split."
                    )
        else:
            tp, pp = 1, 1
            slot_memory = memory / n
            slot_specs = None
            notes_extra = []

        examples = _examples_for_budget(slot_memory, runtime, context, kvf)
        if not examples:
            continue

        if profile == "multi-gpu":
            if slot_specs is not None:
                name = "{} isolated GPU slots (heterogeneous)".format(n)
            else:
                name = "{} model(s) x {} GPU(s) each".format(n, tp * pp)
        else:
            name = _option_name(profile, n)

        notes: List[str] = list(notes_extra)
        if profile == "cpu":
            notes.append(
                "CPU inference is slow; models above about 14B will be "
                "very slow."
            )
        biggest = max(examples, key=lambda ex: ex["example_size_b"])
        needed = n * weight_gib(biggest["example_size_b"],
                                biggest["bits_per_weight"])
        if needed > disk_budget:
            notes.append(
                "Storing the largest example ({}B at {}) in all {} slots "
                "needs about {:.0f} GiB of disk, above the {:.0f} GiB "
                "disk budget.".format(
                    biggest["example_size_b"], biggest["quant"], n,
                    needed, disk_budget,
                )
            )

        opt = {
            "id": str(n),
            "name": name,
            "slots": n,
            "slot_memory_gib": round(slot_memory, 1),
            "tensor_parallel_size": tp,
            "max_concurrency": conc,
            "context": context,
            "runtime": runtime,
            "profile": profile,
            "examples": examples,
            "summary": _summary(n, slot_memory, context, examples),
            "notes": notes,
            "recommended": n == 1,
        }
        if pp > 1:
            opt["pipeline_parallel_size"] = pp
        if slot_specs is not None:
            opt["slot_specs"] = slot_specs
        options.append(opt)

        # For 3 uniform GPUs, also offer 2-mixed: [0, 1] (TP=2) + [2] (TP=1).
        if profile == "multi-gpu" and gpu_count == 3 and n == 1 and not heterogeneous:
            mem2 = round(memory * 2.0 / 3.0, 1)
            mem1 = round(memory * 1.0 / 3.0, 1)
            mixed_examples = _examples_for_budget(mem2, runtime, context, kvf)
            if mixed_examples:
                idx0 = accel[0].get("index", 0) if len(accel) >= 1 else 0
                idx1 = accel[1].get("index", 1) if len(accel) >= 2 else 1
                idx2 = accel[2].get("index", 2) if len(accel) >= 3 else 2
                options.append({
                    "id": "2-mixed",
                    "name": "2 models (1 x 2 GPUs TP=2, 1 x 1 GPU TP=1)",
                    "slots": 2,
                    "slot_memory_gib": mem2,
                    "tensor_parallel_size": 2,
                    "max_concurrency": conc,
                    "context": context,
                    "runtime": runtime,
                    "profile": profile,
                    "examples": mixed_examples,
                    "summary": (
                        "2 asymmetric slots: slot1 {:.1f} GiB (2 GPUs TP=2), "
                        "slot2 {:.1f} GiB (1 GPU TP=1), {}K context".format(
                            mem2, mem1, context // 1024
                        )
                    ),
                    "notes": [
                        "slot1 uses GPUs [{}, {}] with tensor_parallel_size=2 "
                        "({:.1f} GiB); slot2 uses GPU [{}] with "
                        "tensor_parallel_size=1 ({:.1f} GiB).".format(
                            idx0, idx1, mem2, idx2, mem1
                        )
                    ],
                    "recommended": False,
                    "slot_specs": [
                        {
                            "gpus": [idx0, idx1],
                            "memory_gib": mem2,
                            "tensor_parallel_size": 2,
                            "pipeline_parallel_size": 1,
                        },
                        {
                            "gpus": [idx2],
                            "memory_gib": mem1,
                            "tensor_parallel_size": 1,
                            "pipeline_parallel_size": 1,
                        },
                    ],
                })

    # Issue #27: opt-in hybrid layout for llamacpp GPU profiles.
    from locaility import resources
    hybrid = _hybrid_option(info, profile, context, bud, resources.load())
    if hybrid is not None:
        options.append(hybrid)
    return options


def _hybrid_option(
    info: Dict[str, Any],
    profile: str,
    context: int,
    bud: Dict[str, Any],
    reserves: Dict[str, Any],
) -> Optional[Dict[str, Any]]:
    """Issue #27: the opt-in hybrid layout for llamacpp GPU profiles: one
    large GPU slot keeps the full GPU budget while a small dedicated CPU
    slot (sized from the spare RAM headroom beyond the RAM reserve) takes
    small, triage-style tasks without ever evicting the warm GPU model.
    Only offered when at least HYBRID_MIN_SPARE_GIB of spare RAM remains;
    CPU-only and vllm/mlx profiles keep their existing layouts."""
    runtime = PROFILE_RUNTIME[profile]
    if runtime != "llamacpp" or profile == "cpu":
        return None
    spare = _spare_ram_gib(info, reserves)
    if spare < HYBRID_MIN_SPARE_GIB:
        return None
    kvf = KV_FACTOR[runtime]
    conc = CONCURRENCY[runtime]
    # Leave one GiB of OS headroom on top of the reserve for the CPU slot.
    cpu_mem = round(max(spare - OVERHEAD_GIB, 0.5), 1)
    memory = bud["memory_budget_gib"]
    disk_budget = bud["disk_budget_gib"]
    examples = _examples_for_budget(memory, runtime, context, kvf)
    if not examples:
        return None
    biggest = max(examples, key=lambda ex: ex["example_size_b"])
    notes = [
        "The CPU slot (device: cpu) runs small models on their own "
        "CPU-only llama-server; it never evicts the GPU model."
    ]
    # Disk check covers both sides: the largest GPU example plus the largest
    # typical CPU-slot example (Q4_K_M, the common small-model quant).
    cpu_quant, cpu_bpw = "Q4_K_M", 4.85
    cpu_size = nice_size(max_params_b(cpu_mem, cpu_bpw, context, kvf))
    if cpu_size > 0:
        notes.append(
            "CPU slot example: about {}B at {} (~{:.1f} GiB of RAM).".format(
                cpu_size, cpu_quant,
                model_memory_gib(cpu_size, cpu_bpw, context, kvf),
            )
        )
    needed = weight_gib(biggest["example_size_b"], biggest["bits_per_weight"])
    if cpu_size > 0:
        needed += weight_gib(cpu_size, cpu_bpw)
    if needed > disk_budget:
        notes.append(
            "Storing the largest GPU and CPU examples together needs about "
            "{:.0f} GiB of disk, above the {:.0f} GiB disk budget.".format(
                needed, disk_budget
            )
        )
    summary_text = _summary(1, memory, context, examples)
    summary_text += ", plus a {:.1f} GiB dedicated CPU slot".format(cpu_mem)
    return {
        "id": "1-hybrid",
        "name": "1 large GPU model + 1 small CPU model",
        "slots": 2,
        "slot_memory_gib": round(memory, 1),
        "tensor_parallel_size": 1,
        "max_concurrency": conc,
        "context": context,
        "runtime": runtime,
        "profile": profile,
        "examples": examples,
        "summary": summary_text,
        "notes": notes,
        "recommended": False,
        "cpu_slot_memory_gib": cpu_mem,
    }


# ---------------------------------------------------------------------------
# Slot roles and selection
# ---------------------------------------------------------------------------

def default_roles(n: int) -> List[str]:
    """Default role names for ``n`` slots."""
    roles = ["general", "code", "small", "embeddings"][:max(0, min(n, 4))]
    while len(roles) < n:
        roles.append("extra{}".format(len(roles) + 1))
    return roles


def build_slots(
    option: Dict[str, Any],
    roles: Optional[List[str]] = None,
) -> List[Dict[str, Any]]:
    """Build concrete slot dicts for ``option``.

    ``roles`` defaults to ``default_roles(option["slots"])``; a provided
    list must have exactly one role per slot. Issue #27: the hybrid layout
    always pairs the general GPU slot with a small dedicated CPU slot
    (kept warm, never reaped), regardless of any provided roles.
    """
    slots = int(option["slots"])
    hybrid = option.get("cpu_slot_memory_gib") is not None
    if hybrid:
        roles = ["general", "small"]
    elif roles is None:
        roles = default_roles(slots)
    if len(roles) != slots:
        raise ValueError(
            "expected {} roles for {} slots, got {}".format(
                slots, slots, len(roles)
            )
        )
    specs = option.get("slot_specs")
    if specs and len(specs) == slots:
        built: List[Dict[str, Any]] = []
        for i, (role, spec) in enumerate(zip(roles, specs)):
            entry: Dict[str, Any] = {
                "name": "slot{}".format(i + 1),
                "role": role,
                "memory_gib": spec.get("memory_gib", option["slot_memory_gib"]),
                "max_concurrency": spec.get("max_concurrency", option["max_concurrency"]),
                "tensor_parallel_size": spec.get("tensor_parallel_size", option["tensor_parallel_size"]),
            }
            if spec.get("gpus") is not None:
                entry["gpus"] = list(spec["gpus"])
            if int(spec.get("pipeline_parallel_size") or 1) > 1:
                entry["pipeline_parallel_size"] = int(spec["pipeline_parallel_size"])
            if spec.get("node"):
                entry["node"] = spec["node"]
            built.append(entry)
        return built

    pp = int(option.get("pipeline_parallel_size") or 1)
    is_multi = option.get("profile") == "multi-gpu"
    per_slot_gpus = int(option["tensor_parallel_size"]) * pp
    cpu_mem = option.get("cpu_slot_memory_gib")
    built = []
    for i, role in enumerate(roles):
        # Issue #27: in the hybrid layout slot 2 is the dedicated CPU slot.
        cpu = hybrid and i == 1
        entry = {
            "name": "slot{}".format(i + 1),
            "role": role,
            "memory_gib": cpu_mem if cpu else option["slot_memory_gib"],
            "max_concurrency": option["max_concurrency"],
            "tensor_parallel_size": 1 if cpu else option["tensor_parallel_size"],
        }
        if is_multi:
            entry["gpus"] = list(range(i * per_slot_gpus, (i + 1) * per_slot_gpus))
        if pp > 1:
            entry["pipeline_parallel_size"] = pp
        if cpu:
            entry["device"] = "cpu"
            entry["keep_warm"] = True
        built.append(entry)
    return built


def choose_layout(
    options: List[Dict[str, Any]],
    answer: str,
) -> Dict[str, Any]:
    """Pick the option whose id equals ``answer`` or whose name matches
    case-insensitively; otherwise raise ValueError listing valid ids."""
    text = str(answer).strip()
    for option in options:
        if option["id"] == text:
            return option
    lowered = text.lower()
    for option in options:
        if option["name"].lower() == lowered:
            return option
    valid = ", ".join(option["id"] for option in options)
    raise ValueError(
        "unknown layout {!r}; valid ids: {}".format(answer, valid)
    )


def format_options(options: List[Dict[str, Any]]) -> str:
    """Render ``options`` as plain ASCII text, one numbered block each."""
    blocks: List[str] = []
    for option in options:
        pp = int(option.get("pipeline_parallel_size") or 1)
        pp_text = " | pipeline parallel: {}".format(pp) if pp > 1 else ""
        lines = [
            "Option {}: {}{}".format(
                option["id"], option["name"],
                " (recommended)" if option.get("recommended") else "",
            ),
            option["summary"],
            "Runtime: {} | slots: {} | slot memory: {:.1f} GiB | "
            "tensor parallel: {}{} | max concurrency per slot: {}".format(
                option["runtime"], option["slots"],
                option["slot_memory_gib"], option["tensor_parallel_size"],
                pp_text, option["max_concurrency"],
            ),
            "Examples:",
        ]
        for example in option["examples"]:
            lines.append(
                "  - {} at {} bits per weight: about {}B params, "
                "est. {:.1f} GiB".format(
                    example["quant"], example["bits_per_weight"],
                    example["example_size_b"], example["est_memory_gib"],
                )
            )
        if option["notes"]:
            lines.append("Notes:")
            for note in option["notes"]:
                lines.append("  - {}".format(note))
        blocks.append("\n".join(lines))
    return "\n\n".join(blocks) + "\n"


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------

def main(argv: Optional[List[str]] = None) -> int:
    """Print planned layouts as text, or as JSON with ``--json``."""
    argv = list(sys.argv[1:] if argv is None else argv)
    as_json = "--json" in argv
    info = hardware.detect()
    options = plan_layouts(info)
    if as_json:
        print(json.dumps(options, indent=2))
    else:
        sys.stdout.write(format_options(options))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())