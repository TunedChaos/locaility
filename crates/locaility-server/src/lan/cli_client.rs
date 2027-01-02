// crates/locaility-server/src/lan/cli_client.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 M2: `locaility coordinator` client discovery, selection, forget,
//! `print-dns`, and `print-it-config` CLI subcommands.

use std::io::{self, IsTerminal};
use std::path::Path;

use serde_json::{json, Value};

use crate::cli_kit::take_opt_val;
use crate::config::Config;
#[allow(unused_imports)]
pub use crate::lan::cli_it_render::{
    cmd_print_dns, cmd_print_it_config, render_it_config_document, render_unicast_dns_records,
};
use crate::lan::client_store::{
    ClientCoordinatorStore, SelectionMode, TrustMode, TrustedCoordinatorPin,
};
use crate::lan::resolver::{
    active_local_lan_ips, discover_all_candidates, discover_candidates_with_mdns,
    extract_url_host_port, is_loopback_url, parse_endpoint_socket_addr, pick_nearest_healthy,
    CoordinatorCandidate,
};
use crate::lan::transport::probe_lan_identity;

fn run_async<F: std::future::Future>(fut: F) -> F::Output {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        tokio::task::block_in_place(|| handle.block_on(fut))
    } else {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime")
            .block_on(fut)
    }
}

pub fn cmd_list(argv: &[String], state_dir: &Path) -> i32 {
    let mut domain: Option<String> = None;
    let mut cfg_file: Option<String> = None;
    let mut cfg_url: Option<String> = None;
    let mut as_json = false;
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--domain" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => domain = Some(v),
                Err(e) => {
                    eprintln!("locaility coordinator list: {e}");
                    return 2;
                }
            },
            "--config-file" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => cfg_file = Some(v),
                Err(e) => {
                    eprintln!("locaility coordinator list: {e}");
                    return 2;
                }
            },
            "--config-url" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => cfg_url = Some(v),
                Err(e) => {
                    eprintln!("locaility coordinator list: {e}");
                    return 2;
                }
            },
            "--json" => {
                as_json = true;
            }
            other => {
                eprintln!("locaility coordinator list: unknown argument '{other}'");
                return 2;
            }
        }
        i += 1;
    }

    let cfg = Config::load(&state_dir.join("config.json")).unwrap_or_default();
    let store = ClientCoordinatorStore::load_or_default(state_dir);
    let candidates = run_async(discover_candidates_with_mdns(
        state_dir,
        &cfg,
        domain.as_deref(),
        cfg_file.as_deref(),
        cfg_url.as_deref(),
        true,
    ));
    let local_ips = active_local_lan_ips();
    let nearest_id = pick_nearest_healthy(&candidates, &local_ips).map(|c| c.id.clone());

    if as_json {
        let rows: Vec<Value> = candidates
            .iter()
            .map(|c| candidate_to_json(c, &store, nearest_id.as_deref()))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "mode": store.mode.as_str(),
                "selected_id": store.selected_id,
                "selected_url": store.selected_url,
                "nearest_healthy_id": nearest_id,
                "fallback_order": store.fallback_order,
                "coordinators": rows,
            }))
            .unwrap_or_default()
        );
        return 0;
    }

    println!("Discovered coordinators ({}):", candidates.len());
    for c in &candidates {
        let badge = c.trust_badge(&store);
        let rtt = c
            .rtt_ms
            .map(|ms| format!("{ms}ms"))
            .unwrap_or_else(|| "-".to_string());
        let fp = c.fingerprint.as_deref().unwrap_or("-");
        let near = if nearest_id.as_deref() == Some(c.id.as_str()) {
            " [nearest-healthy]"
        } else {
            ""
        };
        println!(
            "  - {} ({}) url={} ver={} role={} src={} health={:?} rtt={} trust={} fp={}{}",
            c.name, c.id, c.url, c.version, c.role, c.source, c.health, rtt, badge, fp, near
        );
    }
    0
}

