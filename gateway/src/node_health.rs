// gateway/src/node_health.rs
// Per-node health monitoring and failover (issue #2). A background loop
// probes each configured remote node's /health endpoint every
// gateway.node_health_interval_s seconds (0 or less disables polling). A
// node that fails gateway.node_failure_threshold probes in a row is marked
// down: the scheduler stops placing new work on its slots, and requests that
// only fit there fail immediately with 503 node_unavailable instead of
// queueing behind dead nodes. A mid-request transport failure marks the node
// down immediately too (see the proxy failover path). The new Scheduler
// methods that drive this live here so scheduler.rs stays focused on
// placement; scheduler.rs itself is over the line cap.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::clock;
use crate::config::{Config, NodeConfig};
use crate::events::{NODE_DOWN, NODE_UP};
use crate::http_client::http_json_ca;
use crate::node_auth::verify_worker_identity;
use crate::node_transport::{coordinator_headers, validate_node_transport_url};
use crate::scheduler::{epoch_now, node_label, slot_by_name, Scheduler, SlotState};
use crate::scorecard::{FacetScorecardSummary, TierScorecardSummary};

const MAX_VERSION_LEN: usize = 64;
const MAX_SCORECARD_SUMMARIES: usize = 16;
const MAX_FACET_SCORECARD_SUMMARIES: usize = 32;

/// Additive worker `/health` payload fields parsed by the coordinator.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeHealthReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scorecard_summaries: Vec<TierScorecardSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub facet_scorecard_summaries: Vec<FacetScorecardSummary>,
}

