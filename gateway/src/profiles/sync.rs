// gateway/src/profiles/sync.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Verified, zero-telemetry profile bundle sync from `TunedChaos/locaility-profiles`.
//!
//! Security invariants:
//! - Network fetches occur ONLY on explicit user/install/download commands
//!   (`locaility install`, `locaility update`, `llm-find get --download`, or
//!   `locaility profile sync`) and NEVER during inference.
//! - Uses `curl` with TLS 1.2+ (`--proto =https --tlsv1.2`); plaintext `http://`
//!   is rejected for non-loopback URLs.
//! - Verifies `profiles-v1.json` against `SHA256SUMS` via `node_staging::sha256_file`.
//! - Passes every entry through `sanitize::validate_remote_entry` before writing
//!   `<state_dir>/model_profiles.cache.json` atomically, and re-validates on read.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cli_self_update::parse_sha256sums;
use crate::config::is_loopback_host;
use crate::kit;
use crate::node_staging;

use super::attestation;
use super::sanitize::validate_remote_entry;
use super::ModelProfileSpec;

pub const DEFAULT_PROFILES_REPO: &str = "TunedChaos/locaility-profiles";
pub const CACHE_FILE: &str = "model_profiles.cache.json";
pub const SYNC_META_FILE: &str = "model_profiles.sync.json";
pub const DEFAULT_TTL_SECS: u64 = 24 * 3600;
pub const MAX_BUNDLE_BYTES: u64 = 2 * 1024 * 1024;
pub const MAX_SUMS_BYTES: u64 = 64 * 1024;
pub const MAX_PROFILE_PATTERNS: usize = 4096;
pub const SIGNER_WORKFLOW_REL: &str = ".github/workflows/publish-bundle.yml";
const BUNDLE_ASSET: &str = "profiles-v1.json";
const SUMS_ASSET: &str = "SHA256SUMS";

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncMeta {
    pub synced_at_epoch: u64,
    pub bundle_version: String,
    pub sha256: String,
    pub source: String,
    pub family_count: usize,
    pub pattern_count: usize,
    #[serde(default)]
    pub attestation_verified: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncOutcome {
    pub synced: bool,
    pub skipped_reason: Option<String>,
    pub bundle_version: Option<String>,
    pub family_count: usize,
    pub pattern_count: usize,
    pub attestation_verified: bool,
    pub attestation_skipped_reason: Option<String>,
    pub cache_path: PathBuf,
}

struct TempSyncDir {
    path: PathBuf,
}

impl TempSyncDir {
    fn new() -> Result<Self, String> {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "locaility-profile-sync-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path)
            .map_err(|e| format!("cannot create staging dir {}: {e}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o700));
        }
        Ok(Self { path })
    }
}

impl Drop for TempSyncDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Return true unless `preferences.profile_sync` is explicitly `"off"`.
pub fn is_profile_sync_enabled(state_dir: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(state_dir.join("config.json")) else {
        return true;
    };
    let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
        return true;
    };
    let pref = doc
        .pointer("/preferences/profile_sync")
        .and_then(Value::as_str)
        .unwrap_or("on");
    !pref.trim().eq_ignore_ascii_case("off")
}

fn validate_repo_slug(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    let Some((owner, repo)) = s.split_once('/') else {
        return Err(format!("invalid profile repo '{s}' (expected owner/repo)"));
    };
    let ok = |p: &str| {
        !p.is_empty()
            && p != "."
            && p != ".."
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if !ok(owner) || !ok(repo) || repo.contains('/') {
        return Err(format!("invalid profile repo '{s}' (expected owner/repo)"));
    }
    Ok(s.to_string())
}

pub(crate) fn validate_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.starts_with("https://") {
        return Ok(trimmed.to_string());
    }
    if let Some(rest) = trimmed.strip_prefix("http://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let host = if let Some(inner) = authority.strip_prefix('[') {
            inner.split(']').next().unwrap_or_default()
        } else {
            authority.split(':').next().unwrap_or_default()
        };
        if is_loopback_host(host) {
            return Ok(trimmed.to_string());
        }
        return Err(format!(
            "refusing plaintext http:// profile sync URL on non-loopback host '{host}'"
        ));
    }
    Err(format!(
        "profile sync base URL must use https:// (got '{trimmed}')"
    ))
}

