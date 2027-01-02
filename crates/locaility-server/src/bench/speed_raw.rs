// crates/locaility-server/src/bench/speed_raw.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Raw `llama-bench` driver for the throughput benchmark (`locaility bench speed`).
//!
//! Strictly offline: models resolve from the local Hugging Face hub cache or a
//! local GGUF path with zero network access. Multi-shard GGUFs sum all shard
//! sizes for `file_bytes`, and auxiliary `mmproj` / `mtp` GGUFs are skipped.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

use crate::config::{Config, ModelSpec};
use crate::finder::hf::find_quant_label;
use crate::runtime::expand_home;

pub const RAW_MODE: &str = "raw";
const SHARD_MARK: &str = "-of-";

/// A GGUF file (or shard group) already present on disk.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedGguf {
    pub path: PathBuf,
    pub file_bytes: i64,
    pub quant: Option<String>,
    pub hf_repo: Option<String>,
}

/// Effective raw-mode `llama-bench` settings derived from config defaults and
/// the model's preset.
#[derive(Debug, Clone, PartialEq)]
pub struct RawSettings {
    pub ngl: i64,
    pub device: Option<String>,
    pub threads: Option<u64>,
    pub pp: u32,
    pub tg: u32,
    pub repeats: u32,
    pub override_tensor: Vec<String>,
    pub flash_attn: Option<String>,
    pub cache_type_k: Option<String>,
    pub cache_type_v: Option<String>,
    pub load_mode: Option<String>,
    pub lazy_mode: Option<String>,
    pub n_cpu_moe: Option<u64>,
    pub extra_json: Value,
}

/// Resolve a model to a local GGUF without touching the network.
pub fn resolve_local_gguf(model: &ModelSpec, hub_dir: &Path) -> Result<ResolvedGguf, String> {
    if model.has_external_url() {
        return Err("external URL model; raw mode requires a local GGUF".to_string());
    }
    let raw = model.source.as_deref().map(str::trim).unwrap_or("");
    if raw.is_empty() {
        return Err("no source configured".to_string());
    }
    let local = expand_home(raw);
    if local.is_file() {
        return resolve_local_file(&local);
    }
    let (repo, quant) = split_repo_source(raw);
    if repo.is_empty() || !repo.contains('/') {
        return Err(format!(
            "source is neither a local GGUF file nor an org/repo source: {raw}"
        ));
    }
    let snap = snapshot_dir(&hub_dir.join(cache_dir_name(&repo)))
        .ok_or_else(|| format!("model {repo} is not cached under {}", hub_dir.display()))?;
    let (path, bytes) = pick_shard_group(&snap, quant.as_deref())?;
    let quant = quant.or_else(|| quant_of(&path));
    Ok(ResolvedGguf {
        path,
        file_bytes: bytes,
        quant,
        hf_repo: Some(repo),
    })
}

fn resolve_local_file(path: &Path) -> Result<ResolvedGguf, String> {
    let name = file_name(path).to_ascii_lowercase();
    let (picked, bytes) = if let Some((stem, count)) = shard_stem_and_count(&name) {
        let dir = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let first =
            find_first_shard_in_dir(&dir, &stem, count).unwrap_or_else(|| path.to_path_buf());
        let total = shard_group_bytes(&dir, &stem, count);
        let bytes = if total > 0 { total } else { file_size(&first) };
        (first, bytes)
    } else {
        (path.to_path_buf(), file_size(path))
    };
    Ok(ResolvedGguf {
        quant: quant_of(&picked),
        path: picked,
        file_bytes: bytes,
        hf_repo: None,
    })
}

fn find_first_shard_in_dir(dir: &Path, stem: &str, count: i64) -> Option<PathBuf> {
    let rd = fs::read_dir(dir).ok()?;
    for ent in rd.flatten() {
        let p = ent.path();
        let lower = file_name(&p).to_ascii_lowercase();
        if lower.contains("-00001-of-")
            && shard_stem_and_count(&lower).is_some_and(|(s, c)| s == stem && c == count)
        {
            return Some(p);
        }
    }
    None
}

/// Split `stem-00001-of-00003.gguf` style names into `(stem, shard_count)`.
pub fn shard_stem_and_count(name: &str) -> Option<(String, i64)> {
    let stem = name.strip_suffix(".gguf")?;
    let at = stem.rfind(SHARD_MARK)?;
    let tail = &stem[at + SHARD_MARK.len()..];
    let head_with_cur = &stem[..at];
    let dash = head_with_cur.rfind('-')?;
    let base = &head_with_cur[..dash];
    let cur_str = &head_with_cur[dash + 1..];
    let cur: i64 = cur_str.parse().ok()?;
    let total: i64 = tail.parse().ok()?;
    if base.is_empty() || cur <= 0 || total < cur || total <= 1 {
        return None;
    }
    Some((base.to_string(), total))
}

