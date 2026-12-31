// gateway/src/harness/intel_sync.rs
//! Non-blocking 7-day weekly remote intelligence sync coordinator for
//! `<state_dir>/harness_intel.json` and `<state_dir>/model_intel.json`,
//! lockfile stampede guard, graveyard sidelining radar, and upgrade notices.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cli_kit::load_config_json;
use crate::config::Config;
use crate::finder::trust::{validate_discovery_url, DiscoveryRole, DEFAULT_OPENROUTER_API};
use crate::kit;
use crate::node_staging;
use crate::profiles::attestation;
use crate::profiles::model_intel::{
    compute_top_model_challenger, load_verified_model_intel, read_model_intel_meta,
    write_verified_model_intel, IntelSidecarMeta, MAX_COMPACTED_INTEL_BYTES,
    MAX_RAW_DIRECTORY_BYTES,
};
use crate::profiles::model_intel_sources::{
    merge_ai_model_directory_compacted, merge_artificial_analysis_json, merge_free_ai_models_json,
    merge_hf_sizing_json, merge_llm_value_rankings_json, merge_openrouter_json,
};

use super::{detect_all, load_catalog, GraveyardEntry};

#[cfg(test)]
#[path = "intel_sync_tests.rs"]
mod tests;

pub const HARNESS_INTEL_FILE: &str = "harness_intel.json";
pub const HARNESS_INTEL_META_FILE: &str = "harness_intel.meta.json";
pub const INTEL_SYNC_LOCK_FILE: &str = "intel_sync.lock";
pub const WEEKLY_TTL_SECS: u64 = 7 * 24 * 3600;
const LOCK_STALE_SECS: u64 = 300;

pub const UPSTREAM_HARNESS_ATTR: &str = "RyanAlberts/best-of-Agent-Harnesses (CC-BY-SA-4.0 dataset metadata; https://github.com/RyanAlberts/best-of-Agent-Harnesses)";
const DEFAULT_HARNESS_INTEL_URL: &str =
    "https://raw.githubusercontent.com/RyanAlberts/best-of-Agent-Harnesses/main/data/harnesses.json";
const DEFAULT_HARNESS_CHANGES_URL: &str =
    "https://raw.githubusercontent.com/RyanAlberts/best-of-Agent-Harnesses/main/data/changes.json";
const DEFAULT_HARNESS_QUEUE_URL: &str =
    "https://raw.githubusercontent.com/RyanAlberts/best-of-Agent-Harnesses/main/data/curation-queue.json";
const DEFAULT_VALUE_RANKINGS_URL: &str =
    "https://raw.githubusercontent.com/yyh-001/llm-value-rankings/main/data/models.json";
const DEFAULT_AI_MODEL_DIR_URL: &str =
    "https://raw.githubusercontent.com/The-Best-Codes/ai-model-directory/main/data/all.min.json";
const DEFAULT_FREE_MODELS_URL: &str =
    "https://raw.githubusercontent.com/ClawLabsAI/free-ai-models/main/data/models.json";