fn resolve_base_url() -> Result<(String, String, bool), String> {
    if let Ok(custom) = std::env::var("LOCAILITY_PROFILES_BASE_URL") {
        if !custom.trim().is_empty() {
            let url = validate_base_url(&custom)?;
            return Ok((url.clone(), url, true));
        }
    }
    let repo_raw = std::env::var("LOCAILITY_PROFILES_REPO")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_PROFILES_REPO.to_string());
    let repo = validate_repo_slug(&repo_raw)?;
    let custom_repo = repo != DEFAULT_PROFILES_REPO;
    let url = format!("https://github.com/{repo}/releases/latest/download");
    Ok((url, repo, custom_repo))
}

fn ensure_size_limit(path: &Path, max_bytes: u64, label: &str) -> Result<(), String> {
    let len = fs::metadata(path)
        .map_err(|e| format!("cannot inspect {label}: {e}"))?
        .len();
    if len > max_bytes {
        return Err(format!(
            "{label} size ({len} bytes) exceeds {max_bytes}-byte security limit"
        ));
    }
    Ok(())
}

fn curl_fetch(url: &str, dest: &Path, max_bytes: u64) -> Result<(), String> {
    let mut cmd = Command::new("curl");
    cmd.arg("-fsSL")
        .arg("--max-time")
        .arg("30")
        .arg("--max-filesize")
        .arg(max_bytes.to_string())
        .arg("-A")
        .arg(format!("locaility/{}", kit::VERSION));
    if url.starts_with("https://") {
        cmd.arg("--proto").arg("=https").arg("--tlsv1.2");
    }
    cmd.arg("-o").arg(dest).arg(url);
    let out = cmd
        .output()
        .map_err(|e| format!("failed to run curl for {url}: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("download failed for {url}: {}", err.trim()));
    }
    Ok(())
}

pub fn read_sync_meta(state_dir: &Path) -> Option<SyncMeta> {
    let raw = fs::read_to_string(state_dir.join(SYNC_META_FILE)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Sync `profiles-v1.json` + `SHA256SUMS` into `<state_dir>/model_profiles.cache.json`
/// when enabled, online, and either `force == true` or the 24h TTL has elapsed.
pub fn sync_if_due(state_dir: &Path, force: bool, offline: bool) -> Result<SyncOutcome, String> {
    let req = attestation::is_attestation_required(state_dir, false);
    sync_if_due_with_base_opts(state_dir, force, offline, None, req)
}

#[cfg(test)]
pub(crate) fn sync_if_due_with_base(
    state_dir: &Path,
    force: bool,
    offline: bool,
    base_override: Option<&str>,
) -> Result<SyncOutcome, String> {
    let req = attestation::is_attestation_required(state_dir, false);
    sync_if_due_with_base_opts(state_dir, force, offline, base_override, req)
}

pub(crate) fn sync_if_due_with_base_opts(
    state_dir: &Path,
    force: bool,
    offline: bool,
    base_override: Option<&str>,
    require_attestation: bool,
) -> Result<SyncOutcome, String> {
    let cache_path = state_dir.join(CACHE_FILE);
    let prev_meta = read_sync_meta(state_dir);
    if offline {
        return Ok(SyncOutcome {
            synced: false,
            skipped_reason: Some("offline".to_string()),
            bundle_version: prev_meta.as_ref().map(|m| m.bundle_version.clone()),
            family_count: 0,
            pattern_count: 0,
            attestation_verified: prev_meta.as_ref().is_some_and(|m| m.attestation_verified),
            attestation_skipped_reason: None,
            cache_path,
        });
    }
    if !is_profile_sync_enabled(state_dir) {
        return Ok(SyncOutcome {
            synced: false,
            skipped_reason: Some("disabled via preferences.profile_sync=off".to_string()),
            bundle_version: prev_meta.as_ref().map(|m| m.bundle_version.clone()),
            family_count: 0,
            pattern_count: 0,
            attestation_verified: prev_meta.as_ref().is_some_and(|m| m.attestation_verified),
            attestation_skipped_reason: None,
            cache_path,
        });
    }
    if !force && cache_path.is_file() {
        if let Some(meta) = prev_meta {
            if now_epoch().saturating_sub(meta.synced_at_epoch) < DEFAULT_TTL_SECS
                && (!require_attestation || meta.attestation_verified)
            {
                return Ok(SyncOutcome {
                    synced: false,
                    skipped_reason: Some("cache fresh (< 24h TTL)".to_string()),
                    bundle_version: Some(meta.bundle_version),
                    family_count: meta.family_count,
                    pattern_count: meta.pattern_count,
                    attestation_verified: meta.attestation_verified,
                    attestation_skipped_reason: None,
                    cache_path,
                });
            }
        }
    }

    let (base_url, source, custom_source) = match base_override {
        Some(raw) => {
            let url = validate_base_url(raw)?;
            (url.clone(), url, true)
        }
        None => resolve_base_url()?,
    };
    let tmp = TempSyncDir::new()?;
    let bundle_tmp = tmp.path.join(BUNDLE_ASSET);
    let sums_tmp = tmp.path.join(SUMS_ASSET);

    curl_fetch(
        &format!("{base_url}/{BUNDLE_ASSET}"),
        &bundle_tmp,
        MAX_BUNDLE_BYTES,
    )?;
    curl_fetch(
        &format!("{base_url}/{SUMS_ASSET}"),
        &sums_tmp,
        MAX_SUMS_BYTES,
    )?;
    ensure_size_limit(&bundle_tmp, MAX_BUNDLE_BYTES, BUNDLE_ASSET)?;
    ensure_size_limit(&sums_tmp, MAX_SUMS_BYTES, SUMS_ASSET)?;

    let sums_text = fs::read_to_string(&sums_tmp)
        .map_err(|e| format!("cannot read downloaded {SUMS_ASSET}: {e}"))?;
    let expected_sha = parse_sha256sums(&sums_text, BUNDLE_ASSET)
        .ok_or_else(|| format!("{SUMS_ASSET} missing digest for {BUNDLE_ASSET}"))?;
    let (actual_sha, _) = node_staging::sha256_file(&bundle_tmp)?;
    if actual_sha != expected_sha {
        return Err(format!(
            "SHA-256 mismatch for {BUNDLE_ASSET}: expected {expected_sha}, got {actual_sha}"
        ));
    }

    let attest_status = attestation::verify_github_release_artifact(
        &bundle_tmp,
        DEFAULT_PROFILES_REPO,
        SIGNER_WORKFLOW_REL,
        custom_source,
        require_attestation,
    )?;

    let raw_bundle = fs::read_to_string(&bundle_tmp)
        .map_err(|e| format!("cannot read downloaded {BUNDLE_ASSET}: {e}"))?;
    let parsed: Value = serde_json::from_str(&raw_bundle)
        .map_err(|e| format!("invalid JSON in {BUNDLE_ASSET}: {e}"))?;
    if parsed.get("schema_version").and_then(Value::as_u64) != Some(1) {
        return Err(format!("{BUNDLE_ASSET}: unsupported schema_version"));
    }
    let profiles_obj = parsed
        .get("profiles")
        .and_then(Value::as_object)
        .filter(|m| !m.is_empty())
        .ok_or_else(|| format!("{BUNDLE_ASSET}: missing non-empty profiles object"))?;
    if profiles_obj.len() > MAX_PROFILE_PATTERNS {
        return Err(format!(
            "{BUNDLE_ASSET}: pattern count ({}) exceeds {MAX_PROFILE_PATTERNS} limit",
            profiles_obj.len()
        ));
    }

    // Fail-closed validation of EVERY remote entry before touching local cache.
    let mut families = std::collections::BTreeSet::new();
    for (pat, val) in profiles_obj {
        let spec = validate_remote_entry(pat, val)
            .map_err(|e| format!("rejecting untrusted bundle ({pat}): {e}"))?;
        if let Some(fam) = spec.family {
            families.insert(fam);
        }
    }

    let bundle_version = parsed
        .get("bundle_version")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let family_count = families.len();
    let pattern_count = profiles_obj.len();
    let attestation_verified = attest_status.is_verified();
    let attestation_skipped_reason = attest_status.skipped_reason().map(str::to_string);

    fs::create_dir_all(state_dir)
        .map_err(|e| format!("cannot create {}: {e}", state_dir.display()))?;
    kit::atomic_write(&cache_path, raw_bundle.as_bytes(), None)?;

    let meta = SyncMeta {
        synced_at_epoch: now_epoch(),
        bundle_version: bundle_version.clone(),
        sha256: actual_sha,
        source,
        family_count,
        pattern_count,
        attestation_verified,
    };
    let meta_json = serde_json::to_string_pretty(&meta).unwrap_or_default() + "\n";
    kit::atomic_write(&state_dir.join(SYNC_META_FILE), meta_json.as_bytes(), None)?;

    Ok(SyncOutcome {
        synced: true,
        skipped_reason: None,
        bundle_version: Some(bundle_version),
        family_count,
        pattern_count,
        attestation_verified,
        attestation_skipped_reason,
        cache_path,
    })
}

/// Load `<state_dir>/model_profiles.cache.json` with defense-in-depth size,
/// entry-count, and per-entry re-validation so tampered or oversized caches
/// fail closed.
pub fn load_verified_cache(state_dir: &Path) -> BTreeMap<String, ModelProfileSpec> {
    if attestation::is_attestation_required(state_dir, false)
        && !read_sync_meta(state_dir).is_some_and(|m| m.attestation_verified)
    {
        return BTreeMap::new();
    }
    let cache_path = state_dir.join(CACHE_FILE);
    let Ok(meta) = fs::metadata(&cache_path) else {
        return BTreeMap::new();
    };
    if !meta.is_file() || meta.len() > MAX_BUNDLE_BYTES {
        return BTreeMap::new();
    }
    let Ok(raw) = fs::read_to_string(&cache_path) else {
        return BTreeMap::new();
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        return BTreeMap::new();
    };
    if parsed.get("schema_version").and_then(Value::as_u64) != Some(1) {
        return BTreeMap::new();
    }
    let Some(profiles_obj) = parsed.get("profiles").and_then(Value::as_object) else {
        return BTreeMap::new();
    };
    if profiles_obj.len() > MAX_PROFILE_PATTERNS {
        return BTreeMap::new();
    }
    let mut out = BTreeMap::new();
    for (pat, val) in profiles_obj {
        if let Ok(spec) = validate_remote_entry(pat, val) {
            out.insert(pat.clone(), spec);
        }
    }
    out
}

/// Best-effort sync hook for `locaility install` / `locaility update`.
pub fn sync_on_install_best_effort(state_dir: &Path, offline: bool) {
    match sync_if_due(state_dir, false, offline) {
        Ok(res) if res.synced => println!(
            "== Model profiles: synced {} families ({} patterns, v{})",
            res.family_count,
            res.pattern_count,
            res.bundle_version.as_deref().unwrap_or("unknown")
        ),
        Ok(_) => {}
        Err(e) => println!("== Model profiles: offline fallback to built-in catalog ({e})"),
    }
}

/// CLI handler for `locaility profile sync [--force] [--offline] [--require-attestation] [--json]`.
pub fn cmd_sync(argv: &[String], state_dir: &Path) -> i32 {
    let mut force = false;
    let mut offline = false;
    let mut cli_require_attest = false;
    let mut json_out = false;
    let mut allow_unattested_intel = false;
    for arg in argv {
        match arg.as_str() {
            "--force" => force = true,
            "--offline" => offline = true,
            "--require-attestation" => cli_require_attest = true,
            "--allow-unattested-intel" => allow_unattested_intel = true,
            "--json" => json_out = true,
            "-h" | "--help" | "help" => {
                println!(
                    "usage: locaility profile sync [--force] [--offline] [--require-attestation] [--allow-unattested-intel] [--json]"
                );
                return 0;
            }
            other => {
                eprintln!("locaility profile sync: unknown option '{other}'");
                return 2;
            }
        }
    }
    let require_attest = attestation::is_attestation_required(state_dir, cli_require_attest);
    let intel_res = crate::harness::intel_sync::sync_weekly_intel_live(
        state_dir,
        force,
        offline,
        allow_unattested_intel,
    )
    .ok();
    match sync_if_due_with_base_opts(state_dir, force, offline, None, require_attest) {
        Ok(res) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "synced": res.synced,
                        "skipped_reason": res.skipped_reason,
                        "bundle_version": res.bundle_version,
                        "family_count": res.family_count,
                        "pattern_count": res.pattern_count,
                        "attestation_verified": res.attestation_verified,
                        "attestation_skipped_reason": res.attestation_skipped_reason,
                        "cache_path": res.cache_path,
                        "weekly_intel": intel_res,
                    }))
                    .unwrap_or_default()
                );
            } else if res.synced {
                let attest_tag = if res.attestation_verified {
                    ", SLSA attestation verified"
                } else {
                    ""
                };
                println!(
                    "synced {} families ({} patterns, v{}{attest_tag}) -> {}",
                    res.family_count,
                    res.pattern_count,
                    res.bundle_version.as_deref().unwrap_or("unknown"),
                    res.cache_path.display()
                );
            } else {
                println!(
                    "profile sync skipped ({})",
                    res.skipped_reason.as_deref().unwrap_or("up to date")
                );
            }
            0
        }
        Err(e) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"ok": false, "error": e}))
                        .unwrap_or_default()
                );
            } else {
                eprintln!("locaility profile sync: {e}");
            }
            1
        }
    }
}
