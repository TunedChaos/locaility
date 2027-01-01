// gateway/src/bandit/selector_rank.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Candidate representation, deterministic tie-break comparators, and `PickResult`
//! builders shared by `selector_score.rs` and `bandit.rs`.

use std::cmp::Ordering;

use super::{PickResult, SlotSnapshot, Tier};
use crate::config::{Config, ModelSpec};
use crate::scorecard::RoutingSource;

pub(crate) struct Candidate<'a> {
    pub(crate) name: &'a str,
    pub(crate) tier: Tier,
    pub(crate) spec: &'a ModelSpec,
    pub(crate) cap_score: u8,
    pub(crate) history_score: f64,
    pub(crate) history_tok_s: Option<f64>,
    pub(crate) history_ttft_ms: Option<f64>,
    pub(crate) mem_key: f64,
    pub(crate) warm_idle: Option<&'a SlotSnapshot>,
    pub(crate) warm_busy: Option<&'a SlotSnapshot>,
    pub(crate) empty_idle: Option<&'a SlotSnapshot>,
    pub(crate) cpu_warm_idle: Option<&'a SlotSnapshot>,
    pub(crate) cpu_empty_idle: Option<&'a SlotSnapshot>,
    pub(crate) swap_slot: Option<&'a SlotSnapshot>,
}

pub(crate) fn device_rank(device: &str, target_tier: Tier) -> u8 {
    let norm = device.trim().to_ascii_lowercase();
    match (target_tier, norm.as_str()) {
        (Tier::Small, "cpu") => 0,
        (Tier::Small, "gpu") => 1,
        (Tier::Small, "hybrid") => 2,
        (Tier::Small, "nvme" | "disk") => 3,
        (_, "gpu") => 0,
        (_, "hybrid") => 1,
        (_, "cpu") => 2,
        (_, "nvme" | "disk") => 3,
        (Tier::Small, _) => 1,
        (_, _) => 0,
    }
}

pub(crate) fn slot_order(a: &SlotSnapshot, b: &SlotSnapshot, target_tier: Tier) -> Ordering {
    a.in_flight
        .cmp(&b.in_flight)
        .then_with(|| device_rank(&a.device, target_tier).cmp(&device_rank(&b.device, target_tier)))
        .then_with(|| {
            crate::slot_identity::priority_slot_cmp(&a.name, &a.device, &b.name, &b.device)
        })
        .then_with(|| crate::slot_identity::priority_node_cmp(a.norm_node(), b.norm_node()))
}

pub(crate) fn pick_order(
    a: &Candidate<'_>,
    sa: Option<&SlotSnapshot>,
    b: &Candidate<'_>,
    sb: Option<&SlotSnapshot>,
    target_tier: Tier,
) -> Ordering {
    b.cap_score
        .cmp(&a.cap_score)
        .then_with(|| {
            sa.map(|s| device_rank(&s.device, target_tier))
                .cmp(&sb.map(|s| device_rank(&s.device, target_tier)))
        })
        .then_with(|| sa.map(|s| s.in_flight).cmp(&sb.map(|s| s.in_flight)))
        .then_with(|| b.history_score.total_cmp(&a.history_score))
        .then_with(|| a.mem_key.total_cmp(&b.mem_key))
        .then_with(|| match (sa, sb) {
            (Some(x), Some(y)) => {
                crate::slot_identity::priority_slot_cmp(&x.name, &x.device, &y.name, &y.device)
            }
            (Some(_), None) => Ordering::Greater,
            (None, Some(_)) => Ordering::Less,
            (None, None) => Ordering::Equal,
        })
        .then_with(|| match (sa, sb) {
            (Some(x), Some(y)) => {
                crate::slot_identity::priority_node_cmp(x.norm_node(), y.norm_node())
            }
            _ => Ordering::Equal,
        })
        .then_with(|| a.name.cmp(b.name))
}

