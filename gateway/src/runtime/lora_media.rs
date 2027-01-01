// gateway/src/runtime/lora_media.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hot LoRA adapter attachment (`adapter_of` + `lora_scale`) for `llamacpp` /
//! `vllm` and native OpenAI-compatible generative media server builders for
//! `sdcpp` (`stable-diffusion.cpp`) and `whispercpp` (`whisper.cpp`).

use std::path::Path;

use serde_json::Value;

use super::builders::{expand_home, probe_cached_gguf_path, resolve_hf_snapshot_dir};
use crate::config::{Config, ModelSpec};

pub const RT_SDCPP: &str = "sdcpp";
pub const RT_WHISPERCPP: &str = "whispercpp";

/// Resolved `(base_is_local, base_source, adapter_path, lora_scale)` when a
/// [`ModelSpec`] mounts a specialist LoRA adapter onto a base model via `adapter_of`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedLoraMount {
    pub base_is_local: bool,
    pub base_source: String,
    pub adapter_path: String,
    pub lora_scale: Option<f64>,
}

fn resolve_source_str(
    src: &str,
    spec: Option<&ModelSpec>,
    storage_dir: Option<&Path>,
) -> (bool, String) {
    let trimmed = src.trim();
    if let Some(dir) = storage_dir {
        let cand = dir.join(trimmed);
        if cand.exists() {
            return (true, cand.to_string_lossy().to_string());
        }
    }
    let expanded = expand_home(trimmed);
    if (trimmed.ends_with(".gguf") || expanded.exists()) && expanded.exists() {
        return (true, expanded.to_string_lossy().to_string());
    }
    if let Some(sp) = spec {
        if let Some((cached, _)) = probe_cached_gguf_path(sp) {
            return (true, cached.to_string_lossy().to_string());
        }
        if let Some(bin_path) = probe_cached_whisper_bin_path(sp) {
            return (true, bin_path.to_string_lossy().to_string());
        }
    }
    let is_local = trimmed.ends_with(".gguf") || trimmed.ends_with(".bin");
    (is_local, trimmed.to_string())
}

fn probe_cached_whisper_bin_path(spec: &ModelSpec) -> Option<std::path::PathBuf> {
    if spec.runtime.as_deref() != Some(RT_WHISPERCPP) {
        return None;
    }
    let (snap_dir, quant_opt) = resolve_hf_snapshot_dir(spec)?;
    let mut bins: Vec<String> = std::fs::read_dir(&snap_dir)
        .ok()?
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| {
            let low = n.to_ascii_lowercase();
            low.starts_with("ggml-") && low.ends_with(".bin")
        })
        .collect();
    bins.sort();
    let chosen = if let Some(q) = quant_opt {
        let q_low = q.to_ascii_lowercase();
        bins.iter()
            .find(|n| n.to_ascii_lowercase().contains(&q_low))
            .or_else(|| bins.first())?
    } else {
        bins.first()?
    };
    Some(snap_dir.join(chosen))
}

/// Resolve a LoRA adapter mount when `m.adapter_of` references either another
/// configured base model alias in `cfg.models` or a direct base GGUF/HF source.
pub fn resolve_lora_mount(
    cfg: &Config,
    m: &ModelSpec,
    storage_dir: Option<&Path>,
) -> Option<ResolvedLoraMount> {
    let base_ref = m
        .adapter_of
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let adapter_raw = m
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let (_, adapter_path) = resolve_source_str(adapter_raw, Some(m), storage_dir);
    let (base_is_local, base_source) = if let Some(base_spec) = cfg.models.get(base_ref) {
        let b_src = base_spec
            .source
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        resolve_source_str(b_src, Some(base_spec), storage_dir)
    } else {
        resolve_source_str(base_ref, None, storage_dir)
    };
    let lora_scale = m
        .lora_scale
        .filter(|v| v.is_finite() && *v > 0.0 && (*v - 1.0).abs() > 1e-6);
    Some(ResolvedLoraMount {
        base_is_local,
        base_source,
        adapter_path,
        lora_scale,
    })
}

