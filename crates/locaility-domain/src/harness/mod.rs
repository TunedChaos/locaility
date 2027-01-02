// crates/locaility-domain/src/harness/mod.rs
//! Local agent harness catalog: detection, multi-axis rubric schema, graveyard
//! integrity registry, custom drop-in overlays, `auto` selection config, and
//! two-stage prerequisite/installer wiring.

pub mod auto_select;
pub mod bridge_advisor;
pub mod bridge_verify;
pub mod bridges;
pub mod bridges_detect;
mod cli;
mod cli_bridges;
mod cli_ext;
mod cli_portability;
pub mod custom;
mod docs;
mod docs_ext;
pub mod install_timeout;
mod intel_parse;
pub mod intel_sync;
pub mod licensing;
pub mod mcp_advisor;
pub mod mcp_clients;
mod migrate;
pub mod migrate_apply;
mod migrate_assets;
mod migrate_mcp;
pub mod migrate_scan;
mod migrate_sources;
pub mod portability;
pub mod prereqs;
pub mod pty_prompts;
pub mod pty_session;
mod pty_spawn;
pub mod recommend;
pub mod rubric;
pub mod runner;
pub mod test_drive;
pub mod upgrade_advisor;
pub mod verify_install;
pub mod wire;

pub use licensing::HarnessLicensing;
pub use rubric::*;

#[cfg(test)]
mod bridges_tests;
#[cfg(test)]
mod review_v024_tests;
#[cfg(test)]
#[path = "mod_tests.rs"]
mod tests;

pub use cli::cmd_harness;
pub use migrate::cmd_migrate;

use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cli_install::prompt_line;
use crate::cli_kit::load_config_json;
use crate::kit;
use crate::runtime;
use crate::version;

use cli::{confirm, print_table, run_install_cmd};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct HarnessCapabilities {
    pub multi_model: bool,
    pub non_interactive: bool,
    pub read_only_agent: bool,
    pub rules: bool,
    pub skills: bool,
    pub mcp: bool,
    pub custom_agents: bool,
    pub weak_tool_call_fallback: bool,
}

