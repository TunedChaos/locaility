// crates/locaility-cli/src/cli/cli_ask_dag.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Concurrent topological DAG and batch execution types, validation, and
//! `/admin/plan` lease helpers for `llm-ask` and MCP `locaility_ask`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::cli_use::{admin_headers, gateway_url};
use crate::config::Config;
use crate::http_client;
use crate::placement::{PlacementPlan, PlacementRequest, SubtaskSpec};
use crate::selector;

#[path = "cli_ask_batch.rs"]
mod batch;
#[path = "cli_ask_dag_exec.rs"]
mod exec;

pub(crate) use batch::cmd_dag_value;
#[cfg(test)]
pub(crate) use batch::parse_subtask_shorthand;
pub use batch::{cmd_batch, is_dag_spec, mcp_ask_dag};
pub use exec::execute_dag;

fn default_auto_model() -> String {
    "auto".to_string()
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DagStep {
    #[serde(default)]
    pub id: String,
    #[serde(default = "default_auto_model")]
    pub model: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub node: Option<String>,
    #[serde(default)]
    pub slot: Option<String>,
    #[serde(default)]
    pub strict_pin: bool,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub system: Option<String>,
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub temp: Option<f64>,
}

impl Default for DagStep {
    fn default() -> Self {
        Self {
            id: String::new(),
            model: default_auto_model(),
            prompt: String::new(),
            role: None,
            task: None,
            tier: None,
            node: None,
            slot: None,
            strict_pin: false,
            depends_on: Vec::new(),
            files: Vec::new(),
            system: None,
            max_tokens: None,
            temp: None,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct DagSpec {
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub fail_fast: bool,
    #[serde(default)]
    pub allow_swap: bool,
    #[serde(default)]
    pub allow_lan_stage: bool,
    #[serde(default)]
    pub allow_tier_downgrade: bool,
    #[serde(default)]
    pub steps: Vec<DagStep>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DagStepOutcome {
    pub id: String,
    pub status: String,
    pub model: String,
    pub node: String,
    pub slot: String,
    pub output: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub do_not_retry: bool,
    pub latency_ms: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DagRunReport {
    pub task_id: String,
    pub ok: bool,
    pub cancelled: bool,
    pub do_not_retry: bool,
    pub exit_code: i32,
    pub wall_ms: u64,
    pub parallel_nodes_used: Vec<String>,
    pub steps: Vec<DagStepOutcome>,
}

#[derive(Clone)]
pub struct DagExecContext {
    pub shared_files_txt: String,
    pub task_input: Option<String>,
    pub shared_system: Option<String>,
    pub default_max_tokens: Option<u64>,
    pub default_temp: Option<f64>,
    pub json_mode: bool,
    pub agent: String,
    pub tag: Option<String>,
}

/// Fill empty IDs, reject duplicates, unknown dependencies, and dependency cycles.
pub fn validate_dag(spec: &mut DagSpec) -> Result<(), String> {
    if spec.steps.is_empty() {
        return Err("dag spec requires a non-empty \"steps\" list".into());
    }
    for (i, step) in spec.steps.iter_mut().enumerate() {
        if step.id.trim().is_empty() {
            step.id = format!("subtask-{}", i + 1);
        } else {
            step.id = step.id.trim().to_string();
        }
        if step.model.trim().is_empty() {
            step.model = default_auto_model();
        }
        if step.prompt.trim().is_empty() {
            return Err(format!("step '{}': empty prompt", step.id));
        }
    }
    let mut seen = BTreeSet::new();
    for step in &spec.steps {
        if !seen.insert(step.id.clone()) {
            return Err(format!("duplicate step id '{}'", step.id));
        }
    }
    let mut indeg: HashMap<String, usize> = HashMap::new();
    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    for step in &spec.steps {
        indeg.entry(step.id.clone()).or_insert(0);
        let mut local = BTreeSet::new();
        for dep in &step.depends_on {
            if !seen.contains(dep) {
                return Err(format!(
                    "step '{}' depends on unknown step '{dep}'",
                    step.id
                ));
            }
            if dep == &step.id {
                return Err(format!("step '{}' cannot depend on itself", step.id));
            }
            if local.insert(dep.clone()) {
                *indeg.entry(step.id.clone()).or_insert(0) += 1;
                children
                    .entry(dep.clone())
                    .or_default()
                    .push(step.id.clone());
            }
        }
    }
    let mut ready: Vec<String> = indeg
        .iter()
        .filter(|(_, &n)| n == 0)
        .map(|(k, _)| k.clone())
        .collect();
    let mut visited = 0usize;
    while let Some(id) = ready.pop() {
        visited += 1;
        if let Some(kids) = children.get(&id) {
            for kid in kids {
                let entry = indeg.get_mut(kid).expect("known step");
                *entry -= 1;
                if *entry == 0 {
                    ready.push(kid.clone());
                }
            }
        }
    }
    if visited != spec.steps.len() {
        return Err("dependency cycle detected in dag steps".into());
    }
    Ok(())
}

pub(super) fn resp_header_str(headers: &axum::http::HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(super) async fn plan_batch(
    cfg: &Config,
    batch_id: &str,
    spec: &DagSpec,
) -> Option<PlacementPlan> {
    let subtasks: Vec<SubtaskSpec> = spec
        .steps
        .iter()
        .map(|s| {
            let auto = selector::parse_auto_target(&s.model);
            let explicit_model = if auto.is_some() {
                None
            } else {
                Some(s.model.clone())
            };
            let inline_task = auto.as_ref().and_then(|(t, _)| t.clone());
            let inline_tier = auto
                .as_ref()
                .and_then(|(_, tr)| tr.map(|x| x.as_str().to_string()));
            SubtaskSpec {
                id: s.id.clone(),
                role: s
                    .role
                    .clone()
                    .or_else(|| s.task.clone())
                    .or_else(|| inline_task.clone())
                    .unwrap_or_else(|| "worker".to_string()),
                task: s.task.clone().or(inline_task),
                tier: s.tier.clone().or(inline_tier),
                model: explicit_model,
                min_context: None,
                parallelizable: s.depends_on.is_empty(),
                preferred_device: None,
                preferred_node: s.node.clone(),
                preferred_slot: s.slot.clone(),
                allow_tier_downgrade: spec.allow_tier_downgrade,
            }
        })
        .collect();
    let req = PlacementRequest {
        task_id: Some(batch_id.to_string()),
        task: None,
        subtasks,
        allow_swap: spec.allow_swap,
        allow_lan_stage: spec.allow_lan_stage,
        allow_tier_downgrade: spec.allow_tier_downgrade,
        apply: true,
        ttl_s: Some(900),
        overrides: None,
    };
    let url = format!("{}/admin/plan", gateway_url(cfg));
    let body = serde_json::to_value(&req).ok()?;
    match http_client::post_json(&url, &admin_headers(cfg), &body, 60.0).await {
        Ok((200..=299, resp)) => {
            let plan_val = resp.get("plan").unwrap_or(&resp);
            serde_json::from_value::<PlacementPlan>(plan_val.clone()).ok()
        }
        _ => None,
    }
}

pub(super) async fn release_batch(cfg: &Config, batch_id: &str) {
    let url = format!(
        "{}/admin/plan/{}/release",
        gateway_url(cfg),
        http_client::url_encode_component(batch_id)
    );
    let _ = http_client::post_json(&url, &admin_headers(cfg), &json!({}), 15.0).await;
}

pub(super) fn mark_skipped(
    id: &str,
    children: &BTreeMap<String, Vec<String>>,
    skipped: &mut BTreeSet<String>,
) {
    if !skipped.insert(id.to_string()) {
        return;
    }
    if let Some(kids) = children.get(id) {
        for kid in kids {
            mark_skipped(kid, children, skipped);
        }
    }
}

#[cfg(test)]
#[path = "cli_ask_dag_tests.rs"]
mod tests;
