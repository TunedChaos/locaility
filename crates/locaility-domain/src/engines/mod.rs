// crates/locaility-domain/src/engines/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure runtime engine descriptors, Hugging Face Hub / Piper ONNX cache weight
//! probes, and hot-LoRA slot memory footprint helpers shared across domain and
//! server crates.

#![allow(clippy::module_inception)]

pub mod engines;

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use locaility_core::config::{Config, ModelSpec, SlotConfig};
pub use locaility_core::fs_paths::{
    expand_home, hf_hub_dir, resolve_binary_on_path_or_user_local, which,
};

pub fn slots_or_default(cfg: &Config) -> Vec<SlotConfig> {
    if cfg.slots.is_empty() {
        vec![SlotConfig::default()]
    } else {
        cfg.slots.clone()
    }
}

pub mod lora_media {
    use locaility_core::config::{Config, ModelSpec};

    pub fn effective_model_slot_memory_gib(cfg: &Config, spec: &ModelSpec) -> f64 {
        let own = spec.memory_gib.max(0.0);
        let Some(base_ref) = spec
            .adapter_of
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return own;
        };
        let Some(base_spec) = cfg.models.get(base_ref) else {
            return own;
        };
        let base_mem = base_spec
            .memory_gib
            .max(base_spec.size_gib.unwrap_or(0.0))
            .max(0.0);
        if base_mem <= 0.0 {
            return own;
        }
        if own <= 0.0 {
            base_mem + 0.35
        } else if own < base_mem * 0.5 {
            base_mem + own
        } else {
            own
        }
    }

    pub fn is_hot_lora_sibling_on_slot(
        cfg: &Config,
        spec: &ModelSpec,
        slot_loaded_model: Option<&str>,
    ) -> bool {
        let Some(loaded) = slot_loaded_model.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        let Some(want_base) = spec
            .adapter_of
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return false;
        };
        if loaded == want_base {
            return true;
        }
        cfg.models
            .get(loaded)
            .and_then(|other| other.adapter_of.as_deref())
            .map(str::trim)
            .is_some_and(|other_base| other_base == want_base)
    }

    pub fn hot_lora_swap_s(spec: &ModelSpec) -> f64 {
        let adapter_gib = spec
            .size_gib
            .or(Some(spec.memory_gib))
            .unwrap_or(0.35)
            .clamp(0.15, 2.5);
        (0.15 + adapter_gib * 0.35).clamp(0.20, 1.50)
    }
}

pub use lora_media::{
    effective_model_slot_memory_gib, hot_lora_swap_s, is_hot_lora_sibling_on_slot,
};

pub mod tool_media {
    use std::fs;
    use std::io::ErrorKind;
    use std::path::PathBuf;

    pub fn create_atomic_0700_scratch_dir(prefix: &str) -> Result<PathBuf, String> {
        let base = std::env::temp_dir();
        let pid = std::process::id();
        for _ in 0..16 {
            let nonce = locaility_core::node_transport::generate_nonce();
            let candidate = base.join(format!("locaility-{prefix}-{pid}-{nonce}"));
            #[cfg(unix)]
            let builder = {
                use std::os::unix::fs::DirBuilderExt;
                let mut b = fs::DirBuilder::new();
                b.mode(0o700);
                b
            };
            #[cfg(not(unix))]
            let builder = fs::DirBuilder::new();
            match builder.create(&candidate) {
                Ok(()) => {
                    let meta = fs::symlink_metadata(&candidate).map_err(|e| {
                        let _ = fs::remove_dir_all(&candidate);
                        format!("stat scratch dir {}: {e}", candidate.display())
                    })?;
                    if !meta.is_dir() || meta.file_type().is_symlink() {
                        let _ = fs::remove_dir(&candidate);
                        return Err("scratch path is not a regular directory".to_string());
                    }
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let mode = meta.permissions().mode() & 0o777;
                        if mode != 0o700 {
                            fs::set_permissions(&candidate, fs::Permissions::from_mode(0o700))
                                .map_err(|e| {
                                    let _ = fs::remove_dir_all(&candidate);
                                    format!("chmod 0700 scratch dir {}: {e}", candidate.display())
                                })?;
                        }
                    }
                    return Ok(candidate);
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(format!("create scratch dir {}: {e}", candidate.display()));
                }
            }
        }
        Err("exhausted retries creating unique 0700 scratch directory".to_string())
    }
}

