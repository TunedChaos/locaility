// crates/locaility-server/src/lan/pairing/store.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Isolated `0600` pairing stores under `<state_dir>/pairing/`:
//! `pending.json`, `credentials.json`, `approved_nodes.json`, and
//! `worker_credentials.json`.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::{NodeConfig, SlotConfig};
use crate::lan::pairing::sas_crypto::{
    normalize_sas_code, seal_credential_bundle, verify_worker_poll, SealedCredentialBundle,
};
use crate::lan::pairing::{
    MAX_PENDING_GLOBAL, MAX_REQUESTS_PER_IP_PER_MIN, MAX_SAS_ATTEMPTS, PAIRING_TTL_S,
};
use crate::node_auth::{constant_time_eq, register_paired_secret};
use crate::node_transport::{hex_encode, sha256_hex};

static PAIRING_STORE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn store_lock() -> &'static Mutex<()> {
    PAIRING_STORE_LOCK.get_or_init(|| Mutex::new(()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingDecisionState {
    Pending,
    Approved,
    Rejected,
    Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingPairingRecord {
    pub request_id: String,
    pub worker_id: String,
    pub worker_pubkey_b64: String,
    pub fingerprint: String,
    pub proposed_name: String,
    pub assigned_name: Option<String>,
    pub worker_url: String,
    pub version: String,
    pub source_ip: String,
    pub hardware_summary: Value,
    pub name_conflict: bool,
    pub conflict_source: Option<String>,
    pub created_at_unix_s: u64,
    pub expires_at_unix_s: u64,
    pub failed_attempts: u32,
    pub state: PairingDecisionState,
    pub reject_reason: Option<String>,
    pub sas_code: String,
    pub pair_key_hex: String,
    pub transcript_hex: String,
    pub sealed_credentials_b64: Option<String>,
}

impl PendingPairingRecord {
    /// Secret-free public admin view (omits `sas_code`, `pair_key_hex`,
    /// `transcript_hex`, and `sealed_credentials_b64`).
    #[must_use]
    pub fn to_public_admin_json(&self, now_unix_s: u64) -> Value {
        let remaining = self.expires_at_unix_s.saturating_sub(now_unix_s);
        json!({
            "request_id": self.request_id,
            "worker_id": self.worker_id,
            "fingerprint": self.fingerprint,
            "proposed_name": self.proposed_name,
            "assigned_name": self.assigned_name,
            "worker_url": self.worker_url,
            "version": self.version,
            "source_ip": self.source_ip,
            "hardware_summary": self.hardware_summary,
            "name_conflict": self.name_conflict,
            "conflict_source": self.conflict_source,
            "created_at_unix_s": self.created_at_unix_s,
            "expires_at_unix_s": self.expires_at_unix_s,
            "expires_in_s": remaining,
            "failed_attempts": self.failed_attempts,
            "state": self.state,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RateEvent {
    ip: String,
    ts_unix_s: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PendingStoreDoc {
    #[serde(default = "default_schema_v1")]
    schema_version: u32,
    #[serde(default)]
    rate_events: Vec<RateEvent>,
    #[serde(default)]
    requests: Vec<PendingPairingRecord>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PairedSecretsDoc {
    #[serde(default = "default_schema_v1")]
    schema_version: u32,
    #[serde(default)]
    secrets: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ApprovedNodesDoc {
    #[serde(default = "default_schema_v1")]
    schema_version: u32,
    #[serde(default)]
    nodes: BTreeMap<String, ApprovedPairedNode>,
}

fn default_schema_v1() -> u32 {
    1
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovedPairedNode {
    pub name: String,
    pub worker_id: String,
    pub fingerprint: String,
    pub url: String,
    pub token_env: String,
    pub signing_key_env: String,
    #[serde(default)]
    pub allow_plaintext: bool,
    #[serde(default = "default_true")]
    pub require_signed: bool,
    #[serde(default)]
    pub slots_json: Vec<Value>,
    pub approved_at: String,
}

impl ApprovedPairedNode {
    #[must_use]
    pub fn to_node_config(&self) -> NodeConfig {
        NodeConfig {
            url: self.url.clone(),
            uuid: None,
            token_env: self.token_env.clone(),
            timeout_s: 900.0,
            node_id: Some(self.name.clone()),
            allow_plaintext: self.allow_plaintext,
            ca_cert: None,
            signing_key_env: Some(self.signing_key_env.clone()),
            tags: Vec::new(),
            models: Vec::new(),
            weight: 1.0,
            priority: 0,
            enabled: true,
        }
    }

    #[must_use]
    pub fn parsed_slots(&self) -> Vec<SlotConfig> {
        self.slots_json
            .iter()
            .filter_map(|v| serde_json::from_value::<SlotConfig>(v.clone()).ok())
            .collect()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkerPairedCredentials {
    pub node_id: String,
    pub bearer_token: String,
    pub signing_key: String,
    pub require_signed: bool,
    pub coordinator_id: String,
    pub coordinator_uuid: String,
    pub coordinator_fingerprint: String,
    pub coordinator_event_url: Option<String>,
    pub allowed_coordinators: Vec<String>,
    pub allow_plaintext: bool,
    pub allow_downloads: bool,
    pub allow_remote_host_priv: bool,
}

pub struct NewPendingInput {
    pub request_id: String,
    pub worker_id: String,
    pub worker_pubkey_b64: String,
    pub fingerprint: String,
    pub proposed_name: String,
    pub worker_url: String,
    pub version: String,
    pub source_ip: IpAddr,
    pub hardware_summary: Value,
    pub sas_code: String,
    pub pair_key_material: [u8; 32],
    pub transcript_hash: [u8; 32],
    pub now_unix_s: u64,
}

fn pairing_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("pairing")
}

fn write_private_json<T: Serialize>(path: &Path, doc: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create pairing dir: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let bytes = serde_json::to_vec_pretty(doc).map_err(|e| format!("encode json: {e}"))?;
    crate::kit::atomic_write_private(path, &bytes).map_err(|e| format!("write store: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn read_json_or_default<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> T {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<T>(&s).ok())
        .unwrap_or_default()
}

fn expire_stale_locked(doc: &mut PendingStoreDoc, now_unix_s: u64) -> bool {
    let mut changed = false;
    for r in &mut doc.requests {
        if r.state == PairingDecisionState::Pending && now_unix_s >= r.expires_at_unix_s {
            r.state = PairingDecisionState::Expired;
            r.pair_key_hex.clear();
            r.sealed_credentials_b64 = None;
            changed = true;
        }
    }
    let cutoff = now_unix_s.saturating_sub(60);
    let before = doc.rate_events.len();
    doc.rate_events.retain(|e| e.ts_unix_s > cutoff);
    if doc.rate_events.len() != before {
        changed = true;
    }
    let keep_cutoff = now_unix_s.saturating_sub(PAIRING_TTL_S.saturating_mul(4));
    let req_before = doc.requests.len();
    doc.requests
        .retain(|r| r.state == PairingDecisionState::Pending || r.created_at_unix_s >= keep_cutoff);
    if doc.requests.len() != req_before {
        changed = true;
    }
    changed
}

fn detect_name_conflict(
    candidate_name: &str,
    worker_id: &str,
    static_node_names: &BTreeSet<String>,
    discovered_node_names: &BTreeSet<String>,
    approved_nodes: &BTreeMap<String, ApprovedPairedNode>,
) -> Option<&'static str> {
    let lower = candidate_name.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "local" {
        return Some("local");
    }
    if static_node_names
        .iter()
        .any(|n| n.to_ascii_lowercase() == lower)
    {
        return Some("static");
    }
    if discovered_node_names
        .iter()
        .any(|n| n.to_ascii_lowercase() == lower)
    {
        return Some("discovered");
    }
    for (existing_name, node) in approved_nodes {
        if existing_name.to_ascii_lowercase() == lower && node.worker_id != worker_id {
            return Some("paired");
        }
    }
    None
}

fn validate_node_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("node name must be 1..=64 ASCII characters".to_string());
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(
            "node name may contain only ASCII letters, digits, '-', '_', and '.'".to_string(),
        );
    }
    Ok(trimmed.to_string())
}

fn hex_decode_32(hex_str: &str) -> Result<[u8; 32], String> {
    let s = hex_str.trim();
    if s.len() != 64 {
        return Err("invalid 32-byte hex string".to_string());
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        let byte = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16)
            .map_err(|_| "invalid hex digit".to_string())?;
        *slot = byte;
    }
    Ok(out)
}

fn paired_env_keys_for(node_name: &str) -> (String, String) {
    let mut clean = String::new();
    for ch in node_name.chars() {
        if ch.is_ascii_alphanumeric() {
            clean.push(ch.to_ascii_uppercase());
        } else {
            clean.push('_');
        }
    }
    let suffix_hash = &sha256_hex(node_name.as_bytes())[..8].to_ascii_uppercase();
    (
        format!("LOCAILITY_PAIRED_TOKEN_{clean}_{suffix_hash}"),
        format!("LOCAILITY_PAIRED_SIGNING_KEY_{clean}_{suffix_hash}"),
    )
}

pub fn register_pending_request(
    state_dir: &Path,
    static_node_names: &BTreeSet<String>,
    discovered_node_names: &BTreeSet<String>,
    input: NewPendingInput,
) -> Result<PendingPairingRecord, String> {
    let proposed = validate_node_name(&input.proposed_name)?;
    crate::node_transport::validate_node_transport_url(&input.worker_url, false)?;

    let _guard = store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let pdir = pairing_dir(state_dir);
    let pending_path = pdir.join("pending.json");
    let approved_path = pdir.join("approved_nodes.json");

    let mut doc: PendingStoreDoc = read_json_or_default(&pending_path);
    expire_stale_locked(&mut doc, input.now_unix_s);

    let ip_str = input.source_ip.to_string();
    let recent_for_ip = doc.rate_events.iter().filter(|e| e.ip == ip_str).count();
    if recent_for_ip >= MAX_REQUESTS_PER_IP_PER_MIN {
        let _ = write_private_json(&pending_path, &doc);
        return Err("rate_limited: too many pairing requests from source IP".to_string());
    }

    let active_pending = doc
        .requests
        .iter()
        .filter(|r| r.state == PairingDecisionState::Pending)
        .count();
    if active_pending >= MAX_PENDING_GLOBAL {
        let _ = write_private_json(&pending_path, &doc);
        return Err("rate_limited: maximum pending pairing requests reached".to_string());
    }

    let approved_doc: ApprovedNodesDoc = read_json_or_default(&approved_path);
    let conflict = detect_name_conflict(
        &proposed,
        &input.worker_id,
        static_node_names,
        discovered_node_names,
        &approved_doc.nodes,
    );

    // Supersede any older still-pending request from the exact same Ed25519 worker identity.
    doc.requests.retain(|r| {
        !(r.state == PairingDecisionState::Pending && r.fingerprint == input.fingerprint)
    });

    doc.rate_events.push(RateEvent {
        ip: ip_str.clone(),
        ts_unix_s: input.now_unix_s,
    });

    let rec = PendingPairingRecord {
        request_id: input.request_id,
        worker_id: input.worker_id,
        worker_pubkey_b64: input.worker_pubkey_b64,
        fingerprint: input.fingerprint,
        proposed_name: proposed,
        assigned_name: None,
        worker_url: input.worker_url,
        version: input.version,
        source_ip: ip_str,
        hardware_summary: input.hardware_summary,
        name_conflict: conflict.is_some(),
        conflict_source: conflict.map(str::to_string),
        created_at_unix_s: input.now_unix_s,
        expires_at_unix_s: input.now_unix_s.saturating_add(PAIRING_TTL_S),
        failed_attempts: 0,
        state: PairingDecisionState::Pending,
        reject_reason: None,
        sas_code: input.sas_code,
        pair_key_hex: hex_encode(&input.pair_key_material),
        transcript_hex: hex_encode(&input.transcript_hash),
        sealed_credentials_b64: None,
    };
    doc.requests.push(rec.clone());
    write_private_json(&pending_path, &doc)?;
    Ok(rec)
}

pub fn list_active_pending(state_dir: &Path, now_unix_s: u64) -> Vec<PendingPairingRecord> {
    let _guard = store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let pending_path = pairing_dir(state_dir).join("pending.json");
    if !pending_path.is_file() {
        return Vec::new();
    }
    let mut doc: PendingStoreDoc = read_json_or_default(&pending_path);
    if expire_stale_locked(&mut doc, now_unix_s) {
        let _ = write_private_json(&pending_path, &doc);
    }
    doc.requests
        .into_iter()
        .filter(|r| r.state == PairingDecisionState::Pending)
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub fn approve_pending_in_store(
    state_dir: &Path,
    static_node_names: &BTreeSet<String>,
    discovered_node_names: &BTreeSet<String>,
    request_id: &str,
    sas_code: Option<&str>,
    expected_fingerprint: Option<&str>,
    as_name: Option<&str>,
    coordinator_id: &str,
    coordinator_uuid: &str,
    coordinator_fingerprint: &str,
    coordinator_event_url: Option<String>,
    now_unix_s: u64,
) -> Result<ApprovedPairedNode, String> {
    let norm_code = sas_code.map(str::trim).filter(|s| !s.is_empty());
    let norm_fp = expected_fingerprint
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if norm_code.is_none() && norm_fp.is_none() {
        return Err("approval requires a 6-digit SAS pairing code or --fingerprint".to_string());
    }

    let _guard = store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let pdir = pairing_dir(state_dir);
    let pending_path = pdir.join("pending.json");
    let creds_path = pdir.join("credentials.json");
    let approved_path = pdir.join("approved_nodes.json");

    let mut doc: PendingStoreDoc = read_json_or_default(&pending_path);
    expire_stale_locked(&mut doc, now_unix_s);

    let target = request_id.trim();
    let idx = doc
        .requests
        .iter()
        .position(|r| {
            r.state == PairingDecisionState::Pending
                && (r.request_id == target || r.proposed_name == target)
        })
        .ok_or_else(|| {
            let _ = write_private_json(&pending_path, &doc);
            "pending pairing request not found, expired, or invalidated".to_string()
        })?;

    if let Some(code_in) = norm_code {
        let Some(formatted) = normalize_sas_code(code_in) else {
            return Err("SAS pairing code must contain 6 digits (DDD-DDD)".to_string());
        };
        if !constant_time_eq(formatted.as_bytes(), doc.requests[idx].sas_code.as_bytes()) {
            doc.requests[idx].failed_attempts += 1;
            if doc.requests[idx].failed_attempts >= MAX_SAS_ATTEMPTS {
                doc.requests[idx].state = PairingDecisionState::Rejected;
                doc.requests[idx].reject_reason = Some("too_many_failed_sas_attempts".to_string());
                doc.requests[idx].pair_key_hex.clear();
            }
            write_private_json(&pending_path, &doc)?;
            return Err("invalid SAS pairing code".to_string());
        }
    }
    if let Some(fp_in) = norm_fp {
        if !constant_time_eq(fp_in.as_bytes(), doc.requests[idx].fingerprint.as_bytes()) {
            doc.requests[idx].failed_attempts += 1;
            if doc.requests[idx].failed_attempts >= MAX_SAS_ATTEMPTS {
                doc.requests[idx].state = PairingDecisionState::Rejected;
                doc.requests[idx].reject_reason =
                    Some("too_many_failed_fingerprint_attempts".to_string());
                doc.requests[idx].pair_key_hex.clear();
            }
            write_private_json(&pending_path, &doc)?;
            return Err("worker fingerprint mismatch".to_string());
        }
    }

    let mut approved_doc: ApprovedNodesDoc = read_json_or_default(&approved_path);
    let chosen_name = match as_name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(override_name) => validate_node_name(override_name)?,
        None => {
            if doc.requests[idx].name_conflict {
                return Err(
                    "node name conflict with existing node; pass --as <distinct-name>".to_string(),
                );
            }
            doc.requests[idx].proposed_name.clone()
        }
    };
    if let Some(src) = detect_name_conflict(
        &chosen_name,
        &doc.requests[idx].worker_id,
        static_node_names,
        discovered_node_names,
        &approved_doc.nodes,
    ) {
        return Err(format!(
            "node name conflict against {src} node; pass --as <distinct-name>"
        ));
    }

    let bearer_token = crate::crypto::generate_hex_token_32b()?;
    let signing_key = crate::crypto::generate_hex_token_32b()?;
    let (token_env, signing_key_env) = paired_env_keys_for(&chosen_name);

    let pair_key = hex_decode_32(&doc.requests[idx].pair_key_hex)?;
    let transcript = hex_decode_32(&doc.requests[idx].transcript_hex)?;
    let bundle = SealedCredentialBundle {
        assigned_node_name: chosen_name.clone(),
        bearer_token: bearer_token.clone(),
        signing_key: signing_key.clone(),
        coordinator_id: coordinator_id.to_string(),
        coordinator_uuid: coordinator_uuid.to_string(),
        coordinator_fingerprint: coordinator_fingerprint.to_string(),
        coordinator_event_url,
    };
    let sealed = seal_credential_bundle(&pair_key, &transcript, &bundle)?;

    let mut secrets_doc: PairedSecretsDoc = read_json_or_default(&creds_path);
    secrets_doc
        .secrets
        .insert(token_env.clone(), bearer_token.clone());
    secrets_doc
        .secrets
        .insert(signing_key_env.clone(), signing_key.clone());
    write_private_json(&creds_path, &secrets_doc)?;
    register_paired_secret(&token_env, &bearer_token);
    register_paired_secret(&signing_key_env, &signing_key);

    let approved = ApprovedPairedNode {
        name: chosen_name.clone(),
        worker_id: doc.requests[idx].worker_id.clone(),
        fingerprint: doc.requests[idx].fingerprint.clone(),
        url: doc.requests[idx].worker_url.clone(),
        token_env,
        signing_key_env,
        allow_plaintext: false,
        require_signed: true,
        slots_json: Vec::new(),
        approved_at: crate::clock::utc_now_iso(),
    };
    crate::http_client::register_lan_endpoint_fingerprint(&approved.url, &approved.fingerprint);

    // Replace any older entry owned by the same worker_id if renamed.
    approved_doc
        .nodes
        .retain(|k, v| k == &chosen_name || v.worker_id != approved.worker_id);
    approved_doc
        .nodes
        .insert(chosen_name.clone(), approved.clone());
    write_private_json(&approved_path, &approved_doc)?;

    doc.requests[idx].assigned_name = Some(chosen_name);
    doc.requests[idx].state = PairingDecisionState::Approved;
    doc.requests[idx].pair_key_hex.clear();
    doc.requests[idx].sealed_credentials_b64 = Some(sealed);
    write_private_json(&pending_path, &doc)?;

    Ok(approved)
}

pub fn update_approved_node_slots(
    state_dir: &Path,
    node_name: &str,
    slots_json: Vec<Value>,
) -> Result<(), String> {
    let _guard = store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let approved_path = pairing_dir(state_dir).join("approved_nodes.json");
    let mut approved_doc: ApprovedNodesDoc = read_json_or_default(&approved_path);
    if let Some(entry) = approved_doc.nodes.get_mut(node_name) {
        entry.slots_json = slots_json;
        write_private_json(&approved_path, &approved_doc)?;
    }
    Ok(())
}

pub fn reject_pending_in_store(
    state_dir: &Path,
    request_id: &str,
    reason: Option<&str>,
    now_unix_s: u64,
) -> Result<PendingPairingRecord, String> {
    let _guard = store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let pending_path = pairing_dir(state_dir).join("pending.json");
    let mut doc: PendingStoreDoc = read_json_or_default(&pending_path);
    expire_stale_locked(&mut doc, now_unix_s);

    let target = request_id.trim();
    let idx = doc
        .requests
        .iter()
        .position(|r| {
            r.state == PairingDecisionState::Pending
                && (r.request_id == target || r.proposed_name == target)
        })
        .ok_or_else(|| {
            let _ = write_private_json(&pending_path, &doc);
            "pending pairing request not found or already resolved".to_string()
        })?;

    doc.requests[idx].state = PairingDecisionState::Rejected;
    doc.requests[idx].reject_reason = reason
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    doc.requests[idx].pair_key_hex.clear();
    doc.requests[idx].sealed_credentials_b64 = None;
    let out = doc.requests[idx].clone();
    write_private_json(&pending_path, &doc)?;
    Ok(out)
}

#[derive(Debug, Clone)]
pub enum StorePollOutcome {
    Pending,
    Approved { sealed_credentials_b64: String },
    Rejected { reason: String },
    Expired,
}

pub fn poll_request_for_worker(
    state_dir: &Path,
    request_id: &str,
    timestamp_s: u64,
    sig_b64: &str,
    now_unix_s: u64,
) -> Result<StorePollOutcome, String> {
    let _guard = store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let pending_path = pairing_dir(state_dir).join("pending.json");
    let mut doc: PendingStoreDoc = read_json_or_default(&pending_path);
    let mut dirty = expire_stale_locked(&mut doc, now_unix_s);

    let Some(idx) = doc.requests.iter().position(|r| r.request_id == request_id) else {
        if dirty {
            let _ = write_private_json(&pending_path, &doc);
        }
        return Ok(StorePollOutcome::Expired);
    };

    verify_worker_poll(
        &doc.requests[idx].worker_pubkey_b64,
        request_id,
        timestamp_s,
        sig_b64,
        now_unix_s,
    )?;

    let out = match doc.requests[idx].state {
        PairingDecisionState::Pending => StorePollOutcome::Pending,
        PairingDecisionState::Approved => match doc.requests[idx].sealed_credentials_b64.take() {
            Some(sealed) => {
                dirty = true;
                StorePollOutcome::Approved {
                    sealed_credentials_b64: sealed,
                }
            }
            None => StorePollOutcome::Expired,
        },
        PairingDecisionState::Rejected => StorePollOutcome::Rejected {
            reason: doc.requests[idx]
                .reject_reason
                .clone()
                .unwrap_or_else(|| "rejected_by_admin".to_string()),
        },
        PairingDecisionState::Expired => StorePollOutcome::Expired,
    };
    if dirty {
        let _ = write_private_json(&pending_path, &doc);
    }
    Ok(out)
}

pub fn load_approved_nodes(state_dir: &Path) -> BTreeMap<String, ApprovedPairedNode> {
    let _guard = store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let pdir = pairing_dir(state_dir);
    let approved_path = pdir.join("approved_nodes.json");
    let creds_path = pdir.join("credentials.json");
    let secrets_doc: PairedSecretsDoc = read_json_or_default(&creds_path);
    for (k, v) in &secrets_doc.secrets {
        register_paired_secret(k, v);
    }
    let approved_doc: ApprovedNodesDoc = read_json_or_default(&approved_path);
    for node in approved_doc.nodes.values() {
        crate::http_client::register_lan_endpoint_fingerprint(&node.url, &node.fingerprint);
    }
    approved_doc.nodes
}

pub fn save_worker_credentials(
    state_dir: &Path,
    creds: &WorkerPairedCredentials,
) -> Result<(), String> {
    let _guard = store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let path = pairing_dir(state_dir).join("worker_credentials.json");
    write_private_json(&path, creds)
}

pub fn load_worker_credentials(state_dir: &Path) -> Option<WorkerPairedCredentials> {
    let _guard = store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let path = pairing_dir(state_dir).join("worker_credentials.json");
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<WorkerPairedCredentials>(&text).ok()
}
