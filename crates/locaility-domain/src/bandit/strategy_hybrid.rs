// crates/locaility-domain/src/bandit/strategy_hybrid.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Two-level hybrid task-anchor + non-evicting secondary-slot offload and
//! one-tier-at-a-time retry step-up (`Small -> Medium -> Large`).

use serde::Serialize;

use crate::config::Config;
use crate::selector::rank::slot_fits_model;
use crate::selector::{infer_tier, SlotSnapshot, Tier};

/// Read-only snapshot of an active task hold in `task_holds`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldTaskSnapshot {
    pub slot_name: String,
    pub model: String,
    pub steps_done: i64,
    pub rounds: i64,
}

/// Routing adjustment produced by the two-level hybrid task/prompt policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HybridRouteDecision {
    pub target_slot_override: Option<String>,
    pub min_tier_floor: Tier,
    pub disable_downtier: bool,
    pub reason: &'static str,
}

impl HybridRouteDecision {
    fn new(
        slot: Option<String>,
        floor: Tier,
        disable_downtier: bool,
        reason: &'static str,
    ) -> Self {
        Self {
            target_slot_override: slot,
            min_tier_floor: floor,
            disable_downtier,
            reason,
        }
    }
}

pub fn next_tier_up(tier: Tier) -> Tier {
    match tier {
        Tier::Small => Tier::Medium,
        Tier::Medium => Tier::Large,
        Tier::Large => Tier::Large,
    }
}

fn model_tier(cfg: &Config, model: &str, fallback: Tier) -> Tier {
    cfg.models
        .get(model)
        .map_or(fallback, |sp| infer_tier(model, sp))
}

fn anchor_is_healthy(slots: &[SlotSnapshot], name: &str) -> bool {
    slots.iter().any(|s| s.name == name && s.node_healthy)
}

fn zero_eviction_secondary<'a>(
    cfg: &Config,
    slots: &'a [SlotSnapshot],
    anchor_slot: &str,
    inferred_tier: Tier,
    anchor_tier: Tier,
) -> Option<&'a SlotSnapshot> {
    slots.iter().find(|s| {
        s.name != anchor_slot
            && s.node_healthy
            && !s.is_busy()
            && cfg.models.iter().any(|(m_name, m_spec)| {
                let mt = infer_tier(m_name, m_spec);
                mt >= inferred_tier
                    && mt < anchor_tier
                    && slot_fits_model(cfg, s, m_spec)
                    && (s.model.as_deref() == Some(m_name.as_str()) || s.model.is_none())
            })
    })
}