fn shard_group_bytes(dir: &Path, stem: &str, count: i64) -> i64 {
    let Ok(rd) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0_i64;
    for ent in rd.flatten() {
        let p = ent.path();
        let lower = file_name(&p).to_ascii_lowercase();
        if shard_stem_and_count(&lower).is_some_and(|(s, c)| s == stem && c == count) {
            total += file_size(&p);
        }
    }
    total
}

fn pick_shard_group(dir: &Path, quant: Option<&str>) -> Result<(PathBuf, i64), String> {
    let mut files = gguf_files(dir);
    if files.is_empty() {
        return Err("no GGUF files in the cached snapshot".to_string());
    }
    if let Some(q) = quant {
        let want = normalize_quant(q);
        let matched: Vec<PathBuf> = files
            .iter()
            .filter(|p| {
                let lower = file_name(p).to_ascii_lowercase();
                let parent = p
                    .parent()
                    .and_then(|d| d.file_name())
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                file_matches_quant(&lower, &want) || file_matches_quant(&parent, &want)
            })
            .cloned()
            .collect();
        if matched.is_empty() {
            return Err(format!("no cached GGUF matching quant '{q}'"));
        }
        files = matched;
    }
    files.sort();
    let chosen = files
        .iter()
        .find(|p| file_name(p).to_ascii_lowercase().contains("-00001-of-"))
        .cloned()
        .unwrap_or_else(|| files[0].clone());
    let mut total = file_size(&chosen);
    if let Some((stem, count)) = shard_stem_and_count(&file_name(&chosen).to_ascii_lowercase()) {
        let group: i64 = files
            .iter()
            .filter(|p| {
                shard_stem_and_count(&file_name(p).to_ascii_lowercase())
                    .is_some_and(|(s, c)| s == stem && c == count)
            })
            .map(|p| file_size(p))
            .sum();
        if group > 0 {
            total = group;
        }
    }
    Ok((chosen, total))
}

fn file_matches_quant(lower: &str, normalized_want: &str) -> bool {
    if normalized_want.is_empty() {
        return true;
    }
    let clean = lower.trim_end_matches(".gguf");
    clean.contains(normalized_want)
}

fn gguf_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(rd) = fs::read_dir(&cur) else {
            continue;
        };
        for ent in rd.flatten() {
            let path = ent.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let name = file_name(&path).to_ascii_lowercase();
            if !name.ends_with(".gguf") {
                continue;
            }
            if name.contains("mmproj") || name.contains("mtp") {
                continue;
            }
            out.push(path);
        }
    }
    out
}

fn snapshot_dir(model_dir: &Path) -> Option<PathBuf> {
    let ref_path = model_dir.join("refs").join("main");
    if let Ok(rev) = fs::read_to_string(&ref_path) {
        let rev = rev.trim();
        if !rev.is_empty() {
            let cand = model_dir.join("snapshots").join(rev);
            if cand.is_dir() {
                return Some(cand);
            }
        }
    }
    let snaps = model_dir.join("snapshots");
    let rd = fs::read_dir(&snaps).ok()?;
    let mut best: Option<(PathBuf, SystemTime)> = None;
    for ent in rd.flatten() {
        let path = ent.path();
        if !path.is_dir() {
            continue;
        }
        let mt = ent
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(UNIX_EPOCH);
        if best.as_ref().is_none_or(|(_, cur)| mt > *cur) {
            best = Some((path, mt));
        }
    }
    best.map(|(p, _)| p)
}

fn split_repo_source(src: &str) -> (String, Option<String>) {
    let src = src.trim();
    match src.split_once(':') {
        Some((repo, tag)) => {
            let q = tag.trim();
            (
                repo.trim().to_string(),
                if q.is_empty() {
                    None
                } else {
                    Some(q.to_string())
                },
            )
        }
        None => (src.to_string(), None),
    }
}

fn cache_dir_name(repo: &str) -> String {
    format!("models--{}", repo.replace('/', "--"))
}

fn file_name(path: &Path) -> &str {
    path.file_name().and_then(|s| s.to_str()).unwrap_or("")
}

