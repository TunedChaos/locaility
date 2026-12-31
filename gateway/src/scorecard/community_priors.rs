// gateway/src/scorecard/community_priors.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Community leaderboard priors: optional, zero-telemetry seeding of local
//! scorecards from the published `TunedChaos/locaility-benchmarks` bundle.
//!
//! Security invariants:
//! - Network fetches happen ONLY on explicit `locaility bench sync-priors`
//!   commands and NEVER during inference.
//! - Remote bundles are fetched over TLS 1.2+ (plaintext is refused off loopback),
//!   size capped, SHA-256 verified against `SHA256SUMS` fail-closed, and every
//!   entry re-validated before it can influence a prior.
//! - Seeding only ever inserts new priors or upgrades zero-run, uncalibrated
//!   placeholder priors (`total_runs = 0` and `is_seeded = 0`), so real runs and
//!   local `locaility bench calibrate` rows are never overwritten.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cli_kit::take_opt_val;
use crate::cli_self_update::parse_sha256sums;
use crate::clock::utc_now_iso;
use crate::config::{is_loopback_host, Config};
use crate::kit;
use crate::node_staging::sha256_file;
use crate::scorecard::fingerprint::local_hardware_fingerprint;
use crate::scorecard::store::{open_readwrite, seed_prior_if_absent};
use crate::scorecard::{ModelScorecard, ScorecardKey};
use crate::selector::infer_tier;

pub const DEFAULT_BENCHMARKS_REPO: &str = "TunedChaos/locaility-benchmarks";
pub const CACHE_FILE: &str = "community_leaderboard.cache.json";
pub const SYNC_META_FILE: &str = "community_leaderboard.sync.json";
pub const BUNDLE_ASSET: &str = "leaderboard-v1.json";
pub const SUMS_ASSET: &str = "SHA256SUMS";
pub const DEFAULT_TTL_SECS: u64 = 86_400;
pub const MAX_BUNDLE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SUMS_BYTES: u64 = 64 * 1024;

const SYNC_PRIORS_USAGE: &str =
    "locaility bench sync-priors: sync verified community benchmark priors.

  locaility bench sync-priors [--file PATH] [--force] [--dry-run] [--json]

Verifies `leaderboard-v1.json` against `SHA256SUMS` from `TunedChaos/locaility-benchmarks`
(or a local `--file` directory/bundle) and seeds hardware-bracket-aware weak priors
into `model_scorecards` without ever overwriting empirical runs or calibrated rows.";

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempSyncDir {
    path: PathBuf,
}

