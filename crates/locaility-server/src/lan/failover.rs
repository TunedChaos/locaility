// crates/locaility-server/src/lan/failover.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 M2: IP-roaming Ed25519 challenge verification, changed-key
//! blocking, and ordered trusted-only failover with 60s sticky cooldown and
//! HTTP 410 cancellation / mid-stream non-retry discipline.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::lan::client_store::{ClientCoordinatorStore, TrustedCoordinatorPin};
use crate::lan::resolver::parse_endpoint_socket_addr;
use crate::lan::transport::{
    client_request_encrypted_ex, probe_lan_identity, ERR_KEY_CHANGED, ERR_PRE_ACCEPT,
};

#[derive(Debug, Clone)]
pub struct FailoverOutcome {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Value,
    pub raw_bytes: Vec<u8>,
    pub served_by_id: String,
    pub failed_over: bool,
}

/// Verify that a coordinator advertised at `new_url` proves possession of the
/// exact pinned Ed25519 key for `coordinator_id` before updating its stored URL.
/// Blocks immediately with `coordinator_key_changed` if a different key is shown.
pub async fn verify_and_update_roaming_pin(
    store: &mut ClientCoordinatorStore,
    coordinator_id: &str,
    new_url: &str,
) -> Result<(), String> {
    let expected_fp = store
        .find_trusted(coordinator_id)
        .map(|p| p.fingerprint.clone())
        .ok_or_else(|| format!("coordinator '{coordinator_id}' is not in trusted pins"))?;
    let addr = parse_endpoint_socket_addr(new_url)?;
    let probe = probe_lan_identity(addr, 2.0).await?;
    if !probe.challenge_verified {
        return Err(format!(
            "coordinator_key_changed: coordinator '{coordinator_id}' at {new_url} failed Ed25519 challenge proof-of-possession"
        ));
    }
    if probe.fingerprint != expected_fp {
        return Err(format!(
            "coordinator_key_changed: coordinator '{coordinator_id}' at {new_url} presented a changed Ed25519 fingerprint; connection blocked until explicitly forgotten and re-pinned"
        ));
    }
    let clean_url = new_url.trim().trim_end_matches('/').to_string();
    if let Some(pin) = store.find_trusted_mut(coordinator_id) {
        pin.url = clean_url.clone();
    }
    if store
        .selected_id
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case(coordinator_id))
    {
        store.selected_url = Some(clean_url);
    }
    Ok(())
}

fn build_trusted_failover_chain(
    store: &mut ClientCoordinatorStore,
    now_unix_s: u64,
) -> Vec<TrustedCoordinatorPin> {
    // Expire sticky failover once failback_cooldown_s has elapsed.
    let cooldown = store.failback_cooldown_s;
    let sticky_active = match (store.sticky_target_id.as_deref(), store.sticky_since_unix_s) {
        (Some(id), Some(since)) if now_unix_s.saturating_sub(since) < cooldown => {
            Some(id.to_string())
        }
        _ => {
            store.sticky_target_id = None;
            store.sticky_since_unix_s = None;
            None
        }
    };

    let mut ordered_ids: Vec<String> = Vec::new();
    if let Some(ref sticky_id) = sticky_active {
        if store.find_trusted(sticky_id).is_some() {
            ordered_ids.push(sticky_id.clone());
        }
    }
    if let Some(primary) = store
        .selected_id
        .as_deref()
        .and_then(|id| store.find_trusted(id))
        .or_else(|| {
            store
                .selected_url
                .as_deref()
                .and_then(|u| store.find_trusted(u))
        })
        .or_else(|| store.trusted.first())
    {
        if !ordered_ids.iter().any(|x| x == &primary.id) {
            ordered_ids.push(primary.id.clone());
        }
    }
    for fb in &store.fallback_order {
        if let Some(pin) = store.find_trusted(fb) {
            if !ordered_ids.iter().any(|x| x == &pin.id) {
                ordered_ids.push(pin.id.clone());
            }
        }
    }

    ordered_ids
        .into_iter()
        .filter_map(|id| store.find_trusted(&id).cloned())
        .collect()
}

/// Execute an encrypted `locaility-lan-v1` request across the user's saved,
/// trusted coordinator chain:
/// - Never contacts untrusted discovered coordinators or cloud endpoints.
/// - Retries on the next trusted fallback ONLY on pre-accept transport/handshake
///   failure (`ERR_PRE_ACCEPT:`).
/// - Never retries HTTP `410` user cancellations (`prompt_cancelled_by_user`)
///   or requests that already transmitted their inner frame (`ERR_POST_SEND:`)
///   or started receiving a response.
/// - Applies `failback_cooldown_s` (`60s` default) before returning to primary.
pub async fn execute_encrypted_with_failover(
    store: &mut ClientCoordinatorStore,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: Option<&Value>,
    now_unix_s: u64,
) -> Result<FailoverOutcome, String> {
    let primary_id = store.selected_id.clone();
    let chain = build_trusted_failover_chain(store, now_unix_s);
    if chain.is_empty() {
        return Err(
            "no_trusted_coordinator_available: no trusted coordinator is configured; run `locaility coordinator select`"
                .to_string(),
        );
    }

    let mut errors: Vec<String> = Vec::new();
    for pin in &chain {
        let addr = match parse_endpoint_socket_addr(&pin.url) {
            Ok(a) => a,
            Err(e) => {
                errors.push(format!("{} ({}): {e}", pin.name, pin.url));
                continue;
            }
        };
        match client_request_encrypted_ex(addr, &pin.fingerprint, method, path, headers, body).await
        {
            Ok(out) => {
                let is_non_primary = primary_id
                    .as_deref()
                    .is_some_and(|pid| !pid.eq_ignore_ascii_case(&pin.id));
                if is_non_primary && store.sticky_target_id.as_deref() != Some(pin.id.as_str()) {
                    store.sticky_target_id = Some(pin.id.clone());
                    store.sticky_since_unix_s = Some(now_unix_s);
                }
                return Ok(FailoverOutcome {
                    status: out.status,
                    headers: out.headers,
                    body: out.body,
                    raw_bytes: out.raw_bytes,
                    served_by_id: pin.id.clone(),
                    failed_over: is_non_primary,
                });
            }
            Err(err) if err.starts_with(ERR_KEY_CHANGED) => {
                let clean = err.trim_start_matches(ERR_KEY_CHANGED).trim().to_string();
                return Err(clean);
            }
            Err(err) if err.starts_with(ERR_PRE_ACCEPT) => {
                let clean = err.trim_start_matches(ERR_PRE_ACCEPT).trim();
                errors.push(format!("{} ({}): {clean}", pin.name, pin.url));
                continue;
            }
            Err(err) => {
                // Request frame was already sent (`ERR_POST_SEND:`): never retry!
                return Err(err.trim_start_matches("ERR_POST_SEND:").trim().to_string());
            }
        }
    }

    Err(format!(
        "no_trusted_coordinator_available: all trusted coordinators unreachable ({})",
        errors.join("; ")
    ))
}
