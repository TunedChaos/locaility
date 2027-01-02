// gateway/src/doctor.rs
//! `locaility doctor [--json]`: deterministic health checks for this install
//! (version sync, runtime binary, GPUs, PATH links, download lock, SQLite WAL,
//! rules drift, gateway health, plus live hardware capability drift when
//! config.json defines slots, profile, or remote nodes). Exit 0 on ok/warn,
//! 1 on fail.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};

use crate::cli_kit;
use crate::config::Config;
use crate::finder::actions;
use crate::hardware;
use crate::hardware_caps;
use crate::runtime;
use crate::version;

const DOCTOR_USAGE: &str = "locaility doctor [--json]: check this install for problems.

Checks: version_sync, runtime_bin, hardware_gpus, path_links,
        download_lock, sqlite_wal, rule_drift, gateway_health,
        rules_audit, hooks_and_mcp (when config.json exists),
        and hardware_drift (when config.json configures slots/profile/nodes).

Exit code: 0 when everything is ok or warn, 1 when any check fails.";

/// One check result. Status is always "ok", "warn", or "fail".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub id: &'static str,
    pub status: &'static str,
    pub detail: String,
}

impl Check {
    pub(crate) fn new(id: &'static str, status: &'static str, detail: impl Into<String>) -> Self {
        Self {
            id,
            status,
            detail: detail.into(),
        }
    }
}

/// Aggregate status: fail beats warn beats ok.
pub fn overall(checks: &[Check]) -> &'static str {
    if checks.iter().any(|c| c.status == "fail") {
        "fail"
    } else if checks.iter().any(|c| c.status == "warn") {
        "warn"
    } else {
        "ok"
    }
}

pub fn run(argv: &[String], state_dir: &Path) -> i32 {
    if argv
        .iter()
        .any(|a| a == "-h" || a == "--help" || a == "help")
    {
        println!("{DOCTOR_USAGE}");
        return 0;
    }
    let as_json = argv.iter().any(|a| a == "--json");
    let unknown: Vec<&String> = argv.iter().filter(|a| a.as_str() != "--json").collect();
    if !unknown.is_empty() {
        eprintln!(
            "locaility doctor: unknown option {}\n{DOCTOR_USAGE}",
            unknown[0]
        );
        return 2;
    }

    let checks = collect(state_dir);
    let status = overall(&checks);
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report_json(status, &checks)).unwrap_or_default()
        );
    } else {
        println!("locaility doctor: {status}");
        for c in &checks {
            println!("  {:<6} {:<15} {}", c.status, c.id, c.detail);
        }
    }
    i32::from(status == "fail")
}

fn report_json(status: &str, checks: &[Check]) -> Value {
    json!({
        "status": status,
        "checks": checks.iter().map(|c| json!({
            "id": c.id, "status": c.status, "detail": c.detail
        })).collect::<Vec<_>>(),
    })
}

/// Run all deterministic health checks against `state_dir`.
pub fn collect(state_dir: &Path) -> Vec<Check> {
    let cfg = load_config(state_dir);
    let mut checks = vec![
        version_sync_check(state_dir),
        runtime_bin_check(&cfg),
        hardware_gpus_check(),
        path_links_check(),
        download_lock_check(state_dir),
        sqlite_wal_check(state_dir),
        rule_drift_check(state_dir),
        gateway_health_check(&cfg),
    ];
    if let Some(audit) = crate::rules_audit::doctor_check(state_dir) {
        checks.push(audit);
    }
    if let Some(hm) = crate::hooks::audit::doctor_check(state_dir) {
        checks.push(hm);
    }
    if let Some(drift) = hardware_drift_check(state_dir, &cfg) {
        checks.push(drift);
    }
    if let Some(linger) = systemd_linger_check(state_dir) {
        checks.push(linger);
    }
    if let Some(ups_chk) = ups_health_check(state_dir) {
        checks.push(ups_chk);
    }
    if let Some(shard_chk) = crate::planner_sharded::doctor_sharding_check(state_dir, &cfg) {
        checks.push(shard_chk);
    }
    checks.extend(crate::harness::auto_select::doctor_harness_and_intel_checks(state_dir));
    checks
}

