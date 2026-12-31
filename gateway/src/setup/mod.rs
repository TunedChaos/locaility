// gateway/src/setup/mod.rs
//! Gap-aware progressive setup: `locaility setup` inspects which features
//! (idle auto-unload timeout, secret guard, background service, agent
//! harness, harness migration) are still unconfigured, offers to configure
//! them one at a time, and records the outcome under config.json["setup"].
//! Non-interactive runs (no --yes or no TTY) never prompt and never install
//! services or third-party binaries; they only report the gaps so an agent
//! can ask the user and record declines with --mark ID=skipped.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Value};

use crate::cli_kit::load_config_json;
use crate::harness;
use crate::kit;
use crate::rules;
use crate::service;
use crate::version;

mod cmd;
pub mod enforce;
pub mod preferences;
mod preferences_cli;
pub mod preferences_copy;
pub use preferences_cli::{after_install, cmd_configure};
pub mod options;
mod run;
#[cfg(test)]
mod tests;

pub use cmd::cmd_setup;
pub use run::run_progressive;

pub(crate) const FEATURE_IDS: &[&str] = &[
    "idle_timeout",
    "secret_guard",
    "cloud_send_backs",
    "service",
    "harness",
    "harness_migrate",
    "models_cleanup",
    "energy_ups",
];
pub(crate) const MARK_STATUSES: &[&str] = &["configured", "skipped"];

#[derive(Debug, Clone, Serialize)]
pub struct SetupItem {
    pub id: &'static str,
    pub label: &'static str,
    pub status: String,
    pub summary: String,
    pub command: String,
    pub applicable: bool,
}

/// Options for one progressive setup run (from `locaility setup` or the
/// installer's feature step).
#[derive(Default)]
pub struct ProgressiveOpts<'a> {
    pub yes: bool,
    pub dry_run: bool,
    pub reconfigure: bool,
    pub harness_arg: Option<&'a str>,
    pub install_harness: bool,
    pub install_prereqs: bool,
}

/// Status precedence: auto-detection wins, then a recorded "configured",
/// then a recorded "skipped", otherwise "unconfigured".
fn status_for(cfg: &Value, id: &str, auto: bool) -> &'static str {
    let rec = cfg.pointer(&format!("/setup/{id}")).and_then(Value::as_str);
    match (auto, rec) {
        (true, _) | (_, Some("configured")) => "configured",
        (_, Some("skipped")) => "skipped",
        _ => "unconfigured",
    }
}

