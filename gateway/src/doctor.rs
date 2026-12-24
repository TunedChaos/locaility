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
        rules_audit (when config.json exists),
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
    fn new(id: &'static str, status: &'static str, detail: impl Into<String>) -> Self {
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
    if let Some(drift) = hardware_drift_check(state_dir, &cfg) {
        checks.push(drift);
    }
    checks
}

/// 9. Live hardware capability vs configured slots/profile across local and
///    configured remote nodes (issue #60). Omitted when no config.json is
///    present or no slots/profile/nodes are configured, preserving baseline
///    8-check output on unconfigured state directories.
pub fn hardware_drift_check(state_dir: &Path, cfg: &Config) -> Option<Check> {
    if !state_dir.join("config.json").is_file() {
        return None;
    }
    if cfg.slots.is_empty() && cfg.profile.is_none() && cfg.nodes.is_empty() {
        return None;
    }
    let report = hardware_caps::probe_configured_nodes_drift(cfg, None, 3.0);
    let mut issues: Vec<String> = report.warnings.iter().map(|w| w.message.clone()).collect();
    for (node, err) in &report.probe_errors {
        issues.push(format!("node '{node}': hardware probe failed ({err})"));
    }
    if issues.is_empty() {
        Some(Check::new(
            "hardware_drift",
            "ok",
            format!(
                "live hardware matches configured profile/slots across {} node(s)",
                report.probed_nodes
            ),
        ))
    } else {
        Some(Check::new("hardware_drift", "warn", issues.join("; ")))
    }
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
    match hardware::detect_info() {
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
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).ok()?;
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
mod tests {
    use super::*;

    #[test]
    fn version_status_variants() {
        assert_eq!(version_status("0.2.8", Some("0.2.8")).0, "ok");
        assert_eq!(version_status("0.2.8", Some("0.2.7")).0, "warn");
        assert_eq!(version_status("0.2.8", None).0, "warn");
    }

    #[test]
    fn overall_prefers_fail_then_warn() {
        let ok = Check::new("a", "ok", "x");
        let warn = Check::new("b", "warn", "x");
        let fail = Check::new("c", "fail", "x");
        assert_eq!(overall(std::slice::from_ref(&ok)), "ok");
        assert_eq!(overall(&[ok.clone(), warn.clone()]), "warn");
        assert_eq!(overall(&[ok, warn, fail]), "fail");
    }

    #[test]
    fn runtime_bin_mapping() {
        let mut cfg = Config {
            runtime: "static".into(),
            ..Default::default()
        };
        assert_eq!(runtime_bin_name(&cfg), None);
        cfg.runtime = "llamacpp".into();
        assert_eq!(runtime_bin_name(&cfg).as_deref(), Some("llama-server"));
        cfg.runtime = "vllm".into();
        assert_eq!(runtime_bin_name(&cfg).as_deref(), Some("vllm"));
        cfg.runtime = "sglang".into();
        assert_eq!(runtime_bin_name(&cfg).as_deref(), Some("python3"));
        cfg.runtime = "mlx".into();
        assert_eq!(runtime_bin_name(&cfg).as_deref(), Some("mlx_lm.server"));
        cfg.server_bin = Some("/opt/bin/custom".into());
        assert_eq!(runtime_bin_name(&cfg).as_deref(), Some("/opt/bin/custom"));
    }

    #[test]
    fn parses_http_status_lines() {
        assert_eq!(parse_status_line("HTTP/1.1 200 OK\r\n"), Some(200));
        assert_eq!(parse_status_line("HTTP/1.0 503 Unavailable\n"), Some(503));
        assert_eq!(parse_status_line("not http at all"), None);
        assert_eq!(parse_status_line(""), None);
    }

    #[test]
    fn sqlite_wal_check_on_temp_db() {
        let dir = std::env::temp_dir().join("locaility-doctor-sqlite");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Missing db warns.
        assert_eq!(sqlite_wal_check(&dir).status, "warn");
        // A db opened and set to WAL passes.
        let conn = rusqlite::Connection::open(dir.join("locaility.db")).unwrap();
        conn.pragma_update(None, "journal_mode", "wal").unwrap();
        conn.execute_batch("CREATE TABLE t (x INTEGER)").unwrap();
        drop(conn);
        let check = sqlite_wal_check(&dir);
        assert_eq!(check.status, "ok", "{}", check.detail);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn hardware_drift_omitted_without_config_file() {
        let dir = std::env::temp_dir().join("locaility-doctor-empty-drift");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let checks = collect(&dir);
        assert_eq!(checks.len(), 8);
        assert!(checks.iter().all(|c| c.id != "hardware_drift"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn hardware_drift_reports_remote_downgrade_and_mixed_version_worker() {
        use axum::{routing::get, Json, Router};

        let down_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let down_addr = down_listener.local_addr().unwrap();
        let down_app = Router::new().route(
            "/hardware",
            get(|| async {
                Json(json!({
                    "os": "linux",
                    "arch": "x86_64",
                    "cpu": "worker-cpu",
                    "cpu_count": 8,
                    "ram_total_bytes": 32u64 * (1u64 << 30),
                    "ram_available_bytes": 16u64 * (1u64 << 30),
                    "disk_free_bytes": 100u64 * (1u64 << 30),
                    "gpus": [{"vendor": "nvidia", "index": 0, "name": "SmallGPU", "vram_total_mib": 12288, "vram_free_mib": 12288, "unified": false}],
                    "gpu_count": 1,
                    "profile": "llamacpp-single",
                    "probed_at_ms": 1_730_000_000_000u64
                }))
            }),
        );
        let down_task = tokio::spawn(async move {
            let _ = axum::serve(down_listener, down_app).await;
        });

        let legacy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let legacy_addr = legacy_listener.local_addr().unwrap();
        let legacy_app = Router::new().route(
            "/hardware",
            get(|| async {
                Json(json!({
                    "os": "linux",
                    "arch": "x86_64",
                    "cpu_count": 8,
                    "gpus": [{"vendor": "nvidia", "index": 0, "name": "LegacyGPU", "vram_total_mib": 24576}],
                    "gpu_count": 1
                }))
            }),
        );
        let legacy_task = tokio::spawn(async move {
            let _ = axum::serve(legacy_listener, legacy_app).await;
        });

        let dir = std::env::temp_dir().join("locaility-doctor-remote-drift");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_json = json!({
            "runtime": "static",
            "nodes": {
                "worker-down": {
                    "url": format!("http://{down_addr}"),
                    "allow_plaintext": true
                },
                "worker-legacy": {
                    "url": format!("http://{legacy_addr}"),
                    "allow_plaintext": true
                }
            },
            "slots": [
                {"name": "slot-down", "node": "worker-down", "role": "general", "memory_gib": 20.0, "device": "gpu"},
                {"name": "slot-legacy", "node": "worker-legacy", "role": "general", "memory_gib": 20.0, "device": "gpu"}
            ]
        });
        std::fs::write(dir.join("config.json"), cfg_json.to_string()).unwrap();
        let cfg = Config::load(&dir.join("config.json")).unwrap();
        let check_dir = dir.clone();
        let check = tokio::task::spawn_blocking(move || hardware_drift_check(&check_dir, &cfg))
            .await
            .unwrap()
            .expect("hardware_drift present");
        assert_eq!(check.status, "warn", "detail: {}", check.detail);
        assert!(
            check.detail.contains("worker-down") && check.detail.contains("downgrade"),
            "expected downgrade detail: {}",
            check.detail
        );
        assert!(
            check.detail.contains("worker-legacy") && check.detail.contains("unverified"),
            "expected unverified detail: {}",
            check.detail
        );

        down_task.abort();
        legacy_task.abort();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn hardware_drift_ok_when_remote_node_matches_configured_slot() {
        use axum::{routing::get, Json, Router};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/hardware",
            get(|| async {
                // 24 GiB VRAM with default shared reserve (15% = 3.6 GiB) -> 20.4 GiB budget.
                Json(json!({
                    "os": "linux",
                    "arch": "x86_64",
                    "cpu": "worker-cpu",
                    "cpu_count": 8,
                    "ram_total_bytes": 64u64 * (1u64 << 30),
                    "ram_available_bytes": 32u64 * (1u64 << 30),
                    "disk_free_bytes": 200u64 * (1u64 << 30),
                    "gpus": [{"vendor": "nvidia", "index": 0, "name": "MatchedGPU", "vram_total_mib": 24576, "vram_free_mib": 24576, "unified": false}],
                    "gpu_count": 1,
                    "profile": "llamacpp-single",
                    "probed_at_ms": 1_730_000_000_000u64
                }))
            }),
        );
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = std::env::temp_dir().join("locaility-doctor-remote-ok");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_json = json!({
            "runtime": "static",
            "nodes": {
                "worker-ok": {
                    "url": format!("http://{addr}"),
                    "allow_plaintext": true
                }
            },
            "slots": [
                {"name": "slot-ok", "node": "worker-ok", "role": "general", "memory_gib": 20.4, "device": "gpu"}
            ]
        });
        std::fs::write(dir.join("config.json"), cfg_json.to_string()).unwrap();
        let cfg = Config::load(&dir.join("config.json")).unwrap();
        let check_dir = dir.clone();
        let check = tokio::task::spawn_blocking(move || hardware_drift_check(&check_dir, &cfg))
            .await
            .unwrap()
            .expect("hardware_drift present");
        assert_eq!(check.status, "ok", "detail: {}", check.detail);

        task.abort();
        std::fs::remove_dir_all(&dir).ok();
    }
}
