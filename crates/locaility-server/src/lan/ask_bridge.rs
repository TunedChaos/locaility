// crates/locaility-server/src/lan/ask_bridge.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 M2: `llm-ask` bridge into the shared client coordinator resolver,
//! encrypted `locaility-lan-v1` transport with ordered trusted failover, and
//! opt-in interactive TTY coordinator picker when no local gateway is up.

use std::io::{self, IsTerminal};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::{HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;

use crate::cli_use;
use crate::config::Config;
use crate::http_client;
use crate::lan::client_store::{
    ClientCoordinatorStore, SelectionMode, TrustMode, TrustedCoordinatorPin,
};
use crate::lan::failover::execute_encrypted_with_failover;
use crate::lan::resolver::{
    active_local_lan_ips, discover_all_candidates, pick_nearest_healthy, resolve_effective_target,
    ResolveInputs, ResolvedTargetKind,
};

fn now_unix_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Returns `true` when the effective coordinator target is a remote coordinator
/// (so `llm-ask` skips local `NativeRuntime` slot loading and routes over the
/// remote coordinator transport without starting or rebinding any local daemon).
pub fn is_remote_coordinator_active(
    state_dir: &Path,
    cfg: &Config,
    cli_coordinator: Option<&str>,
    cli_fingerprint: Option<&str>,
) -> Result<bool, String> {
    let store = ClientCoordinatorStore::load_or_default(state_dir);
    let local_url = format!("http://{}:{}", cfg.gateway.host, cfg.gateway.port);
    let env_url = std::env::var("LOCAILITY_GATEWAY_URL").ok();
    let resolved = resolve_effective_target(&ResolveInputs {
        cli_coordinator,
        cli_fingerprint,
        env_gateway_url: env_url.as_deref(),
        store: &store,
        local_gateway_url: &local_url,
    })?;
    Ok(matches!(
        resolved.kind,
        ResolvedTargetKind::RemotePinned
            | ResolvedTargetKind::RemotePlaintextConsented
            | ResolvedTargetKind::Auto
    ))
}

/// When no `client_coordinator.json` exists, local gateway is down, no
/// `LOCAILITY_GATEWAY_URL` or `--coordinator` override is set, and both stdin
/// and stderr are interactive TTYs, offer discovered LAN coordinators without
/// affecting non-interactive scripts or upgrades.
pub async fn maybe_offer_interactive_picker(state_dir: &Path, cfg: &Config) -> bool {
    if ClientCoordinatorStore::store_path(state_dir).is_file() {
        return false;
    }
    if std::env::var_os("LOCAILITY_GATEWAY_URL").is_some() {
        return false;
    }
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return false;
    }
    if cli_use::gateway_is_up(cfg).await || !cfg.models.is_empty() {
        return false;
    }
    let candidates = discover_all_candidates(state_dir, cfg, None, None, None).await;
    let remotes: Vec<_> = candidates
        .iter()
        .filter(|c| !c.is_local && c.protocol_compatible && c.fingerprint.is_some())
        .collect();
    if remotes.is_empty() {
        return false;
    }
    eprintln!("No local gateway is running. Discovered LAN coordinator(s):");
    for (idx, c) in remotes.iter().enumerate() {
        eprintln!(
            "  [{}] {} ({}) fp={}",
            idx + 1,
            c.name,
            c.url,
            c.fingerprint.as_deref().unwrap_or("-")
        );
    }
    let ans = crate::cli_install::prompt_line(
        "Enter number to trust (TOFU) and save, or press Enter to keep local default",
        "",
    );
    let Ok(choice) = ans.trim().parse::<usize>() else {
        return false;
    };
    if choice == 0 || choice > remotes.len() {
        return false;
    }
    let picked = remotes[choice - 1];
    let mut store = ClientCoordinatorStore::load_or_default(state_dir);
    store.mode = SelectionMode::Manual;
    store.selected_id = Some(picked.id.clone());
    store.selected_url = Some(picked.url.clone());
    store.upsert_trusted(TrustedCoordinatorPin {
        id: picked.id.clone(),
        name: picked.name.clone(),
        url: picked.url.clone(),
        fingerprint: picked.fingerprint.clone().unwrap_or_default(),
        trust_mode: TrustMode::Tofu,
        allow_plaintext: false,
        source: picked.source.clone(),
        pinned_at: crate::clock::utc_now_iso(),
    });
    store.save(state_dir).is_ok()
}