fn is_safe_revision_segment(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && !s.contains('/')
        && !s.contains('\\')
        && !s.contains('\0')
}

pub fn resolve_hf_snapshot_dir(model: &ModelSpec) -> Option<(PathBuf, Option<&str>)> {
    let src = model.source.as_deref()?.trim();
    let (repo, quant_opt) = match src.split_once(':') {
        Some((r, q)) => (r.trim(), Some(q.trim()).filter(|s| !s.is_empty())),
        None => (src, None),
    };
    if !repo.contains('/') {
        return None;
    }
    let repo_dir = hf_hub_dir().join(format!("models--{}", repo.replace('/', "--")));
    let snaps_dir = repo_dir.join("snapshots");
    if !snaps_dir.is_dir() {
        return None;
    }
    let pinned = model
        .raw
        .get("pinned_revision")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| is_safe_revision_segment(s))
        .map(|rev| snaps_dir.join(rev))
        .filter(|p| p.is_dir());
    let ref_main = fs::read_to_string(repo_dir.join("refs").join("main"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| is_safe_revision_segment(s))
        .map(|rev| snaps_dir.join(rev))
        .filter(|p| p.is_dir());
    let snap_dir = pinned.or(ref_main).or_else(|| {
        fs::read_dir(&snaps_dir)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .max_by(|a, b| {
                let ma = fs::metadata(a).and_then(|m| m.modified()).ok();
                let mb = fs::metadata(b).and_then(|m| m.modified()).ok();
                ma.cmp(&mb).then_with(|| a.cmp(b))
            })
    })?;
    Some((snap_dir, quant_opt))
}

fn collect_snapshot_onnx_files(dir: &Path, out: &mut Vec<(String, PathBuf, u64)>, prefix: &str) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        if ft.is_dir() {
            collect_snapshot_onnx_files(&path, out, &rel);
            continue;
        }
        if let Ok(meta) = fs::metadata(&path) {
            if meta.is_file() && name.to_ascii_lowercase().ends_with(".onnx") {
                out.push((rel, path, meta.len()));
            }
        }
    }
}

pub fn probe_cached_piper_onnx_path(spec: &ModelSpec) -> Option<PathBuf> {
    let src = spec.source.as_deref()?.trim();
    if src.is_empty() {
        return None;
    }
    let direct = expand_home(src);
    if direct.is_file() && src.to_ascii_lowercase().ends_with(".onnx") {
        let cfg_json = PathBuf::from(format!("{}.json", direct.display()));
        return cfg_json.is_file().then_some(direct);
    }
    let (snap_dir, quant_opt) = resolve_hf_snapshot_dir(spec)?;
    let mut files = Vec::new();
    collect_snapshot_onnx_files(&snap_dir, &mut files, "");
    files.retain(|(_, p, _)| PathBuf::from(format!("{}.json", p.display())).is_file());
    if files.is_empty() {
        return None;
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    if let Some(q) = quant_opt {
        let q_low = q.to_ascii_lowercase();
        return files
            .into_iter()
            .find(|(rel, _, _)| rel.to_ascii_lowercase().contains(&q_low))
            .map(|(_, p, _)| p);
    }
    files.into_iter().next().map(|(_, p, _)| p)
}

pub fn probe_cached_piper_onnx_size_gib(spec: &ModelSpec) -> Option<f64> {
    let path = probe_cached_piper_onnx_path(spec)?;
    let len = fs::metadata(path).ok()?.len();
    (len > 0).then(|| len as f64 / 1024.0_f64.powi(3))
}

pub fn is_tool_venv_downloaded(model: &ModelSpec) -> bool {
    if let Some(venv_raw) = model.preset.get("venv").and_then(Value::as_str) {
        let trimmed = venv_raw.trim();
        if !trimmed.is_empty() && !expand_home(trimmed).is_dir() {
            return false;
        }
    }
    let Some(src) = model
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return true;
    };
    if expand_home(src).exists() {
        return true;
    }
    let repo = src.split(':').next().unwrap_or("");
    repo.contains('/')
        && hf_hub_dir()
            .join(format!("models--{}", repo.replace('/', "--")))
            .is_dir()
}

