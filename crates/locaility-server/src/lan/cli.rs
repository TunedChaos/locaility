// crates/locaility-server/src/lan/cli.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `locaility coordinator` CLI subcommands for Milestone 1: coordinator
//! identity inspection, LAN advertising status, and opt-in mDNS/LAN listener
//! enablement with loopback confirmation safety.

use std::io::{self, IsTerminal};
use std::path::Path;

use serde_json::{json, Value};

use crate::cli_kit::{load_config_json, take_opt_val};
use crate::config::is_loopback_host;
use crate::kit;
use crate::lan::dns_wire::sanitize_display_text;
use crate::lan::identity::{IdentityRole, NodeIdentity};
use crate::lan::mdns::should_advertise_coordinator;
use crate::lan::{DEFAULT_LAN_PORT, SERVICE_COORDINATOR, TRANSPORT_PROTO_AEAD};
use crate::schema::stamp_config_schema_version;
use crate::setup::enforce::networked_nodes_enabled;
use crate::version::backup_config;

const USAGE: &str = "usage: locaility coordinator <command> [options]

Commands:
  status [--json]                     show coordinator identity, LAN listener, mDNS, and client selection
  identity [--json]                   show or initialize coordinator Ed25519 identity and fingerprint
  list [opts]                         discover coordinators via mDNS, DNS SRV/TXT, and IT config
  select <local|auto|URL|ID|NAME>     select and pin a coordinator (with optional --fallback list)
  forget [<ID|URL|NAME>|--all]        remove saved coordinator pin(s) and reset selection if active
  advertise <on|off|status> [opts]    enable, disable, or inspect _locaility._tcp.local. mDNS advertising
  print-dns --domain DOMAIN [opts]    print copyable unicast DNS SRV/TXT records for IT administrators
  print-it-config [opts]              print copyable IT coordinator JSON document

Options:
  --domain DOMAIN           unicast DNS SRV domain (_locaility._tcp.<domain>)
  --config-file PATH        IT-provided coordinator JSON file
  --config-url HTTPS_URL    IT-provided coordinator HTTPS JSON URL (<= 64 KiB, 5s timeout)
  --fingerprint SHA256      expected coordinator Ed25519 fingerprint (sha256:<64-hex>)
  --fallback ID_OR_URL      trusted fallback coordinator in priority order (repeatable)
  --allow-plaintext         explicit per-connection consent for plaintext http:// beyond loopback
  --host HOST               LAN listener bind address or print-dns target host
  --port PORT               LAN listener TCP port (default: 18769)
  --name NAME               sanitized display name advertised in DNS-SD TXT (<= 63 chars)
  --advertise-host FQDN     explicit SRV host target (for example coordinator.example.local)
  --interface IFACE         restrict mDNS advertising to named LAN interface (repeatable)
  --enable-lan-listener     confirm opening the authenticated encrypted LAN listener
  --require-pinned          require pre-pinned fingerprints in print-it-config (default)
  --yes                     non-interactive confirmation
  --json                    emit structured JSON output";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdvertiseOutcome {
    pub applied: bool,
    pub needs_confirmation: bool,
    pub message: String,
}

#[derive(Default)]
struct AdvertiseOverrides {
    host: Option<String>,
    port: Option<u16>,
    display_name: Option<String>,
    advertise_host: Option<String>,
    interfaces: Vec<String>,
}

/// Enable coordinator LAN advertising, enforcing explicit confirmation whenever
/// `gateway.host` is loopback and `gateway.lan.enabled` is not yet enabled.
#[cfg(test)]
pub fn advertise_on(gateway_host: &str, confirmed: bool, state_dir: &Path) -> AdvertiseOutcome {
    advertise_on_with_overrides(
        gateway_host,
        confirmed,
        state_dir,
        &AdvertiseOverrides::default(),
    )
}