/// Dispatch a `/v1/chat/completions` call through the shared coordinator
/// resolver when a remote coordinator is active. Returns `None` when the local
/// gateway / local runtime path should handle the request normally.
pub async fn maybe_post_remote_chat(
    state_dir: &Path,
    cfg: &Config,
    cli_coordinator: Option<&str>,
    cli_fingerprint: Option<&str>,
    headers: &[(&str, String)],
    body: &Value,
    timeout_s: f64,
) -> Option<Result<(u16, Value, HeaderMap), String>> {
    let mut store = ClientCoordinatorStore::load_or_default(state_dir);
    let local_url = format!("http://{}:{}", cfg.gateway.host, cfg.gateway.port);
    let env_url = std::env::var("LOCAILITY_GATEWAY_URL").ok();
    let resolved = match resolve_effective_target(&ResolveInputs {
        cli_coordinator,
        cli_fingerprint,
        env_gateway_url: env_url.as_deref(),
        store: &store,
        local_gateway_url: &local_url,
    }) {
        Ok(r) => r,
        Err(e) => return Some(Err(e)),
    };

    match resolved.kind {
        ResolvedTargetKind::Local => None,
        ResolvedTargetKind::RemotePlaintextConsented => {
            let url = format!("{}/v1/chat/completions", resolved.url.trim_end_matches('/'));
            Some(post_direct_chat_json(&url, headers, body, timeout_s).await)
        }
        ResolvedTargetKind::Auto => {
            let candidates = discover_all_candidates(state_dir, cfg, None, None, None).await;
            let local_ips = active_local_lan_ips();
            let Some(best) = pick_nearest_healthy(&candidates, &local_ips) else {
                return Some(Err(
                    "no_trusted_coordinator_available: no healthy trusted coordinator found in auto mode"
                        .to_string(),
                ));
            };
            if best.is_local {
                return None;
            }
            let mut auto_store = store.clone();
            auto_store.selected_id = Some(best.id.clone());
            auto_store.selected_url = Some(best.url.clone());
            Some(run_lan_failover_chat(&mut auto_store, state_dir, false, headers, body).await)
        }
        ResolvedTargetKind::RemotePinned => {
            if resolved.url.starts_with("https://") && resolved.fingerprint.is_none() {
                let url = format!("{}/v1/chat/completions", resolved.url.trim_end_matches('/'));
                return Some(post_direct_chat_json(&url, headers, body, timeout_s).await);
            }
            let persist_sticky = resolved.source == "saved_manual";
            if !persist_sticky {
                if let Some(fp) = resolved.fingerprint.clone() {
                    let temp_id = resolved
                        .id
                        .clone()
                        .unwrap_or_else(|| "ephemeral-cli-pin".to_string());
                    store.selected_id = Some(temp_id.clone());
                    store.selected_url = Some(resolved.url.clone());
                    store.upsert_trusted(TrustedCoordinatorPin {
                        id: temp_id,
                        name: "cli-override".to_string(),
                        url: resolved.url,
                        fingerprint: fp,
                        trust_mode: TrustMode::Pinned,
                        allow_plaintext: false,
                        source: "cli_flag".to_string(),
                        pinned_at: String::new(),
                    });
                }
            }
            Some(run_lan_failover_chat(&mut store, state_dir, persist_sticky, headers, body).await)
        }
    }
}

async fn run_lan_failover_chat(
    store: &mut ClientCoordinatorStore,
    state_dir: &Path,
    persist_sticky: bool,
    headers: &[(&str, String)],
    body: &Value,
) -> Result<(u16, Value, HeaderMap), String> {
    let prev_sticky = store.sticky_target_id.clone();
    let out = execute_encrypted_with_failover(
        store,
        "POST",
        "/v1/chat/completions",
        headers,
        Some(body),
        now_unix_s(),
    )
    .await?;
    if persist_sticky && store.sticky_target_id != prev_sticky {
        let _ = store.save(state_dir);
    }
    let mut hmap = HeaderMap::new();
    for (k, v) in &out.headers {
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            hmap.insert(hn, hv);
        }
    }
    Ok((out.status, out.body, hmap))
}

async fn post_direct_chat_json(
    url: &str,
    headers: &[(&str, String)],
    body: &Value,
    timeout_s: f64,
) -> Result<(u16, Value, HeaderMap), String> {
    let mut non_stream = body.clone();
    if let Some(obj) = non_stream.as_object_mut() {
        obj.insert("stream".to_string(), Value::Bool(false));
        obj.remove("stream_options");
    }
    let payload = serde_json::to_vec(&non_stream).unwrap_or_default();
    http_client::http_json_bytes_with_headers("POST", url, headers, payload, timeout_s).await
}
