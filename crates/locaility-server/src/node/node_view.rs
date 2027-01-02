// crates/locaility-server/src/node/node_view.rs
//! The shared node-view payload for the dashboard Nodes card and
//! GET /admin/nodes (issue #33): a compact `host` summary for the local
//! gateway plus one enriched entry per remote worker node. Secret material
//! never appears in the payload: only booleans that say whether a node's
//! signing key or token env var is configured, never their values.

use std::collections::BTreeSet;

use serde_json::{json, Value};

use crate::config::NodeConfig;
use crate::state::AppState;

/// Classify a node URL's transport for the security badge: "https" for any
/// https:// URL (case-insensitive), "http-loopback" for http:// on a
/// loopback host, and "http" for everything else (plaintext off-host).
pub fn classify_transport(url: &str) -> &'static str {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("lan://") {
        return "lan-aead";
    }
    if lower.starts_with("https://") {
        return "https";
    }
    if let Some(rest) = lower.strip_prefix("http://") {
        // Host part of the authority: up to the first path/query/fragment
        // separator, then strip the port (or the brackets around IPv6).
        let authority = rest
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default()
            .to_string();
        let host = if let Some(inner) = authority.strip_prefix('[') {
            inner.split(']').next().unwrap_or_default().to_string()
        } else {
            authority.split(':').next().unwrap_or_default().to_string()
        };
        if crate::node::is_loopback_host(&host) {
            return "http-loopback";
        }
    }
    "http"
}

/// True when the node's HMAC signing key (or the fallback bearer token) env
/// var is set and parses to at least one token. Reads the env value only to
/// decide; never returns or logs token material.
pub fn node_has_signing_key(node: &NodeConfig) -> bool {
    let var = node
        .signing_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(node.token_env.as_str());
    !crate::node_auth::parse_tokens(&crate::node_auth::resolve_node_env(var)).is_empty()
}

/// Round to one decimal place so GiB sums stay readable in the payload.
pub fn round_1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// Roll up the scheduler slot entries that belong to one node: the slot
/// names, total memory in GiB (one decimal), total max concurrency, total
/// in-flight requests, and the sorted unique loaded model names. A slot with
/// no "node" key counts as "local".
pub fn slot_rollup(
    slots: &[Value],
    node_name: &str,
) -> (Vec<String>, f64, usize, usize, Vec<String>) {
    let mut names = Vec::new();
    let mut single_memory = 0.0;
    let mut has_single = false;
    let mut sharded_slice_mem = 0.0f64;
    let mut single_conc = 0usize;
    let mut sharded_conc = 0usize;
    let mut in_flight = 0usize;
    let mut models = BTreeSet::new();
    for slot in slots {
        if slot["node"].as_str().unwrap_or("local") != node_name {
            continue;
        }
        if let Some(name) = slot["name"].as_str() {
            names.push(name.to_string());
        }
        let slot_mem = slot["memory_gib"].as_f64().unwrap_or(0.0);
        let slot_conc = slot["max_concurrency"].as_u64().unwrap_or(0) as usize;
        if slot["sharded"].as_bool().unwrap_or(false) {
            let n_shards = slot["shard_nodes"].as_array().map_or(1, |a| a.len().max(1)) as f64;
            let slice_gib = slot["shard_plan"]["slices"]
                .as_array()
                .and_then(|arr| {
                    arr.iter()
                        .find(|s| s["node"].as_str() == Some(node_name))
                        .and_then(|s| s["allocated_gib"].as_f64())
                })
                .unwrap_or(slot_mem / n_shards);
            sharded_slice_mem = sharded_slice_mem.max(slice_gib);
            sharded_conc = sharded_conc.max(slot_conc);
        } else {
            has_single = true;
            single_memory += slot_mem;
            single_conc += slot_conc;
        }
        in_flight += slot["in_flight"].as_u64().unwrap_or(0) as usize;
        if let Some(model) = slot["model"].as_str() {
            models.insert(model.to_string());
        }
    }
    let memory = if has_single {
        single_memory
    } else {
        sharded_slice_mem
    };
    let concurrency = single_conc.max(sharded_conc);
    (
        names,
        round_1(memory),
        concurrency,
        in_flight,
        models.into_iter().collect(),
    )
}