fn advertise_on_with_overrides(
    gateway_host: &str,
    confirmed: bool,
    state_dir: &Path,
    overrides: &AdvertiseOverrides,
) -> AdvertiseOutcome {
    let mut cfg = load_config_json(state_dir);
    if cfg
        .pointer("/setup/machine_role")
        .and_then(Value::as_str)
        .is_some_and(|r| r.eq_ignore_ascii_case("worker"))
    {
        return AdvertiseOutcome {
            applied: false,
            needs_confirmation: false,
            message: "worker-only installs cannot advertise a coordinator service".to_string(),
        };
    }

    let lan_already_enabled = cfg
        .pointer("/gateway/lan/enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if is_loopback_host(gateway_host) && !lan_already_enabled && !confirmed {
        return AdvertiseOutcome {
            applied: false,
            needs_confirmation: true,
            message: format!(
                "gateway admin is bound to loopback ({gateway_host}); pass --yes or --enable-lan-listener to create an authenticated encrypted LAN listener (local admin stays on loopback)"
            ),
        };
    }

    let identity = match NodeIdentity::load_or_generate(state_dir, IdentityRole::Coordinator) {
        Ok(id) => id,
        Err(e) => {
            return AdvertiseOutcome {
                applied: false,
                needs_confirmation: false,
                message: format!("failed to initialize coordinator identity: {e}"),
            };
        }
    };

    let _ = backup_config(state_dir);
    if !cfg.is_object() {
        cfg = json!({});
    }
    let root = cfg.as_object_mut().expect("object");
    let gw = root
        .entry("gateway")
        .or_insert_with(|| json!({}))
        .as_object_mut();
    let Some(gw_obj) = gw else {
        return AdvertiseOutcome {
            applied: false,
            needs_confirmation: false,
            message: "config.json 'gateway' field is not an object".to_string(),
        };
    };
    gw_obj.entry("host").or_insert_with(|| json!("127.0.0.1"));
    gw_obj.entry("port").or_insert_with(|| json!(18765));

    let lan_val = gw_obj.entry("lan").or_insert_with(|| json!({}));
    if !lan_val.is_object() {
        *lan_val = json!({});
    }
    let lan_obj = lan_val.as_object_mut().expect("lan object");
    lan_obj.insert("enabled".to_string(), json!(true));
    lan_obj.insert("advertise".to_string(), json!(true));
    let bind_host = overrides
        .host
        .clone()
        .or_else(|| {
            lan_obj
                .get("host")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "0.0.0.0".to_string());
    let bind_port = overrides
        .port
        .or_else(|| {
            lan_obj
                .get("port")
                .and_then(Value::as_u64)
                .and_then(|p| u16::try_from(p).ok())
        })
        .unwrap_or(DEFAULT_LAN_PORT);
    lan_obj.insert("host".to_string(), json!(bind_host));
    lan_obj.insert("port".to_string(), json!(bind_port));
    if let Some(name) = &overrides.display_name {
        lan_obj.insert(
            "display_name".to_string(),
            json!(sanitize_display_text(name)),
        );
    }
    if let Some(fqdn) = &overrides.advertise_host {
        lan_obj.insert("advertise_host".to_string(), json!(fqdn.trim()));
    }
    if !overrides.interfaces.is_empty() {
        lan_obj.insert("interfaces".to_string(), json!(overrides.interfaces));
    }

    let prefs_val = root.entry("preferences").or_insert_with(|| json!({}));
    if !prefs_val.is_object() {
        *prefs_val = json!({});
    }
    if let Some(p_obj) = prefs_val.as_object_mut() {
        p_obj
            .entry("networked_nodes")
            .or_insert_with(|| json!("on"));
    }

    stamp_config_schema_version(&mut cfg);
    let rendered = serde_json::to_string_pretty(&cfg).unwrap_or_default();
    if let Err(e) = kit::atomic_write(&state_dir.join("config.json"), rendered.as_bytes(), None) {
        return AdvertiseOutcome {
            applied: false,
            needs_confirmation: false,
            message: format!("cannot write config.json: {e}"),
        };
    }

    AdvertiseOutcome {
        applied: true,
        needs_confirmation: false,
        message: format!(
            "enabled {SERVICE_COORDINATOR} advertising on {bind_host}:{bind_port} (id={}, fingerprint={})",
            identity.id(),
            identity.fingerprint()
        ),
    }
}

fn advertise_off(state_dir: &Path) -> Result<String, String> {
    let mut cfg = load_config_json(state_dir);
    let _ = backup_config(state_dir);
    if !cfg.is_object() {
        cfg = json!({});
    }
    if let Some(gw) = cfg.as_object_mut().and_then(|r| {
        r.entry("gateway")
            .or_insert_with(|| json!({}))
            .as_object_mut()
    }) {
        let lan = gw.entry("lan").or_insert_with(|| json!({}));
        if !lan.is_object() {
            *lan = json!({});
        }
        if let Some(lan_obj) = lan.as_object_mut() {
            lan_obj.insert("advertise".to_string(), json!(false));
            lan_obj.insert("enabled".to_string(), json!(false));
        }
    }
    stamp_config_schema_version(&mut cfg);
    let rendered = serde_json::to_string_pretty(&cfg).unwrap_or_default();
    kit::atomic_write(&state_dir.join("config.json"), rendered.as_bytes(), None)?;
    Ok("disabled coordinator LAN advertising and closed LAN listener config".to_string())
}

pub(crate) fn build_status_json(state_dir: &Path) -> Result<Value, String> {
    let store = crate::lan::client_store::ClientCoordinatorStore::load_or_default(state_dir);
    let cfg = load_config_json(state_dir);
    let identity = NodeIdentity::load_or_generate(state_dir, IdentityRole::Coordinator)?;
    let gw_host = cfg
        .pointer("/gateway/host")
        .and_then(Value::as_str)
        .unwrap_or("127.0.0.1");
    let gw_port = cfg
        .pointer("/gateway/port")
        .and_then(Value::as_u64)
        .unwrap_or(18765);
    let lan_enabled = cfg
        .pointer("/gateway/lan/enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let advertise_cfg = cfg
        .pointer("/gateway/lan/advertise")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let lan_host = cfg
        .pointer("/gateway/lan/host")
        .and_then(Value::as_str)
        .unwrap_or("0.0.0.0");
    let lan_port = cfg
        .pointer("/gateway/lan/port")
        .and_then(Value::as_u64)
        .unwrap_or(u64::from(DEFAULT_LAN_PORT));
    let is_worker = cfg
        .pointer("/setup/machine_role")
        .and_then(Value::as_str)
        .is_some_and(|r| r.eq_ignore_ascii_case("worker"));
    let nodes_configured = cfg
        .get("nodes")
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty());
    let net_enabled = networked_nodes_enabled(state_dir, nodes_configured);
    let active_advertising =
        should_advertise_coordinator(lan_enabled && advertise_cfg, is_worker, net_enabled);

    Ok(json!({
        "coordinator_id": identity.id(),
        "fingerprint": identity.fingerprint(),
        "public_key_b64": identity.public_key_b64(),
        "service": SERVICE_COORDINATOR,
        "transport": TRANSPORT_PROTO_AEAD,
        "admin_bind": format!("{gw_host}:{gw_port}"),
        "admin_loopback": is_loopback_host(gw_host),
        "lan_listener_enabled": lan_enabled,
        "lan_bind": format!("{lan_host}:{lan_port}"),
        "advertise_configured": advertise_cfg,
        "networked_nodes_enabled": net_enabled,
        "advertising_active": active_advertising,
        "client_mode": store.mode.as_str(),
        "selected_coordinator_id": store.selected_id,
        "selected_coordinator_url": store.selected_url,
        "fallback_order": store.fallback_order,
        "trusted_count": store.trusted.len(),
    }))
}

pub fn cmd_coordinator(argv: &[String], state_dir: &Path) -> i32 {
    let slice = if argv.first().map(String::as_str) == Some("coordinator") {
        &argv[1..]
    } else {
        argv
    };
    if slice.is_empty() || matches!(slice[0].as_str(), "-h" | "--help" | "help") {
        println!("{USAGE}");
        return 0;
    }
    let as_json = slice.iter().any(|a| a == "--json");
    match slice[0].as_str() {
        "status" | "identity" => match build_status_json(state_dir) {
            Ok(v) => {
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
                } else {
                    println!(
                        "coordinator id:  {}",
                        v["coordinator_id"].as_str().unwrap_or("-")
                    );
                    println!(
                        "fingerprint:     {}",
                        v["fingerprint"].as_str().unwrap_or("-")
                    );
                    println!(
                        "admin endpoint:  {} (loopback={})",
                        v["admin_bind"].as_str().unwrap_or("-"),
                        v["admin_loopback"]
                    );
                    println!(
                        "lan listener:    {} (enabled={})",
                        v["lan_bind"].as_str().unwrap_or("-"),
                        v["lan_listener_enabled"]
                    );
                    println!(
                        "mdns advertise:  active={} (service={})",
                        v["advertising_active"], SERVICE_COORDINATOR
                    );
                    println!(
                        "client mode:     {} (selected={}, trusted={})",
                        v["client_mode"].as_str().unwrap_or("local"),
                        v["selected_coordinator_url"]
                            .as_str()
                            .or_else(|| v["selected_coordinator_id"].as_str())
                            .unwrap_or("local"),
                        v["trusted_count"].as_u64().unwrap_or(0)
                    );
                }
                0
            }
            Err(e) => {
                eprintln!("locaility coordinator: {e}");
                2
            }
        },
        "list" => crate::lan::cli_client::cmd_list(&slice[1..], state_dir),
        "select" => crate::lan::cli_client::cmd_select(&slice[1..], state_dir),
        "forget" => crate::lan::cli_client::cmd_forget(&slice[1..], state_dir),
        "print-dns" => crate::lan::cli_client::cmd_print_dns(&slice[1..], state_dir),
        "print-it-config" => crate::lan::cli_client::cmd_print_it_config(&slice[1..], state_dir),
        "advertise" => cmd_advertise(&slice[1..], state_dir, as_json),
        other => {
            eprintln!("locaility coordinator: unknown subcommand '{other}'\n{USAGE}");
            2
        }
    }
}

