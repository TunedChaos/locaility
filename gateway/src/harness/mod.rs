// gateway/src/harness/mod.rs
//! Local agent harness catalog: detection, selection, and installer wiring.
//! The catalog lives in rules/harnesses.json (embedded as a fallback); the
//! chosen harness is saved in config.json under "harness" and re-synced to the
//! harness config file by wire.rs. Nothing is ever downloaded or installed
//! without explicit consent.

mod cli;
mod docs;
pub mod mcp_clients;
mod migrate;
mod migrate_apply;
mod migrate_assets;
mod migrate_mcp;
pub(crate) mod migrate_scan;
mod migrate_sources;
pub mod prereqs;
pub mod wire;

pub use cli::cmd_harness;
pub use migrate::cmd_migrate;

use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::Serialize;
use serde_json::{json, Value};

use crate::cli_install::prompt_line;
use crate::cli_kit::load_config_json;
use crate::kit;
use crate::runtime;
use crate::version;

use cli::{confirm, print_table, run_install_cmd};

#[derive(Debug, Clone, Deserialize, Serialize)]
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

#[derive(Debug, Clone, Deserialize)]
pub struct HarnessEntry {
    pub id: String,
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
    pub config_path: String,
    pub install_cmd: Option<String>,
    pub run_template: String,
    pub read_only_template: Option<String>,
    #[serde(default)]
    pub native_skill_dirs: Vec<String>,
    /// Optional migration destinations for `locaility harness migrate`
    /// (rules file, skills dir, custom-agents dir, MCP config file).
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
    /// "created", "updated", "unchanged", or the "would ..." forms in dry runs.
    pub action: String,
    pub backup: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
struct HarnessesFile {
    harnesses: Vec<HarnessEntry>,
}

/// Load the catalog from the kit checkout when available, else the embedded copy.
pub fn load_harnesses(state_dir: &Path) -> Result<Vec<HarnessEntry>, String> {
    let raw = kit::read_kit_text(
        state_dir,
        "rules/harnesses.json",
        kit::EMBEDDED_HARNESSES_JSON,
    );
    let parsed: HarnessesFile =
        serde_json::from_str(&raw).map_err(|e| format!("bad harnesses.json: {e}"))?;
    Ok(parsed.harnesses)
}

/// Locate a harness binary on PATH or in its extra dirs (~ expanded).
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

/// Detect every catalog harness in priority order.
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

/// The harness to suggest for a profile: the profile default (cecli on cpu,
/// opencode otherwise) when installed, else the first installed harness, else
/// the profile default so the interactive flow can offer to install it.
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

/// First installed harness in catalog priority order.
pub fn first_installed_id(detected: &[DetectedHarness]) -> Option<String> {
    detected.iter().find(|d| d.installed).map(|d| d.id.clone())
}

fn find_entry<'a>(entries: &'a [HarnessEntry], id: &str) -> Result<&'a HarnessEntry, String> {
    entries
        .iter()
        .find(|e| e.id == id)
        .ok_or_else(|| format!("unknown harness '{id}' (see: locaility harness list)"))
}

/// Save the selection into `<state>/config.json` under "harness", backing the
/// existing config up first. Atomic; no-op under `dry_run`.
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
    let obj = cfg
        .as_object_mut()
        .ok_or_else(|| "config.json is not an object".to_string())?;
    obj.insert(
        "harness".into(),
        json!({"id": entry.id, "config_path": entry.config_path}),
    );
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