fn file_size(path: &Path) -> i64 {
    fs::metadata(path).map(|m| m.len() as i64).unwrap_or(0)
}

fn quant_of(path: &Path) -> Option<String> {
    let name = file_name(path);
    find_quant_label(name).filter(|s| !s.trim().is_empty())
}

fn normalize_quant(q: &str) -> String {
    let lower = q.trim().to_ascii_lowercase();
    lower.strip_prefix("ud-").unwrap_or(&lower).to_string()
}

// ---------------------------------------------------------------------------
// Binary locator
// ---------------------------------------------------------------------------

fn bench_bin_name() -> &'static str {
    if cfg!(windows) {
        "llama-bench.exe"
    } else {
        "llama-bench"
    }
}

/// Result of checking whether the configured profile supports raw benchmarking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawProfileSupport {
    /// Use `llama-bench` offline (`llamacpp-single` and `cpu`).
    LlamaBench,
    /// Optional external raw bench tool (never installed automatically).
    ExternalTool { tool: &'static str },
    /// Explicitly skipped with a user-facing reason.
    Skip(String),
}

/// Classify raw-mode support for the configured profile and runtime.
pub fn raw_profile_support(cfg: &Config) -> RawProfileSupport {
    match cfg.profile.as_deref().unwrap_or("") {
        "distributed" => {
            return RawProfileSupport::Skip(
                "distributed multi-node benchmarking is out of scope for now".to_string(),
            );
        }
        "mlx-apple" => {
            return RawProfileSupport::ExternalTool {
                tool: "mlx_lm.benchmark",
            };
        }
        "multi-gpu" => {
            let tool = if cfg.runtime == "sglang" {
                "sglang"
            } else {
                "vllm"
            };
            return RawProfileSupport::ExternalTool { tool };
        }
        "cpu" | "llamacpp-single" | "" => {}
        _ => {}
    }
    match cfg.runtime.as_str() {
        "mlx" => RawProfileSupport::ExternalTool {
            tool: "mlx_lm.benchmark",
        },
        "vllm" => RawProfileSupport::ExternalTool { tool: "vllm" },
        "sglang" => RawProfileSupport::ExternalTool { tool: "sglang" },
        "llamacpp" | "static" | "" => RawProfileSupport::LlamaBench,
        other => RawProfileSupport::Skip(format!("raw mode not supported for runtime '{other}'")),
    }
}