fn sanitize_fingerprint(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() || raw.len() > MAX_VERSION_LEN {
        return None;
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    Some(raw.to_string())
}

fn sanitize_summaries(raw: Vec<TierScorecardSummary>) -> Vec<TierScorecardSummary> {
    raw.into_iter()
        .filter(|s| {
            !s.model_id.trim().is_empty()
                && s.model_id.len() <= 128
                && !s.model_id.chars().any(char::is_control)
                && s.alpha.is_finite()
                && s.beta.is_finite()
                && s.alpha > 0.0
                && s.beta > 0.0
                && s.ewma_latency_ms.is_finite()
                && s.ewma_latency_ms >= 0.0
                && s.ewma_tok_s.is_finite()
                && s.ewma_tok_s >= 0.0
                && s.ewma_wh.is_finite()
                && s.ewma_wh >= 0.0
        })
        .take(MAX_SCORECARD_SUMMARIES)
        .collect()
}

fn sanitize_facet_summaries(raw: Vec<FacetScorecardSummary>) -> Vec<FacetScorecardSummary> {
    raw.into_iter()
        .filter(|s| {
            !s.model_id.trim().is_empty()
                && s.model_id.len() <= 128
                && !s.model_id.chars().any(char::is_control)
                && crate::facets::FacetPath::parse(&s.facet)
                    .is_some_and(|fp| fp.as_str() != "general")
                && s.alpha.is_finite()
                && s.beta.is_finite()
                && s.alpha > 0.0
                && s.beta > 0.0
                && s.ewma_latency_ms.is_finite()
                && s.ewma_latency_ms >= 0.0
                && s.ewma_tok_s.is_finite()
                && s.ewma_tok_s >= 0.0
                && s.ewma_wh.is_finite()
                && s.ewma_wh >= 0.0
        })
        .take(MAX_FACET_SCORECARD_SUMMARIES)
        .collect()
}

/// Normalize a worker-reported version string: trim whitespace, reject empty
/// strings, control characters, and overly long values so untrusted responses
/// cannot bloat node cards or logs.
fn sanitize_version(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    if raw.chars().any(char::is_control) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_VERSION_LEN {
        return None;
    }
    Some(trimmed.to_string())
}

/// One monitored node's health state. Starts healthy: a node only goes down
/// after enough consecutive probe failures or a mid-request transport failure.
#[derive(Debug, Clone, Default)]
struct NodeEntry {
    name: String,
    url: String,
    version: Option<String>,
    hardware_fingerprint: Option<String>,
    scorecard_summaries: Vec<TierScorecardSummary>,
    down: bool,
    consecutive_failures: u32,
    last_ok_at: Option<String>,
    last_error: Option<String>,
    last_checked_at: Option<String>,
    down_since: Option<String>,
}

impl NodeEntry {
    fn new(name: &str, url: &str) -> Self {
        Self {
            name: name.to_string(),
            url: url.to_string(),
            ..Default::default()
        }
    }
}

/// Current time as a UTC ISO 8601 string (second precision), the shape the
/// dashboard and /admin/nodes show.
fn now_iso() -> String {
    clock::epoch_to_utc_iso(epoch_now() as i64)
}

/// The health monitor. Cheap to share: one Mutex over a small BTreeMap,
/// never held across an await.
#[derive(Default)]
pub struct NodeHealth {
    nodes: Mutex<BTreeMap<String, NodeEntry>>,
}

impl NodeHealth {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, NodeEntry>> {
        self.nodes.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Register a configured node so it shows up in snapshots before its
    /// first probe completes. Existing entries keep their history.
    pub fn ensure_node(&self, name: &str, url: &str) {
        let mut nodes = self.lock();
        nodes
            .entry(name.to_string())
            .or_insert_with(|| NodeEntry::new(name, url));
    }

    /// Drop entries for nodes that are no longer configured, so the
    /// dashboard stays clean after a node is removed.
    pub fn prune(&self, keep: &[String]) {
        let mut nodes = self.lock();
        nodes.retain(|name, _| keep.iter().any(|k| k == name));
    }

    /// Clear cached remote worker scorecard summaries after a cluster DB reset.
    pub fn clear_scorecard_summaries(&self) {
        let mut nodes = self.lock();
        for entry in nodes.values_mut() {
            entry.scorecard_summaries.clear();
        }
    }

    /// Sync the monitor with the current config (issue #2): register every
    /// configured remote node so it shows up right away, and drop entries
    /// for nodes that are no longer configured. Called after /admin/reload
    /// so /admin/nodes stays accurate even while polling is disabled.
    pub fn sync_config(&self, nodes: &BTreeMap<String, NodeConfig>) {
        let mut keep = Vec::new();
        for (name, node) in nodes {
            if name == "local" {
                continue;
            }
            self.ensure_node(name, &node.url);
            keep.push(name.clone());
        }
        self.prune(&keep);
    }

    /// True when the node is currently marked down (issue #2).
    pub fn is_node_down(&self, name: &str) -> bool {
        self.lock().get(name).is_some_and(|e| e.down)
    }

    /// Shared helper for recording a healthy signal. When `version_update` is
    /// `Some(v)`, replaces `entry.version` with `v` (used by full `/health`
    /// probes so upgrades and rollbacks reflect the live binary). When `None`,
    /// preserves any previously known version.
    fn record_ok_inner(&self, name: &str, version_update: Option<Option<String>>) -> bool {
        let mut nodes = self.lock();
        let entry = nodes
            .entry(name.to_string())
            .or_insert_with(|| NodeEntry::new(name, ""));
        let was_down = entry.down;
        let now = now_iso();
        entry.down = false;
        entry.consecutive_failures = 0;
        entry.last_ok_at = Some(now.clone());
        entry.last_error = None;
        entry.last_checked_at = Some(now);
        entry.down_since = None;
        if let Some(v) = version_update {
            entry.version = v;
        }
        was_down
    }

    /// Record a successful probe without changing any recorded version. Returns
    /// true on the down -> healthy transition so the caller can re-enable the
    /// node's slots.
    pub fn record_probe_ok(&self, name: &str) -> bool {
        self.record_ok_inner(name, None)
    }

    /// Record a successful `/health` probe along with the worker's reported
    /// version (or `None` for legacy workers that omit `"version"`).
    pub fn record_probe_ok_with_version(&self, name: &str, version: Option<&str>) -> bool {
        self.record_ok_inner(name, Some(sanitize_version(version)))
    }

    /// Record a full `/health` report including optional hardware fingerprint
    /// and empirical per-tier scorecard summaries.
    pub fn record_probe_report(&self, name: &str, report: &NodeHealthReport) -> bool {
        let was_down =
            self.record_ok_inner(name, Some(sanitize_version(report.version.as_deref())));
        let mut nodes = self.lock();
        if let Some(entry) = nodes.get_mut(name) {
            entry.hardware_fingerprint =
                sanitize_fingerprint(report.hardware_fingerprint.as_deref());
            entry.scorecard_summaries = sanitize_summaries(report.scorecard_summaries.clone());
        }
        was_down
    }

    /// Return verified `node_id -> hardware_fingerprint` map for healthy remote nodes.
    pub fn remote_fingerprints(&self) -> BTreeMap<String, String> {
        let nodes = self.lock();
        let mut out = BTreeMap::new();
        for (name, entry) in nodes.iter() {
            if !entry.down {
                if let Some(ref fp) = entry.hardware_fingerprint {
                    out.insert(name.clone(), fp.clone());
                }
            }
        }
        out
    }

    /// Return `(hardware_fingerprint, scorecard_summaries)` cached for `name`.
    pub fn scorecards_for(&self, name: &str) -> (Option<String>, Vec<TierScorecardSummary>) {
        let nodes = self.lock();
        match nodes.get(name) {
            Some(e) => (
                e.hardware_fingerprint.clone(),
                e.scorecard_summaries.clone(),
            ),
            None => (None, Vec::new()),
        }
    }

    /// Record a worker readiness event (`node.ready`/`node.up`). Updates the
    /// recorded version only when a valid version string is supplied so legacy
    /// events never clear a probed version.
    pub fn record_event_ok(&self, name: &str, version: Option<&str>) -> bool {
        self.record_ok_inner(name, sanitize_version(version).map(Some))
    }

    /// Record a failed probe. The node goes down once it has failed at
    /// least `threshold` probes in a row (threshold <= 0 means immediate).
    /// Returns true on the healthy -> down transition.
    pub fn record_probe_failure(&self, name: &str, reason: &str, threshold: u32) -> bool {
        let mut nodes = self.lock();
        let entry = nodes
            .entry(name.to_string())
            .or_insert_with(|| NodeEntry::new(name, ""));
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        entry.last_error = Some(reason.to_string());
        let now = now_iso();
        entry.last_checked_at = Some(now.clone());
        let threshold_reached = entry.consecutive_failures >= threshold.max(1);
        let just_down = threshold_reached && !entry.down;
        if just_down {
            entry.down = true;
            entry.down_since = Some(now);
        }
        just_down
    }

    /// Mark a node down immediately, ignoring the probe threshold. Used by
    /// the proxy when a request's transport fails mid-flight (issue #2):
    /// the node just proved unreachable, so waiting for probes is pointless.
    /// Returns true when the node was healthy before this call.
    pub fn mark_node_down_now(&self, name: &str, reason: &str) -> bool {
        let mut nodes = self.lock();
        let entry = nodes
            .entry(name.to_string())
            .or_insert_with(|| NodeEntry::new(name, ""));
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        entry.last_error = Some(reason.to_string());
        let now = now_iso();
        entry.last_checked_at = Some(now.clone());
        let just_down = !entry.down;
        if just_down {
            entry.down = true;
            entry.down_since = Some(now);
        }
        just_down
    }

    /// The JSON entries for GET /admin/nodes and the dashboard snapshot.
    /// `slots` is the (slot name, node name) list from the scheduler; each
    /// node entry carries the slots that live on it.
    pub fn snapshot(&self, slots: &[(String, String)]) -> Vec<Value> {
        let nodes = self.lock();
        let mut out = Vec::new();
        for (name, entry) in nodes.iter() {
            let mut node_slots: Vec<&str> = slots
                .iter()
                .filter(|(_, n)| n == name)
                .map(|(s, _)| s.as_str())
                .collect();
            node_slots.sort_unstable();
            let mut obj = serde_json::Map::new();
            obj.insert("name".into(), json!(entry.name));
            obj.insert("url".into(), json!(entry.url));
            obj.insert("version".into(), json!(entry.version));
            obj.insert(
                "state".into(),
                json!(if entry.down { "down" } else { "healthy" }),
            );
            obj.insert(
                "consecutive_failures".into(),
                json!(entry.consecutive_failures),
            );
            obj.insert("last_ok_at".into(), json!(entry.last_ok_at));
            obj.insert("last_error".into(), json!(entry.last_error));
            obj.insert("last_checked_at".into(), json!(entry.last_checked_at));
            obj.insert("down_since".into(), json!(entry.down_since));
            obj.insert("slots".into(), json!(node_slots));
            out.push(Value::Object(obj));
        }
        out
    }
}

/// Parse a worker `/health` JSON object into a sanitized [`NodeHealthReport`].
/// Backward-compatible with legacy workers omitting `version`, `hardware_fingerprint`,
/// or `scorecard_summaries`.
pub fn parse_health_report(body: &Value) -> NodeHealthReport {
    let version = sanitize_version(body.get("version").and_then(Value::as_str));
    let hardware_fingerprint =
        sanitize_fingerprint(body.get("hardware_fingerprint").and_then(Value::as_str));
    let raw_summaries: Vec<TierScorecardSummary> = body
        .get("scorecard_summaries")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let raw_facet_summaries: Vec<FacetScorecardSummary> = body
        .get("facet_scorecard_summaries")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    NodeHealthReport {
        version,
        hardware_fingerprint,
        scorecard_summaries: sanitize_summaries(raw_summaries),
        facet_scorecard_summaries: sanitize_facet_summaries(raw_facet_summaries),
    }
}

/// Probe `GET <node url>/health` and return the full additive [`NodeHealthReport`].
pub async fn probe_once_report(
    name: &str,
    node: &NodeConfig,
    timeout_s: f64,
) -> Result<NodeHealthReport, String> {
    validate_node_transport_url(&node.url, node.allow_plaintext)?;
    let url = format!("{}/health", node.url.trim_end_matches('/'));
    let hdrs = coordinator_headers(
        &node.token_env,
        node.signing_key_env.as_deref(),
        "GET",
        &url,
        &[],
    );
    let (status, body) = http_json_ca(
        "GET",
        &url,
        &hdrs,
        Vec::new(),
        timeout_s,
        node.ca_cert.as_deref(),
    )
    .await?;
    if status != 200 {
        return Err(format!("health endpoint returned HTTP {status}"));
    }
    let body_id = body.get("node_id").and_then(Value::as_str);
    verify_worker_identity(node.node_id.as_deref(), None, body_id, name)?;
    Ok(parse_health_report(&body))
}

/// One health probe returning `Ok(version)` when the node answered 200 with a matching identity.
pub async fn probe_once(
    name: &str,
    node: &NodeConfig,
    timeout_s: f64,
) -> Result<Option<String>, String> {
    probe_once_report(name, node, timeout_s)
        .await
        .map(|r| r.version)
}

/// Spawn the background health loop without scorecard DB persistence (used by unit tests).
#[allow(dead_code)]
pub fn spawn(
    cfg: Arc<RwLock<Config>>,
    scheduler: Scheduler,
    health: Arc<NodeHealth>,
) -> tokio::task::JoinHandle<()> {
    spawn_with_usage(cfg, scheduler, health, None)
}

/// Spawn the background health loop and sync worker empirical scorecards into
/// the coordinator's `UsageDb` (`model_scorecards`) while keeping the coordinator
/// authoritative on cloud escalations.
pub fn spawn_with_usage(
    cfg: Arc<RwLock<Config>>,
    scheduler: Scheduler,
    health: Arc<NodeHealth>,
    usage: Option<Arc<crate::usage::UsageDb>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let (interval_s, timeout_s, threshold) = {
                let cfg = cfg.read().unwrap_or_else(|e| e.into_inner());
                (
                    cfg.gateway.node_health_interval_s,
                    cfg.gateway.node_health_timeout_s,
                    cfg.gateway.node_failure_threshold,
                )
            };
            if interval_s > 0.0 {
                let (cfg_snap, nodes): (Config, Vec<(String, NodeConfig)>) = {
                    let cfg = cfg.read().unwrap_or_else(|e| e.into_inner());
                    let nodes = cfg
                        .nodes
                        .iter()
                        .filter(|(name, _)| name.as_str() != "local")
                        .map(|(name, node)| (name.clone(), node.clone()))
                        .collect();
                    (cfg.clone(), nodes)
                };
                if cfg_snap.runtime != "static" {
                    if let Ok(info) = crate::hardware::detect_info() {
                        let cap = crate::hardware_caps::capability_from_info(info);
                        crate::hardware_caps::log_node_drift(
                            &scheduler.node_capabilities(),
                            &cfg_snap,
                            "local",
                            &cap,
                        );
                        scheduler.update_node_capability("local", cap);
                    }
                }
                for (name, node) in &nodes {
                    health.ensure_node(name, &node.url);
                }
                for (name, node) in &nodes {
                    match probe_once_report(name, node, timeout_s).await {
                        Ok(report) => {
                            if health.record_probe_report(name, &report) {
                                scheduler.mark_node_up(name);
                                eprintln!("locaility-gateway: node '{name}' recovered (healthy)");
                            }
                            if let (Some(usage_db), Some(fp)) =
                                (usage.as_ref(), report.hardware_fingerprint.clone())
                            {
                                if !report.scorecard_summaries.is_empty()
                                    || !report.facet_scorecard_summaries.is_empty()
                                {
                                    let conn_arc = usage_db.conn_handle();
                                    let sdir = usage_db.state_dir().to_path_buf();
                                    let node_name = name.clone();
                                    let summaries = report.scorecard_summaries.clone();
                                    let facet_summaries = report.facet_scorecard_summaries.clone();
                                    let _ = tokio::task::spawn_blocking(move || {
                                        let conn =
                                            conn_arc.lock().unwrap_or_else(|e| e.into_inner());
                                        if !summaries.is_empty() {
                                            let _ =
                                                crate::scorecard::store::merge_remote_worker_summaries(
                                                    &conn, &node_name, &fp, &summaries,
                                                );
                                        }
                                        if !facet_summaries.is_empty() {
                                            let _ = crate::scorecard::facet_store::merge_remote_worker_facet_summaries(
                                                &conn,
                                                &node_name,
                                                &fp,
                                                &facet_summaries,
                                            );
                                        }
                                        crate::scorecard::cache::invalidate_state_dir(&sdir);
                                    })
                                    .await;
                                }
                            }
                            match crate::hardware_caps::probe_remote_hardware(name, node, timeout_s)
                                .await
                            {
                                Ok(cap) => {
                                    crate::hardware_caps::log_node_drift(
                                        &scheduler.node_capabilities(),
                                        &cfg_snap,
                                        name,
                                        &cap,
                                    );
                                    scheduler.update_node_capability(name, cap);
                                }
                                Err(reason) => {
                                    eprintln!(
                                        "locaility-gateway: warning: node '{name}' /hardware probe failed: {reason}"
                                    );
                                }
                            }
                        }
                        Err(reason) => {
                            if health.record_probe_failure(name, &reason, threshold) {
                                scheduler.mark_node_down(name);
                                eprintln!(
                                    "locaility-gateway: node '{name}' marked down ({reason})"
                                );
                            }
                        }
                    }
                }
                let keep: Vec<String> = nodes.iter().map(|(n, _)| n.clone()).collect();
                health.prune(&keep);
                scheduler.node_capabilities().prune(&keep);
                crate::sharding::health::probe_active_worker_rpc_sessions(
                    &cfg_snap, &scheduler, &health,
                )
                .await;
            }
            // Polling disabled (interval <= 0): idle instead of busy-spinning;
            // /admin/reload can turn polling back on.
            let sleep_s = if interval_s > 0.0 { interval_s } else { 30.0 };
            tokio::time::sleep(Duration::from_secs_f64(sleep_s.max(0.25))).await;
        }
    })
}