/// Installer step: detect harnesses, choose one, wire it into config.json
/// before the installer writes it. Under `--yes` this never installs anything
/// (that needs `install_missing`) and never fails the install when nothing is
/// installed; under `--dry-run` nothing is written or executed.
pub fn install_step(
    state_dir: &Path,
    cfg_val: &mut Value,
    profile: &str,
    harness_arg: Option<&str>,
    install_missing: bool,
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
        let entry = find_entry(&entries, id)?;
        if installed(&entry.id) {
            Some(entry)
        } else if install_missing {
            let Some(cmd) = entry.install_cmd.as_deref() else {
                return Err(format!("'{}' has no install command", entry.id));
            };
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
        // Never install silently: only wire an already installed harness.
        if let Some(id) = saved.filter(|id| installed(id)) {
            entries.iter().find(|e| e.id == id)
        } else {
            first_installed_id(&detected)
                .as_deref()
                .and_then(|id| entries.iter().find(|e| e.id == id))
        }
    } else {
        // Interactive: suggest the profile default, allow skipping.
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
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        let answer = prompt_line("Choose a harness (or skip)", "skip");
        if answer == "skip" || answer.is_empty() {
            println!("  skipped; run 'locaility harness select <id>' later to wire one");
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn det(id: &str, installed: bool) -> DetectedHarness {
        DetectedHarness {
            id: id.to_string(),
            installed,
            binary: None,
        }
    }

    fn entry(id: &str) -> HarnessEntry {
        serde_json::from_value(json!({
            "id": id,
            "footprint": "test",
            "fit": "test",
            "binaries": [format!("fake-{id}-binary")],
            "extra_dirs": [],
            "config_path": format!("~/.config/{id}/config.json"),
            "install_cmd": null,
            "run_template": "{prompt}",
            "read_only_template": null,
            "native_skill_dirs": [],
            "capabilities": {
                "multi_model": true, "non_interactive": true, "read_only_agent": false,
                "rules": true, "skills": false, "mcp": true, "custom_agents": false,
                "weak_tool_call_fallback": false
            }
        }))
        .unwrap()
    }

    #[test]
    fn embedded_catalog_has_five_harnesses_in_priority_order() {
        let entries: Vec<HarnessEntry> =
            serde_json::from_str::<HarnessesFile>(kit::EMBEDDED_HARNESSES_JSON)
                .unwrap()
                .harnesses;
        let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["opencode", "goose", "crush", "cecli", "aider"]);
        assert!(entries[0].recommended);
        assert!(entries[4].legacy);
        assert!(!entries[4].install_cmd.is_some());
        assert!(entries[3].capabilities.weak_tool_call_fallback);
        assert!(entries[0].capabilities.read_only_agent);
        // Migration destinations: optional per harness, null when unsupported.
        assert_eq!(
            entries[0].rules_path.as_deref(),
            Some("~/.config/opencode/AGENTS.md")
        );
        assert_eq!(
            entries[0].skills_dir.as_deref(),
            Some("~/.config/opencode/skills")
        );
        assert_eq!(
            entries[0].agents_dir.as_deref(),
            Some("~/.config/opencode/agents")
        );
        assert_eq!(
            entries[0].mcp_config_path.as_deref(),
            Some("~/.config/opencode/opencode.json")
        );
        assert_eq!(
            entries[1].rules_path.as_deref(),
            Some("~/.config/goose/.goosehints")
        );
        assert_eq!(entries[1].skills_dir, None);
        assert_eq!(entries[1].agents_dir, None);
        assert_eq!(
            entries[1].mcp_config_path.as_deref(),
            Some("~/.config/goose/config.yaml")
        );
        assert_eq!(
            entries[2].rules_path.as_deref(),
            Some("~/.config/crush/CRUSH.md")
        );
        assert_eq!(entries[3].skills_dir.as_deref(), Some("~/.cecli/skills"));
        assert_eq!(entries[3].agents_dir.as_deref(), Some("~/.cecli/agents"));
        assert_eq!(
            entries[3].mcp_config_path.as_deref(),
            Some("~/.cecli/mcp.json")
        );
        assert_eq!(
            entries[4].rules_path.as_deref(),
            Some("~/.config/locaility/local-first.md")
        );
        assert_eq!(entries[4].skills_dir, None);
        assert_eq!(entries[4].agents_dir, None);
        assert_eq!(entries[4].mcp_config_path, None);
    }

    #[test]
    fn recommended_and_first_installed() {
        let detected = vec![
            det("opencode", false),
            det("goose", true),
            det("aider", true),
        ];
        assert_eq!(recommended_id("llamacpp-single", &detected), "goose");
        assert_eq!(recommended_id("cpu", &detected), "goose");
        assert_eq!(first_installed_id(&detected), Some("goose".to_string()));
        let none = vec![det("opencode", false), det("goose", false)];
        assert_eq!(recommended_id("cpu", &none), "cecli");
        assert_eq!(recommended_id("mlx-apple", &none), "opencode");
        assert_eq!(first_installed_id(&none), None);
        let all = vec![det("opencode", true)];
        assert_eq!(recommended_id("cpu", &all), "opencode");
    }

    #[test]
    fn detect_binary_finds_fake_in_extra_dir() {
        let dir = std::env::temp_dir().join("locaility-harness-detect");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("fake-harness-binary");
        std::fs::write(&bin, b"#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut e = entry("harness");
        e.extra_dirs = vec![dir.to_str().unwrap().to_string()];
        assert_eq!(detect_binary(&e), Some(bin));
        e.extra_dirs = vec![];
        assert!(detect_binary(&e).is_none() || cfg!(windows));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_harnesses_parses_embedded_fallback() {
        // A state dir without a kit-root file still resolves via ancestors;
        // either path must yield the same five ids.
        let dir = std::env::temp_dir().join("locaility-harness-load");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let entries = load_harnesses(&dir).unwrap();
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[0].id, "opencode");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_selection_writes_harness_block_with_backup() {
        let dir = std::env::temp_dir().join("locaility-harness-save");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("config.json");
        std::fs::write(&cfg_path, r#"{"models": {"q": {}}}"#).unwrap();
        let e = entry("crush");
        save_selection(&dir, &e, false).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(v["harness"]["id"], "crush");
        assert_eq!(v["models"]["q"], json!({}));
        let baks: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|r| r.ok().map(|r| r.file_name().to_string_lossy().to_string()))
            .filter(|n| n.contains("locaility-bak"))
            .collect();
        assert_eq!(baks.len(), 1);
        // Dry run changes nothing.
        save_selection(&dir, &e, true).unwrap();
        let v2: Value = serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(v2["harness"]["id"], "crush");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
