// crates/locaility-cli/src/cli/cli_node_join.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 M3 worker-side `locaility node join` CLI subcommand: coordinator
//! LAN discovery/resolution, temporary `_locaility-join._tcp.local.` mDNS
//! announcement with `TTL=0` goodbye, 6-digit SAS code display, and `0600`
//! credential polling.

use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::cli_install::prompt_line;
use crate::cli_kit::take_opt_val;
use crate::config::Config;
use crate::hardware;
use crate::lan::client_store::ClientCoordinatorStore;
use crate::lan::identity::{IdentityRole, NodeIdentity};
use crate::lan::net_ifaces::select_lan_interfaces;
use crate::lan::pairing::worker_join::{
    poll_worker_join_once, submit_worker_join_request, PollJoinStatus, UdpJoinMdnsSink,
    WorkerJoinMdnsGuard,
};
use crate::lan::resolver::{
    active_local_lan_ips, discover_candidates_with_mdns, parse_endpoint_socket_addr,
    CandidateHealth,
};
use crate::service::DEFAULT_NODE_PORT;

pub(super) fn load_local_cfg_or_default(state_dir: &Path) -> Config {
    let cfg_path = state_dir.join("config.json");
    if cfg_path.is_file() {
        Config::load(&cfg_path).unwrap_or_default()
    } else {
        Config::default()
    }
}

fn default_worker_name() -> String {
    std::env::var("LOCAILITY_NODE_ID")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .map(|s| {
            s.chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                .take(48)
                .collect::<String>()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "worker-lan".to_string())
}

fn detect_local_lan_host(explicit: Option<&str>) -> Option<String> {
    if let Some(h) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(h.to_string());
    }
    let ifaces = select_lan_interfaces(&[]);
    for iface in &ifaces {
        if let Some(v4) = iface.v4.first() {
            return Some(std::net::Ipv4Addr::from(*v4).to_string());
        }
    }
    for iface in &ifaces {
        if let Some(v6) = iface.v6.first() {
            return Some(format!("[{}]", std::net::Ipv6Addr::from(*v6)));
        }
    }
    None
}

async fn resolve_join_coordinator_async(
    state_dir: &Path,
    target_opt: Option<&str>,
    fp_opt: Option<&str>,
) -> Result<(SocketAddr, String), String> {
    let cfg = load_local_cfg_or_default(state_dir);
    let store = ClientCoordinatorStore::load_or_default(state_dir);

    if let Some(raw_t) = target_opt
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "auto")
    {
        if let Ok(addr) = parse_endpoint_socket_addr(raw_t) {
            let fp = fp_opt.unwrap_or("").trim().to_string();
            return Ok((addr, fp));
        }
        if let Some(pin) = store.find_trusted(raw_t) {
            if let Ok(addr) = parse_endpoint_socket_addr(&pin.url) {
                let fp = fp_opt
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| pin.fingerprint.clone());
                return Ok((addr, fp));
            }
        }
    }

    let candidates = discover_candidates_with_mdns(state_dir, &cfg, None, None, None, true).await;
    let chosen = if let Some(raw_t) = target_opt
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "auto")
    {
        candidates
            .iter()
            .find(|c| c.id == raw_t || c.name == raw_t || c.url == raw_t)
            .cloned()
    } else {
        let local_ips = active_local_lan_ips();
        candidates
            .iter()
            .filter(|c| {
                !c.is_local && c.protocol_compatible && c.health == CandidateHealth::Healthy
            })
            .min_by(|a, b| {
                b.trusted
                    .cmp(&a.trusted)
                    .then_with(|| {
                        let same_a = a.peer_ip.is_some_and(|ip| {
                            local_ips.iter().any(|l| match (ip, *l) {
                                (std::net::IpAddr::V4(x), std::net::IpAddr::V4(y)) => {
                                    x.octets()[..3] == y.octets()[..3]
                                }
                                _ => false,
                            })
                        });
                        let same_b = b.peer_ip.is_some_and(|ip| {
                            local_ips.iter().any(|l| match (ip, *l) {
                                (std::net::IpAddr::V4(x), std::net::IpAddr::V4(y)) => {
                                    x.octets()[..3] == y.octets()[..3]
                                }
                                _ => false,
                            })
                        });
                        same_b.cmp(&same_a)
                    })
                    .then_with(|| {
                        a.rtt_ms
                            .unwrap_or(u64::MAX)
                            .cmp(&b.rtt_ms.unwrap_or(u64::MAX))
                    })
                    .then_with(|| a.id.cmp(&b.id))
            })
            .cloned()
    };

    let Some(cand) = chosen else {
        return Err(
            "no LAN coordinator discovered; pass --coordinator lan://<host>:18769 --fingerprint sha256:..."
                .to_string(),
        );
    };
    let Ok(addr) = parse_endpoint_socket_addr(&cand.url) else {
        return Err("resolved coordinator endpoint is not a valid socket address".to_string());
    };
    let fp = fp_opt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(cand.fingerprint)
        .unwrap_or_default();
    Ok((addr, fp))
}

