// crates/locaility-domain/src/hooks/subagent_assign.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Round-robin multi-node / multi-slot target assignment and `<host>-subagent`
//! telemetry tagging for parallel subagent spawns (prevents GPU slot stampedes).

use std::collections::BTreeSet;
use std::path::Path;

use crate::config::Config;
use crate::selector::{self, PickRequest, SlotSnapshot};

use super::adapters::HookFormat;
use super::probe::probe_live_slots;
use super::state::{load_store, now_unix, save_store, PlannedSubagentStep};
use super::subagent::{SUBAGENT_MANDATE_PREFIX, SUBAGENT_MANDATE_TAG};
use super::subagent_overrides::SubagentOverride;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentAssignment {
    pub seq_1based: usize,
    pub model: Option<String>,
    pub node: Option<String>,
    pub slot: Option<String>,
    pub tier: Option<String>,
    pub max_tokens: Option<u32>,
    pub agent_tag: &'static str,
}

pub fn host_subagent_tag(format: HookFormat) -> &'static str {
    match format {
        HookFormat::Antigravity => "antigravity-subagent",
        HookFormat::Claude => "claude-subagent",
        HookFormat::Cursor => "cursor-subagent",
        HookFormat::Gemini => "gemini-subagent",
        HookFormat::Default => "locaility-subagent",
    }
}