fn default_protocol() -> String {
    "openai".to_string()
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct HarnessEntry {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub tier: HarnessTier,
    #[serde(default = "default_protocol")]
    pub protocol: String,
    #[serde(default)]
    pub recommended: bool,
    #[serde(default)]
    pub legacy: bool,
    pub footprint: String,
    pub fit: String,
    #[serde(default)]
    pub binaries: Vec<String>,
    #[serde(default)]
    pub extra_dirs: Vec<String>,
    #[serde(default)]
    pub prereqs: Vec<String>,
    pub config_path: String,
    pub install_cmd: Option<String>,
    #[serde(default)]
    pub install_cmd_windows: Option<String>,
    pub run_template: String,
    pub read_only_template: Option<String>,
    #[serde(default)]
    pub stdin_prompt: bool,
    #[serde(default)]
    pub wire_strategy: WireStrategy,
    #[serde(default)]
    pub mcp_format: Option<McpFormat>,
    #[serde(default)]
    pub env_vars: BTreeMap<String, String>,
    #[serde(default)]
    pub source_repo: Option<String>,
    #[serde(default)]
    pub rubric: HarnessRubric,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub licensing: Option<HarnessLicensing>,
    #[serde(default)]
    pub pairing_hints: PairingHints,
    #[serde(default)]
    pub native_skill_dirs: Vec<String>,
    #[serde(default)]
    pub rules_path: Option<String>,
    #[serde(default)]
    pub skills_dir: Option<String>,
    #[serde(default)]
    pub agents_dir: Option<String>,
    #[serde(default)]
    pub mcp_config_path: Option<String>,
    pub capabilities: HarnessCapabilities,
}

impl HarnessEntry {
    pub fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }

    pub fn effective_install_cmd(&self) -> Option<&str> {
        if cfg!(windows) {
            self.install_cmd_windows
                .as_deref()
                .or(self.install_cmd.as_deref())
        } else {
            self.install_cmd.as_deref()
        }
    }

    pub fn effective_wire_strategy(&self) -> WireStrategy {
        if self.wire_strategy != WireStrategy::Auto {
            return self.wire_strategy;
        }
        match self.id.as_str() {
            "opencode" => WireStrategy::JsonOpencode,
            "goose" => WireStrategy::JsonGoose,
            "crush" => WireStrategy::JsonCrush,
            "cecli" | "aider" => WireStrategy::YamlAider,
            _ => WireStrategy::EnvProfile,
        }
    }

    pub fn effective_mcp_format(&self) -> Option<McpFormat> {
        if self.mcp_format.is_some() {
            return self.mcp_format;
        }
        match self.id.as_str() {
            "opencode" => Some(McpFormat::JsonOpencode),
            "crush" | "cecli" => Some(McpFormat::JsonMcpServers),
            "goose" => Some(McpFormat::YamlGoose),
            _ => None,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_auto_id() -> String {
    "auto".to_string()
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct HarnessConfigBlock {
    #[serde(default = "default_auto_id")]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_path: Option<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dismissed_recommendations: Vec<String>,
    #[serde(default = "default_true")]
    pub auto_sync_installed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom: Vec<HarnessEntry>,
}

impl Default for HarnessConfigBlock {
    fn default() -> Self {
        Self {
            id: default_auto_id(),
            config_path: None,
            exclude: Vec::new(),
            dismissed_recommendations: Vec::new(),
            auto_sync_installed: true,
            custom: Vec::new(),
        }
    }
}

impl HarnessConfigBlock {
    pub fn is_auto(&self) -> bool {
        let trimmed = self.id.trim();
        trimmed.eq_ignore_ascii_case("auto") || trimmed.to_ascii_lowercase().starts_with("auto:")
    }
}

#[derive(Debug, Clone)]
pub struct DetectedHarness {
    pub id: String,
    pub installed: bool,
    pub binary: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct SyncResult {
    pub id: String,
    pub path: PathBuf,
    pub action: String,
    pub backup: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct HarnessesCatalog {
    pub harnesses: Vec<HarnessEntry>,
    #[serde(default)]
    pub graveyard: Vec<GraveyardEntry>,
}

pub fn load_catalog_with_dropins(
    state_dir: &Path,
    dropin_dir: Option<&Path>,
) -> Result<HarnessesCatalog, String> {
    let raw = kit::read_kit_text(
        state_dir,
        "rules/harnesses.json",
        kit::EMBEDDED_HARNESSES_JSON,
    );
    let mut catalog: HarnessesCatalog =
        serde_json::from_str(&raw).map_err(|e| format!("bad harnesses.json: {e}"))?;
    if let Ok(embedded) = serde_json::from_str::<HarnessesCatalog>(kit::EMBEDDED_HARNESSES_JSON) {
        for entry in &mut catalog.harnesses {
            if entry.licensing.is_none() {
                entry.licensing = embedded
                    .harnesses
                    .iter()
                    .find(|b| b.id == entry.id)
                    .and_then(|b| b.licensing.clone());
            }
        }
    }

    let cfg = load_config_json(state_dir);
    let cfg_block = load_harness_config_block(&cfg);
    if !cfg_block.custom.is_empty() {
        catalog.harnesses =
            custom::merge_harnesses(catalog.harnesses, cfg_block.custom, &catalog.graveyard);
    }

    let mut dropin_dirs = Vec::new();
    if let Some(explicit) = dropin_dir {
        dropin_dirs.push(explicit.to_path_buf());
    } else {
        let state_dropins = state_dir.join("harnesses.d");
        if state_dropins.is_dir() {
            dropin_dirs.push(state_dropins);
        }
        if !cfg!(test) || std::env::var_os("LOCAILITY_HARNESSES_D").is_some() {
            let def = custom::default_dropin_dir();
            if !dropin_dirs.contains(&def) {
                dropin_dirs.push(def);
            }
        }
    }
    for dir in dropin_dirs {
        let overlays = custom::load_custom_dropins(&dir)?;
        if !overlays.is_empty() {
            catalog.harnesses =
                custom::merge_harnesses(catalog.harnesses, overlays, &catalog.graveyard);
        }
    }

    Ok(catalog)
}

pub fn load_catalog(state_dir: &Path) -> Result<HarnessesCatalog, String> {
    load_catalog_with_dropins(state_dir, None)
}

pub fn load_harnesses(state_dir: &Path) -> Result<Vec<HarnessEntry>, String> {
    Ok(load_catalog(state_dir)?.harnesses)
}

pub fn find_graveyard_match<'a>(
    graveyard: &'a [GraveyardEntry],
    query: &str,
) -> Option<&'a GraveyardEntry> {
    graveyard.iter().find(|g| g.matches_query(query))
}

pub fn load_harness_config_block(cfg: &Value) -> HarnessConfigBlock {
    cfg.get("harness")
        .and_then(|v| serde_json::from_value::<HarnessConfigBlock>(v.clone()).ok())
        .unwrap_or_default()
}

pub fn is_valid_auto_selector(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "auto" | "auto:edit" | "auto:build" | "auto:review" | "auto:unattended" | "auto:triage"
    )
}

pub fn save_auto_selection(
    state_dir: &Path,
    auto_selector: &str,
    exclude: Option<&[String]>,
    dry_run: bool,
) -> Result<(), String> {
    let selector = auto_selector.trim();
    if !is_valid_auto_selector(selector) {
        return Err(format!(
            "invalid auto harness selector '{selector}' (expected auto or auto:<edit|build|review|unattended|triage>)"
        ));
    }
    if dry_run {
        println!(
            "  would save auto harness '{}' to {}",
            selector,
            state_dir.join("config.json").display()
        );
        return Ok(());
    }
    let path = state_dir.join("config.json");
    let mut cfg = load_config_json(state_dir);
    let existing = load_harness_config_block(&cfg);
    let next_exclude = exclude.map(<[String]>::to_vec).unwrap_or(existing.exclude);
    let obj = cfg
        .as_object_mut()
        .ok_or_else(|| "config.json is not an object".to_string())?;
    let mut h_obj = json!({
        "id": selector,
        "auto_sync_installed": existing.auto_sync_installed,
        "exclude": next_exclude,
    });
    if !existing.dismissed_recommendations.is_empty() {
        h_obj["dismissed_recommendations"] = json!(existing.dismissed_recommendations);
    }
    if !existing.custom.is_empty() {
        h_obj["custom"] = serde_json::to_value(&existing.custom).unwrap_or_else(|_| json!([]));
    }
    obj.insert("harness".into(), h_obj);
    crate::setup::mark_status(&mut cfg, "harness", "configured")
        .map_err(|e| format!("setup status not recorded: {e}"))?;
    if path.is_file() {
        let _ = version::backup_config(state_dir);
    }
    kit::atomic_write(
        &path,
        serde_json::to_string_pretty(&cfg)
            .unwrap_or_default()
            .as_bytes(),
        None,
    )
}

pub fn detect_binary(entry: &HarnessEntry) -> Option<PathBuf> {
    for bin in &entry.binaries {
        if let Some(p) = runtime::which(bin) {
            return Some(p);
        }
        for dir in &entry.extra_dirs {
            let cand = runtime::expand_home(dir).join(bin);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

pub fn detect_all(state_dir: &Path) -> Vec<DetectedHarness> {
    load_harnesses(state_dir)
        .unwrap_or_default()
        .iter()
        .map(|e| {
            let binary = detect_binary(e);
            DetectedHarness {
                installed: binary.is_some(),
                binary,
                id: e.id.clone(),
            }
        })
        .collect()
}

pub fn recommended_id(profile: &str, detected: &[DetectedHarness]) -> String {
    let preferred = if profile == "cpu" {
        "cecli"
    } else {
        "opencode"
    };
    let installed = |id: &str| detected.iter().any(|d| d.id == id && d.installed);
    if installed(preferred) {
        return preferred.to_string();
    }
    detected
        .iter()
        .find(|d| d.installed)
        .map(|d| d.id.clone())
        .unwrap_or_else(|| preferred.to_string())
}

pub fn first_installed_id(detected: &[DetectedHarness]) -> Option<String> {
    detected.iter().find(|d| d.installed).map(|d| d.id.clone())
}

fn find_entry<'a>(entries: &'a [HarnessEntry], id: &str) -> Result<&'a HarnessEntry, String> {
    entries
        .iter()
        .find(|e| e.id == id)
        .ok_or_else(|| format!("unknown harness '{id}' (see: locaility harness list)"))
}

fn save_selection(state_dir: &Path, entry: &HarnessEntry, dry_run: bool) -> Result<(), String> {
    if dry_run {
        println!(
            "  would save harness '{}' to {}",
            entry.id,
            state_dir.join("config.json").display()
        );
        return Ok(());
    }
    let path = state_dir.join("config.json");
    let mut cfg = load_config_json(state_dir);
    let existing_block = load_harness_config_block(&cfg);
    let obj = cfg
        .as_object_mut()
        .ok_or_else(|| "config.json is not an object".to_string())?;
    let mut h_obj = json!({
        "id": entry.id,
        "config_path": entry.config_path,
        "auto_sync_installed": existing_block.auto_sync_installed,
    });
    if !existing_block.exclude.is_empty() {
        h_obj["exclude"] = json!(existing_block.exclude);
    }
    if !existing_block.dismissed_recommendations.is_empty() {
        h_obj["dismissed_recommendations"] = json!(existing_block.dismissed_recommendations);
    }
    if !existing_block.custom.is_empty() {
        h_obj["custom"] =
            serde_json::to_value(&existing_block.custom).unwrap_or_else(|_| json!([]));
    }
    obj.insert("harness".into(), h_obj);
    crate::setup::mark_status(&mut cfg, "harness", "configured")
        .map_err(|e| format!("setup status not recorded: {e}"))?;
    if path.is_file() {
        let _ = version::backup_config(state_dir);
    }
    kit::atomic_write(
        &path,
        serde_json::to_string_pretty(&cfg)
            .unwrap_or_default()
            .as_bytes(),
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn install_step_with_prereqs(
    state_dir: &Path,
    cfg_val: &mut Value,
    profile: &str,
    harness_arg: Option<&str>,
    install_missing: bool,
    install_prereqs: bool,
    yes: bool,
    dry_run: bool,
) -> Result<(), String> {
    let entries = load_harnesses(state_dir)?;
    let detected = detect_all(state_dir);
    print_table(&detected);

    let installed = |id: &str| detected.iter().any(|d| d.id == id && d.installed);
    let saved = cfg_val
        .pointer("/harness/id")
        .and_then(Value::as_str)
        .map(str::to_string);

    let chosen: Option<&HarnessEntry> = if let Some(id) = harness_arg {
        if is_valid_auto_selector(id) {
            cfg_val.as_object_mut().unwrap().insert(
                "harness".into(),
                json!({"id": id.trim(), "auto_sync_installed": true}),
            );
            let _ = wire::sync_installed_harnesses(state_dir, cfg_val, dry_run);
            return Ok(());
        }
        let entry = find_entry(&entries, id)?;
        if installed(&entry.id) {
            Some(entry)
        } else if install_missing {
            let Some(cmd) = entry.effective_install_cmd() else {
                return Err(format!("'{}' has no install command", entry.id));
            };
            prereqs::ensure_prereqs_cli(Some(&entry.id), &entry.prereqs, install_prereqs, dry_run)?;
            if dry_run {
                println!("  would run install command: {cmd}");
            } else {
                run_install_cmd(cmd)?;
            }
            Some(entry)
        } else if yes || !std::io::stdin().is_terminal() {
            println!(
                "  '{}' is not installed; skipping (use --install-harness to allow)",
                entry.id
            );
            return Ok(());
        } else {
            let Some(cmd) = entry.install_cmd.as_deref() else {
                println!(
                    "  '{}' is not installed and has no install command; skipping",
                    entry.id
                );
                return Ok(());
            };
            prereqs::ensure_prereqs_cli(Some(&entry.id), &entry.prereqs, false, dry_run)?;
            println!("  {} is not installed. Install it now?", entry.id);
            println!("    {cmd}");
            if !confirm("install") {
                println!("  skipped; re-run install with --install-harness to allow installs");
                return Ok(());
            }
            if dry_run {
                println!("  would run install command: {cmd}");
            } else {
                run_install_cmd(cmd)?;
            }
            Some(entry)
        }
    } else if yes {
        if let Some(id) = saved.filter(|id| installed(id)) {
            entries.iter().find(|e| e.id == id)
        } else {
            first_installed_id(&detected)
                .as_deref()
                .and_then(|id| entries.iter().find(|e| e.id == id))
        }
    } else {
        if !std::io::stdin().is_terminal() {
            println!("  (no terminal: skipping harness selection; use --harness ID or --yes)");
            return Ok(());
        }
        let rec = recommended_id(profile, &detected);
        let rec_entry = entries.iter().find(|e| e.id == rec);
        let rec_note = match rec_entry {
            Some(e) if installed(&e.id) => "installed".to_string(),
            Some(e) => format!("not installed ({} available)", e.fit),
            None => "unknown".to_string(),
        };
        println!(
            "  recommended: {rec} ({rec_note}); other options: {}",
            entries
                .iter()
                .filter(|e| e.id != rec)
                .take(8)
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        let answer = prompt_line("Choose a harness (id, 'auto', '?', or skip)", "skip");
        let answer = if answer.trim() == "?" {
            recommend::run_guided_picker(state_dir, cfg_val)?.unwrap_or_else(|| "skip".to_string())
        } else {
            answer
        };
        if answer == "skip" || answer.is_empty() {
            println!("  skipped; run 'locaility harness select <id|auto>' later to wire one");
            return Ok(());
        }
        if is_valid_auto_selector(&answer) {
            cfg_val
                .as_object_mut()
                .unwrap()
                .insert("harness".into(), json!({"id": answer.trim()}));
            println!("  selected dynamic harness mode '{}'", answer.trim());
            return Ok(());
        }
        let entry = find_entry(&entries, &answer)?;
        if !installed(&entry.id) {
            let Some(cmd) = entry.install_cmd.as_deref() else {
                println!(
                    "  '{}' is not installed and has no install command; skipping",
                    entry.id
                );
                return Ok(());
            };
            prereqs::ensure_prereqs_cli(Some(&entry.id), &entry.prereqs, false, dry_run)?;
            println!("  {} is not installed. Install it now?", entry.id);
            println!("    {cmd}");
            if !confirm("install") {
                println!("  skipped; re-run install with --install-harness to allow installs");
                return Ok(());
            }
            if dry_run {
                println!("  would run install command: {cmd}");
            } else {
                run_install_cmd(cmd)?;
            }
        }
        Some(entry)
    };

    let Some(entry) = chosen else {
        println!("  no harness installed; skipping (see 'locaility harness list')");
        return Ok(());
    };

    cfg_val.as_object_mut().unwrap().insert(
        "harness".into(),
        json!({"id": entry.id, "config_path": entry.config_path}),
    );
    match wire::sync_harness_config(entry, cfg_val, dry_run) {
        Ok(res) => {
            let bak = res
                .backup
                .map(|b| format!("  backup: {}", b.display()))
                .unwrap_or_default();
            println!(
                "  {:<9} {} {}{}",
                entry.id,
                res.action,
                res.path.display(),
                bak
            );
        }
        Err(e) => println!("  WARNING: harness config sync failed: {e}"),
    }
    Ok(())
}
