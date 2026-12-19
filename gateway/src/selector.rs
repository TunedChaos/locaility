// gateway/src/selector.rs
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

    // 2. Cold/empty slot can load the ideal tier without evicting anything.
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

    // 3. Reuse a warm larger model by default so a full single slot does not thrash.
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

    // 4. Closest tier >= target_tier (preferring loaded, then empty slot, then smallest memory).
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

    // 5. Fallback when only smaller models exist: pick the largest capable model.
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
mod tests {
    use super::*;
    use crate::config::SlotConfig;
    use crate::kit::test_env::{lock_env, EnvGuard};

    /// Pin the app-guard process scan and state dir so select_model tests are
    /// deterministic regardless of what runs on the host or what the real user
    /// config says. `LOCAILITY_TEST_PROCESSES` is injected (pass "[]" for no
    /// apps) and `LOCAILITY_STATE` points at an empty temp dir so the builtin
    /// profiles and the default app_aware=true apply. Returns the guards in
    /// lock-first order so env vars restore before the lock releases (locals
    /// drop in reverse declaration order).
    fn app_test_env(
        procs_json: &str,
    ) -> (
        std::sync::MutexGuard<'static, ()>,
        crate::kit::test_env::EnvGuard,
        crate::kit::test_env::EnvGuard,
    ) {
        let lock = lock_env();
        let procs_guard = EnvGuard::set("LOCAILITY_TEST_PROCESSES", procs_json);
        let state_dir = crate::kit::test_env::unique_temp_dir("locaility-selector-test");
        let state_guard = EnvGuard::set("LOCAILITY_STATE", &state_dir);
        (lock, procs_guard, state_guard)
    }

    fn mk_spec(source: &str, mem: f64, tags: &[&str]) -> ModelSpec {
        ModelSpec {
            source: Some(source.to_string()),
            memory_gib: mem,
            tags: tags.iter().map(|s| s.to_string()).collect(),
            ..ModelSpec::default()
        }
    }

    fn base_cfg() -> Config {
        let mut cfg = Config {
            slots: vec![SlotConfig {
                name: "slot1".into(),
                memory_gib: 20.4,
                ..SlotConfig::default()
            }],
            ..Config::default()
        };
        cfg.models.insert(
            "small-7b".into(),
            mk_spec(
                "Qwen/Qwen2.5-7B-Instruct-GGUF:Q4_K_M",
                5.5,
                &["triage", "summarize"],
            ),
        );
        cfg.models.insert(
            "qwen4".into(),
            mk_spec(
                "unsloth/Qwen4-35B-A3B-GGUF:UD-IQ4_XS",
                18.5,
                &["code", "reasoning", "triage"],
            ),
        );
        cfg
    }

    #[test]
    fn infers_tiers_from_explicit_params_name_and_memory() {
        assert_eq!(
            infer_tier(
                "qwen4",
                &mk_spec("unsloth/Qwen4-35B-A3B-GGUF:IQ4_XS", 18.0, &[])
            ),
            Tier::Large
        );
        assert_eq!(
            infer_tier("fast", &mk_spec("org/Gemma-3-12B-GGUF:Q4_K_M", 8.0, &[])),
            Tier::Small
        );
        let mut ov = mk_spec("org/Custom-70B-GGUF", 4.0, &[]);
        ov.tier = Some("small".into());
        assert_eq!(infer_tier("custom", &ov), Tier::Small);
    }

    #[test]
    fn single_slot_reuses_warm_large_model_unless_allow_swap() {
        let (_l, _p, _s) = app_test_env("[]");
        let cfg = base_cfg();
        let slots = vec![SlotSnapshot {
            name: "slot1".into(),
            memory_gib: 20.4,
            model: Some("qwen4".into()),
            ready: true,
        }];
        let reuse = select_model(
            &cfg,
            &slots,
            &|_| true,
            &PickRequest {
                task: Some("triage".into()),
                ..PickRequest::default()
            },
        )
        .unwrap();
        assert_eq!(reuse.model, "qwen4");
        assert!(!reuse.would_swap);

        let swap = select_model(
            &cfg,
            &slots,
            &|_| true,
            &PickRequest {
                task: Some("triage".into()),
                allow_swap: true,
                ..PickRequest::default()
            },
        )
        .unwrap();
        assert_eq!(swap.model, "small-7b");
        assert!(swap.would_swap);
    }

    #[test]
    fn empty_slot_after_unload_picks_small_model_for_triage() {
        let (_l, _p, _s) = app_test_env("[]");
        let cfg = base_cfg();
        let slots = vec![SlotSnapshot {
            name: "slot1".into(),
            memory_gib: 20.4,
            model: None,
            ready: false,
        }];
        let pick = select_model(
            &cfg,
            &slots,
            &|_| true,
            &PickRequest {
                task: Some("log".into()),
                ..PickRequest::default()
            },
        )
        .unwrap();
        assert_eq!(pick.model, "small-7b");
        assert_eq!(pick.tier, Tier::Small);
        assert!(!pick.would_swap);
    }

