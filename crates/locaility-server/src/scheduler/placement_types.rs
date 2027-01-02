// crates/locaility-server/src/scheduler/placement_types.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Request, inventory, assignment, staging, and plan data types for
//! `placement` (issue #48).

use serde::{Deserialize, Serialize};

use crate::strategy_history::ObservedThroughput;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SubtaskSpec {
    pub id: String,
    pub role: String,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub min_context: Option<usize>,
    #[serde(default = "default_true")]
    pub parallelizable: bool,
    #[serde(default)]
    pub preferred_device: Option<String>,
    #[serde(default)]
    pub preferred_node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_slot: Option<String>,
    #[serde(default)]
    pub allow_tier_downgrade: bool,
}

impl Default for SubtaskSpec {
    fn default() -> Self {
        Self {
            id: String::new(),
            role: String::new(),
            task: None,
            tier: None,
            model: None,
            min_context: None,
            parallelizable: true,
            preferred_device: None,
            preferred_node: None,
            preferred_slot: None,
            allow_tier_downgrade: false,
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct PlacementOverrides {
    pub max_parallel: Option<usize>,
    pub prefer_split: Option<bool>,
    pub allow_swap: Option<bool>,
    pub allow_lan_stage: Option<bool>,
    #[serde(default)]
    pub allow_tier_downgrade: Option<bool>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct PlacementRequest {
    pub task_id: Option<String>,
    pub task: Option<String>,
    #[serde(default)]
    pub subtasks: Vec<SubtaskSpec>,
    #[serde(default)]
    pub allow_swap: bool,
    #[serde(default)]
    pub allow_lan_stage: bool,
    #[serde(default)]
    pub allow_tier_downgrade: bool,
    #[serde(default)]
    pub apply: bool,
    pub ttl_s: Option<u64>,
    pub overrides: Option<PlacementOverrides>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct ModelInventoryEntry {
    pub name: String,
    pub installed: bool,
    pub size_gib: f64,
    pub memory_gib: f64,
    pub checksum_sha256: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct NodeProfile {
    pub name: String,
    pub healthy: bool,
    pub enabled: bool,
    pub cpu_count: usize,
    pub ram_total_gib: f64,
    pub gpu_budget_gib: f64,
    pub cpu_budget_gib: f64,
    pub disk_free_gib: f64,
    pub disk_reserve_gib: f64,
    #[serde(default)]
    pub installed_models: Vec<ModelInventoryEntry>,
    #[serde(default)]
    pub throughput: Vec<ObservedThroughput>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlacementAction {
    #[default]
    ReuseWarm,
    LoadEmpty,
    ReassignIdle,
    LanStageAndLoad,
    ApprovalRequired,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct SubtaskAssignment {
    pub subtask_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub role: String,
    #[serde(default)]
    pub min_tier: String,
    pub model: String,
    pub node: String,
    pub device: String,
    pub slot: String,
    pub action: PlacementAction,
    pub estimated_swap_s: f64,
    pub estimated_transfer_s: f64,
    pub estimated_tok_s: f64,
    #[serde(default)]
    pub estimated_total_s: f64,
    pub memory_gib: f64,
    pub reason: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct StagingAction {
    pub model: String,
    pub source_node: String,
    pub target_node: String,
    pub size_gib: f64,
    pub checksum_sha256: Option<String>,
    pub target_disk_free_gib: f64,
    pub target_usable_disk_gib: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct DownloadApproval {
    pub model: String,
    pub repo: Option<String>,
    pub estimated_download_gib: f64,
    pub estimated_memory_gib: f64,
    pub target_node: String,
    pub target_disk_free_gib: f64,
    pub requires_user_approval: bool,
    pub reason: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct PlacementPlan {
    pub mode: String,
    pub split_strategy: String,
    pub assignments: Vec<SubtaskAssignment>,
    pub staging_actions: Vec<StagingAction>,
    pub download_approvals_required: Vec<DownloadApproval>,
    pub override_warnings: Vec<String>,
    pub parallel_slots_used: usize,
    pub estimated_speedup: f64,
}