impl TempSyncDir {
    fn new() -> Result<Self, String> {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "locaility-bench-priors-{}-{seq}",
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

/// One validated local community benchmark row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommunityEntry {
    pub model_id: String,
    pub family: String,
    pub hardware_bracket: String,
    pub quantization: String,
    pub kind: String,
    pub median_pass_pct: f64,
    pub sample_count: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommunityLeaderboard {
    pub bundle_version: String,
    pub entries: Vec<CommunityEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommunitySyncMeta {
    pub synced_at_epoch: u64,
    pub bundle_version: String,
    pub sha256: String,
    pub source: String,
    pub entry_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct CommunitySyncOutcome {
    pub synced: bool,
    pub skipped_reason: Option<String>,
    pub bundle_version: Option<String>,
    pub entry_count: usize,
    pub source: String,
    pub cache_path: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct SeededPriorSummary {
    pub model_name: String,
    pub matched_model_id: String,
    pub task_tier: String,
    pub hardware_bracket: String,
    pub prior_source: String,
    pub prior_strength: f64,
    pub alpha: f64,
    pub beta: f64,
    pub mean_p_success: f64,
    pub applied: bool,
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn has_control_chars(s: &str) -> bool {
    s.chars().any(char::is_control)
}

fn normalize_slug(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    if let Some((_, tail)) = s.rsplit_once('/') {
        s = tail.to_string();
    }
    if let Some((head, _)) = s.split_once(':') {
        s = head.to_string();
    }
    for suffix in ["-gguf", "-instruct", ".gguf", ".safetensors"] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            s = stripped.to_string();
        }
    }
    s.chars().filter(|c| c.is_ascii_alphanumeric()).collect()
}

/// Hardware bracket of the local node, driven by the largest local GPU slot.
pub fn infer_hardware_bracket(cfg: &Config) -> &'static str {
    let mut best = 0.0f64;
    for s in &cfg.slots {
        if s.node.as_deref().unwrap_or("local") != "local" {
            continue;
        }
        if s.device
            .as_deref()
            .unwrap_or("gpu")
            .eq_ignore_ascii_case("cpu")
        {
            continue;
        }
        if s.memory_gib.is_finite() && s.memory_gib > best {
            best = s.memory_gib;
        }
    }
    if best >= 40.0 {
        "gpu-48g+"
    } else if best >= 28.0 {
        "gpu-32g"
    } else if best >= 18.0 {
        "gpu-24g"
    } else if best >= 12.0 {
        "gpu-16g"
    } else if best >= 6.0 {
        "gpu-8g"
    } else {
        "cpu"
    }
}

fn parse_entry(val: &Value) -> Result<Option<CommunityEntry>, String> {
    let field = |k: &str| -> Result<String, String> {
        let s = val
            .get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| format!("entry missing non-empty '{k}'"))?;
        if has_control_chars(s) {
            return Err(format!("entry field '{k}' contains control characters"));
        }
        Ok(s.to_string())
    };
    let kind = field("kind")?.to_ascii_lowercase();
    if !matches!(kind.as_str(), "local" | "cloud" | "hybrid") {
        return Err(format!("unsupported entry kind '{kind}'"));
    }
    let model_id = field("model_id")?;
    let family = field("family")?;
    let hardware_bracket = field("hardware_bracket")?;
    let quantization = field("quantization")?;
    let median_pass_pct = val
        .get("median_pass_pct")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && (0.0..=100.0).contains(v))
        .ok_or_else(|| format!("entry '{model_id}' has invalid median_pass_pct"))?;
    let sample_count = val
        .get("sample_count")
        .and_then(Value::as_u64)
        .filter(|v| *v >= 1)
        .ok_or_else(|| format!("entry '{model_id}' has invalid sample_count"))?;
    if kind != "local" {
        return Ok(None);
    }
    Ok(Some(CommunityEntry {
        model_id,
        family,
        hardware_bracket,
        quantization,
        kind,
        median_pass_pct,
        sample_count,
    }))
}

/// Fail-closed parse of `leaderboard-v1.json`, retaining validated `kind == "local"` entries.
pub fn validate_and_parse_bundle(raw: &str) -> Result<CommunityLeaderboard, String> {
    if raw.len() > MAX_BUNDLE_BYTES as usize {
        return Err(format!(
            "bundle size ({} bytes) exceeds {MAX_BUNDLE_BYTES}-byte limit",
            raw.len()
        ));
    }
    let parsed: Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid JSON in {BUNDLE_ASSET}: {e}"))?;
    if parsed.get("schema_version").and_then(Value::as_u64) != Some(1) {
        return Err(format!("{BUNDLE_ASSET}: unsupported schema_version"));
    }
    let bundle_version = parsed
        .get("bundle_version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty() && !has_control_chars(v))
        .ok_or_else(|| format!("{BUNDLE_ASSET}: missing or malformed bundle_version"))?
        .to_string();
    let rows = parsed
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{BUNDLE_ASSET}: missing entries array"))?;
    let mut entries = Vec::new();
    for row in rows {
        if let Some(entry) = parse_entry(row)? {
            entries.push(entry);
        }
    }
    Ok(CommunityLeaderboard {
        bundle_version,
        entries,
    })
}

pub fn read_sync_meta(state_dir: &Path) -> Option<CommunitySyncMeta> {
    let raw = fs::read_to_string(state_dir.join(SYNC_META_FILE)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn validate_base_url(raw: &str) -> Result<String, String> {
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
            "refusing plaintext http:// benchmark URL on non-loopback host '{host}'"
        ));
    }
    Err(format!(
        "benchmark base URL must use https:// (got '{trimmed}')"
    ))
}

fn candidate_bases() -> Result<Vec<String>, String> {
    if let Ok(custom) = std::env::var("LOCAILITY_BENCHMARKS_BASE_URL") {
        if !custom.trim().is_empty() {
            return Ok(vec![validate_base_url(&custom)?]);
        }
    }
    Ok(vec![
        format!("https://github.com/{DEFAULT_BENCHMARKS_REPO}/releases/latest/download"),
        format!("https://raw.githubusercontent.com/{DEFAULT_BENCHMARKS_REPO}/main/dist"),
    ])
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

fn verify_against_sums(bundle: &Path, sums: &Path) -> Result<String, String> {
    ensure_size_limit(bundle, MAX_BUNDLE_BYTES, BUNDLE_ASSET)?;
    ensure_size_limit(sums, MAX_SUMS_BYTES, SUMS_ASSET)?;
    let sums_text =
        fs::read_to_string(sums).map_err(|e| format!("cannot read {SUMS_ASSET}: {e}"))?;
    let expected = parse_sha256sums(&sums_text, BUNDLE_ASSET)
        .ok_or_else(|| format!("{SUMS_ASSET} missing digest for {BUNDLE_ASSET}"))?;
    let (actual, _) = sha256_file(bundle)?;
    if !actual.eq_ignore_ascii_case(&expected) {
        return Err(format!(
            "SHA-256 mismatch for {BUNDLE_ASSET}: expected {expected}, got {actual}"
        ));
    }
    Ok(actual)
}

fn write_cache_and_meta(
    state_dir: &Path,
    raw: &str,
    sha: &str,
    source: &str,
    board: &CommunityLeaderboard,
) -> Result<(), String> {
    fs::create_dir_all(state_dir)
        .map_err(|e| format!("cannot create {}: {e}", state_dir.display()))?;
    kit::atomic_write_private(&state_dir.join(CACHE_FILE), raw.as_bytes())?;
    let meta = CommunitySyncMeta {
        synced_at_epoch: now_epoch(),
        bundle_version: board.bundle_version.clone(),
        sha256: sha.to_string(),
        source: source.to_string(),
        entry_count: board.entries.len(),
    };
    let meta_json = serde_json::to_string_pretty(&meta).unwrap_or_default() + "\n";
    kit::atomic_write_private(&state_dir.join(SYNC_META_FILE), meta_json.as_bytes())?;
    Ok(())
}

/// Sync `leaderboard-v1.json` + `SHA256SUMS` from a local path or remote `locaility-benchmarks`.
pub fn sync_community_leaderboard(
    state_dir: &Path,
    local_source: Option<&Path>,
    force: bool,
) -> Result<CommunitySyncOutcome, String> {
    if let Some(src_path) = local_source {
        let bundle_path = if src_path.is_dir() {
            src_path.join(BUNDLE_ASSET)
        } else {
            src_path.to_path_buf()
        };
        if !bundle_path.is_file() {
            return Err(format!(
                "local leaderboard bundle not found at {}",
                bundle_path.display()
            ));
        }
        ensure_size_limit(&bundle_path, MAX_BUNDLE_BYTES, BUNDLE_ASSET)?;
        let sums_path = bundle_path
            .parent()
            .map(|p| p.join(SUMS_ASSET))
            .unwrap_or_else(|| PathBuf::from(SUMS_ASSET));
        let sha = if sums_path.is_file() {
            verify_against_sums(&bundle_path, &sums_path)?
        } else {
            sha256_file(&bundle_path)?.0
        };
        let raw =
            fs::read_to_string(&bundle_path).map_err(|e| format!("cannot read bundle: {e}"))?;
        let board = validate_and_parse_bundle(&raw)?;
        let source = format!("file://{}", bundle_path.display());
        write_cache_and_meta(state_dir, &raw, &sha, &source, &board)?;
        return Ok(CommunitySyncOutcome {
            synced: true,
            skipped_reason: None,
            bundle_version: Some(board.bundle_version),
            entry_count: board.entries.len(),
            source,
            cache_path: state_dir.join(CACHE_FILE),
        });
    }

    let cache_path = state_dir.join(CACHE_FILE);
    if !force && cache_path.is_file() {
        if let Some(meta) = read_sync_meta(state_dir) {
            if now_epoch().saturating_sub(meta.synced_at_epoch) < DEFAULT_TTL_SECS {
                return Ok(CommunitySyncOutcome {
                    synced: false,
                    skipped_reason: Some("cache fresh (< 24h TTL)".to_string()),
                    bundle_version: Some(meta.bundle_version),
                    entry_count: meta.entry_count,
                    source: meta.source,
                    cache_path,
                });
            }
        }
    }

    let bases = candidate_bases()?;
    let mut last_err = String::from("no candidate benchmark sources");
    for base in bases {
        let tmp = TempSyncDir::new()?;
        let bundle_tmp = tmp.path.join(BUNDLE_ASSET);
        let sums_tmp = tmp.path.join(SUMS_ASSET);
        if let Err(e) = curl_fetch(
            &format!("{base}/{BUNDLE_ASSET}"),
            &bundle_tmp,
            MAX_BUNDLE_BYTES,
        ) {
            last_err = e;
            continue;
        }
        if let Err(e) = curl_fetch(&format!("{base}/{SUMS_ASSET}"), &sums_tmp, MAX_SUMS_BYTES) {
            last_err = e;
            continue;
        }
        let sha = verify_against_sums(&bundle_tmp, &sums_tmp)?;
        let raw =
            fs::read_to_string(&bundle_tmp).map_err(|e| format!("cannot read bundle: {e}"))?;
        let board = validate_and_parse_bundle(&raw)?;
        write_cache_and_meta(state_dir, &raw, &sha, &base, &board)?;
        return Ok(CommunitySyncOutcome {
            synced: true,
            skipped_reason: None,
            bundle_version: Some(board.bundle_version),
            entry_count: board.entries.len(),
            source: base,
            cache_path,
        });
    }
    Err(last_err)
}

fn median_f64(mut vals: Vec<f64>) -> f64 {
    if vals.is_empty() {
        return 50.0;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    let mid = vals.len() / 2;
    if vals.len().is_multiple_of(2) {
        (vals[mid - 1] + vals[mid]) / 2.0
    } else {
        vals[mid]
    }
}

fn entry_matches_model(entry: &CommunityEntry, model_name: &str, source_raw: &str) -> bool {
    if entry.model_id.eq_ignore_ascii_case(model_name) {
        return true;
    }
    let name_slug = normalize_slug(model_name);
    let src_slug = normalize_slug(source_raw);
    let id_slug = normalize_slug(&entry.model_id);
    let fam_slug = normalize_slug(&entry.family);
    (!name_slug.is_empty() && (name_slug == id_slug || name_slug == fam_slug))
        || (!src_slug.is_empty()
            && (src_slug == id_slug
                || src_slug == fam_slug
                || (fam_slug.len() >= 6 && src_slug.contains(&fam_slug))))
}

/// Seed hardware-bracket-aware weak priors from `<state_dir>/community_leaderboard.cache.json`.
pub fn seed_priors_from_cached_bundle(
    state_dir: &Path,
    cfg: &Config,
    dry_run: bool,
) -> Result<Vec<SeededPriorSummary>, String> {
    let cache_path = state_dir.join(CACHE_FILE);
    if !cache_path.is_file() {
        return Ok(Vec::new());
    }
    ensure_size_limit(&cache_path, MAX_BUNDLE_BYTES, CACHE_FILE)?;
    let raw = fs::read_to_string(&cache_path).map_err(|e| format!("cannot read cache: {e}"))?;
    let board = validate_and_parse_bundle(&raw)?;
    if board.entries.is_empty() || cfg.models.is_empty() {
        return Ok(Vec::new());
    }

    let local_fp = local_hardware_fingerprint(cfg, &[]);
    let local_bracket = infer_hardware_bracket(cfg);
    let now_iso = utc_now_iso();
    let conn = if dry_run {
        None
    } else {
        Some(open_readwrite(state_dir)?)
    };

    let mut out = Vec::new();
    for (model_name, spec) in &cfg.models {
        let src_str = spec.source.as_deref().unwrap_or("");
        let matches: Vec<&CommunityEntry> = board
            .entries
            .iter()
            .filter(|e| entry_matches_model(e, model_name, src_str))
            .collect();
        if matches.is_empty() {
            continue;
        }
        let hw_matches: Vec<&CommunityEntry> = matches
            .iter()
            .copied()
            .filter(|e| e.hardware_bracket.eq_ignore_ascii_case(local_bracket))
            .collect();
        let (chosen, prior_source, strength) = if !hw_matches.is_empty() {
            (
                hw_matches,
                "community_leaderboard_matched",
                cfg.router.prior_strength.max(1.0),
            )
        } else {
            (
                matches,
                "community_leaderboard_cross_bracket",
                (cfg.router.prior_strength * 0.7).max(3.0),
            )
        };
        let matched_model_id = chosen[0].model_id.clone();
        let pass_pct = median_f64(chosen.iter().map(|e| e.median_pass_pct).collect());
        let tier = infer_tier(model_name, spec);
        let card = ModelScorecard::weak_prior_from_score(
            ScorecardKey::new("local", &local_fp, model_name, tier),
            (pass_pct / 100.0).clamp(0.10, 0.90),
            strength,
            prior_source,
            &now_iso,
        );

        let mut applied = false;
        if let Some(ref c) = conn {
            if seed_prior_if_absent(c, &card)? {
                applied = true;
            } else {
                let updated = c
                    .execute(
                        "UPDATE model_scorecards
                         SET alpha = ?5, beta = ?6, prior_source = ?7, updated_at = ?8
                         WHERE node_id = ?1 AND hardware_fingerprint = ?2
                           AND model_id = ?3 AND task_tier = ?4
                           AND total_runs = 0 AND is_seeded = 0
                           AND prior_source IN ('none', 'ephemeral_neutral', 'challengers_weak_prior')",
                        params![
                            card.key.node_id,
                            card.key.hardware_fingerprint,
                            card.key.model_id,
                            card.key.task_tier.as_str(),
                            card.alpha,
                            card.beta,
                            card.prior_source,
                            card.updated_at,
                        ],
                    )
                    .map_err(|e| format!("upgrade weak prior failed: {e}"))?;
                applied = updated > 0;
            }
        }
        out.push(SeededPriorSummary {
            model_name: model_name.clone(),
            matched_model_id,
            task_tier: tier.as_str().to_string(),
            hardware_bracket: local_bracket.to_string(),
            prior_source: prior_source.to_string(),
            prior_strength: (strength * 100.0).round() / 100.0,
            alpha: (card.alpha * 1000.0).round() / 1000.0,
            beta: (card.beta * 1000.0).round() / 1000.0,
            mean_p_success: (card.posterior_mean() * 1000.0).round() / 1000.0,
            applied,
        });
    }
    Ok(out)
}

pub fn cmd_bench_sync_priors(argv: &[String], state_dir: PathBuf) -> i32 {
    let mut file_opt: Option<PathBuf> = None;
    let mut force = false;
    let mut dry_run = false;
    let mut json_out = false;
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "-h" | "--help" | "help" => {
                println!("{SYNC_PRIORS_USAGE}");
                return 0;
            }
            "--file" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) if !v.trim().is_empty() => file_opt = Some(PathBuf::from(v)),
                _ => {
                    eprintln!("locaility: --file requires a non-empty path\n\n{SYNC_PRIORS_USAGE}");
                    return 2;
                }
            },
            "--force" => force = true,
            "--dry-run" => dry_run = true,
            "--json" => json_out = true,
            other => {
                eprintln!("locaility: unknown sync-priors option '{other}'\n\n{SYNC_PRIORS_USAGE}");
                return 2;
            }
        }
        i += 1;
    }

    let sync_res = match sync_community_leaderboard(&state_dir, file_opt.as_deref(), force) {
        Ok(o) => o,
        Err(e) => {
            if json_out {
                println!("{}", json!({"ok": false, "error": e}));
            } else {
                eprintln!("locaility: community prior sync failed: {e}");
            }
            return 1;
        }
    };

    let cfg_path = state_dir.join("config.json");
    let mut cfg = Config::load(&cfg_path).unwrap_or_default();
    cfg.source_path = Some(cfg_path);
    let priors = match seed_priors_from_cached_bundle(&state_dir, &cfg, dry_run) {
        Ok(p) => p,
        Err(e) => {
            if json_out {
                println!("{}", json!({"ok": false, "error": e}));
            } else {
                eprintln!("locaility: seeding community priors failed: {e}");
            }
            return 1;
        }
    };

    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "dry_run": dry_run,
                "hardware_bracket": infer_hardware_bracket(&cfg),
                "sync": sync_res,
                "priors": priors,
            })
        );
    } else {
        println!(
            "community priors: bundle={} entries={} bracket={} matched_models={} dry_run={}",
            sync_res.bundle_version.as_deref().unwrap_or("-"),
            sync_res.entry_count,
            infer_hardware_bracket(&cfg),
            priors.len(),
            dry_run
        );
        for p in &priors {
            println!(
                "  {:<18} tier={:<6} mean={:>5.1}% (a={:.2} b={:.2}) src={} applied={}",
                p.model_name,
                p.task_tier,
                p.mean_p_success * 100.0,
                p.alpha,
                p.beta,
                p.prior_source,
                p.applied
            );
        }
    }
    0
}

#[cfg(test)]
#[path = "community_priors_tests.rs"]
mod tests;
