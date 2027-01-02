// crates/locaility-domain/src/harness/custom.rs
//! User harness drop-in loader (`~/.config/locaility/harnesses.d/*.json` and
//! `config.json["harness"]["custom"]`) and overlay merger.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::runtime;

use super::{GraveyardEntry, HarnessEntry};

pub fn default_dropin_dir() -> PathBuf {
    if let Ok(raw) = std::env::var("LOCAILITY_HARNESSES_D") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    runtime::expand_home("~/.config/locaility/harnesses.d")
}

fn parse_dropin_value(val: Value, src: &Path) -> Result<Vec<HarnessEntry>, String> {
    if val.is_array() {
        return serde_json::from_value(val)
            .map_err(|e| format!("bad custom harness array in {}: {e}", src.display()));
    }
    if let Some(arr) = val.get("harnesses") {
        return serde_json::from_value(arr.clone())
            .map_err(|e| format!("bad 'harnesses' list in {}: {e}", src.display()));
    }
    let single: HarnessEntry = serde_json::from_value(val)
        .map_err(|e| format!("bad custom harness entry in {}: {e}", src.display()))?;
    Ok(vec![single])
}

pub fn is_valid_harness_id(raw: &str) -> bool {
    let s = raw.trim();
    !s.is_empty()
        && s.len() <= 64
        && s == raw
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn load_custom_dropins(dropin_dir: &Path) -> Result<Vec<HarnessEntry>, String> {
    if !dropin_dir.is_dir() {
        return Ok(Vec::new());
    }
    let rd = fs::read_dir(dropin_dir)
        .map_err(|e| format!("cannot read {}: {e}", dropin_dir.display()))?;
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        })
        .collect();
    files.sort();

    let mut out = Vec::new();
    for file in files {
        let Ok(raw) = fs::read_to_string(&file) else {
            eprintln!(
                "locaility: skipping unreadable custom harness drop-in {}",
                file.display()
            );
            continue;
        };
        let val: Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(e) => {
                eprintln!(
                    "locaility: skipping malformed custom harness drop-in {}: {e}",
                    file.display()
                );
                continue;
            }
        };
        let parsed = match parse_dropin_value(val, &file) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("locaility: skipping invalid custom harness drop-in: {e}");
                continue;
            }
        };
        for entry in parsed {
            if !is_valid_harness_id(&entry.id) {
                eprintln!(
                    "locaility: skipping custom harness with unsafe id '{}' in {}",
                    entry.id,
                    file.display()
                );
                continue;
            }
            out.push(entry);
        }
    }
    Ok(out)
}

fn blocked_by_integrity_graveyard(entry: &HarnessEntry, graveyard: &[GraveyardEntry]) -> bool {
    graveyard.iter().any(|g| {
        g.status == "integrity_flagged"
            && (g.matches_query(&entry.id)
                || entry
                    .source_repo
                    .as_deref()
                    .is_some_and(|repo| g.matches_query(repo)))
    })
}

pub fn merge_harnesses(
    mut base: Vec<HarnessEntry>,
    overlays: Vec<HarnessEntry>,
    graveyard: &[GraveyardEntry],
) -> Vec<HarnessEntry> {
    for overlay in overlays {
        if !is_valid_harness_id(&overlay.id) || blocked_by_integrity_graveyard(&overlay, graveyard)
        {
            continue;
        }
        if let Some(existing) = base.iter_mut().find(|e| e.id == overlay.id) {
            *existing = overlay;
        } else {
            base.push(overlay);
        }
    }
    base
}