pub fn is_downloaded(model: &ModelSpec) -> bool {
    if model.has_external_url() {
        return true;
    }
    if model
        .runtime
        .as_deref()
        .and_then(engines::canonical_runtime)
        == Some(engines::RT_PIPER)
    {
        return probe_cached_piper_onnx_path(model).is_some();
    }
    if model
        .runtime
        .as_deref()
        .and_then(engines::canonical_runtime)
        == Some(engines::RT_TOOL_VENV)
    {
        return is_tool_venv_downloaded(model);
    }
    let Some(src) = model.source.as_deref() else {
        return false;
    };
    if !src.is_empty() && expand_home(src).exists() {
        return true;
    }
    let repo = src.split(':').next().unwrap_or("");
    if !repo.contains('/') {
        return false;
    }
    hf_hub_dir()
        .join(format!("models--{}", repo.replace('/', "--")))
        .is_dir()
}

fn collect_snapshot_gguf_files(dir: &Path, out: &mut Vec<(String, u64)>, prefix: &str) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        if ft.is_dir() {
            if !name.eq_ignore_ascii_case("mtp") {
                collect_snapshot_gguf_files(&path, out, &rel);
            }
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.is_file() {
            let lower = name.to_ascii_lowercase();
            if lower.ends_with(".gguf")
                && !lower.contains("mmproj")
                && !lower.starts_with("mtp-")
                && !lower.starts_with("dflash-")
            {
                out.push((rel, meta.len()));
            }
        }
    }
}

pub fn probe_cached_model_size_gib(model: &ModelSpec) -> Option<f64> {
    let src = model.source.as_deref()?.trim();
    if src.is_empty() {
        return None;
    }
    let direct = expand_home(src);
    if direct.is_file() {
        let len = fs::metadata(&direct).ok()?.len();
        return (len > 0).then(|| len as f64 / 1024.0_f64.powi(3));
    }
    let (snap_dir, quant_opt) = resolve_hf_snapshot_dir(model)?;
    let mut files = Vec::new();
    collect_snapshot_gguf_files(&snap_dir, &mut files, "");
    if files.is_empty() {
        return probe_cached_piper_onnx_size_gib(model);
    }
    let total_bytes: u64 = if let Some(q) = quant_opt {
        let q_low = q.to_ascii_lowercase();
        let matched: u64 = files
            .iter()
            .filter(|(rel, _)| rel.to_ascii_lowercase().contains(&q_low))
            .map(|(_, len)| *len)
            .sum();
        if matched > 0 {
            matched
        } else {
            files.iter().map(|(_, len)| *len).sum()
        }
    } else {
        files.iter().map(|(_, len)| *len).sum()
    };
    (total_bytes > 0).then(|| total_bytes as f64 / 1024.0_f64.powi(3))
}

fn dir_has_mmproj_gguf(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            name.ends_with(".gguf") && name.contains("mmproj")
        })
    })
}

pub fn probe_cached_gguf_path(model: &ModelSpec) -> Option<(PathBuf, bool)> {
    let src = model.source.as_deref()?.trim();
    if src.is_empty() {
        return None;
    }
    let direct = expand_home(src);
    if direct.is_file()
        && direct
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("gguf"))
    {
        let has_mmproj = direct.parent().is_some_and(dir_has_mmproj_gguf);
        return Some((direct, has_mmproj));
    }
    let (snap_dir, quant_opt) = resolve_hf_snapshot_dir(model)?;
    let mut files = Vec::new();
    collect_snapshot_gguf_files(&snap_dir, &mut files, "");
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let chosen_rel = if let Some(q) = quant_opt {
        let q_low = q.to_ascii_lowercase();
        files
            .iter()
            .find(|(rel, _)| rel.to_ascii_lowercase().contains(&q_low))
            .or_else(|| files.first())
            .map(|(rel, _)| rel.as_str())?
    } else {
        files.first().map(|(rel, _)| rel.as_str())?
    };
    let has_mmproj = dir_has_mmproj_gguf(&snap_dir);
    Some((snap_dir.join(chosen_rel), has_mmproj))
}