/// Build the shared payload for GET /admin/nodes and the dashboard snapshot:
/// `(host, entries)` where `host` is the local gateway summary and `entries`
/// are the remote worker entries from the health monitor, enriched with the
/// routing metadata, slot allowance, transport, and security badges. The
/// health monitor's own keys (url, state, failures, last_error, slots, ...)
/// are preserved untouched.
pub fn build_nodes_payload(state: &AppState) -> (Value, Vec<Value>) {
    let (host, host_uuid, port, discovery_mode, nodes, cfg_slots, cfg_profile, reserves) = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        (
            cfg.gateway.host.clone(),
            cfg.host_uuid(),
            cfg.gateway.port,
            cfg.discovery.mode.clone(),
            cfg.nodes.clone(),
            cfg.slots.clone(),
            cfg.profile.clone(),
            cfg.reserves(),
        )
    };
    let discovered: BTreeSet<String> = crate::node_discovery::discovered_names(state);
    let paired: BTreeSet<String> = crate::node_discovery::paired_names(state);
    let slots = state.scheduler.snapshot_slots();
    let admin_auth = crate::admin::token_required(state);
    // IPv6 literals need brackets so the URL stays parseable.
    let host_shown = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host
    };
    let (host_slots, host_mem, host_conc, host_inflight, host_models) =
        slot_rollup(&slots, "local");
    let count_dev = |want: &str| {
        slots
            .iter()
            .filter(|s| {
                s["node"].as_str().unwrap_or("local") == "local"
                    && s["device"]
                        .as_str()
                        .unwrap_or("gpu")
                        .eq_ignore_ascii_case(want)
            })
            .count()
    };
    let host_cpu_slots = count_dev("cpu");
    let host_hybrid_slots = count_dev("hybrid");
    let host_nvme_slots = count_dev("nvme");
    let host_gpu_slots = host_slots
        .len()
        .saturating_sub(host_cpu_slots + host_hybrid_slots + host_nvme_slots);
    let host_weight = nodes.get("local").map_or(1.0, |n| n.weight);
    let host_load_ratio =
        (crate::lb::node_util(host_inflight, host_conc, host_weight) * 1000.0).round() / 1000.0;
    let mut host_entry = json!({
        "name": "local",
        "uuid": host_uuid,
        "role": "host",
        "state": "healthy",
        "version": crate::kit::VERSION,
        "url": format!("http://{host_shown}:{port}"),
        "slots": host_slots,
        "gpu_slots": host_gpu_slots,
        "hybrid_slots": host_hybrid_slots,
        "cpu_slots": host_cpu_slots,
        "nvme_slots": host_nvme_slots,
        "active_drive_leases": crate::reserve_gate::active_drive_leases(),
        "memory_gib": host_mem,
        "max_concurrency": host_conc,
        "in_flight": host_inflight,
        "load_ratio": host_load_ratio,
        "models": host_models,
        "admin_auth": admin_auth,
        "discovery_mode": discovery_mode,
    });
    let (cached_caps, cached_storage) = crate::hardware_storage::cached_local_caps_and_storage();
    host_entry["cpu_caps"] = json!(cached_caps);
    host_entry["storage"] = json!(cached_storage);
    let local_cfg_slots: Vec<&crate::config::SlotConfig> = cfg_slots
        .iter()
        .filter(|s| s.node.as_deref().unwrap_or("local") == "local")
        .collect();
    if let Some(hw) =
        state
            .node_caps
            .summary_json("local", cfg_profile.as_deref(), &local_cfg_slots, &reserves)
    {
        host_entry["hardware"] = hw;
    }
    {
        let local_fp = {
            let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
            crate::scorecard::fingerprint::local_hardware_fingerprint(&cfg, &[])
        };
        host_entry["hardware_fingerprint"] = json!(local_fp);
        if let Ok(conn) = state.usage.conn.lock() {
            if let Ok(summaries) =
                crate::scorecard::store::top_summaries_for_node(&conn, "local", &local_fp, 3)
            {
                if !summaries.is_empty() {
                    host_entry["scorecard_summaries"] = json!(summaries);
                }
            }
        }
        host_entry["scorecards"] = crate::admin_scorecard_view::build_scorecards_snapshot(state);
    }
    let ups_snap = crate::energy::latest_ups_snapshot();
    if let Some(loc_e) = crate::energy::fleet::latest_local_sample() {
        host_entry["energy"] = json!({
            "gpu_w": loc_e.gpu_w,
            "cpu_w": loc_e.cpu_w,
            "total_w": loc_e.total_w,
            "wall_w": loc_e.wall_w.or_else(|| ups_snap.reading.as_ref().and_then(|r| r.wall_w)),
            "host_wall_w": ups_snap.reading.as_ref().and_then(|r| r.host_wall_w),
            "ups_state": ups_snap.reading.as_ref().map(|r| r.state.as_str()),
            "battery_pct": ups_snap.reading.as_ref().and_then(|r| r.battery_pct),
            "on_battery_active": ups_snap.on_battery_active,
        });
    }
    let mut entries = state
        .node_health
        .snapshot(&state.scheduler.health_slot_pairs());
    crate::sharding::view::attach_active_shards_to_nodes(&slots, &mut host_entry, &mut entries);
    for entry in &mut entries {
        let name = entry["name"].as_str().unwrap_or_default().to_string();
        entry["role"] = json!("worker");
        entry["source"] = json!(if paired.contains(name.as_str()) {
            "paired"
        } else if discovered.contains(name.as_str()) {
            "discovered"
        } else {
            "static"
        });
        match nodes.get(name.as_str()) {
            Some(node) => {
                let u = node
                    .uuid
                    .clone()
                    .unwrap_or_else(|| crate::slot_identity::deterministic_uuid("node", &name));
                entry["uuid"] = json!(u);
                entry["tags"] = json!(node.tags);
                entry["weight"] = json!(node.weight);
                entry["priority"] = json!(node.priority);
                entry["enabled"] = json!(node.enabled);
                entry["signed"] = json!(node_has_signing_key(node));
                entry["identity_pinned"] = json!(node
                    .node_id
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty()));
            }
            // A health entry without a config entry (pruned between probe
            // and render) reports no key and no pin rather than panicking.
            None => {
                entry["uuid"] = json!(crate::slot_identity::deterministic_uuid("node", &name));
                entry["signed"] = json!(false);
                entry["identity_pinned"] = json!(false);
            }
        }
        let (node_slot_names, mem, conc, inflight, models) = slot_rollup(&slots, &name);
        let count_worker_dev = |want: &str| {
            slots
                .iter()
                .filter(|s| {
                    s["node"].as_str().unwrap_or("local") == name
                        && s["device"]
                            .as_str()
                            .unwrap_or("gpu")
                            .eq_ignore_ascii_case(want)
                })
                .count()
        };
        let node_cpu_slots = count_worker_dev("cpu");
        let node_hybrid_slots = count_worker_dev("hybrid");
        let node_nvme_slots = count_worker_dev("nvme");
        let node_gpu_slots = node_slot_names
            .len()
            .saturating_sub(node_cpu_slots + node_hybrid_slots + node_nvme_slots);
        entry["gpu_slots"] = json!(node_gpu_slots);
        entry["hybrid_slots"] = json!(node_hybrid_slots);
        entry["cpu_slots"] = json!(node_cpu_slots);
        entry["nvme_slots"] = json!(node_nvme_slots);
        entry["memory_gib"] = json!(mem);
        entry["max_concurrency"] = json!(conc);
        entry["in_flight"] = json!(inflight);
        let node_weight = nodes.get(name.as_str()).map_or(1.0, |n| n.weight);
        let node_healthy = entry["state"].as_str() == Some("healthy")
            && nodes.get(name.as_str()).is_none_or(|n| n.enabled);
        let load_ratio = if node_healthy {
            (crate::lb::node_util(inflight, conc, node_weight) * 1000.0).round() / 1000.0
        } else {
            0.0
        };
        entry["load_ratio"] = json!(load_ratio);
        entry["models"] = json!(models);
        let transport = classify_transport(entry["url"].as_str().unwrap_or_default());
        entry["transport"] = json!(transport);
        // https or pinned lan-aead means transport identity/confidentiality is verified.
        entry["ca_verified"] = json!(transport == "https" || transport == "lan-aead");
        let node_cfg_slots: Vec<&crate::config::SlotConfig> = cfg_slots
            .iter()
            .filter(|s| s.node.as_deref() == Some(name.as_str()))
            .collect();
        if let Some(hw) = state
            .node_caps
            .summary_json(&name, None, &node_cfg_slots, &reserves)
        {
            entry["hardware"] = hw;
        }
        let (remote_fp, remote_sc) = state.node_health.scorecards_for(&name);
        if let Some(fp) = remote_fp {
            entry["hardware_fingerprint"] = json!(fp);
        }
        if !remote_sc.is_empty() {
            entry["scorecard_summaries"] = json!(remote_sc);
        }
        if let Some(ne) = crate::energy::fleet::latest_remote_snapshot(&name) {
            entry["energy"] = json!({
                "gpu_w": ne.gpu_w,
                "cpu_w": ne.cpu_w,
                "total_w": ne.total_w,
                "wall_w": ne.wall_w,
                "host_wall_w": ne.host_wall_w,
                "ups_state": ne.ups_state,
                "battery_pct": ne.battery_pct,
                "on_battery_active": ne.on_battery_active,
                "block_reason": ne.block_reason,
            });
        }
    }
    entries.sort_by(|a, b| {
        let na = a["name"].as_str().unwrap_or("");
        let nb = b["name"].as_str().unwrap_or("");
        crate::slot_identity::priority_node_cmp(na, nb)
    });
    (host_entry, entries)
}

#[cfg(test)]
#[path = "node_view_tests.rs"]
mod tests;