const DEFAULT_AA_API_URL: &str = "https://api.artificialanalysis.ai/api/v2/data/llms/models";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnvettedQueueItem {
    pub id: String,
    #[serde(default)]
    pub github_id: Option<String>,
    pub unvetted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HarnessUpgradeNotice {
    pub id: String,
    pub name: String,
    pub score: f64,
    pub fit: String,
    pub preview_cmd: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HarnessIntelBundle {
    pub schema_version: u32,
    pub fetched_at_epoch: u64,
    pub attribution: String,
    pub source_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_ref: Option<String>,
    pub remote_scores: BTreeMap<String, f64>,
    pub graveyard_updates: Vec<GraveyardEntry>,
    pub recent_changes: Vec<String>,
    pub curation_queue: Vec<UnvettedQueueItem>,
    pub newly_graveyard_installed: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_uninstalled_upgrade: Option<HarnessUpgradeNotice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeeklySyncOutcome {
    pub synced: bool,
    pub skipped_reason: Option<String>,
    pub harness_entries: usize,
    pub model_entries: usize,
}

struct LockGuard(PathBuf);

impl LockGuard {
    fn try_acquire(state_dir: &Path) -> Option<Self> {
        let _ = fs::create_dir_all(state_dir);
        let lock_path = state_dir.join(INTEL_SYNC_LOCK_FILE);
        if let Ok(meta) = fs::metadata(&lock_path) {
            let age = meta
                .modified()
                .ok()
                .and_then(|m| SystemTime::now().duration_since(m).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            if age > LOCK_STALE_SECS {
                let _ = fs::remove_file(&lock_path);
            } else {
                return None;
            }
        }
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
            .ok()?;
        let _ = writeln!(f, "pid={}", std::process::id());
        Some(Self(lock_path))
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn is_intel_sync_enabled(cfg: &Value) -> bool {
    let pref = cfg
        .pointer("/preferences/intel_sync")
        .and_then(Value::as_str)
        .unwrap_or("on");
    !pref.trim().eq_ignore_ascii_case("off")
}

fn configured_ttl_secs(cfg: &Value) -> u64 {
    cfg.pointer("/preferences/intel_ttl_s")
        .and_then(Value::as_u64)
        .filter(|&n| n >= 60)
        .unwrap_or(WEEKLY_TTL_SECS)
}

pub fn read_harness_intel_meta(state_dir: &Path) -> Option<IntelSidecarMeta> {
    let raw = fs::read_to_string(state_dir.join(HARNESS_INTEL_META_FILE)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn write_verified_harness_intel(
    state_dir: &Path,
    bundle: &HarnessIntelBundle,
) -> Result<(), String> {
    fs::create_dir_all(state_dir)
        .map_err(|e| format!("cannot create {}: {e}", state_dir.display()))?;
    let mut sanitized = bundle.clone();
    if sanitized.schema_version == 0 {
        sanitized.schema_version = 1;
    }
    if sanitized.attribution.trim().is_empty() {
        sanitized.attribution = UPSTREAM_HARNESS_ATTR.to_string();
    }
    for item in &mut sanitized.curation_queue {
        item.unvetted = true;
    }
    let rendered = serde_json::to_string_pretty(&sanitized)
        .map_err(|e| format!("serialize harness_intel: {e}"))?;
    if rendered.len() >= MAX_COMPACTED_INTEL_BYTES {
        return Err("harness_intel.json exceeds 2 MiB security limit".to_string());
    }
    let data_path = state_dir.join(HARNESS_INTEL_FILE);
    kit::atomic_write(&data_path, rendered.as_bytes(), None)?;
    let (sha256, _) = node_staging::sha256_file(&data_path)
        .map_err(|e| format!("sha256 harness_intel.json: {e}"))?;
    let meta = IntelSidecarMeta {
        synced_at_epoch: sanitized.fetched_at_epoch,
        sha256,
        entry_count: sanitized.remote_scores.len(),
        byte_len: rendered.len(),
    };
    let meta_bytes =
        serde_json::to_vec_pretty(&meta).map_err(|e| format!("serialize harness meta: {e}"))?;
    kit::atomic_write(&state_dir.join(HARNESS_INTEL_META_FILE), &meta_bytes, None)?;
    Ok(())
}

pub fn load_verified_harness_intel(state_dir: &Path) -> Option<HarnessIntelBundle> {
    let meta = read_harness_intel_meta(state_dir)?;
    let data_path = state_dir.join(HARNESS_INTEL_FILE);
    let len = fs::metadata(&data_path).ok()?.len() as usize;
    if len >= MAX_COMPACTED_INTEL_BYTES {
        return None;
    }
    let (actual_sha, _) = node_staging::sha256_file(&data_path).ok()?;
    if !actual_sha.eq_ignore_ascii_case(&meta.sha256) {
        return None;
    }
    let raw = fs::read_to_string(&data_path).ok()?;
    let mut parsed: HarnessIntelBundle = serde_json::from_str(&raw).ok()?;
    for item in &mut parsed.curation_queue {
        item.unvetted = true;
    }
    Some(parsed)
}

pub fn build_harness_intel_from_upstream(
    harnesses_json: &Value,
    changes_json: Option<&Value>,
    curation_queue_json: Option<&Value>,
    state_dir: &Path,
    installed_ids: &[String],
    now_epoch: u64,
) -> HarnessIntelBundle {
    let catalog = load_catalog(state_dir).unwrap_or_default();
    let mut remote_scores = BTreeMap::new();
    let mut graveyard_updates = Vec::new();

    if let Some(arr) = harnesses_json
        .get("projects")
        .or_else(|| harnesses_json.get("harnesses"))
        .and_then(Value::as_array)
        .or_else(|| harnesses_json.as_array())
    {
        for item in arr {
            let gh = item
                .get("github_id")
                .or_else(|| item.get("repo"))
                .and_then(Value::as_str)
                .map(str::trim);
            let raw_id = item
                .get("id")
                .or_else(|| item.get("slug"))
                .and_then(Value::as_str)
                .map(str::trim);
            let resolved_id = raw_id
                .and_then(|rid| {
                    catalog
                        .harnesses
                        .iter()
                        .find(|h| h.id.eq_ignore_ascii_case(rid))
                        .map(|h| h.id.clone())
                        .or_else(|| Some(rid.to_ascii_lowercase()))
                })
                .or_else(|| {
                    gh.and_then(|g| {
                        catalog
                            .harnesses
                            .iter()
                            .find(|h| {
                                h.source_repo
                                    .as_deref()
                                    .is_some_and(|sr| sr.eq_ignore_ascii_case(g))
                            })
                            .map(|h| h.id.clone())
                    })
                });
            let flagged = item
                .get("flagged")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || item
                    .get("archived")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                || item.get("status").and_then(Value::as_str).is_some_and(|s| {
                    matches!(
                        s,
                        "flagged" | "integrity_flagged" | "archived" | "archived_upstream"
                    )
                });
            if flagged {
                if let Some(ref hid) = resolved_id {
                    let status = if item.get("archived").and_then(Value::as_bool) == Some(true) {
                        "archived_upstream"
                    } else {
                        "integrity_flagged"
                    };
                    let reason = item
                        .get("flag_reason")
                        .or_else(|| item.get("reason"))
                        .and_then(Value::as_str)
                        .unwrap_or("Flagged or archived in upstream harness intelligence feed")
                        .to_string();
                    graveyard_updates.push(GraveyardEntry {
                        id: hid.clone(),
                        aliases: Vec::new(),
                        github_id: gh.map(str::to_string),
                        status: status.to_string(),
                        reason,
                        replacement_id: Some("opencode".to_string()),
                    });
                }
                continue;
            }
            if let (Some(hid), Some(sc)) = (
                resolved_id,
                item.get("score")
                    .or_else(|| item.get("rating"))
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v > 0.0),
            ) {
                let norm = if sc <= 1.0 { sc * 100.0 } else { sc }.clamp(0.0, 100.0);
                remote_scores.insert(hid, norm);
            }
        }
    }

    let mut recent_changes = Vec::new();
    if let Some(ch_arr) = changes_json.and_then(|c| {
        c.get("changes")
            .and_then(Value::as_array)
            .or_else(|| c.as_array())
    }) {
        for ch in ch_arr.iter().take(20) {
            if let Some(s) = ch
                .get("summary")
                .or_else(|| ch.get("title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                recent_changes.push(s.to_string());
            }
        }
    }

    let mut curation_queue = Vec::new();
    if let Some(q_arr) = curation_queue_json.and_then(|q| {
        q.get("items")
            .or_else(|| q.get("queue"))
            .and_then(Value::as_array)
            .or_else(|| q.as_array())
    }) {
        for q in q_arr.iter().take(50) {
            if let Some(id) = q
                .get("id")
                .or_else(|| q.get("github_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                curation_queue.push(UnvettedQueueItem {
                    id: id.to_string(),
                    github_id: q
                        .get("github_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    unvetted: true,
                });
            }
        }
    }

    let mut all_graveyard = catalog.graveyard.clone();
    all_graveyard.extend(graveyard_updates.clone());

    let newly_graveyard_installed: Vec<String> = installed_ids
        .iter()
        .filter(|id| all_graveyard.iter().any(|g| g.matches_query(id)))
        .cloned()
        .collect();

    let best_installed_score = installed_ids
        .iter()
        .filter(|id| !newly_graveyard_installed.contains(id))
        .filter_map(|id| remote_scores.get(id).copied())
        .fold(0.0_f64, f64::max);

    let top_uninstalled_upgrade = catalog
        .harnesses
        .iter()
        .filter(|h| {
            !installed_ids.contains(&h.id)
                && !all_graveyard.iter().any(|g| g.matches_query(&h.id))
                && h.install_cmd.is_some()
        })
        .filter_map(|h| {
            let sc = remote_scores.get(&h.id).copied()?;
            (sc >= best_installed_score + 5.0).then_some((sc, h))
        })
        .max_by(|(a, _), (b, _)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(score, h)| HarnessUpgradeNotice {
            id: h.id.clone(),
            name: h.display_name().to_string(),
            score,
            fit: h.fit.clone(),
            preview_cmd: format!("locaility harness select {} --dry-run", h.id),
        });

    HarnessIntelBundle {
        schema_version: 1,
        fetched_at_epoch: now_epoch,
        attribution: UPSTREAM_HARNESS_ATTR.to_string(),
        source_url: DEFAULT_HARNESS_INTEL_URL.to_string(),
        snapshot_ref: None,
        remote_scores,
        graveyard_updates,
        recent_changes,
        curation_queue,
        newly_graveyard_installed,
        top_uninstalled_upgrade,
    }
}

pub fn sync_weekly_intel_with_fetcher<F>(
    state_dir: &Path,
    force: bool,
    offline: bool,
    allow_unattested_cli: bool,
    now_epoch: u64,
    fetcher: F,
) -> Result<WeeklySyncOutcome, String>
where
    F: FnOnce(&Path) -> Result<(usize, usize), String>,
{
    if offline {
        return Ok(WeeklySyncOutcome {
            synced: false,
            skipped_reason: Some("offline".to_string()),
            harness_entries: 0,
            model_entries: 0,
        });
    }
    let raw_cfg = load_config_json(state_dir);
    if !is_intel_sync_enabled(&raw_cfg) {
        return Ok(WeeklySyncOutcome {
            synced: false,
            skipped_reason: Some("intel_sync_disabled".to_string()),
            harness_entries: 0,
            model_entries: 0,
        });
    }
    let parsed_cfg = Config::from_value(&raw_cfg).unwrap_or_default();
    let allow_unattested =
        allow_unattested_cli || parsed_cfg.router.discovery.allow_unattested_intel_feeds;
    if attestation::is_attestation_required(state_dir, false) && !allow_unattested {
        return Ok(WeeklySyncOutcome {
            synced: false,
            skipped_reason: Some("attestation_required_for_third_party_feeds".to_string()),
            harness_entries: 0,
            model_entries: 0,
        });
    }

    let ttl_s = configured_ttl_secs(&raw_cfg);
    if !force {
        let h_fresh = load_verified_harness_intel(state_dir).is_some()
            && read_harness_intel_meta(state_dir)
                .is_some_and(|m| now_epoch.saturating_sub(m.synced_at_epoch) < ttl_s);
        let m_fresh = load_verified_model_intel(state_dir).is_some()
            && read_model_intel_meta(state_dir)
                .is_some_and(|m| now_epoch.saturating_sub(m.synced_at_epoch) < ttl_s);
        if h_fresh && m_fresh {
            return Ok(WeeklySyncOutcome {
                synced: false,
                skipped_reason: Some("fresh_within_weekly_ttl".to_string()),
                harness_entries: read_harness_intel_meta(state_dir)
                    .map(|m| m.entry_count)
                    .unwrap_or(0),
                model_entries: read_model_intel_meta(state_dir)
                    .map(|m| m.entry_count)
                    .unwrap_or(0),
            });
        }
    }

    let Some(_guard) = LockGuard::try_acquire(state_dir) else {
        return Ok(WeeklySyncOutcome {
            synced: false,
            skipped_reason: Some("sync_in_progress".to_string()),
            harness_entries: 0,
            model_entries: 0,
        });
    };

    let (harness_entries, model_entries) = fetcher(state_dir)?;
    Ok(WeeklySyncOutcome {
        synced: true,
        skipped_reason: None,
        harness_entries,
        model_entries,
    })
}

fn curl_json_feed(
    url: &str,
    max_bytes: u64,
    bearer_token: Option<&str>,
    trust_cfg: &crate::config::DiscoveryTrustConfig,
) -> Result<Value, String> {
    validate_discovery_url(url, DiscoveryRole::ExternalIntelFeed, trust_cfg)?;
    let mut cmd = Command::new("curl");
    cmd.arg("-fsSL")
        .arg("--max-time")
        .arg("20")
        .arg("--max-filesize")
        .arg(max_bytes.to_string())
        .arg("-A")
        .arg(format!("locaility/{}", kit::VERSION));
    if url.starts_with("https://") {
        cmd.arg("--proto").arg("=https").arg("--tlsv1.2");
    }
    if let Some(tok) = bearer_token.filter(|s| !s.trim().is_empty()) {
        cmd.arg("-H").arg(format!("x-api-key: {}", tok.trim()));
    }
    cmd.arg(url);
    let out = cmd
        .output()
        .map_err(|e| format!("failed to invoke curl for {url}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "HTTP fetch failed for {url}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("invalid JSON from {url}: {e}"))
}

pub fn apply_feed_refresh_with_reader<F>(
    sd: &Path,
    ts: u64,
    mut read_feed: F,
) -> Result<(usize, usize), String>
where
    F: FnMut(
        &str,
        u64,
        Option<&str>,
        &crate::config::DiscoveryTrustConfig,
    ) -> Result<Value, String>,
{
    let raw_cfg = load_config_json(sd);
    let parsed_cfg = Config::from_value(&raw_cfg).unwrap_or_default();
    let trust = &parsed_cfg.router.discovery;
    let std_cap = MAX_COMPACTED_INTEL_BYTES as u64;

    let existing_m_meta = read_model_intel_meta(sd);
    let mut m_bundle = load_verified_model_intel(sd).unwrap_or_default();
    let mut model_feed_ok = false;

    let or_url = std::env::var("LOCAILITY_OPENROUTER_API")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_OPENROUTER_API.to_string());
    if let Ok(val) = read_feed(&or_url, std_cap * 4, None, trust) {
        merge_openrouter_json(&mut m_bundle, &val, ts);
        model_feed_ok = true;
    }
    if let Ok(val) = read_feed(DEFAULT_VALUE_RANKINGS_URL, std_cap, None, trust) {
        merge_llm_value_rankings_json(&mut m_bundle, &val, ts);
        model_feed_ok = true;
    }
    if let Ok(aa_key) = std::env::var("ARTIFICIAL_ANALYSIS_API_KEY") {
        if !aa_key.trim().is_empty() {
            if let Ok(val) = read_feed(DEFAULT_AA_API_URL, std_cap * 2, Some(&aa_key), trust) {
                merge_artificial_analysis_json(&mut m_bundle, &val, ts);
                model_feed_ok = true;
            }
        }
    }
    if trust.enable_ai_model_directory {
        if let Ok(val) = read_feed(
            DEFAULT_AI_MODEL_DIR_URL,
            MAX_RAW_DIRECTORY_BYTES,
            None,
            trust,
        ) {
            merge_ai_model_directory_compacted(&mut m_bundle, &val, 800, ts);
            model_feed_ok = true;
        }
    }
    if trust.enable_free_ai_models {
        if let Ok(val) = read_feed(DEFAULT_FREE_MODELS_URL, std_cap, None, trust) {
            merge_free_ai_models_json(&mut m_bundle, &val, ts);
            model_feed_ok = true;
        }
    }
    let mut hf_repos: Vec<String> = parsed_cfg
        .models
        .values()
        .filter_map(|s| {
            s.source
                .as_deref()
                .map(str::trim)
                .filter(|r| r.contains('/') && !r.starts_with('/') && !r.contains("://"))
                .map(str::to_string)
        })
        .take(8)
        .collect();
    if model_feed_ok {
        let mut unconfigured_hf: Vec<(f64, String)> = m_bundle
            .models
            .values()
            .filter(|e| e.param_count_b.is_none())
            .filter_map(|e| {
                let repo = e.hf_repo_id.as_ref()?;
                let sc = e.quality_coding.or(e.quality_intelligence).unwrap_or(0.0);
                (sc > 0.0).then_some((sc, repo.clone()))
            })
            .collect();
        unconfigured_hf.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        for (_, repo) in unconfigured_hf.into_iter().take(6) {
            if !hf_repos.iter().any(|r| r.eq_ignore_ascii_case(&repo)) {
                hf_repos.push(repo);
            }
        }
    }
    for repo in hf_repos {
        let hf_url = format!("https://huggingface.co/api/models/{repo}");
        if let Ok(val) = read_feed(&hf_url, std_cap, None, trust) {
            merge_hf_sizing_json(&mut m_bundle, &val, ts);
            model_feed_ok = true;
        }
    }

    let model_count = if model_feed_ok {
        m_bundle.schema_version = 1;
        m_bundle.fetched_at_epoch = ts;
        let max_slot_gib = parsed_cfg
            .slots
            .iter()
            .map(|s| s.memory_gib)
            .fold(0.0_f64, f64::max)
            .max(16.0);
        m_bundle.top_model_challenger =
            compute_top_model_challenger(&m_bundle, &parsed_cfg, max_slot_gib);
        write_verified_model_intel(sd, &m_bundle)?.entry_count
    } else {
        existing_m_meta.map_or(0, |m| m.entry_count)
    };

    let existing_h = load_verified_harness_intel(sd);
    let mut harness_feed_ok = false;
    let harness_count = match read_feed(DEFAULT_HARNESS_INTEL_URL, std_cap * 2, None, trust) {
        Ok(h_json) => {
            harness_feed_ok = true;
            let installed_ids: Vec<String> = detect_all(sd)
                .into_iter()
                .filter(|d| d.installed)
                .map(|d| d.id)
                .collect();
            let ch_json = read_feed(DEFAULT_HARNESS_CHANGES_URL, std_cap, None, trust).ok();
            let q_json = read_feed(DEFAULT_HARNESS_QUEUE_URL, std_cap, None, trust).ok();
            let mut h_bundle = build_harness_intel_from_upstream(
                &h_json,
                ch_json.as_ref(),
                q_json.as_ref(),
                sd,
                &installed_ids,
                ts,
            );
            if let Some(prev) = existing_h {
                for g in prev.graveyard_updates {
                    if !h_bundle.graveyard_updates.iter().any(|x| x.id == g.id) {
                        h_bundle.graveyard_updates.push(g);
                    }
                }
            }
            write_verified_harness_intel(sd, &h_bundle)?;
            h_bundle.remote_scores.len()
        }
        Err(_) => existing_h.map_or(0, |b| b.remote_scores.len()),
    };

    if !model_feed_ok && !harness_feed_ok {
        return Err(
            "all remote intelligence feeds unreachable; preserved cached intel".to_string(),
        );
    }
    Ok((harness_count, model_count))
}

pub fn sync_weekly_intel_live(
    state_dir: &Path,
    force: bool,
    offline: bool,
    allow_unattested_cli: bool,
) -> Result<WeeklySyncOutcome, String> {
    let ts = now_epoch();
    sync_weekly_intel_with_fetcher(state_dir, force, offline, allow_unattested_cli, ts, |sd| {
        apply_feed_refresh_with_reader(sd, ts, curl_json_feed)
    })
}

/// Spawn a detached background check when the 7-day weekly TTL has elapsed.
/// Never blocks `/v1/*` inference, `SessionStart`, or `update-check`, and fails open silently.
pub fn maybe_trigger_weekly_intel_background(state_dir: &Path) {
    let raw_cfg = load_config_json(state_dir);
    if !is_intel_sync_enabled(&raw_cfg) {
        return;
    }
    let ts = now_epoch();
    let ttl_s = configured_ttl_secs(&raw_cfg);
    let h_fresh = read_harness_intel_meta(state_dir)
        .is_some_and(|m| ts.saturating_sub(m.synced_at_epoch) < ttl_s);
    let m_fresh = read_model_intel_meta(state_dir)
        .is_some_and(|m| ts.saturating_sub(m.synced_at_epoch) < ttl_s);
    if h_fresh && m_fresh {
        return;
    }
    let sd = state_dir.to_path_buf();
    let _ = std::thread::Builder::new()
        .name("locaility-weekly-intel".into())
        .spawn(move || {
            let _ = sync_weekly_intel_live(&sd, false, false, false);
        });
}