pub(crate) fn ups_health_check(state_dir: &Path) -> Option<Check> {
    let cfg_file = state_dir.join("config.json");
    if !cfg_file.is_file() {
        return None;
    }
    let ecfg = crate::energy::load_config(Some(&cfg_file));
    if !ecfg.ups.enabled {
        let detected = crate::energy::ups_setup::detect_local_usb_ups();
        if !detected.is_empty() {
            return Some(Check::new(
                "ups_health",
                "warn",
                format!(
                    "{} USB UPS detected ({}:{}) but energy.ups.enabled is false; run: locaility energy ups setup --apply",
                    detected[0].vendor_label, detected[0].vendor_id, detected[0].product_id
                ),
            ));
        }
        return None;
    }
    match crate::energy::read_ups(&ecfg.ups) {
        Some(r) if r.wall_w.is_some() => Some(Check::new(
            "ups_health",
            "ok",
            format!(
                "UPS {} via {} ({:.0} W wall draw)",
                r.state.as_str(),
                r.provider,
                r.wall_w.unwrap_or(0.0)
            ),
        )),
        Some(r) => Some(Check::new(
            "ups_health",
            "warn",
            format!(
                "UPS {} via {} reports no wall watts; configure loopback NUT via: locaility energy ups setup --apply",
                r.state.as_str(),
                r.provider
            ),
        )),
        None => Some(Check::new(
            "ups_health",
            "warn",
            "energy.ups.enabled is true but no UPS reading returned; verify NUT/upower with: locaility energy ups",
        )),
    }
}

pub(crate) fn linger_check_from_state(state: &crate::service::LingerState) -> Check {
    match state {
        crate::service::LingerState::Enabled => Check::new(
            "systemd_linger",
            "ok",
            "systemd user linger is enabled (user services survive logout and reboot)",
        ),
        crate::service::LingerState::Disabled => Check::new(
            "systemd_linger",
            "warn",
            "systemd user linger is disabled; run: loginctl enable-linger",
        ),
        crate::service::LingerState::Unavailable(msg) => Check::new(
            "systemd_linger",
            "warn",
            format!("cannot verify systemd user linger ({msg})"),
        ),
    }
}

fn systemd_linger_check(state_dir: &Path) -> Option<Check> {
    if std::env::consts::OS != "linux" || !state_dir.join("config.json").is_file() {
        return None;
    }
    let gw_unit = crate::service::service_file_path_for(
        "linux",
        crate::service::Target::Gateway,
        crate::service::Scope::User,
    )
    .is_some_and(|p| p.is_file());
    let node_unit = crate::service::service_file_path_for(
        "linux",
        crate::service::Target::Node,
        crate::service::Scope::User,
    )
    .is_some_and(|p| p.is_file());
    if !gw_unit && !node_unit {
        return None;
    }
    Some(linger_check_from_state(&crate::service::check_linger(None)))
}