pub fn candidate_to_json(
    c: &CoordinatorCandidate,
    store: &ClientCoordinatorStore,
    nearest_id: Option<&str>,
) -> Value {
    json!({
        "id": c.id,
        "name": c.name,
        "url": c.url,
        "version": c.version,
        "role": c.role,
        "source": c.source,
        "health": c.health,
        "rtt_ms": c.rtt_ms,
        "fingerprint": c.fingerprint,
        "trust_status": c.trust_badge(store),
        "trusted": c.trusted,
        "is_local": c.is_local,
        "protocol_compatible": c.protocol_compatible,
        "queued": c.queued,
        "running": c.running,
        "nearest_healthy": nearest_id == Some(c.id.as_str()),
    })
}

pub fn cmd_select(argv: &[String], state_dir: &Path) -> i32 {
    if argv.is_empty() {
        eprintln!("locaility coordinator select: target (<local|auto|URL|ID|NAME>) is required");
        return 2;
    }
    let target = argv[0].trim();
    let mut fingerprint: Option<String> = None;
    let mut fallbacks: Vec<String> = Vec::new();
    let mut allow_plaintext = false;
    let mut domain: Option<String> = None;
    let mut cfg_file: Option<String> = None;
    let mut cfg_url: Option<String> = None;
    let mut yes = false;
    let mut as_json = false;
    let mut i = 1;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--fingerprint" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => fingerprint = Some(v),
                Err(e) => {
                    eprintln!("locaility coordinator select: {e}");
                    return 2;
                }
            },
            "--fallback" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => fallbacks.push(v),
                Err(e) => {
                    eprintln!("locaility coordinator select: {e}");
                    return 2;
                }
            },
            "--domain" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => domain = Some(v),
                Err(e) => {
                    eprintln!("locaility coordinator select: {e}");
                    return 2;
                }
            },
            "--config-file" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => cfg_file = Some(v),
                Err(e) => {
                    eprintln!("locaility coordinator select: {e}");
                    return 2;
                }
            },
            "--config-url" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => cfg_url = Some(v),
                Err(e) => {
                    eprintln!("locaility coordinator select: {e}");
                    return 2;
                }
            },
            "--allow-plaintext" => {
                allow_plaintext = true;
            }
            "--yes" | "-y" => {
                yes = true;
            }
            "--json" => {
                as_json = true;
            }
            other => {
                eprintln!("locaility coordinator select: unknown argument '{other}'");
                return 2;
            }
        }
        i += 1;
    }

    let mut store = ClientCoordinatorStore::load_or_default(state_dir);
    if let Some(d) = domain.clone() {
        store.dns_domain = Some(d);
    }
    if let Some(f) = cfg_file.clone() {
        store.it_config_file = Some(f);
    }
    if let Some(u) = cfg_url.clone() {
        store.it_config_url = Some(u);
    }

    if target.eq_ignore_ascii_case("local") {
        store.mode = SelectionMode::Local;
        store.selected_id = None;
        store.selected_url = None;
        if !fallbacks.is_empty() {
            store.fallback_order = fallbacks;
        }
        if let Err(e) = store.save(state_dir) {
            eprintln!("locaility coordinator select: {e}");
            return 1;
        }
        emit_select_result(as_json, &store, "selected local gateway");
        return 0;
    }

    if target.eq_ignore_ascii_case("auto") {
        if store.trusted.is_empty() {
            let cfg = Config::load(&state_dir.join("config.json")).unwrap_or_default();
            let candidates = run_async(discover_all_candidates(
                state_dir,
                &cfg,
                domain.as_deref(),
                cfg_file.as_deref(),
                cfg_url.as_deref(),
            ));
            let remote_untrusted: Vec<&CoordinatorCandidate> = candidates
                .iter()
                .filter(|c| !c.is_local && !c.trusted && c.fingerprint.is_some())
                .collect();
            if let Some(first) = remote_untrusted.first() {
                let fp = first.fingerprint.as_deref().unwrap_or("");
                if !confirm_tofu_or_pin(
                    &first.name,
                    &first.url,
                    fp,
                    fingerprint.as_deref(),
                    store.require_pinned,
                    yes,
                ) {
                    return 2;
                }
                store.upsert_trusted(TrustedCoordinatorPin {
                    id: first.id.clone(),
                    name: first.name.clone(),
                    url: first.url.clone(),
                    fingerprint: fp.to_string(),
                    trust_mode: if fingerprint.is_some() {
                        TrustMode::Pinned
                    } else {
                        TrustMode::Tofu
                    },
                    allow_plaintext: false,
                    source: first.source.clone(),
                    pinned_at: crate::clock::utc_now_iso(),
                });
            }
        }
        store.mode = SelectionMode::Auto;
        store.selected_id = None;
        store.selected_url = None;
        if !fallbacks.is_empty() {
            store.fallback_order = fallbacks;
        }
        if let Err(e) = store.save(state_dir) {
            eprintln!("locaility coordinator select: {e}");
            return 1;
        }
        emit_select_result(
            as_json,
            &store,
            "selected automatic nearest-healthy coordinator mode",
        );
        return 0;
    }

    // Check already-trusted pins first, then discovered candidates, then manual URL.
    let cfg = Config::load(&state_dir.join("config.json")).unwrap_or_default();
    let candidates = run_async(discover_candidates_with_mdns(
        state_dir,
        &cfg,
        domain.as_deref(),
        cfg_file.as_deref(),
        cfg_url.as_deref(),
        true,
    ));
    let matched_cand = candidates.iter().find(|c| {
        !c.is_local
            && (c.id.eq_ignore_ascii_case(target)
                || c.name.eq_ignore_ascii_case(target)
                || c.url
                    .trim_end_matches('/')
                    .eq_ignore_ascii_case(target.trim_end_matches('/')))
    });

    let (pin_id, pin_name, pin_url, live_fp, src) = if let Some(c) = matched_cand {
        (
            c.id.clone(),
            c.name.clone(),
            c.url.clone(),
            c.fingerprint.clone(),
            c.source.clone(),
        )
    } else {
        let Some((scheme, _h, _p)) = extract_url_host_port(target) else {
            eprintln!("locaility coordinator select: coordinator '{target}' not found");
            return 2;
        };
        if scheme == "http" && !is_loopback_url(target) && !allow_plaintext {
            eprintln!(
                "locaility coordinator select: refusing plaintext http:// coordinator beyond loopback without --allow-plaintext"
            );
            return 2;
        }
        let normalized_url = if target.contains("://") {
            target.to_string()
        } else {
            format!("lan://{target}")
        };
        let probed = parse_endpoint_socket_addr(&normalized_url)
            .ok()
            .and_then(|addr| run_async(probe_lan_identity(addr, 2.0)).ok());
        let fp = probed
            .as_ref()
            .filter(|p| p.challenge_verified)
            .map(|p| p.fingerprint.clone())
            .or_else(|| fingerprint.clone());
        let id = probed
            .as_ref()
            .map(|p| p.id.clone())
            .or_else(|| {
                fp.as_ref()
                    .filter(|s| s.starts_with("sha256:") && s.len() == 71)
                    .map(|s| s["sha256:".len()..][..32].to_string())
            })
            .unwrap_or_else(|| normalized_url.clone());
        (
            id,
            "remote-coordinator".to_string(),
            normalized_url,
            fp,
            "manual".to_string(),
        )
    };

    // Changed-key guard against existing saved pin!
    let has_changed_key = store
        .find_trusted(&pin_id)
        .or_else(|| store.find_trusted(&pin_url))
        .is_some_and(|existing| {
            !existing.fingerprint.is_empty()
                && live_fp
                    .as_deref()
                    .is_some_and(|lfp| lfp != existing.fingerprint)
        });
    if has_changed_key {
        eprintln!(
            "locaility coordinator select: SECURITY ERROR [coordinator_key_changed]: coordinator at '{pin_url}' presented a changed Ed25519 public key; run `locaility coordinator forget` first if the key rotation was intentional"
        );
        return 1;
    }

    let final_fp = if allow_plaintext && live_fp.is_none() {
        String::new()
    } else {
        let Some(fp) = live_fp.or_else(|| fingerprint.clone()) else {
            eprintln!(
                "locaility coordinator select: could not verify Ed25519 identity at '{pin_url}'; pass --fingerprint sha256:<64-hex>"
            );
            return 2;
        };
        if store.find_trusted(&pin_id).is_none()
            && !confirm_tofu_or_pin(
                &pin_name,
                &pin_url,
                &fp,
                fingerprint.as_deref(),
                store.require_pinned,
                yes,
            )
        {
            return 2;
        }
        fp
    };

    let trust_mode = if allow_plaintext {
        TrustMode::PlaintextConsent
    } else if fingerprint.is_some() {
        TrustMode::Pinned
    } else {
        TrustMode::Tofu
    };
    store.upsert_trusted(TrustedCoordinatorPin {
        id: pin_id.clone(),
        name: pin_name.clone(),
        url: pin_url.clone(),
        fingerprint: final_fp,
        trust_mode,
        allow_plaintext,
        source: src,
        pinned_at: crate::clock::utc_now_iso(),
    });
    store.mode = SelectionMode::Manual;
    store.selected_id = Some(pin_id);
    store.selected_url = Some(pin_url);
    if !fallbacks.is_empty() {
        store.fallback_order = fallbacks;
    }
    if let Err(e) = store.save(state_dir) {
        eprintln!("locaility coordinator select: {e}");
        return 1;
    }
    emit_select_result(
        as_json,
        &store,
        &format!("selected coordinator '{pin_name}'"),
    );
    0
}