pub fn cmd_join(argv: &[String], state_dir: &Path) -> i32 {
    let mut coordinator_opt: Option<String> = None;
    let mut fingerprint_opt: Option<String> = None;
    let mut name_opt: Option<String> = None;
    let mut advertise_host: Option<String> = None;
    let mut port: u16 = DEFAULT_NODE_PORT;
    let mut timeout_s: u64 = 300;
    let mut once = false;
    let mut as_json = false;

    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        let res: Result<(), String> = (|| {
            match k {
                "--coordinator" => {
                    coordinator_opt = Some(take_opt_val(argv, &mut i, inline, k)?);
                }
                "--fingerprint" => {
                    fingerprint_opt = Some(take_opt_val(argv, &mut i, inline, k)?);
                }
                "--name" => name_opt = Some(take_opt_val(argv, &mut i, inline, k)?),
                "--advertise-host" => {
                    advertise_host = Some(take_opt_val(argv, &mut i, inline, k)?);
                }
                "--port" => {
                    port = take_opt_val(argv, &mut i, inline, k)?
                        .parse()
                        .map_err(|_| "--port must be a valid port".to_string())?;
                }
                "--timeout" => {
                    timeout_s = take_opt_val(argv, &mut i, inline, k)?
                        .parse()
                        .map_err(|_| "--timeout must be seconds".to_string())?;
                }
                "--once" => once = true,
                "--json" => as_json = true,
                "-h" | "--help" => {
                    println!(
                        "usage: locaility node join [--coordinator <id|url|auto>] [--fingerprint <sha256:...>] [--name <worker-name>] [--advertise-host <ip>] [--port 18770] [--timeout 300] [--once] [--json]"
                    );
                    return Err(String::new());
                }
                other => return Err(format!("unknown argument '{other}'")),
            }
            Ok(())
        })();
        match res {
            Ok(()) => {}
            Err(msg) if msg.is_empty() => return 0,
            Err(msg) => {
                eprintln!("locaility node join: {msg}");
                return 2;
            }
        }
        i += 1;
    }

    let worker_name = name_opt.unwrap_or_else(default_worker_name);
    let Some(host_str) = detect_local_lan_host(advertise_host.as_deref()) else {
        eprintln!(
            "locaility node join: could not determine local LAN IP; pass --advertise-host <lan-ip>"
        );
        return 2;
    };
    let worker_url = format!("lan://{host_str}:{port}");
    let hw_summary = match hardware::detect_info() {
        Ok(info) => json!({
            "os": info.os,
            "arch": info.arch,
            "cpu_count": info.cpu_count,
            "ram_gib": (info.ram_total_bytes as f64 / (1024.0 * 1024.0 * 1024.0) * 10.0).round() / 10.0,
            "gpu_count": info.gpus.len(),
            "profile": info.profile,
        }),
        Err(_) => json!({}),
    };

    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        eprintln!("locaility node join: failed to start async runtime");
        return 1;
    };

    rt.block_on(async move {
        let (coord_addr, mut expected_fp) = match resolve_join_coordinator_async(
            state_dir,
            coordinator_opt.as_deref(),
            fingerprint_opt.as_deref(),
        )
        .await
        {
            Ok(pair) => pair,
            Err(e) => {
                eprintln!("locaility node join: {e}");
                return 1;
            }
        };

        if expected_fp.is_empty() && !as_json && std::io::stdin().is_terminal() {
            let probe = crate::lan::transport::probe_lan_identity(coord_addr, 3.0).await;
            if let Ok(p) = probe {
                println!("Discovered coordinator at {coord_addr}:");
                println!("  coordinator_id : {}", p.id);
                println!("  fingerprint    : {}", p.fingerprint);
                let ans = prompt_line("Trust this coordinator fingerprint for pairing? [y/N]", "n");
                if !matches!(ans.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                    eprintln!("locaility node join: cancelled by operator");
                    return 1;
                }
                expected_fp = p.fingerprint;
            }
        }

        let ifaces = select_lan_interfaces(&[]);
        let mut mdns_guard = NodeIdentity::load_or_generate(state_dir, IdentityRole::Worker)
            .ok()
            .and_then(|wid| {
                UdpJoinMdnsSink::bind(ifaces.clone()).ok().and_then(|sink| {
                    let fqdn = format!("{worker_name}.local.");
                    WorkerJoinMdnsGuard::start(sink, &worker_name, &fqdn, port, wid, ifaces).ok()
                })
            });

        let session = match submit_worker_join_request(
            state_dir,
            coord_addr,
            &expected_fp,
            &worker_name,
            &worker_url,
            hw_summary,
        )
        .await
        {
            Ok(s) => s,
            Err(e) => {
                if let Some(ref mut g) = mdns_guard {
                    let _ = g.stop_with_goodbye();
                }
                eprintln!("locaility node join: {e}");
                return 1;
            }
        };

        if !as_json {
            println!("== Worker join request submitted (pending admin approval)");
            println!("  request_id            : {}", session.request_id);
            println!("  proposed_name         : {worker_name}");
            println!("  worker_url            : {worker_url}");
            println!("  worker_fingerprint    : {}", session.worker_fingerprint);
            println!(
                "  coordinator_fp        : {}",
                session.coordinator_fingerprint
            );
            println!("  6-digit pairing code  : {}", session.sas_code);
            println!("\nApprove on the coordinator CLI or Dashboard (/dashboard/nodes):");
            println!(
                "  locaility node approve {} --code {}",
                session.request_id, session.sas_code
            );
        }

        if once {
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "state": "pending",
                        "request_id": session.request_id,
                        "proposed_name": worker_name,
                        "worker_url": worker_url,
                        "sas_code": session.sas_code,
                        "worker_fingerprint": session.worker_fingerprint,
                        "coordinator_fingerprint": session.coordinator_fingerprint,
                    }))
                    .unwrap_or_default()
                );
            }
            if let Some(ref mut g) = mdns_guard {
                let _ = g.stop_with_goodbye();
            }
            return 0;
        }

        let deadline = Instant::now() + Duration::from_secs(timeout_s.clamp(5, 600));
        loop {
            if Instant::now() >= deadline {
                if let Some(ref mut g) = mdns_guard {
                    let _ = g.stop_with_goodbye();
                }
                eprintln!("locaility node join: pairing request timed out waiting for approval");
                return 1;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            match poll_worker_join_once(state_dir, coord_addr, &session).await {
                Ok(PollJoinStatus::Pending) => continue,
                Ok(PollJoinStatus::Approved(creds)) => {
                    if let Some(ref mut g) = mdns_guard {
                        let _ = g.stop_with_goodbye();
                    }
                    if as_json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "state": "approved",
                                "request_id": session.request_id,
                                "assigned_node_name": creds.node_id,
                                "require_signed": creds.require_signed,
                            }))
                            .unwrap_or_default()
                        );
                    } else {
                        println!(
                            "Approved and paired as '{}'! Credentials saved (mode 0600).",
                            creds.node_id
                        );
                    }
                    return 0;
                }
                Ok(PollJoinStatus::Rejected(reason)) => {
                    if let Some(ref mut g) = mdns_guard {
                        let _ = g.stop_with_goodbye();
                    }
                    eprintln!("locaility node join: request rejected ({reason})");
                    return 1;
                }
                Ok(PollJoinStatus::Expired) => {
                    if let Some(ref mut g) = mdns_guard {
                        let _ = g.stop_with_goodbye();
                    }
                    eprintln!("locaility node join: pairing request expired");
                    return 1;
                }
                Err(e) => {
                    if let Some(ref mut g) = mdns_guard {
                        let _ = g.stop_with_goodbye();
                    }
                    eprintln!("locaility node join: {e}");
                    return 1;
                }
            }
        }
    })
}
