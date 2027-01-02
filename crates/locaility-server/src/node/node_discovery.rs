// crates/locaility-server/src/node/node_discovery.rs
// Node discovery (issue #1: distribute load across nodes on separate
// machines). Instead of hard-coding machine names, the coordinator learns
// about nodes from a JSON file or an environment variable. Sources accept
// {"nodes": {name: NodeConfig}} or a bare array of {name, ...} entries;
// static config entries win on name collision. Discovered nodes merge into
// the live config's "nodes" map, so the scheduler, health monitor, and
// controller all see them without further plumbing. Seeds are probed for
// liveness through the same probe_once path the health monitor uses.
// refresh_s drives an optional background re-merge. Tokens, signing keys,
// and signatures are never logged or echoed.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde_json::{json, Value};

use crate::config::{Config, NodeConfig};
use crate::node_health;
use crate::state::AppState;

/// What one discovery run did. Reported by POST /admin/nodes/discover and
/// logged (names only, never node credentials) at startup.
#[derive(Debug, Default)]
pub struct DiscoveryOutcome {
    /// The discovery mode that ran ("file", "env"); "static" is a no-op.
    pub mode: String,
    /// Node names added to the config by this run.
    pub added: Vec<String>,
    /// Discovered names a static config entry overrode on collision.
    pub overridden: Vec<String>,
    /// Total nodes in the config after the merge.
    pub total: usize,
}

impl DiscoveryOutcome {
    pub fn to_json(&self) -> Value {
        json!({
            "mode": self.mode,
            "added": self.added,
            "overridden": self.overridden,
            "total_nodes": self.total,
        })
    }
}

/// Parse a discovery document: {"nodes": {name: NodeConfig}} or a bare
/// array of {name, ...} entries. NodeConfig defaults fill every field the
/// document omits. Unknown fields are ignored, matching config loading.
pub fn parse_node_entries(value: &Value) -> Result<Vec<(String, NodeConfig)>, String> {
    if let Value::Object(map) = value {
        if let Some(nodes) = map.get("nodes") {
            let Value::Object(entries) = nodes else {
                return Err("discovery \"nodes\" must be an object".to_string());
            };
            let mut out = Vec::new();
            for (name, entry) in entries {
                let node: NodeConfig = serde_json::from_value(entry.clone())
                    .map_err(|e| format!("node '{name}': {e}"))?;
                out.push((name.clone(), node));
            }
            return Ok(out);
        }
    }
    if let Value::Array(items) = value {
        let mut out = Vec::new();
        for (i, item) in items.iter().enumerate() {
            let Value::Object(entry) = item else {
                return Err(format!("discovery entry {i} must be an object"));
            };
            let Some(name) = entry.get("name").and_then(Value::as_str) else {
                return Err(format!("discovery entry {i} is missing \"name\""));
            };
            let node: NodeConfig =
                serde_json::from_value(item.clone()).map_err(|e| format!("node '{name}': {e}"))?;
            out.push((name.to_string(), node));
        }
        return Ok(out);
    }
    Err(
        "discovery document must be {\"nodes\": {...}} or an array of {name, ...} entries"
            .to_string(),
    )
}

/// Load node entries from a JSON file (discovery mode "file").
pub fn load_file_nodes(path: &str) -> Result<Vec<(String, NodeConfig)>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read discovery file '{path}': {e}"))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| format!("discovery file '{path}' is not valid JSON: {e}"))?;
    parse_node_entries(&value)
}

/// Load node entries from an environment variable holding JSON in the same
/// shapes as the file source (discovery mode "env").
pub fn parse_env_nodes(env_var: &str) -> Result<Vec<(String, NodeConfig)>, String> {
    let text = std::env::var(env_var).map_err(|_| format!("env var '{env_var}' is not set"))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| format!("env var '{env_var}' is not valid JSON: {e}"))?;
    parse_node_entries(&value)
}