#[derive(Clone, Copy)]
pub(crate) enum PlacementKind {
    Warm,
    Empty,
    Swap,
    NoSlots,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn finish_pick_with_telemetry(
    c: &Candidate<'_>,
    chosen: Option<&SlotSnapshot>,
    kind: PlacementKind,
    reason: String,
    app_note: Option<&str>,
    routing_source: Option<RoutingSource>,
    expected_cost_usd: Option<f64>,
    direct_cloud_cost_usd: Option<f64>,
    cloud_bypass: Option<bool>,
) -> PickResult {
    let loaded_slot = match (kind, chosen) {
        (PlacementKind::Warm, Some(s)) => Some(s.name.clone()),
        _ => None,
    };
    let would_swap = matches!(kind, PlacementKind::Swap);
    let (node, slot, in_flight, max_concurrency, busy, parallel_ready) = match chosen {
        Some(s) => {
            let cap = s.max_concurrency.max(1);
            let is_busy = s.in_flight >= cap;
            let ready_now = !would_swap && !is_busy;
            (
                Some(s.norm_node().to_string()),
                Some(s.name.clone()),
                s.in_flight,
                cap,
                is_busy,
                ready_now,
            )
        }
        None => (None, None, 0, 0, false, false),
    };
    let reason = match app_note {
        Some(note) => format!("{reason}{note}"),
        None => reason,
    };
    let execution_mode = Some(
        crate::device::resolve_arm_mode(c.spec, chosen.map_or("gpu", |s| s.device.as_str()))
            .as_str()
            .to_string(),
    );
    PickResult {
        model: c.name.to_string(),
        tier: c.tier,
        loaded_slot,
        would_swap,
        reason,
        node,
        slot,
        in_flight,
        max_concurrency,
        busy,
        parallel_ready,
        routing_source,
        expected_cost_usd,
        direct_cloud_cost_usd,
        cloud_bypass,
        execution_mode,
        harness: None,
        harness_mode: None,
        harness_cmd_hint: None,
        recommended_cloud_model: None,
        fallback_reason: None,
        recommended_harness_install: None,
        recommended_bridge_install: None,
        bridge_mode: None,
        facet: None,
        required_modalities: Vec::new(),
    }
}

pub(crate) fn finish_pick(
    c: &Candidate<'_>,
    chosen: Option<&SlotSnapshot>,
    kind: PlacementKind,
    reason: String,
    app_note: Option<&str>,
) -> PickResult {
    finish_pick_with_telemetry(c, chosen, kind, reason, app_note, None, None, None, None)
}

/// The app-guard annotation for a pick (issue #22): shown only when the guard
/// reduced the budget and the picked model still fits within it.
pub(crate) fn app_note_for(
    picked_mem: f64,
    app_budget: Option<f64>,
    app_note: Option<&str>,
) -> Option<&str> {
    match (app_budget, app_note) {
        (Some(b), Some(note)) if picked_mem <= b => Some(note),
        _ => None,
    }
}

pub(crate) fn slot_fits_model(cfg: &Config, s: &SlotSnapshot, spec: &ModelSpec) -> bool {
    let eff_mem = crate::runtime::lora_media::effective_model_slot_memory_gib(cfg, spec);
    (spec.bypasses_mem_cap(&cfg.runtime) || s.memory_gib >= eff_mem)
        && crate::sched_nodes::pin_matches_slot(
            cfg,
            &s.name,
            s.norm_node(),
            &s.device,
            &s.node_tags,
            Some(spec),
        )
}

pub(crate) fn best_slot_for<'a>(
    c: &Candidate<'a>,
    has_slots: bool,
) -> (u8, Option<&'a SlotSnapshot>, PlacementKind) {
    if let Some(s) = c.warm_idle {
        (0, Some(s), PlacementKind::Warm)
    } else if let Some(s) = c.empty_idle {
        (1, Some(s), PlacementKind::Empty)
    } else if let Some(s) = c.warm_busy {
        (2, Some(s), PlacementKind::Warm)
    } else if has_slots {
        (3, c.swap_slot, PlacementKind::Swap)
    } else {
        (3, None, PlacementKind::NoSlots)
    }
}
