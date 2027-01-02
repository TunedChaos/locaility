// crates/locaility-server/src/lan/cli_it_render.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 M2: `locaility coordinator print-dns` and `print-it-config`
//! generators for unicast DNS-SD (`_locaility._tcp.<domain>`) SRV/TXT records
//! and IT-managed coordinator JSON configurations.

use std::path::Path;

use serde_json::json;

use crate::cli_kit::take_opt_val;
use crate::lan::dns_wire::sanitize_display_text;
use crate::lan::identity::{IdentityRole, NodeIdentity};
use crate::lan::it_discovery::{ItCoordinatorDocument, ItCoordinatorEntry, ItDiscoveryPolicy};
use crate::lan::{DEFAULT_LAN_PORT, DISCOVERY_PROTO_VERSION, TRANSPORT_PROTO_AEAD};

pub fn render_unicast_dns_records(
    identity: &NodeIdentity,
    domain: &str,
    host_fqdn: &str,
    port: u16,
    display_name: &str,
    ttl_s: u32,
) -> Result<String, String> {
    let clean_dom = domain.trim().trim_matches('.');
    if clean_dom.is_empty() {
        return Err("--domain must not be empty".to_string());
    }
    let clean_host = host_fqdn.trim().trim_end_matches('.');
    if clean_host.is_empty() {
        return Err("--host must not be empty".to_string());
    }
    let safe_name = {
        let s = sanitize_display_text(display_name);
        if s.is_empty() {
            format!("coordinator-{}", &identity.id()[..8])
        } else {
            s
        }
    };
    let svc = format!("_locaility._tcp.{clean_dom}.");
    let target = format!("{clean_host}.");
    let ver = crate::kit::VERSION;
    let id = identity.id();
    let fp = identity.fingerprint();
    Ok(format!(
        "; Unicast DNS-SD SRV + TXT records for LocAIlity coordinator ({safe_name})\n\
{svc} {ttl_s} IN SRV 10 100 {port} {target}\n\
{target} {ttl_s} IN TXT \"v={DISCOVERY_PROTO_VERSION}\" \"id={id}\" \"fp={fp}\" \"name={safe_name}\" \"ver={ver}\" \"role=coordinator\" \"proto={TRANSPORT_PROTO_AEAD}\" \"api=1\"\n"
    ))
}

pub fn render_it_config_document(
    identity: &NodeIdentity,
    url: &str,
    display_name: &str,
    require_pinned: bool,
) -> Result<String, String> {
    let clean_url = url.trim().trim_end_matches('/');
    if clean_url.is_empty() {
        return Err("coordinator URL must not be empty".to_string());
    }
    let safe_name = {
        let s = sanitize_display_text(display_name);
        if s.is_empty() {
            format!("coordinator-{}", &identity.id()[..8])
        } else {
            s
        }
    };
    let doc = ItCoordinatorDocument {
        schema_version: 1,
        domain: None,
        policy: ItDiscoveryPolicy {
            require_pinned,
            allow_tofu: !require_pinned,
        },
        coordinators: vec![ItCoordinatorEntry {
            id: Some(identity.id()),
            name: safe_name,
            url: clean_url.to_string(),
            fingerprint: Some(identity.fingerprint()),
            priority: 10,
            weight: 100,
        }],
    };
    serde_json::to_string_pretty(&doc).map_err(|e| format!("serialize IT config JSON: {e}"))
}

pub fn cmd_print_dns(argv: &[String], state_dir: &Path) -> i32 {
    let mut domain: Option<String> = None;
    let mut host: Option<String> = None;
    let mut port = DEFAULT_LAN_PORT;
    let mut ttl_s = 300u32;
    let mut name = String::new();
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
                    eprintln!("locaility coordinator print-dns: {e}");
                    return 2;
                }
            },
            "--host" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => host = Some(v),
                Err(e) => {
                    eprintln!("locaility coordinator print-dns: {e}");
                    return 2;
                }
            },
            "--port" => match take_opt_val(argv, &mut i, inline, k)
                .and_then(|v| v.parse::<u16>().map_err(|_| "invalid --port".into()))
            {
                Ok(v) => port = v,
                Err(e) => {
                    eprintln!("locaility coordinator print-dns: {e}");
                    return 2;
                }
            },
            "--ttl" => match take_opt_val(argv, &mut i, inline, k)
                .and_then(|v| v.parse::<u32>().map_err(|_| "invalid --ttl".into()))
            {
                Ok(v) => ttl_s = v,
                Err(e) => {
                    eprintln!("locaility coordinator print-dns: {e}");
                    return 2;
                }
            },
            "--name" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => name = v,
                Err(e) => {
                    eprintln!("locaility coordinator print-dns: {e}");
                    return 2;
                }
            },
            "--json" => {
                as_json = true;
            }
            other => {
                eprintln!("locaility coordinator print-dns: unknown argument '{other}'");
                return 2;
            }
        }
        i += 1;
    }
    let Some(dom) = domain else {
        eprintln!("locaility coordinator print-dns: --domain <DOMAIN> is required");
        return 2;
    };
    let identity = match NodeIdentity::load_or_generate(state_dir, IdentityRole::Coordinator) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("locaility coordinator print-dns: {e}");
            return 1;
        }
    };
    let host_fqdn = host.unwrap_or_else(|| format!("coordinator.{dom}"));
    match render_unicast_dns_records(&identity, &dom, &host_fqdn, port, &name, ttl_s) {
        Ok(records) => {
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "domain": dom,
                        "host": host_fqdn,
                        "port": port,
                        "id": identity.id(),
                        "fingerprint": identity.fingerprint(),
                        "records": records,
                    }))
                    .unwrap_or_default()
                );
            } else {
                print!("{records}");
            }
            0
        }
        Err(e) => {
            eprintln!("locaility coordinator print-dns: {e}");
            2
        }
    }
}

pub fn cmd_print_it_config(argv: &[String], state_dir: &Path) -> i32 {
    let mut url: Option<String> = None;
    let mut name = String::new();
    let mut require_pinned = true;
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--url" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => url = Some(v),
                Err(e) => {
                    eprintln!("locaility coordinator print-it-config: {e}");
                    return 2;
                }
            },
            "--name" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => name = v,
                Err(e) => {
                    eprintln!("locaility coordinator print-it-config: {e}");
                    return 2;
                }
            },
            "--require-pinned" => {
                require_pinned = true;
            }
            "--allow-tofu" => {
                require_pinned = false;
            }
            other => {
                eprintln!("locaility coordinator print-it-config: unknown argument '{other}'");
                return 2;
            }
        }
        i += 1;
    }
    let identity = match NodeIdentity::load_or_generate(state_dir, IdentityRole::Coordinator) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("locaility coordinator print-it-config: {e}");
            return 1;
        }
    };
    let endpoint =
        url.unwrap_or_else(|| format!("lan://coordinator.example.local:{DEFAULT_LAN_PORT}"));
    match render_it_config_document(&identity, &endpoint, &name, require_pinned) {
        Ok(doc) => {
            println!("{doc}");
            0
        }
        Err(e) => {
            eprintln!("locaility coordinator print-it-config: {e}");
            2
        }
    }
}
