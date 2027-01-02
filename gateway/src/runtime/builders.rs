// gateway/src/runtime/builders.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure path, INI, argv, and GPU environment builders for native runtimes.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::config::{Config, ModelSpec, SlotConfig};

pub fn expand_home(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            let mut out = PathBuf::from(home);
            for seg in rest.split(['/', '\\']).filter(|s| !s.is_empty()) {
                out.push(seg);
            }
            #[cfg(windows)]
            let out = PathBuf::from(
                out.to_string_lossy()
                    .replace('/', std::path::MAIN_SEPARATOR_STR),
            );
            return out;
        }
    } else if raw == "~" {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            let out = PathBuf::from(home);
            #[cfg(windows)]
            let out = PathBuf::from(
                out.to_string_lossy()
                    .replace('/', std::path::MAIN_SEPARATOR_STR),
            );
            return out;
        }
    }
    PathBuf::from(raw)
}

pub fn hf_hub_dir() -> PathBuf {
    if let Some(v) = std::env::var_os("HF_HUB_CACHE").filter(|s| !s.is_empty()) {
        return PathBuf::from(v);
    }
    let base = std::env::var_os("HF_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| expand_home("~/.cache/huggingface"));
    let hub = base.join("hub");
    // expand_home keeps the forward slashes of "~/.cache/huggingface"; use native
    // separators on Windows so the printed path matches the Python backup.
    #[cfg(windows)]
    let hub = PathBuf::from(
        hub.to_string_lossy()
            .replace('/', std::path::MAIN_SEPARATOR_STR),
    );
    hub
}

pub fn is_downloaded(model: &ModelSpec) -> bool {
    if model.has_external_url() {
        return true;
    }
    if model
        .runtime
        .as_deref()
        .and_then(super::engines::canonical_runtime)
        == Some(super::engines::RT_PIPER)
    {
        return super::piper_tts::probe_cached_piper_onnx_path(model).is_some();
    }
    if model
        .runtime
        .as_deref()
        .and_then(super::engines::canonical_runtime)
        == Some(super::engines::RT_TOOL_VENV)
    {
        return super::tool_media::is_tool_venv_downloaded(model);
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
    let Ok(entries) = std::fs::read_dir(dir) else {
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
        let Ok(meta) = std::fs::metadata(&path) else {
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

fn is_safe_revision_segment(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && !s.contains('/')
        && !s.contains('\\')
        && !s.contains('\0')
}

pub(super) fn resolve_hf_snapshot_dir(model: &ModelSpec) -> Option<(PathBuf, Option<&str>)> {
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
    let ref_main = std::fs::read_to_string(repo_dir.join("refs").join("main"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| is_safe_revision_segment(s))
        .map(|rev| snaps_dir.join(rev))
        .filter(|p| p.is_dir());
    let snap_dir = pinned.or(ref_main).or_else(|| {
        std::fs::read_dir(&snaps_dir)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .max_by(|a, b| {
                let ma = std::fs::metadata(a).and_then(|m| m.modified()).ok();
                let mb = std::fs::metadata(b).and_then(|m| m.modified()).ok();
                ma.cmp(&mb).then_with(|| a.cmp(b))
            })
    })?;
    Some((snap_dir, quant_opt))
}

/// Probe the on-disk GGUF weight size in GiB for a local file or Hugging Face
/// hub cached `org/repo[:quant]` model without double-counting multiple snapshot
/// revisions or auxiliary `mmproj`/`mtp-` files.
pub fn probe_cached_model_size_gib(model: &ModelSpec) -> Option<f64> {
    let src = model.source.as_deref()?.trim();
    if src.is_empty() {
        return None;
    }
    let direct = expand_home(src);
    if direct.is_file() {
        let len = std::fs::metadata(&direct).ok()?.len();
        return (len > 0).then(|| len as f64 / 1024.0_f64.powi(3));
    }
    let (snap_dir, quant_opt) = resolve_hf_snapshot_dir(model)?;
    let mut files = Vec::new();
    collect_snapshot_gguf_files(&snap_dir, &mut files, "");
    if files.is_empty() {
        return super::piper_tts::probe_cached_piper_onnx_size_gib(model);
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
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            name.ends_with(".gguf") && name.contains("mmproj")
        })
    })
}

/// Resolve the primary cached `.gguf` weight path (first shard or single file)
/// and whether an `mmproj*.gguf` vision projector exists alongside it on disk,
/// without reading tensor weights.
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

fn fmt_ini_value(val: &Value) -> String {
    match val {
        Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn value_as_list(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(fmt_ini_value)
            .collect::<Vec<_>>()
            .join(","),
        other => fmt_ini_value(other),
    }
}

pub fn slots_or_default(cfg: &Config) -> Vec<SlotConfig> {
    if cfg.slots.is_empty() {
        vec![SlotConfig::default()]
    } else {
        cfg.slots.clone()
    }
}

/// GPU-specific INI keys stripped from dedicated CPU slot presets so global
/// GPU defaults (such as `device = Vulkan0` or `n-gpu-layers = 99`) never leak
/// into a CPU-only llama-server process (issue #27).
const CPU_STRIP_INI_KEYS: &[&str] = &[
    "device",
    "n-gpu-layers",
    "ngl",
    "main-gpu",
    "tensor-split",
    "split-mode",
];

/// INI keys stripped when `allow_disk_offload = true` so llama.cpp keeps
/// its default memory-mapped streaming (`use_mmap = true`) enabled instead of
/// pinning the full model in RAM or emitting an unrecognized `mmap` preset key.
const DISK_OFFLOAD_STRIP_INI_KEYS: &[&str] = &["no-mmap", "mlock", "mmap"];

/// The INI block for one model in a models preset (shared by the full preset
/// and the per-slot CPU preset, issue #27).
fn model_ini_section(cfg: &Config, name: &str, m: &ModelSpec, cpu_only: bool) -> Vec<String> {
    let mut lines = vec![String::new(), format!("[{name}]")];
    lines.extend(super::lora_media::render_llamacpp_source_and_lora_lines(
        cfg, m, None,
    ));
    if let Some(ctx) = m.context {
        lines.push(format!("ctx-size = {ctx}"));
    }
    let mut has_no_mmap = false;
    for (k, v) in &m.preset {
        if cpu_only && CPU_STRIP_INI_KEYS.contains(&k.as_str()) {
            continue;
        }
        if m.allow_disk_offload && DISK_OFFLOAD_STRIP_INI_KEYS.contains(&k.as_str()) {
            continue;
        }
        if k == "no-mmap" {
            has_no_mmap = true;
        }
        if k == "mmap" {
            // llama-server presets enable mmap by default and reject `mmap = ...`;
            // only translate explicit `mmap = false` into `no-mmap = true`.
            if v == &Value::Bool(false) && !has_no_mmap {
                has_no_mmap = true;
                lines.push("no-mmap = true".to_string());
            }
            continue;
        }
        lines.push(format!("{k} = {}", fmt_ini_value(v)));
    }
    lines
}

/// Slots that stay on the shared llamacpp router: every slot except those
/// isolated onto dedicated per-slot processes (`cpu`, `hybrid`, `nvme`, or
/// per-slot `runtime`/`server_bin` overrides).
pub(crate) fn router_slot_count(cfg: &Config) -> usize {
    slots_or_default(cfg)
        .iter()
        .filter(|s| !crate::device::isolated_slot(s))
        .count()
        .max(1)
}

pub fn render_models_ini(cfg: &Config) -> String {
    let slots = slots_or_default(cfg);
    let max_conc = slots
        .iter()
        .map(|s| s.max_concurrency.max(1))
        .max()
        .unwrap_or(1);
    let mut lines = vec![
        "version = 1".to_string(),
        String::new(),
        "[*]".to_string(),
        "load-on-startup = false".to_string(),
    ];
    let mut defaults = cfg.defaults.clone();
    defaults
        .entry("parallel".to_string())
        .or_insert_with(|| Value::from(max_conc));
    for (k, v) in &defaults {
        lines.push(format!("{k} = {}", fmt_ini_value(v)));
    }
    for (name, m) in &cfg.models {
        let non_llamacpp_override = m
            .runtime
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some_and(|rt| {
                !super::engines::canonical_runtime(rt)
                    .is_some_and(super::engines::is_llamacpp_family)
            });
        if m.has_external_url() || non_llamacpp_override {
            continue;
        }
        lines.extend(model_ini_section(cfg, name, m, false));
    }
    lines.push(String::new());
    lines.join("\n")
}

/// A models preset holding exactly one model, used by the dedicated CPU
/// llama-server of a `device: "cpu"` slot (issue #27) so it can only serve
/// the model placed in that slot. Strips GPU-specific defaults/preset keys
/// (such as `device = Vulkan0` or `n-gpu-layers = 99`) and forces
/// `n-gpu-layers = 0`.
pub fn render_slot_models_ini(cfg: &Config, model_name: &str) -> String {
    let Some(m) = cfg.models.get(model_name) else {
        return String::new();
    };
    if m.has_external_url() {
        return String::new();
    }
    let mut lines = vec![
        "version = 1".to_string(),
        String::new(),
        "[*]".to_string(),
        "load-on-startup = false".to_string(),
    ];
    let mut defaults = cfg.defaults.clone();
    for key in CPU_STRIP_INI_KEYS {
        defaults.remove(*key);
    }
    defaults.insert("n-gpu-layers".to_string(), Value::from(0));
    defaults
        .entry("parallel".to_string())
        .or_insert_with(|| Value::from(1));
    for (k, v) in &defaults {
        lines.push(format!("{k} = {}", fmt_ini_value(v)));
    }
    lines.extend(model_ini_section(cfg, model_name, m, true));
    lines.push(String::new());
    lines.join("\n")
}

pub fn llamacpp_argv(cfg: &Config, ini_path: &Path) -> Vec<String> {
    let bin = cfg.server_bin.as_deref().unwrap_or("llama-server");
    let mut argv = vec![
        bin.to_string(),
        "--models-preset".to_string(),
        ini_path.to_string_lossy().to_string(),
        "--models-max".to_string(),
        router_slot_count(cfg).to_string(),
        "--host".to_string(),
        cfg.host.clone(),
        "--port".to_string(),
        cfg.backend_port.to_string(),
    ];
    if !cfg.rpc_workers.is_empty() {
        argv.push("--rpc".to_string());
        argv.push(cfg.rpc_workers.join(","));
    }
    if let Some(split) = &cfg.tensor_split {
        argv.push("--tensor-split".to_string());
        argv.push(value_as_list(split));
    }
    argv.extend(cfg.server_args.iter().cloned());
    argv
}

/// argv for the dedicated CPU llama-server of a `device: "cpu"` slot
/// (issue #27): one model, no GPU layers, explicit port. `--threads` is
/// appended by the caller from the resource reserves.
#[cfg(test)]
pub fn llamacpp_cpu_argv(cfg: &Config, ini_path: &Path, port: u16) -> Vec<String> {
    let bin = cfg.server_bin.as_deref().unwrap_or("llama-server");
    let mut argv = vec![
        bin.to_string(),
        "--models-preset".to_string(),
        ini_path.to_string_lossy().to_string(),
        "--models-max".to_string(),
        "1".to_string(),
        "--host".to_string(),
        cfg.host.clone(),
        "--port".to_string(),
        port.to_string(),
        "--n-gpu-layers".to_string(),
        "0".to_string(),
    ];
    argv.extend(cfg.server_args.iter().cloned());
    argv
}

/// Environment for a dedicated CPU llama-server (issue #27): all four GPU
/// visibility variables empty so the process cannot touch any GPU.
pub fn llamacpp_cpu_env() -> Vec<(String, String)> {
    vec![
        ("CUDA_VISIBLE_DEVICES".to_string(), String::new()),
        ("HIP_VISIBLE_DEVICES".to_string(), String::new()),
        ("ROCR_VISIBLE_DEVICES".to_string(), String::new()),
        ("GGML_VK_VISIBLE_DEVICES".to_string(), String::new()),
    ]
}

pub fn llamacpp_gpu_env(cfg: &Config) -> Vec<(String, String)> {
    if cfg.no_gpu_pinning {
        return Vec::new();
    }
    let gpus = if !cfg.gpus.is_empty() {
        &cfg.gpus
    } else if cfg.slots.len() == 1 && !cfg.slots[0].gpus.is_empty() {
        &cfg.slots[0].gpus
    } else {
        return Vec::new();
    };
    let ids = gpus.iter().map(fmt_ini_value).collect::<Vec<_>>().join(",");
    vec![
        ("CUDA_VISIBLE_DEVICES".to_string(), ids.clone()),
        ("HIP_VISIBLE_DEVICES".to_string(), ids.clone()),
        ("ROCR_VISIBLE_DEVICES".to_string(), ids.clone()),
        ("GGML_VK_VISIBLE_DEVICES".to_string(), ids),
    ]
}

pub fn slot_gpu_env(cfg: &Config, slot_idx: usize, slot: &SlotConfig) -> Vec<(String, String)> {
    if cfg.no_gpu_pinning {
        return Vec::new();
    }
    let ids = if !slot.gpus.is_empty() {
        slot.gpus
            .iter()
            .map(fmt_ini_value)
            .collect::<Vec<_>>()
            .join(",")
    } else if cfg.slots.len() >= 2 {
        let count = (slot.tensor_parallel_size.max(1) * slot.pipeline_parallel_size.max(1)).max(1);
        (0..count)
            .map(|k| (slot_idx * count + k).to_string())
            .collect::<Vec<_>>()
            .join(",")
    } else {
        return Vec::new();
    };
    vec![
        ("CUDA_VISIBLE_DEVICES".to_string(), ids.clone()),
        ("HIP_VISIBLE_DEVICES".to_string(), ids.clone()),
        ("ROCR_VISIBLE_DEVICES".to_string(), ids),
    ]
}

pub fn vllm_argv(
    cfg: &Config,
    name: &str,
    m: &ModelSpec,
    port: u16,
    s: &SlotConfig,
) -> Vec<String> {
    let tp = m
        .tensor_parallel_size
        .unwrap_or(s.tensor_parallel_size)
        .max(1);
    let pp = m
        .pipeline_parallel_size
        .unwrap_or(s.pipeline_parallel_size)
        .max(1);
    let (vllm_src, lora_args) = super::lora_media::resolve_vllm_source_and_lora_args(cfg, name, m);
    let mut a = vec![
        cfg.server_bin.as_deref().unwrap_or("vllm").to_string(),
        "serve".to_string(),
        vllm_src,
        "--host".to_string(),
        cfg.host.clone(),
        "--port".to_string(),
        port.to_string(),
        "--served-model-name".to_string(),
        name.to_string(),
        "--tensor-parallel-size".to_string(),
        tp.to_string(),
        "--max-num-seqs".to_string(),
        s.max_concurrency.max(1).to_string(),
    ];
    a.extend(lora_args);
    if pp > 1 {
        a.push("--pipeline-parallel-size".to_string());
        a.push(pp.to_string());
    }
    if let Some(b) = m
        .distributed_executor_backend
        .as_deref()
        .or(s.distributed_executor_backend.as_deref())
    {
        a.push("--distributed-executor-backend".to_string());
        a.push(b.to_string());
    }
    if let Some(ctx) = m.context {
        a.push("--max-model-len".to_string());
        a.push(ctx.to_string());
    }
    a.extend(m.args.iter().cloned());
    a.extend(cfg.server_args.iter().cloned());
    a
}

pub fn sglang_argv(
    cfg: &Config,
    name: &str,
    m: &ModelSpec,
    port: u16,
    s: &SlotConfig,
) -> Vec<String> {
    let tp = m
        .tensor_parallel_size
        .unwrap_or(s.tensor_parallel_size)
        .max(1);
    let pp = m
        .pipeline_parallel_size
        .unwrap_or(s.pipeline_parallel_size)
        .max(1);
    let mut a = vec![
        cfg.python.as_deref().unwrap_or("python3").to_string(),
        "-m".to_string(),
        "sglang.launch_server".to_string(),
        "--model-path".to_string(),
        m.source.clone().unwrap_or_default(),
        "--host".to_string(),
        cfg.host.clone(),
        "--port".to_string(),
        port.to_string(),
        "--served-model-name".to_string(),
        name.to_string(),
        "--tp-size".to_string(),
        tp.to_string(),
        "--max-running-requests".to_string(),
        s.max_concurrency.max(1).to_string(),
    ];
    if pp > 1 {
        a.push("--pp-size".to_string());
        a.push(pp.to_string());
    }
    if let Some(Value::Object(dist)) = m.distributed.as_ref().or(s.distributed.as_ref()) {
        if let Some(n) = dist.get("nnodes").and_then(Value::as_u64) {
            a.push("--nnodes".to_string());
            a.push(n.to_string());
        }
        if let Some(r) = dist.get("node_rank").and_then(Value::as_u64) {
            a.push("--node-rank".to_string());
            a.push(r.to_string());
        }
        if let Some(addr) = dist.get("dist_init_addr").and_then(Value::as_str) {
            a.push("--dist-init-addr".to_string());
            a.push(addr.to_string());
        }
    }
    if let Some(ctx) = m.context {
        a.push("--context-length".to_string());
        a.push(ctx.to_string());
    }
    a.extend(m.args.iter().cloned());
    a.extend(cfg.server_args.iter().cloned());
    a
}

pub fn mlx_argv(cfg: &Config, m: &ModelSpec, port: u16) -> Vec<String> {
    let mut a = vec![
        cfg.server_bin
            .as_deref()
            .unwrap_or("mlx_lm.server")
            .to_string(),
        "--model".to_string(),
        m.source.clone().unwrap_or_default(),
        "--host".to_string(),
        cfg.host.clone(),
        "--port".to_string(),
        port.to_string(),
    ];
    a.extend(m.args.iter().cloned());
    a.extend(cfg.server_args.iter().cloned());
    a
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn renders_models_ini_with_defaults_and_presets() {
        let _env = crate::kit::test_env::lock_env();
        let empty_hub = crate::kit::test_env::unique_temp_dir("builders-empty-hf-hub");
        let _hub = crate::kit::test_env::EnvGuard::set("HF_HUB_CACHE", &empty_hub);
        let mut cfg = Config::default();
        cfg.defaults
            .insert("flash-attn".into(), Value::String("on".into()));
        cfg.models.insert(
            "qwen4".into(),
            ModelSpec {
                source: Some("unsloth/Qwen4-35B-A3B-GGUF:UD-IQ4_XS".into()),
                context: Some(131072),
                preset: [("no-mmproj".into(), Value::Bool(true))]
                    .into_iter()
                    .collect(),
                ..Default::default()
            },
        );
        let ini = render_models_ini(&cfg);
        assert!(ini.contains("version = 1"));
        assert!(ini.contains("flash-attn = on"));
        assert!(ini.contains("parallel = 1"));
        assert!(ini.contains("[qwen4]"));
        assert!(ini.contains("hf-repo = unsloth/Qwen4-35B-A3B-GGUF:UD-IQ4_XS"));
        assert!(ini.contains("ctx-size = 131072"));
        assert!(ini.contains("no-mmproj = true"));
    }

    #[test]
    fn builds_llamacpp_rpc_tensor_split_and_gpu_env() {
        let cfg = Config {
            gpus: vec![Value::from(1)],
            rpc_workers: vec!["198.51.100.20:50052".into()],
            tensor_split: Some(Value::String("1,1".into())),
            ..Default::default()
        };
        let argv = llamacpp_argv(&cfg, Path::new("/tmp/models.ini"));
        assert!(argv.contains(&"--rpc".to_string()));
        assert!(argv.contains(&"198.51.100.20:50052".to_string()));
        assert!(argv.contains(&"--tensor-split".to_string()));
        assert!(argv.contains(&"1,1".to_string()));
        let env = llamacpp_gpu_env(&cfg);
        assert!(env.contains(&("GGML_VK_VISIBLE_DEVICES".into(), "1".into())));
    }

    #[test]
    fn builds_vllm_and_sglang_distributed_argv_and_gpu_env() {
        let mut cfg = Config::default();
        let slot = SlotConfig {
            name: "slot1".into(),
            gpus: vec![Value::from(2), Value::from(3)],
            max_concurrency: 8,
            tensor_parallel_size: 2,
            pipeline_parallel_size: 2,
            distributed_executor_backend: Some("ray".into()),
            distributed: Some(
                json!({"nnodes": 2, "node_rank": 0, "dist_init_addr": "198.51.100.10:5000"}),
            ),
            ..Default::default()
        };
        cfg.slots.push(slot.clone());
        let m = ModelSpec {
            source: Some("org/big".into()),
            context: Some(32768),
            ..Default::default()
        };
        let env = slot_gpu_env(&cfg, 0, &slot);
        assert!(env.contains(&("CUDA_VISIBLE_DEVICES".into(), "2,3".into())));
        assert!(env.contains(&("ROCR_VISIBLE_DEVICES".into(), "2,3".into())));
        let va = vllm_argv(&cfg, "big", &m, 18766, &slot);
        assert!(va.contains(&"--pipeline-parallel-size".to_string()));
        assert!(va.contains(&"ray".to_string()));
        let sa = sglang_argv(&cfg, "big", &m, 18766, &slot);
        assert!(sa.contains(&"--pp-size".to_string()));
        assert!(sa.contains(&"--nnodes".to_string()));
        assert!(sa.contains(&"--dist-init-addr".to_string()));
    }
}
