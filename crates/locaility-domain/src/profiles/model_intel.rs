// crates/locaility-domain/src/profiles/model_intel.rs
//! Offline-first, SHA-256-attested `<state_dir>/model_intel.json` cache schema,
//! verified reader/writer, canonical model lookup, and challenger upgrade radar.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::kit;
use crate::node_staging;

#[cfg(test)]
#[path = "model_intel_tests.rs"]
mod tests;

pub const MODEL_INTEL_FILE: &str = "model_intel.json";
pub const MODEL_INTEL_META_FILE: &str = "model_intel.meta.json";
pub const MAX_COMPACTED_INTEL_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_RAW_DIRECTORY_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelIntelSourceAttribution {
    pub name: String,
    pub url: String,
    pub license: String,
    pub fetched_at_epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelIntelEntry {
    pub canonical_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub openrouter_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hf_repo_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_length: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_parameters: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_price_per_mtok: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion_price_per_mtok: Option<f64>,
    #[serde(default)]
    pub is_free_tier: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality_coding: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality_reasoning: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality_intelligence: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub median_tps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub param_count_b: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_param_b: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_quant: Option<String>,
    #[serde(default)]
    pub retracted: bool,
}

impl ModelIntelEntry {
    pub fn supports_tools(&self) -> bool {
        self.supported_parameters
            .iter()
            .any(|p| p == "tools" || p == "tool_choice")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelIntelUpgradeNotice {
    pub role: String,
    pub candidate_id: String,
    pub hf_repo_id: String,
    pub candidate_score: f64,
    pub incumbent_model: Option<String>,
    pub incumbent_score: f64,
    pub est_memory_gib: f64,
    pub dry_run_cmd: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelIntelBundle {
    pub schema_version: u32,
    pub fetched_at_epoch: u64,
    pub sources: Vec<ModelIntelSourceAttribution>,
    pub models: BTreeMap<String, ModelIntelEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_model_challenger: Option<ModelIntelUpgradeNotice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntelSidecarMeta {
    pub synced_at_epoch: u64,
    pub sha256: String,
    pub entry_count: usize,
    pub byte_len: usize,
}

/// Normalize a model/repo/filename identifier into a canonical family key.
/// Keeps `:free` distinct so free-tier metadata never overwrites paid rates,
/// and preserves `openrouter/auto` so it never collides with LocAIlity `auto`.
pub fn canonicalize_model_key(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return String::new();
    }
    if lower == "openrouter/auto" {
        return lower;
    }
    let (base_part, free_suffix) = match lower.strip_suffix(":free") {
        Some(b) => (b, ":free"),
        None => (lower.as_str(), ""),
    };
    let tail = base_part.rsplit('/').next().unwrap_or(base_part);
    let mut s = tail
        .strip_suffix(".gguf")
        .or_else(|| tail.strip_suffix(".safetensors"))
        .unwrap_or(tail)
        .to_string();
    // Strip trailing `:q4_k_m` style tags.
    if let Some((before_colon, _)) = s.split_once(':') {
        if !before_colon.is_empty() {
            s = before_colon.to_string();
        }
    }
    for quant_suf in [
        "-ud-q4_k_xl",
        "-ud-q5_k_xl",
        "-ud-iq4_xs",
        "-q4_k_m",
        "-q4_k_s",
        "-q5_k_m",
        "-q6_k",
        "-q8_0",
        "-q3_k_m",
        "-iq4_xs",
        "-fp16",
        "-bf16",
        "-gguf",
        "-instruct",
    ] {
        while let Some(stripped) = s.strip_suffix(quant_suf) {
            s = stripped.to_string();
        }
    }
    // Strip `-instruct` even when it appeared before `-ud-q4_k_xl` (handled by while loop if ordered, repeat pass).
    for suf in ["-gguf", "-instruct"] {
        if let Some(stripped) = s.strip_suffix(suf) {
            s = stripped.to_string();
        }
    }
    format!("{s}{free_suffix}")
}

pub fn write_verified_model_intel(
    state_dir: &Path,
    bundle: &ModelIntelBundle,
) -> Result<IntelSidecarMeta, String> {
    fs::create_dir_all(state_dir)
        .map_err(|e| format!("cannot create state_dir {}: {e}", state_dir.display()))?;
    let mut working = bundle.clone();
    if working.schema_version == 0 {
        working.schema_version = 1;
    }
    let mut rendered = serde_json::to_string_pretty(&working)
        .map_err(|e| format!("serialize model_intel: {e}"))?;
    // Compact further if close to the 2 MiB budget by switching to compact JSON
    // and trimming lowest-priority unpriced/unscored entries.
    if rendered.len() >= MAX_COMPACTED_INTEL_BYTES {
        rendered =
            serde_json::to_string(&working).map_err(|e| format!("serialize model_intel: {e}"))?;
    }
    while rendered.len() >= MAX_COMPACTED_INTEL_BYTES && working.models.len() > 64 {
        let drop_key = working
            .models
            .iter()
            .find(|(_, m)| m.quality_coding.is_none() && m.hf_repo_id.is_none())
            .or_else(|| working.models.iter().next_back())
            .map(|(k, _)| k.clone());
        let Some(k) = drop_key else {
            break;
        };
        working.models.remove(&k);
        rendered =
            serde_json::to_string(&working).map_err(|e| format!("serialize model_intel: {e}"))?;
    }
    if rendered.len() >= MAX_COMPACTED_INTEL_BYTES {
        return Err(format!(
            "compacted model_intel.json ({} bytes) exceeds 2 MiB cap",
            rendered.len()
        ));
    }

    let data_path = state_dir.join(MODEL_INTEL_FILE);
    kit::atomic_write(&data_path, rendered.as_bytes(), None)?;
    let (sha256, _) = node_staging::sha256_file(&data_path)
        .map_err(|e| format!("sha256 model_intel.json: {e}"))?;
    let meta = IntelSidecarMeta {
        synced_at_epoch: working.fetched_at_epoch,
        sha256,
        entry_count: working.models.len(),
        byte_len: rendered.len(),
    };
    let meta_bytes =
        serde_json::to_vec_pretty(&meta).map_err(|e| format!("serialize meta: {e}"))?;
    kit::atomic_write(&state_dir.join(MODEL_INTEL_META_FILE), &meta_bytes, None)?;
    Ok(meta)
}

pub fn read_model_intel_meta(state_dir: &Path) -> Option<IntelSidecarMeta> {
    let raw = fs::read_to_string(state_dir.join(MODEL_INTEL_META_FILE)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn load_verified_model_intel(state_dir: &Path) -> Option<ModelIntelBundle> {
    let meta = read_model_intel_meta(state_dir)?;
    let data_path = state_dir.join(MODEL_INTEL_FILE);
    let len = fs::metadata(&data_path).ok()?.len() as usize;
    if len >= MAX_COMPACTED_INTEL_BYTES {
        return None;
    }
    let (actual_sha, _) = node_staging::sha256_file(&data_path).ok()?;
    if !actual_sha.eq_ignore_ascii_case(&meta.sha256) {
        return None;
    }
    let raw = fs::read_to_string(&data_path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn lookup_model_intel<'a>(
    bundle: &'a ModelIntelBundle,
    model_name: &str,
    api_model: Option<&str>,
    source: Option<&str>,
) -> Option<&'a ModelIntelEntry> {
    let probes = [Some(model_name), api_model, source];
    for probe in probes.into_iter().flatten() {
        let trimmed = probe.trim();
        if trimmed.is_empty() {
            continue;
        }
        let low = trimmed.to_ascii_lowercase();
        if let Some(exact) = bundle.models.get(&low) {
            return Some(exact);
        }
        if let Some(found) = bundle.models.values().find(|m| {
            m.openrouter_id
                .as_deref()
                .is_some_and(|o| o.eq_ignore_ascii_case(trimmed))
                || m.hf_repo_id
                    .as_deref()
                    .is_some_and(|h| h.eq_ignore_ascii_case(trimmed))
        }) {
            return Some(found);
        }
        let canon = canonicalize_model_key(trimmed);
        if !canon.is_empty() {
            if let Some(found) = bundle.models.get(&canon) {
                return Some(found);
            }
        }
    }
    None
}

fn estimate_q4_memory_gib(entry: &ModelIntelEntry) -> Option<f64> {
    let params = entry
        .param_count_b
        .filter(|v| v.is_finite() && *v > 0.0)
        .or_else(|| crate::selector::parse_params_b_from_text(&entry.canonical_id))
        .or_else(|| {
            entry
                .hf_repo_id
                .as_deref()
                .and_then(crate::selector::parse_params_b_from_text)
        })?;
    Some(params * 0.58 + 1.5)
}

fn score_for_role(entry: &ModelIntelEntry, role: &str) -> Option<f64> {
    match role {
        "code" => entry.quality_coding.or(entry.quality_intelligence),
        "reasoning" => entry.quality_reasoning.or(entry.quality_intelligence),
        _ => entry.quality_intelligence.or(entry.quality_coding),
    }
    .filter(|v| v.is_finite() && *v > 0.0)
}

pub fn compute_top_model_challenger(
    bundle: &ModelIntelBundle,
    cfg: &Config,
    max_slot_gib: f64,
) -> Option<ModelIntelUpgradeNotice> {
    if max_slot_gib <= 0.0 {
        return None;
    }
    let mut best_notice: Option<(f64, ModelIntelUpgradeNotice)> = None;

    for role in ["code", "reasoning", "writing", "triage"] {
        let mut incumbent_model: Option<String> = None;
        let mut incumbent_score = 0.0_f64;

        for (name, spec) in &cfg.models {
            let covers_role = spec.roles.is_empty() || spec.roles.iter().any(|r| r == role);
            if !covers_role {
                continue;
            }
            if let Some(intel) = lookup_model_intel(
                bundle,
                name,
                spec.api_model.as_deref(),
                spec.source.as_deref(),
            ) {
                if let Some(sc) = score_for_role(intel, role) {
                    if sc > incumbent_score {
                        incumbent_score = sc;
                        incumbent_model = Some(name.clone());
                    }
                }
            }
        }

        let configured_repos: Vec<String> = cfg
            .models
            .values()
            .filter_map(|s| s.source.as_ref().map(|r| r.to_ascii_lowercase()))
            .collect();

        let trusted_orgs = &cfg.router.discovery.trusted_hf_orgs;
        for entry in bundle.models.values() {
            if entry.retracted {
                continue;
            }
            let Some(ref hf_repo) = entry.hf_repo_id else {
                continue;
            };
            if !trusted_orgs.is_empty() {
                let org = hf_repo.split('/').next().unwrap_or("").trim();
                if !trusted_orgs.iter().any(|t| t.eq_ignore_ascii_case(org)) {
                    continue;
                }
            }
            if configured_repos.contains(&hf_repo.to_ascii_lowercase()) {
                continue;
            }
            let Some(est_gib) = estimate_q4_memory_gib(entry) else {
                continue;
            };
            if est_gib > max_slot_gib {
                continue;
            }
            let Some(cand_score) = score_for_role(entry, role) else {
                continue;
            };
            let delta = cand_score - incumbent_score;
            if delta < 3.0 {
                continue;
            }
            let notice = ModelIntelUpgradeNotice {
                role: role.to_string(),
                candidate_id: entry.canonical_id.clone(),
                hf_repo_id: hf_repo.clone(),
                candidate_score: cand_score,
                incumbent_model: incumbent_model.clone(),
                incumbent_score,
                est_memory_gib: (est_gib * 10.0).round() / 10.0,
                dry_run_cmd: format!("llm-find get {hf_repo} --capability {role}"),
            };
            if best_notice
                .as_ref()
                .is_none_or(|(best_d, _)| delta > *best_d)
            {
                best_notice = Some((delta, notice));
            }
        }
    }

    best_notice.map(|(_, n)| n)
}