/// 9. Live hardware capability vs configured slots/profile across local and
///    configured remote nodes (issue #60). Omitted when no config.json is
///    present or no slots/profile/nodes are configured, preserving baseline
///    8-check output on unconfigured state directories.
///    When remote nodes are configured and the local gateway is already running,
///    verified healthy remote node drift is read from `GET /admin/nodes` first
///    so signed clusters do not emit false HTTP 401 warnings from unauthenticated
///    CLI shells.
pub fn hardware_drift_check(state_dir: &Path, cfg: &Config) -> Option<Check> {
    if !state_dir.join("config.json").is_file() {
        return None;
    }
    if cfg.slots.is_empty() && cfg.profile.is_none() && cfg.nodes.is_empty() {
        return None;
    }

    let mut issues: Vec<String> = Vec::new();
    let mut probed_nodes: usize = 0;
    let mut gateway_verified = std::collections::BTreeSet::new();

    if !cfg.nodes.is_empty() {
        if let Some(admin_nodes) = fetch_gateway_admin_nodes(cfg) {
            if let Some(entries) = admin_nodes.get("nodes").and_then(Value::as_array) {
                for (name, node_cfg) in &cfg.nodes {
                    let Some(entry) = entries.iter().find(|e| {
                        e.get("name").and_then(Value::as_str) == Some(name.as_str())
                            && urls_match(
                                e.get("url").and_then(Value::as_str).unwrap_or_default(),
                                &node_cfg.url,
                            )
                    }) else {
                        continue;
                    };
                    let healthy = entry.get("state").and_then(Value::as_str) == Some("healthy");
                    let verified =
                        entry.pointer("/hardware/verified").and_then(Value::as_bool) == Some(true);
                    if healthy && verified {
                        gateway_verified.insert(name.clone());
                        probed_nodes += 1;
                        if let Some(drift) =
                            entry.pointer("/hardware/drift").and_then(Value::as_array)
                        {
                            for item in drift {
                                if let Some(msg) = item.get("message").and_then(Value::as_str) {
                                    issues.push(msg.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let mut direct_cfg = cfg.clone();
    direct_cfg
        .nodes
        .retain(|name, _| !gateway_verified.contains(name));

    let report = hardware_caps::probe_configured_nodes_drift(&direct_cfg, None, 3.0);
    probed_nodes += report.probed_nodes;
    issues.extend(report.warnings.into_iter().map(|w| w.message));
    for (node, err) in &report.probe_errors {
        let hint = auth_probe_hint(cfg, node, err);
        issues.push(format!(
            "node '{node}': hardware probe failed ({err}){hint}"
        ));
    }
    if issues.is_empty() {
        Some(Check::new(
            "hardware_drift",
            "ok",
            format!("live hardware matches configured profile/slots across {probed_nodes} node(s)"),
        ))
    } else {
        Some(Check::new("hardware_drift", "warn", issues.join("; ")))
    }
}

fn urls_match(a: &str, b: &str) -> bool {
    a.trim().trim_end_matches('/') == b.trim().trim_end_matches('/')
}

fn auth_probe_hint(cfg: &Config, node_name: &str, err: &str) -> String {
    if !err.contains("401") {
        return String::new();
    }
    let Some(node_cfg) = cfg.nodes.get(node_name) else {
        return String::new();
    };
    let env_name = node_cfg
        .signing_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(node_cfg.token_env.as_str());
    if env_name.is_empty() {
        return String::new();
    }
    let is_set = !crate::node_auth::resolve_node_env(env_name)
        .trim()
        .is_empty();
    if !is_set {
        format!("; hint: export {env_name} or start the local gateway")
    } else {
        String::new()
    }
}

fn loopback_connect_host(host: &str) -> &str {
    match host.trim() {
        "0.0.0.0" | "" => "127.0.0.1",
        "::" | "[::]" => "::1",
        other => other,
    }
}

pub(crate) fn connect_timeout_for(addr: &std::net::SocketAddr) -> Duration {
    if addr.ip().is_loopback() {
        Duration::from_millis(250)
    } else {
        Duration::from_secs(2)
    }
}

/// Minimal synchronous GET /admin/nodes against the configured local gateway
/// (passing Bearer admin token when present in the environment).
fn fetch_gateway_admin_nodes(cfg: &Config) -> Option<Value> {
    let host = loopback_connect_host(&cfg.gateway.host);
    let port = cfg.gateway.port;
    let addr = (host, port).to_socket_addrs().ok()?.next()?;
    let mut stream = TcpStream::connect_timeout(&addr, connect_timeout_for(&addr)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    let host_hdr = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let mut req = format!("GET /admin/nodes HTTP/1.0\r\nHost: {host_hdr}\r\nConnection: close\r\n");
    if let Some(tok) = crate::admin::configured_token(&cfg.gateway.admin_token_env) {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).ok()?;

    let mut raw = Vec::new();
    let mut limited = stream.take(2 * 1024 * 1024);
    limited.read_to_end(&mut raw).ok()?;
    let text = std::str::from_utf8(&raw).ok()?;
    let (head, body) = text.split_once("\r\n\r\n")?;
    if parse_status_line(head) != Some(200) {
        return None;
    }
    serde_json::from_str(body).ok()
}

fn load_config(state_dir: &Path) -> Config {
    let path = state_dir.join("config.json");
    if path.is_file() {
        Config::load(&path).unwrap_or_default()
    } else {
        Config::default()
    }
}

/// 1. Kit and installed versions must match; a missing install marker warns.
pub fn version_sync_check(state_dir: &Path) -> Check {
    let kit = version::kit_version(state_dir);
    let installed = version::installed_version(state_dir);
    let (status, mut detail) = version_status(&kit, installed.as_deref());
    let mut status = status;
    let binary = crate::kit::VERSION;
    if kit != binary {
        status = "warn";
        detail.push_str(&format!(
            "; kit VERSION {kit} differs from this binary {binary}; rebuild with: locaility update"
        ));
    }
    Check::new("version_sync", status, detail)
}

/// Pure comparison so tests can drive it without touching the filesystem.
pub fn version_status(kit: &str, installed: Option<&str>) -> (&'static str, String) {
    match installed {
        None => (
            "warn",
            format!("kit {kit} but no installed-version marker; run: locaility install"),
        ),
        Some(v) if v == kit => ("ok", format!("kit and install both {kit}")),
        Some(v) => (
            "warn",
            format!("kit {kit} differs from installed {v}; run: locaility update"),
        ),
    }
}

/// 2. The configured runtime's server binary must exist on PATH. The
///    "static" runtime needs no binary. sglang launches through python, so
///    the python interpreter is the binary that gets checked.
pub fn runtime_bin_check(cfg: &Config) -> Check {
    let Some(bin) = runtime_bin_name(cfg) else {
        return Check::new(
            "runtime_bin",
            "ok",
            "static runtime: no backend binary required",
        );
    };
    match runtime::which(&bin) {
        Some(p) => Check::new(
            "runtime_bin",
            "ok",
            format!("{} found at {}", bin, p.display()),
        ),
        None => Check::new(
            "runtime_bin",
            "fail",
            format!(
                "'{bin}' (runtime '{}') not found on PATH; install the runtime for this profile",
                cfg.runtime
            ),
        ),
    }
}

/// The binary the configured runtime actually launches, or None for "static".
pub fn runtime_bin_name(cfg: &Config) -> Option<String> {
    if let Some(b) = cfg.server_bin.as_deref().filter(|b| !b.is_empty()) {
        return Some(b.to_string());
    }
    match cfg.runtime.as_str() {
        "static" => None,
        "llamacpp" => Some("llama-server".to_string()),
        "vllm" => Some("vllm".to_string()),
        "sglang" => Some(cfg.python.clone().unwrap_or_else(|| "python3".to_string())),
        "mlx" => Some("mlx_lm.server".to_string()),
        other => Some(other.to_string()),
    }
}

/// 3. Hardware detection must succeed; no GPUs is a warning (CPU-only works).
pub fn hardware_gpus_check() -> Check {
    match hardware::cached_detect_info() {
        Err(e) => Check::new("hardware_gpus", "warn", format!("detection failed: {e}")),
        Ok(info) if info.gpus.is_empty() => Check::new(
            "hardware_gpus",
            "warn",
            format!("no GPUs detected; CPU-only profile '{}'", info.profile),
        ),
        Ok(info) => {
            let names: Vec<String> = info
                .gpus
                .iter()
                .map(|g| format!("{} {}", g.vendor, g.name))
                .collect();
            Check::new(
                "hardware_gpus",
                "ok",
                format!("{} GPU(s): {}", info.gpus.len(), names.join(", ")),
            )
        }
    }
}

/// 4. The kit helper binaries must be reachable on PATH or in ~/.local/bin.
pub fn path_links_check() -> Check {
    const LINKS: [&str; 4] = ["locaility", "llm-use", "llm-ask", "llm-find"];
    let local_bin = runtime::expand_home("~/.local/bin");
    let missing: Vec<&str> = LINKS
        .iter()
        .copied()
        .filter(|b| {
            runtime::which(b).is_none()
                && !local_bin.join(b).is_file()
                && !local_bin.join(format!("{b}.exe")).is_file()
        })
        .collect();
    if missing.is_empty() {
        Check::new(
            "path_links",
            "ok",
            "locaility, llm-use, llm-ask, llm-find all reachable",
        )
    } else {
        Check::new(
            "path_links",
            "warn",
            format!(
                "missing from PATH and ~/.local/bin: {}; run: locaility install",
                missing.join(", ")
            ),
        )
    }
}

/// 5. A held download lock means a model download is running right now.
pub fn download_lock_check(state_dir: &Path) -> Check {
    if actions::download_lock_held(state_dir) {
        Check::new(
            "download_lock",
            "warn",
            "download lock held; a model download is in progress",
        )
    } else {
        Check::new("download_lock", "ok", "no download lock held")
    }
}

/// 6. The usage database must exist, run in WAL mode, and pass quick_check.
pub fn sqlite_wal_check(state_dir: &Path) -> Check {
    let db = state_dir.join("locaility.db");
    if !db.exists() {
        return Check::new(
            "sqlite_wal",
            "warn",
            "no usage database yet; it is created on first gateway start or log",
        );
    }
    let conn = match rusqlite::Connection::open(&db) {
        Ok(c) => c,
        Err(e) => {
            return Check::new(
                "sqlite_wal",
                "fail",
                format!("cannot open {}: {e}", db.display()),
            )
        }
    };
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap_or_default();
    if !mode.eq_ignore_ascii_case("wal") {
        return Check::new(
            "sqlite_wal",
            "warn",
            format!("journal_mode is '{mode}', expected 'wal'"),
        );
    }
    let qc: String = conn
        .query_row("PRAGMA quick_check", [], |row| row.get(0))
        .unwrap_or_else(|_| "error".to_string());
    if qc == "ok" {
        Check::new("sqlite_wal", "ok", "WAL mode and quick_check ok")
    } else {
        Check::new("sqlite_wal", "fail", format!("quick_check returned '{qc}'"))
    }
}

/// 7. Rule files for detected platforms must match the rendered rules.
pub fn rule_drift_check(state_dir: &Path) -> Check {
    let (level, rounds, send_backs) = cli_kit::saved_rules_choice(state_dir);
    match cli_kit::drift_check(state_dir) {
        Err(e) => Check::new("rule_drift", "warn", format!("cannot check rules: {e}")),
        Ok((0, _)) => Check::new("rule_drift", "ok", "no rule targets for detected platforms"),
        Ok((checked, stale)) if stale.is_empty() => Check::new(
            "rule_drift",
            "ok",
            format!(
                "all {checked} rule file(s) up to date (level: {level}, max_rounds: {rounds}, max_send_backs: {send_backs})"
            ),
        ),
        Ok((_, stale)) => Check::new(
            "rule_drift",
            "warn",
            format!(
                "{} stale rule file(s): {} (level: {level}, max_rounds: {rounds}, max_send_backs: {send_backs}); run: locaility rules install",
                stale.len(),
                stale.join(", ")
            ),
        ),
    }
}

/// 8. The gateway must answer GET /health on its configured port.
pub fn gateway_health_check(cfg: &Config) -> Check {
    let host = cfg.gateway.host.clone();
    let port = cfg.gateway.port;
    let url = format!("http://{host}:{port}/health");
    match probe_health(&host, port) {
        Some(200) => Check::new("gateway_health", "ok", format!("gateway up at {url}")),
        Some(code) => Check::new(
            "gateway_health",
            "warn",
            format!("gateway answered HTTP {code} at {url}"),
        ),
        None => Check::new(
            "gateway_health",
            "warn",
            format!("gateway not running at {url}; start it or check gateway.host/port"),
        ),
    }
}

/// Minimal synchronous GET /health over a raw TCP socket; returns the status
/// code or None when the gateway is unreachable or speaks no HTTP.
fn probe_health(host: &str, port: u16) -> Option<u16> {
    let addr = (host, port).to_socket_addrs().ok()?.next()?;
    let mut stream = TcpStream::connect_timeout(&addr, connect_timeout_for(&addr)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    let req = format!("GET /health HTTP/1.0\r\nHost: {host}:{port}\r\n\r\n");
    stream.write_all(req.as_bytes()).ok()?;
    let mut buf = [0_u8; 256];
    let n = stream.read(&mut buf).ok()?;
    parse_status_line(std::str::from_utf8(&buf[..n]).ok()?)
}

/// Extract the status code from an HTTP/1.x response status line.
pub fn parse_status_line(text: &str) -> Option<u16> {
    let line = text.lines().next()?;
    let mut parts = line.splitn(3, ' ');
    let proto = parts.next()?;
    if !proto.starts_with("HTTP/") {
        return None;
    }
    parts.next()?.parse().ok()
}

#[cfg(test)]
#[path = "doctor_tests.rs"]
mod tests;