fn harness_selected(cfg: &Value) -> Option<&str> {
    cfg.pointer("/harness/id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn item(
    id: &'static str,
    label: &'static str,
    auto: bool,
    cfg: &Value,
    summary: String,
    command: String,
    applicable: bool,
) -> SetupItem {
    SetupItem {
        id,
        label,
        status: status_for(cfg, id, auto).to_string(),
        summary,
        command,
        applicable,
    }
}

/// Inspect the feature registry and report each feature's status, summary,
/// and configuration command. Read-only.
pub fn inspect(state_dir: &Path, cfg: &Value) -> Vec<SetupItem> {
    inspect_with_service_path(
        state_dir,
        cfg,
        service::service_file_path(std::env::consts::OS),
    )
}

pub(crate) fn inspect_with_service_path(
    _state_dir: &Path,
    cfg: &Value,
    svc_path: Option<PathBuf>,
) -> Vec<SetupItem> {
    let idle = cfg
        .pointer("/gateway/idle_timeout_s")
        .and_then(Value::as_u64);
    let idle_summary = match idle {
        Some(0) => "idle auto-unload disabled (gateway.idle_timeout_s = 0)".to_string(),
        Some(s) => format!("idle model slots auto-unload after {s}s"),
        None => "idle auto-unload timeout is not set".to_string(),
    };

    let guard = cfg
        .pointer("/gateway/secret_guard")
        .and_then(Value::as_str)
        .map(str::to_string);
    let guard_configured = guard
        .as_deref()
        .is_some_and(|s| matches!(s, "redact" | "block" | "off"));
    let guard_summary = match guard.as_deref() {
        Some(mode @ ("redact" | "block" | "off")) => {
            format!("request secret guard is set to '{mode}'")
        }
        Some(other) => format!("gateway.secret_guard has an unknown value '{other}'"),
        None => "request secret guard uses the default ('redact')".to_string(),
    };

    let rules_level = cfg
        .pointer("/rules/iteration_level")
        .and_then(Value::as_str)
        .and_then(|s| rules::normalize_level(s).ok())
        .unwrap_or(rules::DEFAULT_LEVEL);
    let send_backs = cfg.pointer("/rules/max_send_backs").and_then(Value::as_u64);
    let send_backs_applicable = rules_level != "local-only";
    let send_backs_summary = match send_backs {
        Some(0) => "cloud-to-local send-backs disabled (rules.max_send_backs = 0)".to_string(),
        Some(n) => format!("cloud-to-local send-backs capped at {n} per prompt"),
        None if !send_backs_applicable => "not used in local-only mode".to_string(),
        None => "cloud-to-local send-backs use the default (3)".to_string(),
    };

    let svc_installed = svc_path.as_ref().is_some_and(|p| p.is_file());
    let svc_summary = match &svc_path {
        Some(p) if svc_installed => {
            format!("background gateway service installed ({})", p.display())
        }
        _ => "the gateway does not run as a background service yet".to_string(),
    };

    let hid = harness_selected(cfg);
    let harness_command = format!("locaility harness select {}", hid.unwrap_or("ID"));
    let harness_summary = match hid {
        Some(id) => format!("agent harness '{id}' is wired into config.json"),
        None => "no agent harness is selected yet".to_string(),
    };

    let migrate_applicable = hid.is_some_and(|id| {
        let inv = harness::migrate_scan::scan_inventory(id, &[]);
        !(inv.rules.is_empty()
            && inv.skills.is_empty()
            && inv.mcp.is_empty()
            && inv.agents.is_empty())
    });
    let migrate_summary = if migrate_applicable {
        "migration sources found; rules, skills, MCP servers, and agents can be copied into the harness".to_string()
    } else if hid.is_none() {
        "needs a selected harness first (locaility harness select ID)".to_string()
    } else {
        "no migration sources found on this machine".to_string()
    };

    let prune_val = cfg
        .pointer("/models_cleanup/prune_unused")
        .and_then(Value::as_bool);
    let prune_summary = match prune_val {
        Some(true) => {
            "unused-model pruning enabled (models_cleanup.prune_unused = true)".to_string()
        }
        Some(false) => {
            "unused-model pruning disabled (models_cleanup.prune_unused = false)".to_string()
        }
        None => "unused-model pruning uses the default (true)".to_string(),
    };

    let ups_val = cfg.pointer("/energy/ups/enabled").and_then(Value::as_bool);
    let ups_summary = match ups_val {
        Some(true) => {
            "UPS wall-power telemetry and on-battery model auto-unload enabled".to_string()
        }
        Some(false) => "UPS awareness disabled (energy.ups.enabled = false)".to_string(),
        None => "UPS wall-power telemetry and on-battery unload disabled by default".to_string(),
    };

    vec![
        item(
            "idle_timeout",
            "Idle auto-unload timeout",
            idle.is_some(),
            cfg,
            idle_summary,
            "locaility setup".into(),
            true,
        ),
        item(
            "secret_guard",
            "Request secret guard",
            guard_configured,
            cfg,
            guard_summary,
            "locaility setup".into(),
            true,
        ),
        item(
            "cloud_send_backs",
            "Cloud-to-local send-backs",
            send_backs.is_some(),
            cfg,
            send_backs_summary,
            "locaility setup".into(),
            send_backs_applicable,
        ),
        item(
            "service",
            "Background gateway service",
            svc_installed,
            cfg,
            svc_summary,
            "locaility service install".into(),
            svc_path.is_some(),
        ),
        item(
            "harness",
            "Agent harness",
            hid.is_some(),
            cfg,
            harness_summary,
            harness_command,
            true,
        ),
        item(
            "harness_migrate",
            "Harness migration",
            false,
            cfg,
            migrate_summary,
            "locaility harness migrate".into(),
            migrate_applicable,
        ),
        item(
            "models_cleanup",
            "Unused-model pruning",
            prune_val.is_some(),
            cfg,
            prune_summary,
            "locaility setup --set prune_unused=true".into(),
            true,
        ),
        item(
            "energy_ups",
            "UPS power awareness",
            ups_val.is_some(),
            cfg,
            ups_summary,
            "locaility setup --set ups_enabled=true".into(),
            true,
        ),
    ]
}

/// Validate and record a feature status in an in-memory config value.
pub fn mark_status(cfg: &mut Value, id: &str, status: &str) -> Result<(), String> {
    if !FEATURE_IDS.contains(&id) {
        return Err(format!(
            "unknown setup feature '{id}' (valid: {})",
            FEATURE_IDS.join(", ")
        ));
    }
    if !MARK_STATUSES.contains(&status) && status != "unconfigured" {
        return Err(format!(
            "invalid status '{status}' (valid: {}, unconfigured)",
            MARK_STATUSES.join(", ")
        ));
    }
    cfg.as_object_mut()
        .ok_or_else(|| "config.json is not an object".to_string())?
        .entry("setup".to_string())
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| "config setup section is not an object".to_string())?
        .insert(id.into(), json!(status));
    Ok(())
}

/// Best-effort: record a status in the saved config.json (backing it up
/// first). Does nothing when there is no saved config yet; never fails the
/// caller.
pub fn mark_saved_status(state_dir: &Path, id: &str, status: &str) {
    let path = state_dir.join("config.json");
    if !path.is_file() {
        return;
    }
    let mut cfg = load_config_json(state_dir);
    if mark_status(&mut cfg, id, status).is_err() {
        return;
    }
    let _ = version::backup_config(state_dir);
    let _ = kit::atomic_write(
        &path,
        serde_json::to_string_pretty(&cfg)
            .unwrap_or_default()
            .as_bytes(),
        None,
    );
}