/// Order healthy slots so consecutive parallel subagent spawns spread across
/// distinct nodes first (interleaving nodes, preferring idle GPU slots before
/// CPU/NVMe slots and non-busy slots before busy ones).
fn diversified_slot_pool(snaps: &[SlotSnapshot]) -> Vec<SlotSnapshot> {
    let mut healthy: Vec<SlotSnapshot> = snaps
        .iter()
        .filter(|s| s.node_healthy && !s.name.is_empty())
        .cloned()
        .collect();
    healthy.sort_by(|a, b| {
        let a_busy = a.is_busy();
        let b_busy = b.is_busy();
        let a_dev_rank = match a.device.as_str() {
            "gpu" | "hybrid" => 0,
            "cpu" => 1,
            _ => 2,
        };
        let b_dev_rank = match b.device.as_str() {
            "gpu" | "hybrid" => 0,
            "cpu" => 1,
            _ => 2,
        };
        a_busy
            .cmp(&b_busy)
            .then_with(|| a_dev_rank.cmp(&b_dev_rank))
            .then_with(|| b.ready.cmp(&a.ready))
            .then_with(|| {
                b.memory_gib
                    .partial_cmp(&a.memory_gib)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.norm_node().cmp(b.norm_node()))
            .then_with(|| a.name.cmp(&b.name))
    });

    // Interleave across distinct nodes on each pass so seq 0, 1, 2 fan out across nodes first.
    let mut out = Vec::with_capacity(healthy.len());
    let mut used = vec![false; healthy.len()];
    while out.len() < healthy.len() {
        let mut seen_nodes = BTreeSet::new();
        let mut progressed = false;
        for (idx, snap) in healthy.iter().enumerate() {
            if used[idx] {
                continue;
            }
            let node = snap.norm_node().to_string();
            if seen_nodes.insert(node) {
                used[idx] = true;
                out.push(snap.clone());
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    out
}

fn best_fitting_model_for_slot(cfg: &Config, snap: &SlotSnapshot) -> Option<String> {
    if let Some(ref warm) = snap.model {
        if !warm.trim().is_empty() {
            return Some(warm.clone());
        }
    }
    let req = PickRequest {
        memory_budget_gib: (snap.memory_gib > 0.0).then_some(snap.memory_gib),
        ..PickRequest::default()
    };
    selector::select_model(cfg, std::slice::from_ref(snap), &|_| true, &req)
        .ok()
        .map(|p| p.model)
        .or_else(|| cfg.default_model.clone())
}

fn resolve_target_for_seq(
    state_dir: &Path,
    planned: &[PlannedSubagentStep],
    seq: usize,
) -> (Option<String>, Option<String>, Option<String>) {
    let cfg = Config::load(&state_dir.join("config.json")).unwrap_or_default();
    let (_, snaps) = probe_live_slots(&cfg);
    let pool = diversified_slot_pool(&snaps);

    if planned.len() >= 2 {
        let step = &planned[seq % planned.len()];
        let fallback_slot = pool.get(seq % pool.len().max(1));
        return (
            (!step.model.is_empty()).then(|| step.model.clone()),
            step.node
                .clone()
                .or_else(|| fallback_slot.map(|s| s.norm_node().to_string())),
            step.slot
                .clone()
                .or_else(|| fallback_slot.map(|s| s.name.clone())),
        );
    }

    if seq == 0 {
        if let Some(step) = planned.first() {
            let fallback_slot = pool.first();
            return (
                (!step.model.is_empty()).then(|| step.model.clone()),
                step.node
                    .clone()
                    .or_else(|| fallback_slot.map(|s| s.norm_node().to_string())),
                step.slot
                    .clone()
                    .or_else(|| fallback_slot.map(|s| s.name.clone())),
            );
        }
    }

    if let Some(snap) = pool
        .get(seq % pool.len().max(1))
        .filter(|_| !pool.is_empty())
    {
        let model = best_fitting_model_for_slot(&cfg, snap).or_else(|| {
            planned
                .first()
                .filter(|s| !s.model.is_empty())
                .map(|s| s.model.clone())
        });
        return (
            model,
            Some(snap.norm_node().to_string()),
            Some(snap.name.clone()),
        );
    }

    if let Some(step) = planned.first() {
        return (
            (!step.model.is_empty()).then(|| step.model.clone()),
            step.node.clone(),
            step.slot.clone(),
        );
    }
    (cfg.default_model, None, None)
}

/// Allocate the next round-robin placement target with optional per-subagent overrides.
pub fn allocate_subagent_assignment_with_override(
    format: HookFormat,
    state_dir: &Path,
    parent_sid: &str,
    ov: Option<&SubagentOverride>,
) -> SubagentAssignment {
    let mut store = load_store(state_dir);
    let entry = store.sessions.entry(parent_sid.to_string()).or_default();
    let seq = entry.spawned_subagent_seq;
    entry.spawned_subagent_seq = seq.saturating_add(1);
    entry.updated_at = now_unix();
    let planned = entry.planned_steps.clone();
    save_store(state_dir, &mut store);

    let (mut model, mut node, mut slot) = resolve_target_for_seq(state_dir, &planned, seq);
    let mut tier = None;
    let mut max_tokens = None;
    if let Some(o) = ov {
        if let Some(ref m) = o.model {
            model = Some(m.clone());
        }
        if let Some(ref nd) = o.node {
            if o.slot.is_none() && node.as_deref() != Some(nd.as_str()) {
                slot = None;
            }
            node = Some(nd.clone());
        }
        if let Some(ref sl) = o.slot {
            slot = Some(sl.clone());
        }
        tier = o.tier.clone();
        max_tokens = o.max_tokens;
    }
    SubagentAssignment {
        seq_1based: seq + 1,
        model,
        node,
        slot,
        tier,
        max_tokens,
        agent_tag: host_subagent_tag(format),
    }
}

fn format_budget_clauses(assign: &SubagentAssignment) -> (String, String, String) {
    let mut summary = Vec::new();
    let mut mcp_args = Vec::new();
    let mut cli_args = Vec::new();
    if let Some(ref t) = assign.tier {
        summary.push(format!("tier='{t}'"));
        mcp_args.push(format!("tier='{t}'"));
        cli_args.push(format!("--tier {t}"));
    }
    if let Some(mt) = assign.max_tokens {
        summary.push(format!("max_tokens={mt}"));
        mcp_args.push(format!("max_tokens={mt}"));
        cli_args.push(format!("-t {mt}"));
    }
    let s = if summary.is_empty() {
        String::new()
    } else {
        format!(", {}", summary.join(", "))
    };
    let m = if mcp_args.is_empty() {
        String::new()
    } else {
        format!(", {}", mcp_args.join(", "))
    };
    let c = if cli_args.is_empty() {
        String::new()
    } else {
        format!(" {}", cli_args.join(" "))
    };
    (s, m, c)
}

pub fn format_assignment_directive(assign: &SubagentAssignment) -> String {
    let n = assign.seq_1based;
    let ag = assign.agent_tag;
    let (sum_ext, mcp_ext, cli_ext) = format_budget_clauses(assign);
    match (
        assign.model.as_deref(),
        assign.node.as_deref(),
        assign.slot.as_deref(),
    ) {
        (Some(m), Some(nd), Some(sl)) => format!(
            "Assigned placement (subagent #{n}): model='{m}', node='{nd}', slot='{sl}', agent='{ag}'{sum_ext} (pass model='{m}', node='{nd}', slot='{sl}', agent='{ag}'{mcp_ext} to `locaility_ask` or `{m} --node {nd} --slot {sl} --agent {ag}{cli_ext}` to `llm-ask` to avoid parallel slot contention; pass `--agent {ag}` on `llm-ask skip`).\n\n"
        ),
        (Some(m), Some(nd), None) => format!(
            "Assigned placement (subagent #{n}): model='{m}', node='{nd}', agent='{ag}'{sum_ext} (pass model='{m}', node='{nd}', agent='{ag}'{mcp_ext} to `locaility_ask` or `{m} --node {nd} --agent {ag}{cli_ext}` to `llm-ask`; pass `--agent {ag}` on `llm-ask skip`).\n\n"
        ),
        (Some(m), None, None) => format!(
            "Assigned placement (subagent #{n}): model='{m}', agent='{ag}'{sum_ext} (pass model='{m}', agent='{ag}'{mcp_ext} to `locaility_ask` or `{m} --agent {ag}{cli_ext}` to `llm-ask`; pass `--agent {ag}` on `llm-ask skip`).\n\n"
        ),
        _ => format!(
            "Subagent telemetry tag (subagent #{n}): pass `agent='{ag}'{mcp_ext}` to `locaility_ask` / `locaility_skip` (or `--agent {ag}{cli_ext}` to `llm-ask` / `llm-ask skip`).\n\n"
        ),
    }
}

pub fn ensure_assigned_mandate(
    prompt: &str,
    assign: &SubagentAssignment,
    extra_note: Option<&str>,
) -> String {
    if prompt.contains(SUBAGENT_MANDATE_TAG) {
        return prompt.to_string();
    }
    let directive = format_assignment_directive(assign);
    match extra_note {
        Some(note) => format!("{SUBAGENT_MANDATE_PREFIX}{directive}{note}{prompt}"),
        None => format!("{SUBAGENT_MANDATE_PREFIX}{directive}{prompt}"),
    }
}