fn confirm_tofu_or_pin(
    name: &str,
    url: &str,
    actual_fp: &str,
    expected_fp: Option<&str>,
    require_pinned: bool,
    yes: bool,
) -> bool {
    if let Some(exp) = expected_fp.map(str::trim).filter(|s| !s.is_empty()) {
        if exp != actual_fp {
            eprintln!(
                "locaility coordinator select: fingerprint mismatch for '{name}' ({url}): expected {exp}, got {actual_fp}"
            );
            return false;
        }
        return true;
    }
    if require_pinned {
        eprintln!(
            "locaility coordinator select: IT policy requires pre-pinned fingerprints (--fingerprint {actual_fp}); trust-on-first-use is disabled"
        );
        return false;
    }
    eprintln!(
        "Coordinator '{name}' ({url}) fingerprint:\n  {actual_fp}\nNote: Trust-on-first-use (TOFU) trusts the key observed on this first connection without out-of-band verification. Compare this fingerprint with `locaility coordinator identity` on the coordinator for full assurance."
    );
    if yes {
        return true;
    }
    if !io::stdin().is_terminal() {
        eprintln!(
            "locaility coordinator select: non-interactive session cannot approve TOFU silently; pass --fingerprint {actual_fp} (recommended) or --yes"
        );
        return false;
    }
    let ans =
        crate::cli_install::prompt_line("Trust and pin this coordinator fingerprint? [y/N]", "n");
    matches!(ans.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn emit_select_result(as_json: bool, store: &ClientCoordinatorStore, msg: &str) {
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "message": msg,
                "mode": store.mode.as_str(),
                "selected_id": store.selected_id,
                "selected_url": store.selected_url,
                "fallback_order": store.fallback_order,
            }))
            .unwrap_or_default()
        );
    } else {
        println!("locaility coordinator: {msg}");
    }
}