// -- scheduler failover methods (issue #2) ---------------------------------
// These live here, not in scheduler.rs, which is already over the line cap.

impl Scheduler {
    /// The node a slot belongs to; "local" when the slot has no node or is
    /// unknown to the scheduler (issue #51: also used for task-hold
    /// attribution in GET /admin/queue and the dashboard snapshot).
    pub fn slot_node(&self, slot_name: &str) -> String {
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        match slot_by_name(&st, slot_name) {
            Some(idx) => node_label(&st.slots[idx]),
            None => "local".to_string(),
        }
    }

    /// The execution device ("gpu" or "cpu") of `slot_name`; defaults to "gpu".
    pub fn slot_device(&self, slot_name: &str) -> String {
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        match slot_by_name(&st, slot_name) {
            Some(idx) => {
                let d = st.slots[idx].device.trim();
                if d.is_empty() {
                    "gpu".to_string()
                } else {
                    d.to_ascii_lowercase()
                }
            }
            None => "gpu".to_string(),
        }
    }

    /// Mark a node down: no slot on it receives new work, and every idle
    /// slot on it is emptied so a recovered node reloads clean and a healthy
    /// sibling can take over. Slots with in-flight requests keep serving
    /// until those requests finish; release() empties them then. Task holds
    /// (held_by) survive: the claim outlives the node.
    pub fn mark_node_down(&self, node: &str) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let first = st.down_nodes.insert(node.to_string());
        let mut emptied: Vec<usize> = Vec::new();
        for (idx, slot) in st.slots.iter_mut().enumerate() {
            let touches_node = slot.node == node || slot.shard_nodes.iter().any(|n| n == node);
            if !touches_node || slot.in_flight > 0 || slot.state == SlotState::Empty {
                continue;
            }
            slot.state = SlotState::Empty;
            slot.model = None;
            slot.api_model = None;
            slot.base_url = None;
            slot.shard_plan = None;
            slot.loaded_at = None;
            emptied.push(idx);
        }
        if first {
            // Issue #34: the node just went down.
            crate::events_sched::emit_node(&self.inner, &st, NODE_DOWN, node, json!({}));
        }
        let node_slots: Vec<String> = st
            .slots
            .iter()
            .filter(|s| s.node == node)
            .map(|s| s.name.clone())
            .collect();
        for idx in emptied {
            // Issue #34: each emptied slot is placeable again.
            let slot = &st.slots[idx];
            crate::events_sched::emit_slot_open(&self.inner, &st, slot);
        }
        drop(st);
        self.inner.lb.invalidate_slots(&node_slots);
        self.inner.notify.notify_waiters();
    }

    /// Mark a node healthy again after probes succeed: its slots become
    /// placeable once more (they are empty, so they reload on demand).
    pub fn mark_node_up(&self, node: &str) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let changed = st.down_nodes.remove(node);
        if changed {
            // Issue #34: the node is placeable again.
            crate::events_sched::emit_node(&self.inner, &st, NODE_UP, node, json!({}));
        }
        drop(st);
        if changed {
            self.inner.notify.notify_waiters();
        }
    }

    /// Invalidate one slot after a transport failure (issue #2). With no
    /// in-flight work the slot goes Empty immediately; with in-flight work
    /// it waits in Error until the last request releases, then release()
    /// empties it. The model is cleared either way so a healthy sibling can
    /// reload it. The task hold (held_by) is kept: invalidating a slot never
    /// releases its claim.
    pub fn invalidate_slot(&self, slot_name: &str) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(idx) = slot_by_name(&st, slot_name) else {
            return;
        };
        {
            let slot = &mut st.slots[idx];
            if slot.in_flight == 0 {
                slot.state = SlotState::Empty;
                slot.model = None;
                slot.api_model = None;
                slot.base_url = None;
                slot.shard_plan = None;
                slot.loaded_at = None;
            } else {
                slot.state = SlotState::Error;
            }
        }
        // Issue #34: report the invalidated slot; an Error slot emits again
        // when release() finally empties it.
        let slot = &st.slots[idx];
        if slot.state == SlotState::Empty {
            crate::events_sched::emit_slot_open(&self.inner, &st, slot);
        } else {
            crate::events_sched::emit_slot(
                &self.inner,
                &st,
                crate::events_sched::SLOT_ERROR,
                slot,
                json!({}),
            );
        }
        drop(st);
        self.inner.lb.invalidate_slot(slot_name);
        self.inner.notify.notify_waiters();
    }

    /// (slot name, node name) pairs for the health snapshot.
    pub fn health_slot_pairs(&self) -> Vec<(String, String)> {
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.slots
            .iter()
            .map(|s| (s.name.clone(), s.node.clone()))
            .collect()
    }
}

#[cfg(test)]
#[path = "node_health_tests.rs"]
mod tests;