/// Read the configured discovery source for the current config. Mode
/// "static" yields nothing (the nodes map is the whole truth); an unknown
/// mode or a missing file/env_var is an error so misconfiguration is loud.
pub fn discover_from_config(cfg: &Config) -> Result<Vec<(String, NodeConfig)>, String> {
    match cfg.discovery.mode.as_str() {
        "static" => Ok(Vec::new()),
        "file" => {
            let path = cfg
                .discovery
                .file
                .as_deref()
                .ok_or("discovery.mode is \"file\" but discovery.file is unset")?;
            load_file_nodes(path)
        }
        "env" => {
            let var = cfg
                .discovery
                .env_var
                .as_deref()
                .ok_or("discovery.mode is \"env\" but discovery.env_var is unset")?;
            parse_env_nodes(var)
        }
        other => Err(format!(
            "unknown discovery.mode '{other}' (expected \"static\", \"file\", or \"env\")"
        )),
    }
}

/// Merge discovered entries into a copy of the static nodes map. Static
/// entries win on name collision. Returns the merged map plus the names
/// actually added and the names a static entry overrode.
pub fn merge_nodes(
    static_nodes: &BTreeMap<String, NodeConfig>,
    discovered: Vec<(String, NodeConfig)>,
) -> (BTreeMap<String, NodeConfig>, Vec<String>, Vec<String>) {
    let mut merged = static_nodes.clone();
    let mut added = Vec::new();
    let mut overridden = Vec::new();
    for (name, node) in discovered {
        if static_nodes.contains_key(&name) {
            overridden.push(name);
            continue;
        }
        merged.insert(name.clone(), node);
        added.push(name);
    }
    (merged, added, overridden)
}

/// Run one discovery pass against the live app state: read the source,
/// merge into cfg.nodes, refresh the scheduler's node routing and the
/// health monitor, and record which nodes are discovered (for the source
/// label in /admin/nodes). Seeds are not probed here; see probe_seeds.
pub fn discover_into(state: &AppState) -> Result<DiscoveryOutcome, String> {
    let nodes_configured = !state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .nodes
        .is_empty();
    if !crate::setup::enforce::networked_nodes_enabled(
        &crate::resources::state_dir(),
        nodes_configured,
    ) {
        return Ok(DiscoveryOutcome::default());
    }
    let discovered = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        discover_from_config(&cfg)?
    };
    let mode = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .discovery
        .mode
        .clone();
    let (merged, added, overridden) = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        merge_nodes(&cfg.nodes, discovered)
    };
    let total = merged.len();
    {
        let mut cfg = state.config.write().unwrap_or_else(|e| e.into_inner());
        cfg.nodes = merged;
    }
    {
        let mut names = state
            .discovered_nodes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        names.clear();
        names.extend(added.iter().cloned());
    }
    state.scheduler.sync_node_meta();
    if !added.is_empty() {
        // Issue #34: new nodes joined the pool (names only, never creds).
        let st = state
            .scheduler
            .inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::events_sched::emit_discovered(&state.scheduler.inner, &st, &added);
    }
    let nodes = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .nodes
        .clone();
    state.node_health.sync_config(&nodes);
    Ok(DiscoveryOutcome {
        mode,
        added,
        overridden,
        total,
    })
}

/// One seed probe result for the discover report.
#[derive(Debug)]
pub struct SeedProbe {
    pub seed: String,
    pub node: Option<String>,
    pub ok: bool,
    pub error: Option<String>,
}

