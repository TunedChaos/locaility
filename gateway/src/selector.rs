// gateway/src/selector.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Swap-aware per-step local model selector.
//!
//! Matches subtask complexity and capability keywords against configured
//! models while respecting live slot occupancy so single-slot setups avoid
//! unloading a warm model just for one small triage check.

use std::cmp::Ordering;

use serde::Serialize;

use crate::config::{Config, ModelSpec};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Small,
    Medium,
    Large,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Small => "small",
            Tier::Medium => "medium",
            Tier::Large => "large",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "small" | "s" | "fast" | "tiny" | "mini" => Some(Tier::Small),
            "medium" | "m" | "mid" => Some(Tier::Medium),
            "large" | "l" | "big" | "heavy" => Some(Tier::Large),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SlotSnapshot {
    pub name: String,
    pub memory_gib: f64,
    pub model: Option<String>,
    pub ready: bool,
    /// Effective device of the slot (issue #27): "gpu" or "cpu".
    pub device: String,
}

#[derive(Clone, Debug, Default)]
pub struct PickRequest {
    pub task: Option<String>,
    pub tier: Option<Tier>,
    pub allow_swap: bool,
    pub require_downloaded: bool,
    /// Explicit VRAM budget override in GiB. `None` lets the selector derive
    /// the budget from the app-guard assessment (issue #22); `Some(v)` uses v
    /// as the budget unconditionally.
    pub memory_budget_gib: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PickResult {
    pub model: String,
    pub tier: Tier,
    pub loaded_slot: Option<String>,
    pub would_swap: bool,
    pub reason: String,
}

/// Parse `"auto"` or `"auto:<task-or-tier>"`. Returns `None` for explicit model names.
pub fn parse_auto_target(target: &str) -> Option<(Option<String>, Option<Tier>)> {
    let trimmed = target.trim();
    if trimmed.eq_ignore_ascii_case("auto") {
        return Some((None, None));
    }
    let rest = trimmed
        .strip_prefix("auto:")
        .or_else(|| trimmed.strip_prefix("AUTO:"))?;
    let spec = rest.trim();
    if spec.is_empty() {
        return Some((None, None));
    }
    if let Some(tier) = Tier::parse(spec) {
        Some((None, Some(tier)))
    } else {
        Some((Some(spec.to_string()), None))
    }
}

/// Extract total parameter count in billions from model names/repos such as
/// `Qwen4-35B-A3B` (35.0), `Qwen2.5-7B-Instruct` (7.0), or `gemma-3-12b-it` (12.0).
pub fn parse_params_b_from_text(text: &str) -> Option<f64> {
    let lower = text.to_ascii_lowercase();
    for raw in lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '.') {
        let tok = raw.trim();
        let Some(num_str) = tok.strip_suffix('b') else {
            continue;
        };
        if num_str.is_empty() || !num_str.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            continue;
        }
        if let Ok(val) = num_str.parse::<f64>() {
            if val > 0.0 && val < 10_000.0 {
                return Some(val);
            }
        }
    }
    None
}

fn tier_from_params(params_b: f64) -> Tier {
    if params_b <= 12.0 {
        Tier::Small
    } else if params_b <= 24.0 {
        Tier::Medium
    } else {
        Tier::Large
    }
}

/// Infer a model's size tier from explicit `tier`, `params_b`, repo/name `<N>B`,
/// `memory_gib`, or `size_gib`.
pub fn infer_tier(name: &str, spec: &ModelSpec) -> Tier {
    if let Some(t) = spec.tier.as_deref().and_then(Tier::parse) {
        return t;
    }
    if let Some(p) = spec.params_b.filter(|&v| v > 0.0) {
        return tier_from_params(p);
    }
    if let Some(src) = spec.source.as_deref() {
        if let Some(p) = parse_params_b_from_text(src) {
            return tier_from_params(p);
        }
    }
    if let Some(p) = parse_params_b_from_text(name) {
        return tier_from_params(p);
    }
    if spec.memory_gib > 0.0 {
        return if spec.memory_gib <= 9.0 {
            Tier::Small
        } else if spec.memory_gib <= 16.0 {
            Tier::Medium
        } else {
            Tier::Large
        };
    }
    if let Some(sz) = spec.size_gib.filter(|&v| v > 0.0) {
        return if sz <= 7.5 {
            Tier::Small
        } else if sz <= 14.0 {
            Tier::Medium
        } else {
            Tier::Large
        };
    }
    Tier::Medium
}

