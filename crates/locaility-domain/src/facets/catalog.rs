// crates/locaility-domain/src/facets/catalog.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Declarative universal capability facet catalog loader (`rules/facets.json`
//! embedded fallback + `~/.config/locaility/facets.d/*.json` user drop-ins).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{FacetPath, Modality};
use crate::selector::Tier;

/// Execution environment and companion bridge hints associated with a facet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FacetExecutionNeeds {
    #[serde(default)]
    pub requires_mcp: bool,
    #[serde(default)]
    pub prefers_batch_cli: bool,
    #[serde(default)]
    pub prefers_vlm_critic: bool,
    #[serde(default)]
    pub requires_gui_grounding: bool,
    #[serde(default)]
    pub companion_bridges: Vec<String>,
    #[serde(default)]
    pub host_binaries: Vec<String>,
}

/// Declarative seed entry in `rules/facets.json` or `facets.d/*.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FacetCatalogEntry {
    pub path: String,
    pub default_tier: Tier,
    #[serde(default)]
    pub required_modalities: Vec<Modality>,
    #[serde(default)]
    pub hf_pipeline: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub code_fences: Vec<String>,
    #[serde(default)]
    pub file_extensions: Vec<String>,
    #[serde(default)]
    pub tool_prefixes: Vec<String>,
    #[serde(default)]
    pub execution_needs: FacetExecutionNeeds,
}

#[allow(dead_code)]
#[derive(Deserialize)]
struct FacetCatalogFile {
    #[serde(default)]
    facets: Vec<FacetCatalogEntry>,
}

fn sanitize_entry(mut entry: FacetCatalogEntry) -> Option<FacetCatalogEntry> {
    let raw = entry.path.trim();
    if raw.is_empty() || raw.contains("..") || raw.starts_with('/') || raw.starts_with('.') {
        return None;
    }
    let fp = FacetPath::parse(raw)?;
    if fp.as_str() != raw.to_ascii_lowercase() {
        return None;
    }
    entry.path = fp.as_str().to_string();
    entry.aliases = entry
        .aliases
        .into_iter()
        .map(|a| a.trim().to_ascii_lowercase())
        .filter(|a| !a.is_empty())
        .collect();
    entry.code_fences = entry
        .code_fences
        .into_iter()
        .map(|f| f.trim().trim_start_matches('`').to_ascii_lowercase())
        .filter(|f| !f.is_empty())
        .collect();
    entry.file_extensions = entry
        .file_extensions
        .into_iter()
        .map(|ext| {
            let clean = ext.trim().to_ascii_lowercase();
            if clean.starts_with('.') {
                clean
            } else {
                format!(".{clean}")
            }
        })
        .filter(|ext| ext.len() >= 2)
        .collect();
    entry.tool_prefixes = entry
        .tool_prefixes
        .into_iter()
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    if entry.required_modalities.is_empty() {
        entry.required_modalities.push(Modality::Text);
    }
    Some(entry)
}

fn parse_entries_from_value(val: Value, strict_embedded: bool) -> Vec<FacetCatalogEntry> {
    let items: Vec<Value> = match val {
        Value::Array(arr) => arr,
        Value::Object(mut map) => match map.remove("facets") {
            Some(Value::Array(arr)) => arr,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    };
    let mut out = Vec::with_capacity(items.len());
    for (idx, item) in items.into_iter().enumerate() {
        match serde_json::from_value::<FacetCatalogEntry>(item) {
            Ok(raw_entry) => {
                let raw_path = raw_entry.path.clone();
                if let Some(clean) = sanitize_entry(raw_entry) {
                    out.push(clean);
                } else if strict_embedded {
                    panic!("embedded rules/facets.json entry #{idx} ('{raw_path}') failed sanitize_entry");
                }
            }
            Err(e) => {
                if strict_embedded {
                    panic!("embedded rules/facets.json entry #{idx} failed schema parse: {e}");
                }
            }
        }
    }
    out
}

pub fn embedded_facet_catalog() -> &'static [FacetCatalogEntry] {
    static EMBEDDED: OnceLock<Vec<FacetCatalogEntry>> = OnceLock::new();
    EMBEDDED.get_or_init(|| {
        let val: Value = serde_json::from_str(crate::kit::EMBEDDED_FACETS_JSON)
            .expect("embedded rules/facets.json must be valid JSON");
        parse_entries_from_value(val, true)
    })
}

pub fn default_facets_dropin_dir() -> Option<PathBuf> {
    if let Ok(ov) = std::env::var("LOCAILITY_FACETS_DIR") {
        let trimmed = ov.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    if home.is_empty() {
        return None;
    }
    Some(PathBuf::from(home).join(".config/locaility/facets.d"))
}

pub fn load_facet_catalog_with_dropins(dropin_dir: Option<&Path>) -> Vec<FacetCatalogEntry> {
    let mut out = embedded_facet_catalog().to_vec();
    let Some(dir) = dropin_dir.filter(|d| d.is_dir()) else {
        return out;
    };
    let Ok(rd) = fs::read_dir(dir) else {
        return out;
    };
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
    for file in files {
        let Ok(raw) = fs::read_to_string(&file) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        for entry in parse_entries_from_value(val, false) {
            if let Some(pos) = out.iter().position(|e| e.path == entry.path) {
                out[pos] = entry;
            } else {
                out.push(entry);
            }
        }
    }
    out
}

struct CachedLiveCatalog {
    dir: Option<PathBuf>,
    mtime: Option<SystemTime>,
    entries: Arc<[FacetCatalogEntry]>,
}

pub fn live_facet_catalog_arc() -> Arc<[FacetCatalogEntry]> {
    static CACHE: OnceLock<RwLock<Option<CachedLiveCatalog>>> = OnceLock::new();
    let lock = CACHE.get_or_init(|| RwLock::new(None));
    let dir = default_facets_dropin_dir();
    let mtime = dir
        .as_deref()
        .and_then(|d| fs::metadata(d).ok())
        .and_then(|m| m.modified().ok());

    if let Ok(guard) = lock.read() {
        if let Some(ref cached) = *guard {
            if cached.dir == dir && cached.mtime == mtime {
                return Arc::clone(&cached.entries);
            }
        }
    }

    let loaded: Arc<[FacetCatalogEntry]> =
        Arc::from(load_facet_catalog_with_dropins(dir.as_deref()));
    if let Ok(mut guard) = lock.write() {
        *guard = Some(CachedLiveCatalog {
            dir,
            mtime,
            entries: Arc::clone(&loaded),
        });
    }
    loaded
}

pub fn live_facet_catalog() -> Vec<FacetCatalogEntry> {
    live_facet_catalog_arc().to_vec()
}