fn is_ini_truthy(v: &Value) -> bool {
    v == &Value::Bool(true)
        || v.as_str()
            .map(str::trim)
            .is_some_and(|s| s.eq_ignore_ascii_case("true") || s == "1")
}

fn mmproj_suppressed(cfg: &Config, m: &ModelSpec) -> bool {
    if m.preset.contains_key("mmproj") || m.preset.get("no-mmproj").is_some_and(is_ini_truthy) {
        return true;
    }
    if m.preset.contains_key("no-mmproj") {
        return false;
    }
    if let Some(base_spec) = m
        .adapter_of
        .as_deref()
        .map(str::trim)
        .and_then(|b| cfg.models.get(b))
    {
        if base_spec.preset.contains_key("mmproj")
            || base_spec.preset.get("no-mmproj").is_some_and(is_ini_truthy)
        {
            return true;
        }
    }
    cfg.defaults.contains_key("mmproj") || cfg.defaults.get("no-mmproj").is_some_and(is_ini_truthy)
}

fn scan_dir_for_mmproj(dir: &Path) -> Option<String> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut cands: Vec<(u8, String, String)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !std::fs::metadata(&path).ok()?.is_file() {
                return None;
            }
            let low = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if !low.ends_with(".gguf") || !low.contains("mmproj") {
                return None;
            }
            let rank = if low.contains("f16") && !low.contains("bf16") {
                0
            } else if !low.contains("bf16") {
                1
            } else {
                2
            };
            Some((rank, low, path.to_string_lossy().to_string()))
        })
        .collect();
    cands.sort();
    cands.into_iter().next().map(|(_, _, full)| full)
}

fn find_sibling_mmproj_path(local_model_path: &str) -> Option<String> {
    let parent = Path::new(local_model_path).parent()?;
    if let Some(found) = scan_dir_for_mmproj(parent) {
        return Some(found);
    }
    let snap_parent = parent.parent()?;
    if snap_parent
        .parent()
        .and_then(|gp| gp.file_name())
        .is_some_and(|n| n == "snapshots")
    {
        return scan_dir_for_mmproj(snap_parent);
    }
    None
}

/// Emit the `[model]` source + optional `mmproj` + `lora` / `lora-scaled` INI
/// lines for a `llamacpp`-family preset section.
pub fn render_llamacpp_source_and_lora_lines(
    cfg: &Config,
    m: &ModelSpec,
    storage_dir: Option<&Path>,
) -> Vec<String> {
    if let Some(mount) = resolve_lora_mount(cfg, m, storage_dir) {
        let mut out = vec![format!(
            "{} = {}",
            if mount.base_is_local {
                "model"
            } else {
                "hf-repo"
            },
            mount.base_source
        )];
        if mount.base_is_local && !mmproj_suppressed(cfg, m) {
            if let Some(mmproj) = find_sibling_mmproj_path(&mount.base_source) {
                out.push(format!("mmproj = {mmproj}"));
            }
        }
        if let Some(scale) = mount.lora_scale {
            out.push(format!("lora-scaled = {}:{:.4}", mount.adapter_path, scale));
        } else {
            out.push(format!("lora = {}", mount.adapter_path));
        }
        return out;
    }
    let src = m.source.as_deref().unwrap_or("");
    let (is_local, src_str) = resolve_source_str(src, Some(m), storage_dir);
    let mut out = vec![format!(
        "{} = {src_str}",
        if is_local { "model" } else { "hf-repo" }
    )];
    if is_local && !mmproj_suppressed(cfg, m) {
        if let Some(mmproj) = find_sibling_mmproj_path(&src_str) {
            out.push(format!("mmproj = {mmproj}"));
        }
    }
    out
}

/// Append `--enable-lora --lora-modules <name>=<adapter>` to `vllm serve` argv
/// when `m.adapter_of` mounts a LoRA adapter onto a base model.
pub fn resolve_vllm_source_and_lora_args(
    cfg: &Config,
    name: &str,
    m: &ModelSpec,
) -> (String, Vec<String>) {
    if let Some(mount) = resolve_lora_mount(cfg, m, None) {
        let extra = vec![
            "--enable-lora".to_string(),
            "--lora-modules".to_string(),
            format!("{name}={}", mount.adapter_path),
        ];
        return (mount.base_source, extra);
    }
    (m.source.clone().unwrap_or_default(), Vec::new())
}

