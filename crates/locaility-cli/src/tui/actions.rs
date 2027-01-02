// crates/locaility-cli/src/tui/actions.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Interactive mutation helpers for `locaility tui` (`[a]` Auto model,
//! `[i]` cooked-TTY harness installation and auto-wiring).

#[cfg(unix)]
use std::io::{self, Write};
#[cfg(unix)]
use std::path::Path;

#[cfg(unix)]
use serde_json::json;

#[cfg(unix)]
use crate::cli_kit::load_config_json;
#[cfg(unix)]
use crate::harness::intel_sync::load_verified_harness_intel;
#[cfg(unix)]
use crate::harness::prereqs::{ensure_prereqs_cli, run_cmd_with_augmented_path};
#[cfg(unix)]
use crate::harness::{find_graveyard_match, load_catalog, wire};
#[cfg(unix)]
use crate::kit;
#[cfg(unix)]
use crate::version;

#[cfg(unix)]
pub(super) fn set_default_model_auto(state_dir: &Path) -> Result<(), String> {
    let path = state_dir.join("config.json");
    let mut cfg = load_config_json(state_dir);
    let obj = cfg
        .as_object_mut()
        .ok_or_else(|| "config.json is not an object".to_string())?;
    obj.insert("default_model".to_string(), json!("auto"));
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

#[cfg(unix)]
pub(super) fn run_interactive_install_in_cooked_tty(state_dir: &Path, hid: &str) -> String {
    let Ok(catalog) = load_catalog(state_dir) else {
        return "failed loading harness catalog".to_string();
    };
    let mut all_g = catalog.graveyard;
    if let Some(hi) = load_verified_harness_intel(state_dir) {
        all_g.extend(hi.graveyard_updates);
    }
    if let Some(g) = find_graveyard_match(&all_g, hid) {
        return format!(
            "'{}' is blocked by the harness graveyard ({}): {}",
            g.id, g.status, g.reason
        );
    }
    let Some(entry) = catalog.harnesses.into_iter().find(|e| e.id == hid) else {
        return format!("unknown harness '{hid}'");
    };
    let Some(cmd) = entry.effective_install_cmd() else {
        return format!("'{hid}' has no install command");
    };
    println!(
        "== Interactive Harness Install: {} ({})",
        entry.display_name(),
        entry.id
    );
    if let Err(e) = ensure_prereqs_cli(Some(&entry.id), &entry.prereqs, false, false) {
        return format!("prerequisite step skipped/failed: {e}");
    }
    println!("Running installer: {cmd}\n");
    let status_msg = match run_cmd_with_augmented_path(cmd) {
        Ok(()) => {
            let cfg = load_config_json(state_dir);
            match wire::sync_harness_config(&entry, &cfg, false) {
                Ok(res) => format!("installed and wired '{}' ({})", entry.id, res.action),
                Err(e) => format!("installed '{}'; wire warning: {e}", entry.id),
            }
        }
        Err(e) => format!("install failed for '{}': {e}", entry.id),
    };
    print!("\n{status_msg}\nPress Enter to return to locaility tui...");
    let _ = io::stdout().flush();
    let mut dummy = String::new();
    let _ = io::stdin().read_line(&mut dummy);
    status_msg
}
