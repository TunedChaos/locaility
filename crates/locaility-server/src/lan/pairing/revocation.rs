// crates/locaility-server/src/lan/pairing/revocation.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 M4: worker node revocation (`cancel` vs `drain`), persistent
//! `0600` `<state_dir>/pairing/revoked.json` tombstones, credential
//! invalidation, active connection + Mode B RPC/distributed session teardown,
//! best-effort signed revocation notice, and worker `locaility node leave`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::audit::{append_audit_event, sanitize_untrusted_label, AuditRecordInput};
use super::store::{
    pairing_dir, read_json_or_default, store_lock, write_private_json, ApprovedNodesDoc,
    ApprovedPairedNode, PairedSecretsDoc, WorkerPairedCredentials,
};
use crate::config::NodeConfig;
use crate::events::NODE_REVOKED;
use crate::http_client::{http_json_ca, unregister_lan_endpoint_fingerprint};
use crate::node_auth::unregister_paired_secret;
use crate::node_discovery::state_dir_for_state;
use crate::node_transport::coordinator_headers;
use crate::rpc_tunnel::protocol::HEADER_COORDINATOR_ID;
use crate::state::AppState;

static REVOKED_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn revoked_lock() -> &'static Mutex<()> {
    REVOKED_LOCK.get_or_init(|| Mutex::new(()))
}