/// Total resident memory required to host `spec`: when `spec.adapter_of` points
/// to a configured base model and `spec.memory_gib` only reflects the small
/// adapter delta (`< 50%` of the base model's footprint), combine `base + adapter`
/// so a specialist LoRA for a 30B base model is never placed onto an undersized slot.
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

/// True when `slot_loaded_model` is already running either `spec`'s exact
/// `adapter_of` base model or a sibling LoRA sharing the same `adapter_of` base.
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

/// Fast swap time estimate (seconds) when hot-attaching a LoRA onto a warm base slot.
pub fn hot_lora_swap_s(spec: &ModelSpec) -> f64 {
    let adapter_gib = spec
        .size_gib
        .or(Some(spec.memory_gib))
        .unwrap_or(0.35)
        .clamp(0.15, 2.5);
    (0.15 + adapter_gib * 0.35).clamp(0.20, 1.50)
}

/// Search `PATH` plus `~/.local/bin` (so systemd user services with minimal
/// `PATH` still locate user-installed `whisper-server` / `sd-server` binaries).
pub fn resolve_binary_on_path_or_user_local(bin: &str) -> Option<std::path::PathBuf> {
    let p = Path::new(bin);
    if bin.contains(std::path::MAIN_SEPARATOR) || bin.contains('/') {
        return p.is_file().then(|| p.to_path_buf());
    }
    let mut search_dirs: Vec<std::path::PathBuf> = std::env::var_os("PATH")
        .map(|pv| std::env::split_paths(&pv).collect())
        .unwrap_or_default();
    let user_local = expand_home("~/.local/bin");
    if !search_dirs.iter().any(|d| d == &user_local) {
        search_dirs.push(user_local);
    }
    for dir in search_dirs {
        let cand = dir.join(bin);
        if cand.is_file() {
            return Some(cand);
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{bin}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

/// Build `argv` for a managed `stable-diffusion.cpp` HTTP server (`sd-server`),
/// exposing OpenAI-compatible `POST /v1/images/generations`.
pub fn sdcpp_argv(
    cfg: &Config,
    server_bin: Option<&str>,
    m: &ModelSpec,
    port: u16,
    storage_dir: Option<&Path>,
    threads: Option<usize>,
) -> Vec<String> {
    let bin = server_bin.unwrap_or("sd-server").to_string();
    let src = m.source.as_deref().unwrap_or("");
    let (_, model_path) = resolve_source_str(src, Some(m), storage_dir);
    let mut argv = vec![
        bin,
        "--listen-ip".to_string(),
        cfg.host.clone(),
        "--listen-port".to_string(),
        port.to_string(),
        "-m".to_string(),
        model_path,
    ];
    if let Some(t) = threads.filter(|&n| n > 0) {
        argv.push("-t".to_string());
        argv.push(t.to_string());
    }
    for (preset_key, cli_flag) in [
        ("vae", "--vae"),
        ("clip_l", "--clip_l"),
        ("clip_g", "--clip_g"),
        ("t5xxl", "--t5xxl"),
        ("lora_model_dir", "--lora-model-dir"),
        ("steps", "--steps"),
        ("cfg_scale", "--cfg-scale"),
        ("sampling_method", "--sampling-method"),
    ] {
        if let Some(val) = m.preset.get(preset_key) {
            let rendered = match val {
                Value::String(s) if !s.trim().is_empty() => {
                    expand_home(s.trim()).to_string_lossy().to_string()
                }
                Value::Number(n) => n.to_string(),
                _ => continue,
            };
            argv.push(cli_flag.to_string());
            argv.push(rendered);
        }
    }
    if m.preset
        .get("diffusion_fa")
        .is_some_and(|v| v == &Value::Bool(true) || v.as_str() == Some("true"))
    {
        argv.push("--diffusion-fa".to_string());
    }
    argv.extend(m.args.iter().cloned());
    argv
}

/// Build `argv` for a managed `whisper.cpp` HTTP server (`whisper-server`),
/// exposing OpenAI-compatible `POST /v1/audio/transcriptions`.
pub fn whispercpp_argv(
    cfg: &Config,
    server_bin: Option<&str>,
    m: &ModelSpec,
    port: u16,
    storage_dir: Option<&Path>,
    cpu_only: bool,
    threads: Option<usize>,
) -> Vec<String> {
    let bin = server_bin.unwrap_or("whisper-server").to_string();
    let src = m.source.as_deref().unwrap_or("");
    let (_, model_path) = resolve_source_str(src, Some(m), storage_dir);
    let mut argv = vec![
        bin,
        "--host".to_string(),
        cfg.host.clone(),
        "--port".to_string(),
        port.to_string(),
        "-m".to_string(),
        model_path,
        "--inference-path".to_string(),
        "/v1/audio/transcriptions".to_string(),
    ];
    if cpu_only {
        argv.push("--no-gpu".to_string());
    }
    if let Some(t) = threads.filter(|&n| n > 0) {
        argv.push("-t".to_string());
        argv.push(t.to_string());
    }
    if let Some(lang) = m
        .preset
        .get("language")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        argv.push("-l".to_string());
        argv.push(lang.to_string());
    }
    argv.extend(m.args.iter().cloned());
    argv
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::*;

    #[test]
    fn resolves_lora_ini_memory_footprint_and_hot_swap_siblings() {
        let _env = crate::kit::test_env::lock_env();
        let empty_hub = crate::kit::test_env::unique_temp_dir("lora-empty-hf-hub");
        let _hub = crate::kit::test_env::EnvGuard::set("HF_HUB_CACHE", &empty_hub);

        let mut cfg = Config::default();
        cfg.models.insert(
            "qwen3-coder".into(),
            ModelSpec {
                source: Some("unsloth/Qwen3-Coder-30B-GGUF:UD-Q4_K_XL".into()),
                memory_gib: 18.9,
                ..ModelSpec::default()
            },
        );
        let lora_spec = ModelSpec {
            source: Some("/models/adapters/openusd-lora.gguf".into()),
            adapter_of: Some("qwen3-coder".into()),
            lora_scale: Some(0.85),
            memory_gib: 0.4,
            ..ModelSpec::default()
        };
        cfg.models.insert("openusd-lora".into(), lora_spec.clone());
        cfg.models.insert(
            "rust-lora".into(),
            ModelSpec {
                source: Some("/models/adapters/rust-lora.gguf".into()),
                adapter_of: Some("qwen3-coder".into()),
                memory_gib: 0.3,
                ..ModelSpec::default()
            },
        );

        let ini_lines = render_llamacpp_source_and_lora_lines(&cfg, &lora_spec, None);
        assert_eq!(
            ini_lines,
            vec![
                "hf-repo = unsloth/Qwen3-Coder-30B-GGUF:UD-Q4_K_XL".to_string(),
                "lora-scaled = /models/adapters/openusd-lora.gguf:0.8500".to_string(),
            ]
        );

        // Slot fit combines 18.9 GiB base + 0.4 GiB adapter = 19.3 GiB.
        let eff_mem = effective_model_slot_memory_gib(&cfg, &lora_spec);
        assert!((eff_mem - 19.3).abs() < 1e-6);

        // Both the warm base model and a sibling LoRA qualify for hot swap.
        assert!(is_hot_lora_sibling_on_slot(
            &cfg,
            &lora_spec,
            Some("qwen3-coder")
        ));
        assert!(is_hot_lora_sibling_on_slot(
            &cfg,
            &lora_spec,
            Some("rust-lora")
        ));
        assert!(!is_hot_lora_sibling_on_slot(
            &cfg,
            &lora_spec,
            Some("qwen4")
        ));
        assert!(hot_lora_swap_s(&lora_spec) < 0.5);
    }

    #[test]
    fn builds_sdcpp_and_whispercpp_openai_compatible_argvs() {
        let cfg = Config::default();
        let sd_spec = ModelSpec {
            source: Some("/models/flux1-schnell-q4_k.gguf".into()),
            runtime: Some("sdcpp".into()),
            preset: BTreeMap::from([
                ("diffusion_fa".into(), json!(true)),
                ("steps".into(), json!(4)),
            ]),
            ..ModelSpec::default()
        };
        let sd_argv = sdcpp_argv(&cfg, None, &sd_spec, 18910, None, Some(8));
        assert_eq!(sd_argv[0], "sd-server");
        assert!(sd_argv.windows(2).any(|w| w == ["--listen-port", "18910"]));
        assert!(sd_argv.windows(2).any(|w| w == ["--steps", "4"]));
        assert!(sd_argv.iter().any(|a| a == "--diffusion-fa"));

        let wh_spec = ModelSpec {
            source: Some("/models/ggml-large-v3-turbo.bin".into()),
            runtime: Some("whispercpp".into()),
            preset: BTreeMap::from([("language".into(), json!("en"))]),
            ..ModelSpec::default()
        };
        let wh_argv = whispercpp_argv(&cfg, None, &wh_spec, 18911, None, true, Some(4));
        assert_eq!(wh_argv[0], "whisper-server");
        assert!(wh_argv
            .windows(2)
            .any(|w| w == ["--inference-path", "/v1/audio/transcriptions"]));
        assert!(wh_argv.iter().any(|a| a == "--no-gpu"));
        assert!(wh_argv.windows(2).any(|w| w == ["-l", "en"]));
    }

    #[test]
    fn resolves_cached_hf_snapshot_sibling_mmproj_and_null_memory_gib() {
        let _env = crate::kit::test_env::lock_env();
        let hub = crate::kit::test_env::unique_temp_dir("lora-cached-mmproj-hub");
        let snap = hub
            .join("models--unsloth--Qwen3.8-27B-GGUF")
            .join("snapshots")
            .join("rev1");
        std::fs::create_dir_all(&snap).unwrap();
        let base_gguf = snap.join("Qwen3.8-27B-UD-Q4_K_M.gguf");
        let mm_bf16 = snap.join("mmproj-BF16.gguf");
        let mm_f16 = snap.join("mmproj-F16.gguf");
        let adapter_gguf = hub.join("qwen-super-lora.gguf");
        for p in [&base_gguf, &mm_bf16, &mm_f16, &adapter_gguf] {
            std::fs::write(p, b"GGUF").unwrap();
        }
        let _hub_guard = crate::kit::test_env::EnvGuard::set("HF_HUB_CACHE", &hub);

        let mut cfg = Config::default();
        let base_spec = ModelSpec {
            source: Some("unsloth/Qwen3.8-27B-GGUF:Q4_K_M".into()),
            memory_gib: 16.5,
            ..ModelSpec::default()
        };
        cfg.models.insert("qwen".into(), base_spec.clone());
        let base_lines = render_llamacpp_source_and_lora_lines(&cfg, &base_spec, None);
        assert_eq!(
            base_lines,
            vec![
                format!("model = {}", base_gguf.display()),
                format!("mmproj = {}", mm_f16.display()),
            ]
        );

        let lora_spec = ModelSpec {
            source: Some(adapter_gguf.to_string_lossy().to_string()),
            adapter_of: Some("qwen".into()),
            lora_scale: Some(0.85),
            memory_gib: 0.47,
            ..ModelSpec::default()
        };
        let lora_lines = render_llamacpp_source_and_lora_lines(&cfg, &lora_spec, None);
        assert_eq!(
            lora_lines,
            vec![
                format!("model = {}", base_gguf.display()),
                format!("mmproj = {}", mm_f16.display()),
                format!("lora-scaled = {}:0.8500", adapter_gguf.display()),
            ]
        );

        let mut no_mm_spec = base_spec.clone();
        no_mm_spec
            .preset
            .insert("no-mmproj".into(), Value::String("true".into()));
        let suppressed_lines = render_llamacpp_source_and_lora_lines(&cfg, &no_mm_spec, None);
        assert_eq!(
            suppressed_lines,
            vec![format!("model = {}", base_gguf.display())]
        );

        let null_mem: ModelSpec = serde_json::from_value(
            json!({"source": "ggerganov/whisper.cpp:q5_0", "memory_gib": null}),
        )
        .unwrap();
        assert_eq!(null_mem.memory_gib, 0.0);
        let _ = std::fs::remove_dir_all(&hub);
    }
}
