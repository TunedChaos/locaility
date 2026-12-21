# src/locaility/selector.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Swap-aware per-step local model selector (mirrors gateway/src/selector.rs)."""

import re

TIERS = ("small", "medium", "large")
_TIER_RANK = {"small": 0, "medium": 1, "large": 2}
_TIER_ALIASES = {
    "small": "small", "s": "small", "fast": "small", "tiny": "small", "mini": "small",
    "medium": "medium", "m": "medium", "mid": "medium",
    "large": "large", "l": "large", "big": "large", "heavy": "large",
}
_SMALL_TASKS = (
    "triage", "log", "logs", "classify", "classification", "extract",
    "format", "commit", "summarize", "summary", "translate", "translation", "quick",
)
_CODE_TASKS = ("code", "coding", "debug", "refactor", "fix", "patch")
_REASONING_TASKS = ("reasoning", "critique", "review", "analysis", "analyze", "architecture", "plan", "long-context")
_WRITING_TASKS = ("writing", "draft", "edit", "docs", "email", "general")


def parse_tier(raw):
    if not isinstance(raw, str):
        return None
    return _TIER_ALIASES.get(raw.strip().lower())


def parse_auto_target(target):
    """Parse 'auto' or 'auto:<task-or-tier>'. Returns None for explicit names."""
    if not isinstance(target, str):
        return None
    trimmed = target.strip()
    if trimmed.lower() == "auto":
        return (None, None)
    if trimmed[:5].lower() != "auto:":
        return None
    spec = trimmed[5:].strip()
    if not spec:
        return (None, None)
    t = parse_tier(spec)
    return (None, t) if t else (spec, None)


def parse_params_b_from_text(text):
    if not isinstance(text, str):
        return None
    for tok in re.split(r"[^a-zA-Z0-9.]+", text.lower()):
        if not tok.endswith("b") or len(tok) < 2:
            continue
        num_str = tok[:-1]
        if not re.fullmatch(r"\d+(?:\.\d+)?", num_str):
            continue
        try:
            val = float(num_str)
        except ValueError:
            continue
        if 0.0 < val < 10000.0:
            return val
    return None


def _tier_from_params(params_b):
    if params_b <= 12.0:
        return "small"
    if params_b <= 24.0:
        return "medium"
    return "large"


def infer_tier(name, spec):
    """Infer 'small', 'medium', or 'large' for a configured model dict."""
    spec = spec or {}
    explicit = parse_tier(spec.get("tier"))
    if explicit:
        return explicit
    pb = spec.get("params_b")
    if isinstance(pb, (int, float)) and pb > 0:
        return _tier_from_params(float(pb))
    for text in (spec.get("source"), name):
        parsed = parse_params_b_from_text(text)
        if parsed is not None:
            return _tier_from_params(parsed)
    mem = spec.get("memory_gib")
    if isinstance(mem, (int, float)) and mem > 0:
        if mem <= 9.0:
            return "small"
        if mem <= 16.0:
            return "medium"
        return "large"
    sz = spec.get("size_gib")
    if isinstance(sz, (int, float)) and sz > 0:
        if sz <= 7.5:
            return "small"
        if sz <= 14.0:
            return "medium"
        return "large"
    return "medium"


def task_target_tier(task):
    norm = (task or "").strip().lower()
    explicit = parse_tier(norm)
    if explicit:
        return explicit, []
    words = [w for w in re.split(r"[^a-z0-9]+", norm) if w]

    def has(keys):
        return any(k in words or k in norm for k in keys)

    if has(_SMALL_TASKS):
        return "small", [norm, "triage", "summarize", "writing", "general"]
    if has(_CODE_TASKS):
        return "large", [norm, "code", "coding"]
    if has(_REASONING_TASKS):
        return "large", [norm, "reasoning", "critique", "analysis"]
    if has(_WRITING_TASKS):
        return "medium", [norm, "writing", "general", "summarize"]
    return ("medium", []) if not norm else ("medium", [norm])


