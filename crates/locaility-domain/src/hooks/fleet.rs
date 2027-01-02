// crates/locaility-domain/src/hooks/fleet.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Optional multi-slot, multi-node fleet readiness summary for `PreInvocation`
//! hooks. Returns `None` on single-slot installs so single-machine hints carry
//! zero extra tokens.

use serde::Serialize;

use crate::config::Config;
use crate::device::model_fits_device;
use crate::sched_nodes::pin_matches_slot;
use crate::selector::{infer_tier, SlotSnapshot, Tier};

#[derive(Clone, Debug, Serialize)]
pub struct FleetSlotEntry {
    pub node: String,
    pub slot: String,
    pub device: String,
    pub max_tier: Option<String>,
    pub loaded_model: Option<String>,
    pub idle: bool,
    pub in_flight: usize,
    pub max_concurrency: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct FleetSummary {
    pub total_slots: usize,
    pub idle_slots: usize,
    pub distinct_nodes: usize,
    pub slots: Vec<FleetSlotEntry>,
    pub hint_suffix: String,
}

fn best_fitting_tier(cfg: &Config, slot: &SlotSnapshot) -> Option<Tier> {
    let mut best: Option<Tier> = None;
    for (name, spec) in &cfg.models {
        if !model_fits_device(&spec.device, &slot.device) {
            continue;
        }
        if !pin_matches_slot(
            cfg,
            &slot.name,
            slot.norm_node(),
            &slot.device,
            &slot.node_tags,
            Some(spec),
        ) {
            continue;
        }
        if !spec.bypasses_mem_cap(&cfg.runtime) && slot.memory_gib + 1e-6 < spec.memory_gib {
            continue;
        }
        let tier = infer_tier(name, spec);
        if best.is_none_or(|cur| tier > cur) {
            best = Some(tier);
        }
    }
    best
}

fn format_slot_badge(node: &str, slot: &SlotSnapshot, tier: Option<Tier>) -> String {
    let tier_s = tier.map(Tier::as_str).unwrap_or("none");
    let model_s = slot.model.as_deref().unwrap_or("empty");
    let cap = slot.max_concurrency.max(1);
    if slot.is_busy() {
        format!(
            "{node}/{}:{tier_s}({model_s},busy {}/{cap})",
            slot.name, slot.in_flight
        )
    } else {
        format!("{node}/{}:{tier_s}({model_s},idle)", slot.name)
    }
}

/// Summarize healthy fleet slots when `2+` healthy slots are present.
pub fn summarize_fleet(cfg: &Config, slots: &[SlotSnapshot]) -> Option<FleetSummary> {
    let healthy: Vec<&SlotSnapshot> = slots.iter().filter(|s| s.node_healthy).collect();
    if healthy.len() < 2 || cfg.models.is_empty() {
        return None;
    }
    let mut entries = Vec::with_capacity(healthy.len());
    let mut badges = Vec::with_capacity(healthy.len());
    let mut nodes: Vec<&str> = Vec::new();
    let mut idle_slots = 0usize;

    for s in healthy {
        let node = s.norm_node();
        if !nodes.contains(&node) {
            nodes.push(node);
        }
        let tier = best_fitting_tier(cfg, s);
        let idle = !s.is_busy();
        idle_slots += usize::from(idle);
        badges.push(format_slot_badge(node, s, tier));
        entries.push(FleetSlotEntry {
            node: node.to_string(),
            slot: s.name.clone(),
            device: s.device.clone(),
            max_tier: tier.map(|t| t.as_str().to_string()),
            loaded_model: s.model.clone(),
            idle,
            in_flight: s.in_flight,
            max_concurrency: s.max_concurrency.max(1),
        });
    }

    let hint_suffix = format!(
        " Fleet parallel capacity: {}/{} slots idle across {} node(s) [{}].",
        idle_slots,
        entries.len(),
        nodes.len(),
        badges.join(", ")
    );
    Some(FleetSummary {
        total_slots: entries.len(),
        idle_slots,
        distinct_nodes: nodes.len(),
        slots: entries,
        hint_suffix,
    })
}