pub fn cmd_forget(argv: &[String], state_dir: &Path) -> i32 {
    let mut all = false;
    let mut as_json = false;
    let mut target: Option<String> = None;
    for arg in argv {
        match arg.as_str() {
            "--all" => all = true,
            "--json" => as_json = true,
            s if !s.starts_with('-') && target.is_none() => target = Some(s.to_string()),
            other => {
                eprintln!("locaility coordinator forget: unexpected argument '{other}'");
                return 2;
            }
        }
    }
    let mut store = ClientCoordinatorStore::load_or_default(state_dir);
    let removed = if all {
        store.forget_all();
        true
    } else if let Some(ref t) = target {
        store.forget(t)
    } else {
        eprintln!("locaility coordinator forget: specify <ID|URL|NAME> or --all");
        return 2;
    };
    if !removed {
        eprintln!("locaility coordinator forget: no matching trusted coordinator found");
        return 1;
    }
    if let Err(e) = store.save(state_dir) {
        eprintln!("locaility coordinator forget: {e}");
        return 1;
    }
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "mode": store.mode.as_str(),
                "trusted_remaining": store.trusted.len(),
            }))
            .unwrap_or_default()
        );
    } else {
        println!(
            "locaility coordinator: forgotten; active mode is now {}",
            store.mode.as_str()
        );
    }
    0
}