/// Evaluate task-anchor reuse, zero-eviction secondary offload for lightweight
/// sub-prompts, and one-tier-at-a-time retry step-up.
pub fn evaluate_hybrid_task_prompt(
    cfg: &Config,
    slots: &[SlotSnapshot],
    held: Option<&HeldTaskSnapshot>,
    inferred_tier: Tier,
    incoming_step: Option<i64>,
    explicit_retry: bool,
) -> HybridRouteDecision {
    let is_retry = explicit_retry
        || held.is_some_and(|h| h.rounds >= 1 && incoming_step.is_none_or(|st| st <= h.steps_done));

    if cfg.router.auto_step_up_on_retry && is_retry {
        let base_tier = match held {
            Some(h) => model_tier(cfg, &h.model, inferred_tier).max(inferred_tier),
            None => inferred_tier,
        };
        let stepped = next_tier_up(base_tier).max(inferred_tier);
        let anchor_meets = held.is_some_and(|h| {
            model_tier(cfg, &h.model, Tier::Small) >= stepped
                && anchor_is_healthy(slots, &h.slot_name)
        });
        return match held.filter(|_| anchor_meets) {
            Some(h) => HybridRouteDecision::new(
                Some(h.slot_name.clone()),
                stepped,
                true,
                "retry_anchor_warm",
            ),
            None => HybridRouteDecision::new(None, stepped, true, "retry_tier_step_up"),
        };
    }

    if let Some(h) = held {
        let anchor_tier = model_tier(cfg, &h.model, Tier::Large);
        if inferred_tier < anchor_tier && anchor_is_healthy(slots, &h.slot_name) {
            if let Some(sec) =
                zero_eviction_secondary(cfg, slots, &h.slot_name, inferred_tier, anchor_tier)
            {
                return HybridRouteDecision::new(
                    Some(sec.name.clone()),
                    inferred_tier,
                    false,
                    "subprompt_secondary_offload",
                );
            }
        }
        return HybridRouteDecision::new(
            Some(h.slot_name.clone()),
            inferred_tier,
            false,
            "task_anchor_warm",
        );
    }

    HybridRouteDecision::new(None, inferred_tier, false, "stateless_prompt")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ModelSpec;

    fn spec(params_b: f64, mem_gib: f64) -> ModelSpec {
        ModelSpec {
            params_b: Some(params_b),
            memory_gib: mem_gib,
            ..ModelSpec::default()
        }
    }

    fn slot(name: &str, mem: f64, model: Option<&str>) -> SlotSnapshot {
        SlotSnapshot {
            name: name.to_string(),
            memory_gib: mem,
            model: model.map(str::to_string),
            ready: model.is_some(),
            node_healthy: true,
            max_concurrency: 1,
            ..SlotSnapshot::default()
        }
    }

    fn test_cfg() -> Config {
        let mut c = Config::default();
        c.models.insert("small-4b".into(), spec(4.0, 3.2));
        c.models.insert("mid-14b".into(), spec(14.0, 10.5));
        c.models.insert("large-35b".into(), spec(35.0, 19.5));
        c
    }

    #[test]
    fn offloads_lightweight_subprompt_to_secondary_slot_without_evicting_anchor() {
        let c = test_cfg();
        let slots = vec![
            slot("slot1", 20.4, Some("large-35b")),
            slot("worker-gpu", 6.0, None),
        ];
        let h = HeldTaskSnapshot {
            slot_name: "slot1".into(),
            model: "large-35b".into(),
            steps_done: 1,
            rounds: 0,
        };
        let d = evaluate_hybrid_task_prompt(&c, &slots, Some(&h), Tier::Small, None, false);
        assert_eq!(d.target_slot_override.as_deref(), Some("worker-gpu"));
        assert_eq!(d.reason, "subprompt_secondary_offload");

        // Single-slot host keeps warm anchor rather than evicting 20 GiB VRAM.
        let single = vec![slot("slot1", 20.4, Some("large-35b"))];
        let d_single = evaluate_hybrid_task_prompt(&c, &single, Some(&h), Tier::Small, None, false);
        assert_eq!(d_single.target_slot_override.as_deref(), Some("slot1"));
        assert_eq!(d_single.reason, "task_anchor_warm");
    }

    #[test]
    fn retry_steps_up_one_tier_at_a_time_and_ignores_sequential_pipeline_steps() {
        let c = test_cfg();
        let slots = vec![
            slot("worker-gpu", 6.0, Some("small-4b")),
            slot("slot1", 20.4, None),
        ];
        let h_small = HeldTaskSnapshot {
            slot_name: "worker-gpu".into(),
            model: "small-4b".into(),
            steps_done: 1,
            rounds: 1,
        };
        // Same step / retry -> Small steps up one tier to Medium!
        let r1 =
            evaluate_hybrid_task_prompt(&c, &slots, Some(&h_small), Tier::Small, Some(1), false);
        assert_eq!(r1.min_tier_floor, Tier::Medium);
        assert!(r1.disable_downtier);
        assert_eq!(r1.target_slot_override, None);
        assert_eq!(r1.reason, "retry_tier_step_up");

        // Advancing pipeline step 1 -> 2 is normal progress, NOT a retry!
        let next_step =
            evaluate_hybrid_task_prompt(&c, &slots, Some(&h_small), Tier::Small, Some(2), false);
        assert_eq!(next_step.min_tier_floor, Tier::Small);
        assert!(!next_step.disable_downtier);
        assert_eq!(next_step.reason, "task_anchor_warm");

        // Medium retry steps up one tier to Large!
        let h_mid = HeldTaskSnapshot {
            slot_name: "slot1".into(),
            model: "mid-14b".into(),
            steps_done: 1,
            rounds: 1,
        };
        let r2 = evaluate_hybrid_task_prompt(&c, &slots, Some(&h_mid), Tier::Medium, None, false);
        assert_eq!(r2.min_tier_floor, Tier::Large);
        assert!(r2.disable_downtier);
    }
}