fn default_schema_v1() -> u32 {
    1
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RevokedStoreDoc {
    #[serde(default = "default_schema_v1")]
    schema_version: u32,
    #[serde(default)]
    revoked: BTreeMap<String, RevokedNodeTombstone>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InFlightRevokePolicy {
    #[default]
    Cancel,
    Drain,
}

impl InFlightRevokePolicy {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw
            .map(str::trim)
            .unwrap_or("cancel")
            .to_ascii_lowercase()
            .as_str()
        {
            "" | "cancel" => Ok(Self::Cancel),
            "drain" => Ok(Self::Drain),
            other => Err(format!(
                "invalid --in-flight policy '{other}' (expected 'cancel' or 'drain')"
            )),
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cancel => "cancel",
            Self::Drain => "drain",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevokedNodeTombstone {
    pub fingerprint: String,
    pub worker_id: String,
    pub last_name: String,
    pub revoked_at: String,
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevokeOutcome {
    pub name: String,
    pub worker_id: String,
    pub fingerprint: String,
    pub in_flight_policy: String,
    pub cancelled_requests: usize,
    pub notified_worker: bool,
}

#[must_use]
pub fn load_revoked_tombstones(state_dir: &Path) -> BTreeMap<String, RevokedNodeTombstone> {
    let _guard = revoked_lock().lock().unwrap_or_else(|e| e.into_inner());
    let path = pairing_dir(state_dir).join("revoked.json");
    let doc: RevokedStoreDoc = read_json_or_default(&path);
    doc.revoked
}

#[must_use]
pub fn is_fingerprint_revoked(state_dir: &Path, fingerprint: &str) -> bool {
    let fp = fingerprint.trim();
    if fp.is_empty() {
        return false;
    }
    let _guard = revoked_lock().lock().unwrap_or_else(|e| e.into_inner());
    let path = pairing_dir(state_dir).join("revoked.json");
    let doc: RevokedStoreDoc = read_json_or_default(&path);
    doc.revoked.contains_key(fp)
}

pub fn clear_revoked_tombstone(state_dir: &Path, fingerprint: &str) -> Result<(), String> {
    let fp = fingerprint.trim();
    if fp.is_empty() {
        return Ok(());
    }
    let _guard = revoked_lock().lock().unwrap_or_else(|e| e.into_inner());
    let path = pairing_dir(state_dir).join("revoked.json");
    if !path.is_file() {
        return Ok(());
    }
    let mut doc: RevokedStoreDoc = read_json_or_default(&path);
    if doc.revoked.remove(fp).is_some() {
        write_private_json(&path, &doc)?;
    }
    Ok(())
}

fn persist_tombstone(state_dir: &Path, tombstone: &RevokedNodeTombstone) -> Result<(), String> {
    let _guard = revoked_lock().lock().unwrap_or_else(|e| e.into_inner());
    let path = pairing_dir(state_dir).join("revoked.json");
    let mut doc: RevokedStoreDoc = read_json_or_default(&path);
    doc.revoked
        .insert(tombstone.fingerprint.clone(), tombstone.clone());
    write_private_json(&path, &doc)
}

fn remove_approved_from_disk_stores(
    state_dir: &Path,
    target: &str,
) -> Result<ApprovedPairedNode, String> {
    let needle = target.trim();
    if needle.is_empty() {
        return Err("revocation target must not be empty".to_string());
    }
    let _guard = store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let pdir = pairing_dir(state_dir);
    let approved_path = pdir.join("approved_nodes.json");
    let creds_path = pdir.join("credentials.json");

    let mut approved_doc: ApprovedNodesDoc = read_json_or_default(&approved_path);
    let matched_key = approved_doc
        .nodes
        .iter()
        .find(|(k, v)| {
            k.as_str() == needle
                || v.name == needle
                || v.worker_id == needle
                || v.fingerprint == needle
        })
        .map(|(k, _)| k.clone())
        .ok_or_else(|| format!("paired worker '{needle}' not found"))?;

    let removed = approved_doc
        .nodes
        .remove(&matched_key)
        .ok_or_else(|| format!("paired worker '{needle}' not found"))?;
    write_private_json(&approved_path, &approved_doc)?;

    let mut secrets_doc: PairedSecretsDoc = read_json_or_default(&creds_path);
    let had_tok = secrets_doc.secrets.remove(&removed.token_env).is_some();
    let had_sig = secrets_doc
        .secrets
        .remove(&removed.signing_key_env)
        .is_some();
    if had_tok || had_sig || creds_path.is_file() {
        write_private_json(&creds_path, &secrets_doc)?;
    }

    Ok(removed)
}

fn build_tombstone(
    approved: &ApprovedPairedNode,
    actor: &str,
    reason: Option<&str>,
) -> RevokedNodeTombstone {
    let clean_actor = sanitize_untrusted_label(actor, 64);
    let clean_reason = reason
        .map(|r| sanitize_untrusted_label(r, 256))
        .filter(|s| !s.is_empty());
    RevokedNodeTombstone {
        fingerprint: approved.fingerprint.clone(),
        worker_id: approved.worker_id.clone(),
        last_name: approved.name.clone(),
        revoked_at: crate::clock::utc_now_iso(),
        actor: if clean_actor.is_empty() {
            "admin".to_string()
        } else {
            clean_actor
        },
        reason: clean_reason,
    }
}

pub fn revoke_paired_worker_in_store(
    state_dir: &Path,
    target: &str,
    actor: &str,
    reason: Option<&str>,
) -> Result<(RevokedNodeTombstone, ApprovedPairedNode), String> {
    let approved = remove_approved_from_disk_stores(state_dir, target)?;
    let tombstone = build_tombstone(&approved, actor, reason);
    persist_tombstone(state_dir, &tombstone)?;
    unregister_paired_secret(&approved.token_env);
    unregister_paired_secret(&approved.signing_key_env);
    unregister_lan_endpoint_fingerprint(&approved.url);
    let _ = append_audit_event(
        state_dir,
        None,
        AuditRecordInput {
            event: NODE_REVOKED,
            actor: &tombstone.actor,
            peer_id: Some(&approved.worker_id),
            peer_name: Some(&approved.name),
            fingerprint: Some(&approved.fingerprint),
            source_ip: None,
            reason: tombstone.reason.as_deref(),
        },
    );
    Ok((tombstone, approved))
}

async fn send_signed_teardown_post(
    node: &NodeConfig,
    coordinator_id: &str,
    path: &str,
    payload_obj: &serde_json::Value,
) -> bool {
    let url = format!("{}{path}", node.url.trim_end_matches('/'));
    let body = serde_json::to_vec(payload_obj).unwrap_or_default();
    let mut hdrs = coordinator_headers(
        &node.token_env,
        node.signing_key_env.as_deref(),
        "POST",
        &url,
        &body,
    );
    hdrs.push((
        HEADER_COORDINATOR_ID.to_string(),
        coordinator_id.to_string(),
    ));
    matches!(
        http_json_ca("POST", &url, &hdrs, body, 2.0, node.ca_cert.as_deref()).await,
        Ok((200..=299, _))
    )
}

pub async fn revoke_paired_worker_live(
    state: &AppState,
    target: &str,
    policy: InFlightRevokePolicy,
    actor: &str,
    reason: Option<&str>,
) -> Result<RevokeOutcome, String> {
    let state_dir = state_dir_for_state(state);
    // Load secrets/pins into memory if not already hydrated, then atomically
    // remove the paired worker from `approved_nodes.json` + `credentials.json`
    // and write `0600` `revoked.json` before any network teardown.
    let _ = super::store::load_approved_nodes(&state_dir);
    let approved = remove_approved_from_disk_stores(&state_dir, target)?;
    let tombstone = build_tombstone(&approved, actor, reason);
    persist_tombstone(&state_dir, &tombstone)?;

    let node_name = approved.name.clone();
    let teardown_node_cfg = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .nodes
        .get(&node_name)
        .cloned()
        .unwrap_or_else(|| approved.to_node_config());

    // 1. Immediately remove from routable `Config.nodes`, `Config.slots`,
    // `paired_nodes`, `node_health`, and `Scheduler` so zero new requests route here.
    let keep_busy_draining = policy == InFlightRevokePolicy::Drain;
    let remaining_nodes = {
        let mut cfg = state.config.write().unwrap_or_else(|e| e.into_inner());
        cfg.nodes.remove(&node_name);
        cfg.slots
            .retain(|s| s.node.as_deref() != Some(node_name.as_str()));
        cfg.nodes.clone()
    };
    {
        let mut pnames = state.paired_nodes.lock().unwrap_or_else(|e| e.into_inner());
        pnames.remove(&node_name);
    }
    state.node_health.sync_config(&remaining_nodes);
    state
        .scheduler
        .remove_paired_node_slots(&node_name, keep_busy_draining);

    // 2. Apply explicit in-flight policy (`cancel` default vs `drain`).
    let cancelled_requests = match policy {
        InFlightRevokePolicy::Cancel => state
            .inflight
            .cancel_all_for_node(&node_name, "node_revoked"),
        InFlightRevokePolicy::Drain => 0,
    };

    // 3. Tear down coordinator Mode B sharded/distributed sessions and deliver
    // best-effort signed `/rpc/stop`, `/distributed/stop`, and `/pair/revoke`
    // before wiping the outgoing in-memory credentials and LAN fingerprint pin.
    let cfg_snap = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let coord_uuid = cfg_snap.host_uuid();
    crate::sharding::orchestrator::teardown_sharded_slots_for_node(
        &cfg_snap, &state_dir, &node_name,
    )
    .await;
    let _ = send_signed_teardown_post(
        &teardown_node_cfg,
        &coord_uuid,
        "/rpc/stop",
        &json!({"all": true, "reason": "node_revoked"}),
    )
    .await;
    let _ = send_signed_teardown_post(
        &teardown_node_cfg,
        &coord_uuid,
        "/distributed/stop",
        &json!({"all": true, "reason": "node_revoked"}),
    )
    .await;
    let notified_worker = send_signed_teardown_post(
        &teardown_node_cfg,
        &coord_uuid,
        "/pair/revoke",
        &json!({
            "coordinator_id": coord_uuid,
            "reason": tombstone.reason,
        }),
    )
    .await;

    // 4. Wipe in-memory paired credentials and LAN endpoint pin immediately.
    unregister_paired_secret(&approved.token_env);
    unregister_paired_secret(&approved.signing_key_env);
    unregister_lan_endpoint_fingerprint(&approved.url);

    // 5. Record structured `0600` audit entry and emit `node.revoked` event.
    let _ = append_audit_event(
        &state_dir,
        Some(&state.events),
        AuditRecordInput {
            event: NODE_REVOKED,
            actor: &tombstone.actor,
            peer_id: Some(&approved.worker_id),
            peer_name: Some(&node_name),
            fingerprint: Some(&approved.fingerprint),
            source_ip: None,
            reason: tombstone.reason.as_deref(),
        },
    );

    Ok(RevokeOutcome {
        name: node_name,
        worker_id: approved.worker_id,
        fingerprint: approved.fingerprint,
        in_flight_policy: policy.as_str().to_string(),
        cancelled_requests,
        notified_worker,
    })
}

pub fn save_worker_credentials(
    state_dir: &Path,
    creds: &WorkerPairedCredentials,
) -> Result<(), String> {
    let _guard = store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let path = pairing_dir(state_dir).join("worker_credentials.json");
    write_private_json(&path, creds)
}

#[must_use]
pub fn load_worker_credentials(state_dir: &Path) -> Option<WorkerPairedCredentials> {
    let _guard = store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let path = pairing_dir(state_dir).join("worker_credentials.json");
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<WorkerPairedCredentials>(&text).ok()
}

/// Worker-side `locaility node leave` and `POST /pair/revoke` credential drop:
/// deletes `0600` `<worker_state_dir>/pairing/worker_credentials.json` so the
/// worker immediately stops accepting coordinator traffic until re-paired.
pub fn worker_leave_local(worker_state_dir: &Path) -> Result<bool, String> {
    let existed = {
        let _guard = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let path = pairing_dir(worker_state_dir).join("worker_credentials.json");
        if path.is_file() {
            std::fs::remove_file(&path)
                .map_err(|e| format!("remove worker_credentials.json: {e}"))?;
            true
        } else {
            false
        }
    };
    if existed {
        let _ = append_audit_event(
            worker_state_dir,
            None,
            AuditRecordInput {
                event: NODE_REVOKED,
                actor: "worker_leave",
                peer_id: None,
                peer_name: None,
                fingerprint: None,
                source_ip: None,
                reason: Some("local_worker_credentials_dropped"),
            },
        );
    }
    Ok(existed)
}