def _capability_score(spec, keywords):
    if not keywords:
        return 1
    meta = [str(v).lower() for v in (list(spec.get("roles") or []) + list(spec.get("tags") or []) + list(spec.get("capabilities") or []))]
    if any(kw in meta for kw in keywords):
        return 2
    pick = str(spec.get("pick") or "").lower()
    if any(kw in pick for kw in keywords):
        return 1
    return 0


def _norm_models(models):
    if isinstance(models, dict):
        return sorted((k, v) for k, v in models.items() if isinstance(v, dict))
    if isinstance(models, list):
        return sorted(((m["name"], m) for m in models if isinstance(m, dict) and m.get("name")), key=lambda kv: kv[0])
    return []


def select_model(cfg, slots, is_downloaded_fn=None, task=None, tier=None, allow_swap=False,
                 require_downloaded=True, memory_budget_gib=None):
    """Pick the best model dict result: {model, tier, loaded_slot, would_swap, reason}."""
    models = _norm_models(cfg.get("models"))
    if not models:
        raise ValueError("no models configured in config.json")
    slots = list(slots or [])
    cfg_slots = cfg.get("slots") or []
    max_slot = max((float(s.get("memory_gib") or 0.0) for s in (slots or cfg_slots)), default=float("inf"))

    # App-aware budget (issue #22): heavy creative/game-dev apps hold VRAM
    # that no config records, so when the guard sees them the selector prefers
    # a model that still fits the reduced budget. An explicit memory_budget_gib
    # overrides the automatic reduction. The reserve gate still makes the hard
    # call on whether a load may proceed.
    from locaility import app_guard
    if memory_budget_gib is not None:
        app_budget = max(0.0, float(memory_budget_gib))
        app_note = None
    else:
        assessment = app_guard.assess_from_state()
        if assessment.extra_vram_gib > 0.0:
            reduced = max(max_slot - assessment.extra_vram_gib, 0.0)
            app_note = ("; app guard: budget reduced to %.1f GiB VRAM (%s)"
                        % (reduced, assessment.reason or "apps hold VRAM"))
            app_budget = reduced
        else:
            app_budget = None
            app_note = None

    fitting = [(n, m) for n, m in models if float(m.get("memory_gib") or 0.0) <= max_slot]
    if not fitting:
        raise ValueError("no configured model fits any slot")
    # Prefer models that fit the app-reduced budget; when none do, keep the
    # full set and let the reserve gate decide. budget_excluded records whether
    # the budget actually dropped a model, so the reason only notes a downsize
    # the budget caused.
    budget_excluded = False
    if app_budget is not None:
        within = [(n, m) for n, m in fitting if float(m.get("memory_gib") or 0.0) <= app_budget]
        if within:
            budget_excluded = len(within) < len(fitting)
            fitting = within
    if not budget_excluded:
        app_note = None
    if require_downloaded and is_downloaded_fn is not None:
        dl = [(n, m) for n, m in fitting if is_downloaded_fn(m)]
        pool = dl if dl else fitting
    else:
        pool = fitting

    target_tier, keywords = task_target_tier(task) if task else ("medium", [])
    if tier:
        parsed = parse_tier(tier)
        if not parsed:
            raise ValueError("invalid tier '%s' (use small, medium, or large)" % tier)
        target_tier = parsed
    target_rank = _TIER_RANK[target_tier]

    candidates = []
    for name, spec in pool:
        mem = float(spec.get("memory_gib") or 0.0)
        loaded = next(
            (s for s in slots if s.get("model") == name and s.get("state", "ready") == "ready"),
            None,
        )
        loaded_slot = loaded.get("name") if loaded else None
        fits_empty = any((not s.get("model")) and float(s.get("memory_gib") or 0.0) >= mem for s in slots)
        # Issue #27: dedicated CPU slot dimensions. Slots may lack a
        # "device" key in tests and older callers; only an explicit "cpu"
        # counts, matching the effective-device semantics of the gateway.
        on_cpu = bool(loaded) and loaded.get("device") == "cpu"
        fits_cpu_empty = any(
            s.get("device") == "cpu" and (not s.get("model"))
            and float(s.get("memory_gib") or 0.0) >= mem
            for s in slots
        )
        mem_key = mem if mem > 0.0 else float(spec.get("size_gib") or 999.0)
        m_tier = infer_tier(name, spec)
        candidates.append({
            "name": name,
            "tier": m_tier,
            "rank": _TIER_RANK[m_tier],
            "cap_score": _capability_score(spec, keywords),
            "loaded_slot": loaded_slot,
            "fits_empty": fits_empty,
            "mem_key": mem_key,
            "on_cpu": on_cpu,
            "fits_cpu_empty": fits_cpu_empty,
        })

    cap_matched = [c for c in candidates if c["cap_score"] > 0]
    active = cap_matched if cap_matched else candidates
    has_slots = bool(slots)

    def sort_key(c):
        return (-c["cap_score"], c["mem_key"], c["name"])

    def app_note_for(picked_mem):
        # The app-guard annotation (issue #22): shown only when the guard
        # reduced the budget and the picked model still fits within it, so the
        # reason explains a downsize the budget actually caused.
        if app_budget is not None and app_note is not None and picked_mem <= app_budget:
            return app_note
        return None

    def finish(c, reason):
        note = app_note_for(c["mem_key"])
        if note:
            reason = reason + note
        return {
            "model": c["name"],
            "tier": c["tier"],
            "loaded_slot": c["loaded_slot"],
            "would_swap": has_slots and (c["loaded_slot"] is None) and (not c["fits_empty"]),
            "reason": reason,
        }

    warm_ideal = [c for c in active if c["loaded_slot"] and c["rank"] == target_rank]
    if warm_ideal:
        best = min(warm_ideal, key=sort_key)
        return finish(best, "already loaded in %s at ideal %s tier" % (best["loaded_slot"], best["tier"]))

    # Issue #27: small/triage work prefers a dedicated CPU slot (empty or
    # already warm) over any GPU slot, so a warm large GPU model is never
    # swapped out for a small task. Only the small tier routes here; larger
    # tiers keep the GPU ladder below. This runs before the generic empty-slot
    # reuse so the CPU slot wins even when a GPU slot is also empty.
    if target_tier == "small":
        cpu_pref = [
            c for c in active
            if (c["on_cpu"] or c["fits_cpu_empty"]) and c["rank"] == target_rank
        ]
        if cpu_pref:
            best = min(cpu_pref, key=sort_key)
            if best["on_cpu"]:
                reason = "already loaded in a CPU slot at %s tier" % best["tier"]
            else:
                reason = ("CPU slot available for %s tier model, "
                          "keeping the GPU slot warm" % best["tier"])
            return finish(best, reason)

    empty_ideal = [c for c in active if c["fits_empty"] and c["rank"] == target_rank]
    if empty_ideal:
        best = min(empty_ideal, key=sort_key)
        return finish(best, "empty slot available for %s tier model" % best["tier"])

    if not allow_swap:
        warm_up = [c for c in active if c["loaded_slot"] and c["rank"] >= target_rank]
        if warm_up:
            best = min(warm_up, key=lambda c: (c["rank"],) + sort_key(c))
            return finish(best, "reusing warm %s model in %s to avoid slot swap" % (best["tier"], best["loaded_slot"]))

    ge_target = [c for c in active if c["rank"] >= target_rank]
    if ge_target:
        best = min(ge_target, key=lambda c: (c["rank"], 0 if c["loaded_slot"] else 1, 0 if c["fits_empty"] else 1) + sort_key(c))
        if best["loaded_slot"]:
            reason = "already loaded in %s (%s tier)" % (best["loaded_slot"], best["tier"])
        elif best["fits_empty"] or not has_slots:
            reason = "best %s tier match for task" % best["tier"]
        else:
            reason = "best %s tier match (swaps into occupied slot)" % best["tier"]
        return finish(best, reason)

    best = min(active, key=lambda c: (-c["rank"], 0 if c["loaded_slot"] else 1, 0 if c["fits_empty"] else 1) + sort_key(c))
    return finish(best, "largest available %s tier fallback" % best["tier"])