/// Map a task description/keyword to its target minimum tier and capability tags.
pub fn task_target_tier(task: &str) -> (Tier, Vec<String>) {
    let norm = task.trim().to_ascii_lowercase();
    if let Some(tier) = Tier::parse(&norm) {
        return (tier, Vec::new());
    }
    let words: Vec<&str> = norm
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let has = |keys: &[&str]| keys.iter().any(|k| words.contains(k) || norm.contains(k));

    if has(&[
        "triage",
        "log",
        "logs",
        "classify",
        "classification",
        "extract",
        "format",
        "commit",
        "summarize",
        "summary",
        "translate",
        "translation",
        "quick",
    ]) {
        return (
            Tier::Small,
            vec![
                norm,
                "triage".into(),
                "summarize".into(),
                "writing".into(),
                "general".into(),
            ],
        );
    }
    if has(&["code", "coding", "debug", "refactor", "fix", "patch"]) {
        return (Tier::Large, vec![norm, "code".into(), "coding".into()]);
    }
    if has(&[
        "reasoning",
        "critique",
        "review",
        "analysis",
        "analyze",
        "architecture",
        "plan",
        "long-context",
    ]) {
        return (
            Tier::Large,
            vec![
                norm,
                "reasoning".into(),
                "critique".into(),
                "analysis".into(),
            ],
        );
    }
    if has(&["writing", "draft", "edit", "docs", "email", "general"]) {
        return (
            Tier::Medium,
            vec![norm, "writing".into(), "general".into(), "summarize".into()],
        );
    }
    if norm.is_empty() {
        (Tier::Medium, Vec::new())
    } else {
        (Tier::Medium, vec![norm])
    }
}

fn capability_score(spec: &ModelSpec, keywords: &[String]) -> u8 {
    if keywords.is_empty() {
        return 1;
    }
    for kw in keywords {
        let in_meta = spec
            .roles
            .iter()
            .chain(spec.tags.iter())
            .chain(spec.capabilities.iter())
            .any(|v| v.eq_ignore_ascii_case(kw));
        if in_meta {
            return 2;
        }
    }
    if let Some(pick) = spec.pick.as_deref() {
        let pick_l = pick.to_ascii_lowercase();
        if keywords.iter().any(|kw| pick_l.contains(kw)) {
            return 1;
        }
    }
    0
}

struct Candidate<'a> {
    name: &'a str,
    tier: Tier,
    cap_score: u8,
    loaded_slot: Option<String>,
    fits_empty: bool,
    mem_key: f64,
    /// Already loaded in a dedicated CPU slot (issue #27).
    on_cpu: bool,
    /// Fits an empty dedicated CPU slot (issue #27).
    fits_cpu_empty: bool,
}

fn candidate_order(a: &Candidate<'_>, b: &Candidate<'_>) -> Ordering {
    b.cap_score
        .cmp(&a.cap_score)
        .then_with(|| a.mem_key.total_cmp(&b.mem_key))
        .then_with(|| a.name.cmp(b.name))
}

fn finish_pick(
    c: &Candidate<'_>,
    has_slots: bool,
    reason: String,
    app_note: Option<&str>,
) -> PickResult {
    let would_swap = has_slots && c.loaded_slot.is_none() && !c.fits_empty;
    let reason = match app_note {
        Some(note) => format!("{reason}{note}"),
        None => reason,
    };
    PickResult {
        model: c.name.to_string(),
        tier: c.tier,
        loaded_slot: c.loaded_slot.clone(),
        would_swap,
        reason,
    }
}

/// The app-guard annotation for a pick (issue #22): shown only when the guard
/// reduced the budget and the picked model still fits within it, so the reason
/// explains a downsize the budget actually caused.
fn app_note_for(picked_mem: f64, app_budget: Option<f64>, app_note: Option<&str>) -> Option<&str> {
    match (app_budget, app_note) {
        (Some(b), Some(note)) if picked_mem <= b => Some(note),
        _ => None,
    }
}