/// Locate an optional external tool on `PATH` (never installs or downloads).
pub fn find_in_path_tool(tool: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join(tool);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// Locate `llama-bench`: sibling of `cfg.server_bin` first, then `PATH`.
pub fn find_llama_bench(cfg: &Config) -> Option<PathBuf> {
    let name = bench_bin_name();
    if let Some(sb) = cfg
        .server_bin
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let expanded = expand_home(sb);
        if let Some(dir) = expanded.parent() {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Settings and argv
// ---------------------------------------------------------------------------

/// Merge model preset keys over global config defaults.
pub fn derive_raw_settings(
    cfg: &Config,
    spec: &ModelSpec,
    pp: u32,
    tg: u32,
    repeats: u32,
) -> RawSettings {
    let mut merged = Map::new();
    for (k, v) in &cfg.defaults {
        merged.insert(k.clone(), v.clone());
    }
    for (k, v) in &spec.preset {
        if !v.is_null() {
            merged.insert(k.clone(), v.clone());
        }
    }
    let extra = Value::Object(merged);
    let mut ngl = first_i64(&extra, &["n-gpu-layers", "ngl", "n_gpu_layers"]).unwrap_or(99);
    let mut device = first_str(&extra, &["device", "dev"])
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty());
    let threads = first_u64(&extra, &["threads", "n_threads", "thread"]);
    let mut override_tensor = first_str_list(&extra, &["override-tensor", "ot"]);
    let flash_attn = first_bool_or_str(&extra, &["flash-attn", "fa"]);
    let cache_type_k = first_str(&extra, &["cache-type-k", "ctk"])
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let cache_type_v = first_str(&extra, &["cache-type-v", "ctv"])
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let load_mode = first_str(&extra, &["load-mode", "lm"])
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let lazy_mode = first_str(&extra, &["lazy-mode", "lzm"])
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let n_cpu_moe = first_u64(&extra, &["n-cpu-moe", "ncmoe"]);
    let wants_cpu = cfg.profile.as_deref() == Some("cpu")
        || spec.device.eq_ignore_ascii_case("cpu")
        || device
            .as_deref()
            .is_some_and(|d| d.eq_ignore_ascii_case("cpu"));
    if wants_cpu {
        ngl = 0;
        device = None;
        override_tensor.clear();
    }
    RawSettings {
        ngl,
        device,
        threads,
        pp,
        tg,
        repeats,
        override_tensor,
        flash_attn,
        cache_type_k,
        cache_type_v,
        load_mode,
        lazy_mode,
        n_cpu_moe,
        extra_json: extra,
    }
}

/// Build the offline `llama-bench` invocation argv.
pub fn llama_bench_argv(gguf: &Path, s: &RawSettings) -> Vec<String> {
    let mut argv = vec![
        "-m".to_string(),
        gguf.to_string_lossy().into_owned(),
        "-p".to_string(),
        s.pp.to_string(),
        "-n".to_string(),
        s.tg.to_string(),
        "-r".to_string(),
        s.repeats.to_string(),
        "-o".to_string(),
        "json".to_string(),
        "--offline".to_string(),
        "-ngl".to_string(),
        s.ngl.to_string(),
    ];
    for ot in &s.override_tensor {
        let trimmed = ot.trim();
        if !trimmed.is_empty() {
            argv.push("-ot".to_string());
            argv.push(trimmed.to_string());
        }
    }
    if let Some(dev) = s.device.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
        argv.push("-dev".to_string());
        argv.push(dev.to_string());
    }
    for (flag, val) in [
        ("-fa", s.flash_attn.as_deref()),
        ("-ctk", s.cache_type_k.as_deref()),
        ("-ctv", s.cache_type_v.as_deref()),
        ("-lm", s.load_mode.as_deref()),
        ("-lzm", s.lazy_mode.as_deref()),
    ] {
        if let Some(v) = val.map(str::trim).filter(|v| !v.is_empty()) {
            argv.push(flag.to_string());
            argv.push(v.to_string());
        }
    }
    if let Some(n) = s.n_cpu_moe {
        argv.push("-ncmoe".to_string());
        argv.push(n.to_string());
    }
    if let Some(t) = s.threads {
        argv.push("-t".to_string());
        argv.push(t.to_string());
    }
    argv
}

fn first_str_list(v: &Value, keys: &[&str]) -> Vec<String> {
    let Some(obj) = v.as_object() else {
        return Vec::new();
    };
    for k in keys {
        let Some(val) = obj.get(*k) else {
            continue;
        };
        if let Some(s) = val.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return vec![trimmed.to_string()];
            }
        } else if let Some(arr) = val.as_array() {
            let items: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            if !items.is_empty() {
                return items;
            }
        }
    }
    Vec::new()
}

fn first_bool_or_str(v: &Value, keys: &[&str]) -> Option<String> {
    let obj = v.as_object()?;
    for k in keys {
        let Some(val) = obj.get(*k) else {
            continue;
        };
        if let Some(b) = val.as_bool() {
            return Some(if b { "on" } else { "off" }.to_string());
        }
        if let Some(n) = val.as_i64() {
            return Some(if n != 0 { "on" } else { "off" }.to_string());
        }
        if let Some(s) = val.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn first_str(v: &Value, keys: &[&str]) -> Option<String> {
    let obj = v.as_object()?;
    for k in keys {
        if let Some(val) = obj.get(*k) {
            if let Some(s) = val.as_str() {
                return Some(s.to_string());
            }
        }
    }
    None
}

fn first_i64(v: &Value, keys: &[&str]) -> Option<i64> {
    let obj = v.as_object()?;
    for k in keys {
        if let Some(val) = obj.get(*k) {
            if let Some(n) = val.as_i64() {
                return Some(n);
            }
            if let Some(s) = val.as_str() {
                if let Ok(n) = s.trim().parse::<i64>() {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn first_u64(v: &Value, keys: &[&str]) -> Option<u64> {
    let obj = v.as_object()?;
    for k in keys {
        if let Some(val) = obj.get(*k) {
            if let Some(n) = val.as_u64() {
                return Some(n);
            }
            if let Some(s) = val.as_str() {
                if let Ok(n) = s.trim().parse::<u64>() {
                    return Some(n);
                }
            }
        }
    }
    None
}

#[cfg(test)]
pub use crate::bench::speed_parse::parse_llama_bench_markdown;
pub use crate::bench::speed_parse::{build_speed_row, parse_llama_bench_json};

#[cfg(test)]
#[path = "speed_raw_tests.rs"]
mod tests;