/// Probe the configured seeds (issue #1) so the coordinator knows which
/// nodes are alive before routing work to them. A seed matches a node by
/// name or by URL (trailing slashes ignored); unmatched seeds are reported
/// without probing. Results feed the health monitor's failure counters with
/// the configured threshold, exactly like a background probe cycle, and
/// down/up transitions drive the scheduler's failover state.
pub async fn probe_seeds(state: &AppState) -> Vec<SeedProbe> {
    let (seeds, timeout_s, threshold) = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        (
            cfg.discovery.seeds.clone(),
            cfg.gateway.node_health_timeout_s,
            cfg.gateway.node_failure_threshold,
        )
    };
    let nodes: BTreeMap<String, NodeConfig> = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .nodes
        .clone();
    let mut out = Vec::new();
    for seed in &seeds {
        let matched = nodes
            .iter()
            .find(|(name, node)| {
                *name == seed || node.url.trim_end_matches('/') == seed.trim_end_matches('/')
            })
            .map(|(name, node)| (name.clone(), node.clone()));
        let Some((name, node)) = matched else {
            out.push(SeedProbe {
                seed: seed.clone(),
                node: None,
                ok: false,
                error: Some("no configured node matches this seed".to_string()),
            });
            continue;
        };
        state.node_health.ensure_node(&name, &node.url);
        match node_health::probe_once(&name, &node, timeout_s).await {
            Ok(version) => {
                if state
                    .node_health
                    .record_probe_ok_with_version(&name, version.as_deref())
                {
                    state.scheduler.mark_node_up(&name);
                }
                // Issue #60: probe live /hardware on join so the coordinator
                // sees current remote capacity and drift warnings immediately.
                match crate::hardware_caps::probe_remote_hardware(&name, &node, timeout_s).await {
                    Ok(cap) => {
                        let cfg_snap = state
                            .config
                            .read()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone();
                        crate::hardware_caps::log_node_drift(
                            &state.node_caps,
                            &cfg_snap,
                            &name,
                            &cap,
                        );
                        state.scheduler.update_node_capability(&name, cap);
                    }
                    Err(e) => {
                        eprintln!(
                            "locaility-gateway: warning: node '{name}' /hardware probe on join failed: {e}"
                        );
                    }
                }
                out.push(SeedProbe {
                    seed: seed.clone(),
                    node: Some(name),
                    ok: true,
                    error: None,
                });
            }
            Err(reason) => {
                if state
                    .node_health
                    .record_probe_failure(&name, &reason, threshold)
                {
                    state.scheduler.mark_node_down(&name);
                }
                out.push(SeedProbe {
                    seed: seed.clone(),
                    node: Some(name),
                    ok: false,
                    error: Some(reason),
                });
            }
        }
    }
    out
}

/// Spawn the background discovery refresh (discovery.refresh_s > 0): re-run
/// discover_into on an interval so nodes added to the source file or env var
/// are picked up without a manual /admin/nodes/discover. Returns the join
/// handle; the caller aborts it on shutdown. Errors are logged, never fatal.
pub fn spawn_refresh(state: AppState) -> tokio::task::JoinHandle<()> {
    let interval_s = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .discovery
        .refresh_s;
    tokio::spawn(async move {
        let interval = Duration::from_secs_f64(interval_s.max(0.25));
        loop {
            tokio::time::sleep(interval).await;
            match discover_into(&state) {
                Ok(outcome) => {
                    if !outcome.added.is_empty() {
                        eprintln!(
                            "locaility-gateway: discovery refresh added node(s): {}",
                            outcome.added.join(", ")
                        );
                    }
                }
                Err(e) => {
                    eprintln!("locaility-gateway: discovery refresh failed: {e}");
                }
            }
        }
    })
}

/// Startup discovery (issue #1): when discovery.mode is not "static", merge
/// discovered nodes into the live config before the first request is served
/// and label them in the discovered set. Static mode is a no-op, so
/// single-machine installs are untouched. Best-effort: a broken discovery
/// source is logged and the static config keeps serving.
pub fn run_startup(state: &AppState) {
    let mode = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .discovery
        .mode
        .clone();
    if mode == "static" {
        return;
    }
    match discover_into(state) {
        Ok(outcome) => {
            if !outcome.added.is_empty() {
                eprintln!(
                    "locaility-gateway: discovery (mode {mode}) added node(s): {}",
                    outcome.added.join(", ")
                );
            }
        }
        Err(e) => eprintln!("locaility-gateway: node discovery failed: {e}"),
    }
}

/// The discovered-node set of an app state, for the /admin/nodes source
/// label. Cloned under the lock so callers never hold it across awaits.
pub fn discovered_names(state: &AppState) -> BTreeSet<String> {
    state
        .discovered_nodes
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

#[cfg(test)]
#[path = "node_discovery_tests.rs"]
mod tests;