/// Select the best configured model for `req` given current slot occupancy.
pub fn select_model(
    cfg: &Config,
    slots: &[SlotSnapshot],
    is_downloaded_fn: &dyn Fn(&ModelSpec) -> bool,
    req: &PickRequest,
) -> Result<PickResult, String> {
    if cfg.models.is_empty() {
        return Err("no models configured in config.json".to_string());
    }
    let max_slot_mem = if !slots.is_empty() {
        slots.iter().map(|s| s.memory_gib).fold(0.0_f64, f64::max)
    } else if !cfg.slots.is_empty() {
        cfg.slots
            .iter()
            .map(|s| s.memory_gib)
            .fold(0.0_f64, f64::max)
    } else {
        f64::INFINITY
    };

    // App-aware budget (issue #22): heavy creative/game-dev apps hold VRAM
    // that no config records, so when the guard sees them the selector prefers
    // a model that still fits the reduced budget. An explicit memory_budget_gib
    // overrides the automatic reduction. The reserve gate still makes the hard
    // call on whether a load may proceed.
    let (app_budget, app_note) = match req.memory_budget_gib {
        Some(v) => (Some(v.max(0.0)), None),
        None => {
            let assessment = crate::app_guard::assess_from_state(&crate::resources::state_dir());
            if assessment.extra_vram_gib > 0.0 {
                let reduced = (max_slot_mem - assessment.extra_vram_gib).max(0.0);
                let note = format!(
                    "; app guard: budget reduced to {reduced:.1} GiB VRAM ({})",
                    assessment.reason.as_deref().unwrap_or("apps hold VRAM")
                );
                (Some(reduced), Some(note))
            } else {
                (None, None)
            }
        }
    };

    let fitting: Vec<(&String, &ModelSpec)> = cfg
        .models
        .iter()
        .filter(|(_, m)| m.memory_gib <= max_slot_mem)
        .collect();
    if fitting.is_empty() {
        return Err("no configured model fits any slot".to_string());
    }

    // Prefer models that fit the app-reduced budget; when none do, keep the
    // full set and let the reserve gate decide. `budget_excluded` records
    // whether the budget actually dropped a model, so the reason only notes a
    // downsize the budget caused.
    let mut budget_excluded = false;
    let fitting: Vec<(&String, &ModelSpec)> = match app_budget {
        Some(b) => {
            let within: Vec<(&String, &ModelSpec)> = fitting
                .iter()
                .copied()
                .filter(|(_, m)| m.memory_gib <= b)
                .collect();
            if within.is_empty() {
                fitting
            } else {
                budget_excluded = within.len() < fitting.len();
                within
            }
        }
        None => fitting,
    };
    let app_note = if budget_excluded { app_note } else { None };

    let pool: Vec<(&String, &ModelSpec)> = if req.require_downloaded {
        let dl: Vec<(&String, &ModelSpec)> = fitting
            .iter()
            .copied()
            .filter(|(_, m)| is_downloaded_fn(m))
            .collect();
        if dl.is_empty() {
            fitting
        } else {
            dl
        }
    } else {
        fitting
    };

    let (mut target_tier, keywords) = match req.task.as_deref() {
        Some(task) => task_target_tier(task),
        None => (Tier::Medium, Vec::new()),
    };
    if let Some(explicit) = req.tier {
        target_tier = explicit;
    }

    let all_candidates: Vec<Candidate<'_>> = pool
        .into_iter()
        .map(|(name, spec)| {
            let loaded_slot = slots
                .iter()
                .find(|s| s.ready && s.model.as_deref() == Some(name.as_str()))
                .map(|s| s.name.clone());
            let fits_empty = slots
                .iter()
                .any(|s| s.model.is_none() && s.memory_gib >= spec.memory_gib);
            // Issue #27: dedicated CPU slot dimensions.
            let on_cpu = loaded_slot.as_deref().is_some_and(|slot_name| {
                slots
                    .iter()
                    .any(|s| s.name == slot_name && s.device == "cpu")
            });
            let fits_cpu_empty = slots
                .iter()
                .any(|s| s.device == "cpu" && s.model.is_none() && s.memory_gib >= spec.memory_gib);
            let mem_key = if spec.memory_gib > 0.0 {
                spec.memory_gib
            } else {
                spec.size_gib.unwrap_or(999.0)
            };
            Candidate {
                name: name.as_str(),
                tier: infer_tier(name, spec),
                cap_score: capability_score(spec, &keywords),
                loaded_slot,
                fits_empty,
                mem_key,
                on_cpu,
                fits_cpu_empty,
            }
        })
        .collect();

    let cap_matched: Vec<&Candidate<'_>> =
        all_candidates.iter().filter(|c| c.cap_score > 0).collect();
    let active: Vec<&Candidate<'_>> = if cap_matched.is_empty() {
        all_candidates.iter().collect()
    } else {
        cap_matched
    };
    let has_slots = !slots.is_empty();

    // 1. Warm model at the ideal tier.
    if let Some(best) = active
        .iter()
        .copied()
        .filter(|c| c.loaded_slot.is_some() && c.tier == target_tier)
        .min_by(|a, b| candidate_order(a, b))
    {
        let slot = best.loaded_slot.as_deref().unwrap_or("slot");
        return Ok(finish_pick(
            best,
            has_slots,
            format!(
                "already loaded in {slot} at ideal {} tier",
                best.tier.as_str()
            ),
            app_note_for(best.mem_key, app_budget, app_note.as_deref()),
        ));
    }

    // 2. Issue #27: small/triage work prefers a dedicated CPU slot (empty or
    // already warm) over any GPU slot, so a warm large GPU model is never
    // swapped out for a small task. Only the Small tier routes here; larger
    // tiers keep the GPU ladder below. This runs before the generic empty-slot
    // reuse so the CPU slot wins even when a GPU slot is also empty.
    if target_tier == Tier::Small {
        if let Some(best) = active
            .iter()
            .copied()
            .filter(|c| (c.on_cpu || c.fits_cpu_empty) && c.tier == target_tier)
            .min_by(|a, b| candidate_order(a, b))
        {
            let reason = if best.on_cpu {
                format!(
                    "already loaded in a CPU slot at {} tier",
                    best.tier.as_str()
                )
            } else {
                format!(
                    "CPU slot available for {} tier model, keeping the GPU slot warm",
                    best.tier.as_str()
                )
            };
            return Ok(finish_pick(
                best,
                has_slots,
                reason,
                app_note_for(best.mem_key, app_budget, app_note.as_deref()),
            ));
        }
    }

    // 3. Cold/empty slot can load the ideal tier without evicting anything.
    if let Some(best) = active
        .iter()
        .copied()
        .filter(|c| c.fits_empty && c.tier == target_tier)
        .min_by(|a, b| candidate_order(a, b))
    {
        return Ok(finish_pick(
            best,
            has_slots,
            format!("empty slot available for {} tier model", best.tier.as_str()),
            app_note_for(best.mem_key, app_budget, app_note.as_deref()),
        ));
    }

    // 4. Reuse a warm larger model by default so a full single slot does not thrash.
    if !req.allow_swap {
        if let Some(best) = active
            .iter()
            .copied()
            .filter(|c| c.loaded_slot.is_some() && c.tier >= target_tier)
            .min_by(|a, b| a.tier.cmp(&b.tier).then_with(|| candidate_order(a, b)))
        {
            let slot = best.loaded_slot.as_deref().unwrap_or("slot");
            return Ok(finish_pick(
                best,
                has_slots,
                format!(
                    "reusing warm {} model in {slot} to avoid slot swap",
                    best.tier.as_str()
                ),
                app_note_for(best.mem_key, app_budget, app_note.as_deref()),
            ));
        }
    }

    // 5. Closest tier >= target_tier (preferring loaded, then empty slot, then smallest memory).
    if let Some(best) = active
        .iter()
        .copied()
        .filter(|c| c.tier >= target_tier)
        .min_by(|a, b| {
            a.tier
                .cmp(&b.tier)
                .then_with(|| b.loaded_slot.is_some().cmp(&a.loaded_slot.is_some()))
                .then_with(|| b.fits_empty.cmp(&a.fits_empty))
                .then_with(|| candidate_order(a, b))
        })
    {
        let reason = if let Some(slot) = &best.loaded_slot {
            format!("already loaded in {slot} ({} tier)", best.tier.as_str())
        } else if best.fits_empty || !has_slots {
            format!("best {} tier match for task", best.tier.as_str())
        } else {
            format!(
                "best {} tier match (swaps into occupied slot)",
                best.tier.as_str()
            )
        };
        return Ok(finish_pick(
            best,
            has_slots,
            reason,
            app_note_for(best.mem_key, app_budget, app_note.as_deref()),
        ));
    }

    // 6. Fallback when only smaller models exist: pick the largest capable model.
    let best = active
        .into_iter()
        .min_by(|a, b| {
            b.tier
                .cmp(&a.tier)
                .then_with(|| b.loaded_slot.is_some().cmp(&a.loaded_slot.is_some()))
                .then_with(|| b.fits_empty.cmp(&a.fits_empty))
                .then_with(|| candidate_order(a, b))
        })
        .ok_or_else(|| "no eligible model found".to_string())?;
    Ok(finish_pick(
        best,
        has_slots,
        format!("largest available {} tier fallback", best.tier.as_str()),
        app_note_for(best.mem_key, app_budget, app_note.as_deref()),
    ))
}

#[cfg(test)]
#[path = "selector_tests.rs"]
mod tests;