fn cmd_advertise(argv: &[String], state_dir: &Path, as_json: bool) -> i32 {
    if argv.is_empty() || matches!(argv[0].as_str(), "-h" | "--help" | "help") {
        println!("{USAGE}");
        return 0;
    }
    let action = argv[0].as_str();
    if action == "status" {
        return cmd_coordinator(
            &[
                "status".to_string(),
                if as_json { "--json" } else { "" }.to_string(),
            ]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>(),
            state_dir,
        );
    }
    if action == "off" || action == "disable" {
        return match advertise_off(state_dir) {
            Ok(msg) => {
                if as_json {
                    println!(
                        "{}",
                        json!({"applied": true, "advertise": false, "message": msg})
                    );
                } else {
                    println!("{msg}");
                }
                0
            }
            Err(e) => {
                eprintln!("locaility coordinator advertise: {e}");
                2
            }
        };
    }
    if action != "on" && action != "enable" {
        eprintln!("locaility coordinator advertise: expected on, off, or status (got '{action}')");
        return 2;
    }

    let mut yes = false;
    let mut enable_lan = false;
    let mut overrides = AdvertiseOverrides::default();
    let rest = &argv[1..];
    let mut i = 0;
    while i < rest.len() {
        let (k, inline) = rest[i]
            .split_once('=')
            .map_or((rest[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--yes" | "-y" => yes = true,
            "--enable-lan-listener" => enable_lan = true,
            "--json" => {}
            "--host" => match take_opt_val(rest, &mut i, inline, k) {
                Ok(v) => overrides.host = Some(v),
                Err(e) => {
                    eprintln!("locaility coordinator advertise: {e}");
                    return 2;
                }
            },
            "--port" => match take_opt_val(rest, &mut i, inline, k).and_then(|v| {
                v.parse::<u16>()
                    .ok()
                    .filter(|&p| p >= 1)
                    .ok_or_else(|| "--port must be 1..=65535".to_string())
            }) {
                Ok(p) => overrides.port = Some(p),
                Err(e) => {
                    eprintln!("locaility coordinator advertise: {e}");
                    return 2;
                }
            },
            "--name" => match take_opt_val(rest, &mut i, inline, k) {
                Ok(v) => overrides.display_name = Some(v),
                Err(e) => {
                    eprintln!("locaility coordinator advertise: {e}");
                    return 2;
                }
            },
            "--advertise-host" => match take_opt_val(rest, &mut i, inline, k) {
                Ok(v) => overrides.advertise_host = Some(v),
                Err(e) => {
                    eprintln!("locaility coordinator advertise: {e}");
                    return 2;
                }
            },
            "--interface" => match take_opt_val(rest, &mut i, inline, k) {
                Ok(v) => overrides.interfaces.push(v),
                Err(e) => {
                    eprintln!("locaility coordinator advertise: {e}");
                    return 2;
                }
            },
            other => {
                eprintln!("locaility coordinator advertise: unknown option '{other}'");
                return 2;
            }
        }
        i += 1;
    }

    let cfg = load_config_json(state_dir);
    let gw_host = cfg
        .pointer("/gateway/host")
        .and_then(Value::as_str)
        .unwrap_or("127.0.0.1")
        .to_string();
    let lan_already_enabled = cfg
        .pointer("/gateway/lan/enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut confirmed = yes || enable_lan || lan_already_enabled || !is_loopback_host(&gw_host);
    if !confirmed && io::stdin().is_terminal() && io::stdout().is_terminal() {
        let port = overrides.port.unwrap_or(DEFAULT_LAN_PORT);
        let ans = crate::cli_install::prompt_line(
            &format!(
                "Gateway admin is on loopback ({gw_host}). Open authenticated encrypted LAN listener on 0.0.0.0:{port}? (yes/no)"
            ),
            "no",
        );
        confirmed = matches!(ans.trim().to_ascii_lowercase().as_str(), "y" | "yes");
    }

    let out = advertise_on_with_overrides(&gw_host, confirmed, state_dir, &overrides);
    if as_json {
        println!(
            "{}",
            json!({
                "applied": out.applied,
                "needs_confirmation": out.needs_confirmation,
                "message": out.message,
            })
        );
    } else if out.applied {
        println!("{}", out.message);
    } else {
        eprintln!("locaility coordinator advertise: {}", out.message);
    }
    if out.applied {
        0
    } else {
        2
    }
}

/// Installer hook (`locaility install`): configure opt-in coordinator LAN
/// advertising when requested interactively or via `--advertise-coordinator`.
#[allow(clippy::too_many_arguments)]
pub fn maybe_configure_install_advertising(
    state_dir: &Path,
    cfg_val: &mut Value,
    is_worker: bool,
    advertise_flag: bool,
    enable_lan_flag: bool,
    yes: bool,
    prefs_interactive: bool,
    is_update: bool,
    dry_run: bool,
) -> Result<(), String> {
    if is_worker {
        return Ok(());
    }
    let net_on = cfg_val
        .pointer("/preferences/networked_nodes")
        .and_then(Value::as_str)
        == Some("on");
    let mut want_adv = advertise_flag;
    let mut lan_confirmed = yes || enable_lan_flag;
    if !want_adv && prefs_interactive && !is_update && net_on {
        let ans = crate::cli_install::prompt_line(
            "Advertise this coordinator on the LAN via mDNS (_locaility._tcp.local.)? (yes/no)",
            "no",
        );
        if matches!(ans.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            want_adv = true;
            let lan_ans = crate::cli_install::prompt_line(
                "Open authenticated encrypted LAN listener on 0.0.0.0:18769 (local admin stays on 127.0.0.1:18765)? (yes/no)",
                "yes",
            );
            lan_confirmed = matches!(lan_ans.trim().to_ascii_lowercase().as_str(), "y" | "yes");
        }
    }
    if !want_adv {
        return Ok(());
    }
    if !lan_confirmed {
        return Err(
            "--advertise-coordinator on a loopback gateway requires --enable-lan-listener or --yes"
                .to_string(),
        );
    }
    if !dry_run {
        let _ = NodeIdentity::load_or_generate(state_dir, IdentityRole::Coordinator);
    }
    if let Some(gw) = cfg_val.as_object_mut().and_then(|o| {
        o.entry("gateway")
            .or_insert_with(|| json!({}))
            .as_object_mut()
    }) {
        let lan = gw.entry("lan").or_insert_with(|| json!({}));
        if !lan.is_object() {
            *lan = json!({});
        }
        lan["enabled"] = json!(true);
        lan["advertise"] = json!(true);
    }
    Ok(())
}

pub(crate) fn apply_advertise_toggle_from_admin(
    state_dir: &Path,
    want_on: bool,
    enable_lan_listener: bool,
    port: Option<u16>,
    display_name: Option<String>,
    advertise_host: Option<String>,
) -> Result<(), (bool, String)> {
    if !want_on {
        return advertise_off(state_dir).map(|_| ()).map_err(|e| (false, e));
    }
    let cfg = load_config_json(state_dir);
    let gw_host = cfg
        .pointer("/gateway/host")
        .and_then(Value::as_str)
        .unwrap_or("127.0.0.1")
        .to_string();
    let lan_already = cfg
        .pointer("/gateway/lan/enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let confirmed = enable_lan_listener || lan_already || !is_loopback_host(&gw_host);
    let overrides = AdvertiseOverrides {
        host: None,
        port,
        display_name,
        advertise_host,
        interfaces: Vec::new(),
    };
    let out = advertise_on_with_overrides(&gw_host, confirmed, state_dir, &overrides);
    if out.applied {
        Ok(())
    } else {
        Err((out.needs_confirmation, out.message))
    }
}

pub fn maybe_configure_install_coordinator(
    state_dir: &Path,
    coordinator_arg: Option<&str>,
    fingerprint_arg: Option<&str>,
    interactive: bool,
    is_update: bool,
    dry_run: bool,
) -> Result<(), String> {
    if let Some(target) = coordinator_arg.map(str::trim).filter(|s| !s.is_empty()) {
        if !target.eq_ignore_ascii_case("local")
            && !target.eq_ignore_ascii_case("auto")
            && !interactive
            && fingerprint_arg
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
            && (!crate::lan::resolver::is_loopback_url(target)
                || target.to_ascii_lowercase().starts_with("lan://"))
        {
            return Err(
                "non-interactive remote --coordinator requires --coordinator-fingerprint sha256:<64-hex> (never trusts a new remote coordinator silently)"
                    .to_string(),
            );
        }
        if dry_run {
            println!("== Coordinator selection: {target} (dry run)");
            return Ok(());
        }
        let mut args = vec![target.to_string()];
        if let Some(fp) = fingerprint_arg.map(str::trim).filter(|s| !s.is_empty()) {
            args.push("--fingerprint".to_string());
            args.push(fp.to_string());
        }
        if interactive {
            args.push("--yes".to_string());
        }
        if crate::lan::cli_client::cmd_select(&args, state_dir) != 0 {
            return Err(format!("failed to select coordinator '{target}'"));
        }
        return Ok(());
    }
    if interactive && !is_update && !dry_run {
        let ans = crate::cli_install::prompt_line(
            "Coordinator target (local, auto, or coordinator URL/ID)",
            "local",
        );
        let t = ans.trim();
        if !t.is_empty()
            && !t.eq_ignore_ascii_case("local")
            && crate::lan::cli_client::cmd_select(&[t.to_string()], state_dir) != 0
        {
            return Err(format!("failed to configure coordinator '{t}'"));
        }
    }
    Ok(())
}