    #[test]
    fn multi_slot_prefers_warm_small_for_triage_and_warm_large_for_code() {
        let (_l, _p, _s) = app_test_env("[]");
        let cfg = base_cfg();
        let slots = vec![
            SlotSnapshot {
                name: "slot1".into(),
                memory_gib: 20.4,
                model: Some("qwen4".into()),
                ready: true,
            },
            SlotSnapshot {
                name: "slot2".into(),
                memory_gib: 8.0,
                model: Some("small-7b".into()),
                ready: true,
            },
        ];
        let triage = select_model(
            &cfg,
            &slots,
            &|_| true,
            &PickRequest {
                task: Some("triage".into()),
                ..PickRequest::default()
            },
        )
        .unwrap();
        assert_eq!(triage.model, "small-7b");
        assert_eq!(triage.loaded_slot.as_deref(), Some("slot2"));
        assert!(!triage.would_swap);

        let code = select_model(
            &cfg,
            &slots,
            &|_| true,
            &PickRequest {
                task: Some("code".into()),
                ..PickRequest::default()
            },
        )
        .unwrap();
        assert_eq!(code.model, "qwen4");
        assert_eq!(code.loaded_slot.as_deref(), Some("slot1"));
    }

    #[test]
    fn no_apps_picks_large_model_for_code() {
        let (_l, _p, _s) = app_test_env("[]");
        let cfg = base_cfg();
        let slots = vec![SlotSnapshot {
            name: "slot1".into(),
            memory_gib: 20.4,
            model: None,
            ready: false,
        }];
        let pick = select_model(
            &cfg,
            &slots,
            &|_| true,
            &PickRequest {
                task: Some("code".into()),
                ..PickRequest::default()
            },
        )
        .unwrap();
        // No heavy app: the full 20.4 GiB slot is the budget, so the 18.5 GiB
        // large model wins and no app-guard note is added.
        assert_eq!(pick.model, "qwen4");
        assert!(
            !pick.reason.contains("app guard"),
            "unexpected: {}",
            pick.reason
        );
    }

    #[test]
    fn app_guard_budget_downsizes_and_annotates() {
        let (_l, _p, _s) =
            app_test_env(r#"[{"pid":1,"name":"blender","cmdline":"blender","rss_gib":2.0}]"#);
        let cfg = base_cfg();
        let slots = vec![SlotSnapshot {
            name: "slot1".into(),
            memory_gib: 20.4,
            model: None,
            ready: false,
        }];
        let pick = select_model(
            &cfg,
            &slots,
            &|_| true,
            &PickRequest {
                task: Some("code".into()),
                ..PickRequest::default()
            },
        )
        .unwrap();
        // Active Blender holds 2.0 GiB VRAM, so the budget drops to 18.4 GiB and
        // the 18.5 GiB model no longer fits; the selector downsizes and the
        // reason explains the reduction.
        assert_eq!(pick.model, "small-7b");
        assert!(
            pick.reason
                .contains("app guard: budget reduced to 18.4 GiB VRAM"),
            "unexpected: {}",
            pick.reason
        );
        assert!(
            pick.reason.contains("blender (active"),
            "unexpected: {}",
            pick.reason
        );
    }

    #[test]
    fn explicit_memory_budget_filters_without_app_note() {
        let (_l, _p, _s) = app_test_env("[]");
        let cfg = base_cfg();
        let slots = vec![SlotSnapshot {
            name: "slot1".into(),
            memory_gib: 20.4,
            model: None,
            ready: false,
        }];
        let pick = select_model(
            &cfg,
            &slots,
            &|_| true,
            &PickRequest {
                task: Some("code".into()),
                memory_budget_gib: Some(10.0),
                ..PickRequest::default()
            },
        )
        .unwrap();
        // An explicit budget overrides the app-guard derivation: the 18.5 GiB
        // model is filtered out, but since this budget was not derived from an
        // app scan, no app-guard note is appended.
        assert_eq!(pick.model, "small-7b");
        assert!(
            !pick.reason.contains("app guard"),
            "unexpected: {}",
            pick.reason
        );
    }

    #[test]
    fn parse_auto_target_handles_plain_task_and_tier() {
        assert_eq!(parse_auto_target("qwen4"), None);
        assert_eq!(parse_auto_target("auto"), Some((None, None)));
        assert_eq!(
            parse_auto_target("auto:triage"),
            Some((Some("triage".into()), None))
        );
        assert_eq!(
            parse_auto_target("auto:small"),
            Some((None, Some(Tier::Small)))
        );
    }
}
