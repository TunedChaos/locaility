// crates/locaility-server/src/runtime/engines_argv.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Isolated `llama-server` INI, `ktransformers`, and `airllm`/`vllm` command-line
//! builders plus split 4-tier [`crate::resources::ResourceNeed`] sizing.

use std::path::Path;

use serde_json::Value;

use super::builders::{expand_home, vllm_argv};
use crate::config::{Config, ExecutionMode, ModelSpec, SlotConfig};
pub use locaility_domain::engines::engines::*;

const CPU_STRIP_KEYS: &[&str] = &[
    "device",
    "n-gpu-layers",
    "ngl",
    "main-gpu",
    "tensor-split",
    "split-mode",
];
const NVME_STRIP_KEYS: &[&str] = &["no-mmap", "mlock", "mmap"];

fn trimmed_nonempty(v: Option<&str>) -> Option<String> {
    v.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn fmt_ini(val: &Value) -> String {
    match val {
        Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Render a single-model `llama-server --models-preset` INI file tailored for an
/// isolated `Cpu`, `Hybrid`, or `Nvme` slot process.
pub fn render_isolated_models_ini(
    cfg: &Config,
    model_name: &str,
    mode: ExecutionMode,
    storage_dir: Option<&Path>,
) -> String {
    let Some(m) = cfg.models.get(model_name) else {
        return String::new();
    };
    if m.has_external_url() {
        return String::new();
    }
    let cpu_only = matches!(mode, ExecutionMode::Cpu | ExecutionMode::Nvme);
    let nvme_stream = mode == ExecutionMode::Nvme || m.allow_disk_offload;

    let mut lines = vec![
        "version = 1".to_string(),
        String::new(),
        "[*]".to_string(),
        "load-on-startup = false".to_string(),
    ];
    let mut defaults = cfg.defaults.clone();
    if cpu_only {
        for k in CPU_STRIP_KEYS {
            defaults.remove(*k);
        }
        defaults.insert("n-gpu-layers".to_string(), Value::from(0));
    }
    if nvme_stream {
        for k in NVME_STRIP_KEYS {
            defaults.remove(*k);
        }
        defaults.insert("parallel".to_string(), Value::from(1));
    } else {
        defaults
            .entry("parallel".to_string())
            .or_insert_with(|| Value::from(1));
    }
    for (k, v) in &defaults {
        lines.push(format!("{k} = {}", fmt_ini(v)));
    }

    lines.push(String::new());
    lines.push(format!("[{model_name}]"));
    lines.extend(super::lora_media::render_llamacpp_source_and_lora_lines(
        cfg,
        m,
        storage_dir,
    ));
    if let Some(ctx) = m.context {
        lines.push(format!("ctx-size = {ctx}"));
    }

    let mut has_no_mmap = false;
    let mut has_no_warmup = false;
    let mut has_ubatch = false;
    for (k, v) in &m.preset {
        if cpu_only && CPU_STRIP_KEYS.contains(&k.as_str()) {
            continue;
        }
        if nvme_stream && NVME_STRIP_KEYS.contains(&k.as_str()) {
            continue;
        }
        if k == "no-mmap" {
            has_no_mmap = true;
        }
        if k == "mmap" {
            if v == &Value::Bool(false) && !has_no_mmap {
                has_no_mmap = true;
                lines.push("no-mmap = true".to_string());
            }
            continue;
        }
        if k == "no-warmup" {
            has_no_warmup = true;
        }
        if k == "ubatch-size" {
            has_ubatch = true;
        }
        if nvme_stream && k == "parallel" {
            lines.push("parallel = 1".to_string());
            continue;
        }
        lines.push(format!("{k} = {}", fmt_ini(v)));
    }
    if nvme_stream {
        if !has_no_warmup {
            lines.push("no-warmup = true".to_string());
        }
        if !has_ubatch {
            lines.push("ubatch-size = 256".to_string());
        }
    }
    lines.push(String::new());
    lines.join("\n")
}

/// Build `argv` for an isolated single-model `llama.cpp` / `ik_llama.cpp` / `bitnet.cpp` slot.
pub fn isolated_llamacpp_argv(
    cfg: &Config,
    server_bin: Option<&str>,
    ini_path: &Path,
    port: u16,
    mode: ExecutionMode,
) -> Vec<String> {
    let bin = server_bin.unwrap_or("llama-server");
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
    ];
    if matches!(mode, ExecutionMode::Cpu | ExecutionMode::Nvme) {
        argv.push("--n-gpu-layers".to_string());
        argv.push("0".to_string());
    }
    argv.extend(cfg.server_args.iter().cloned());
    argv
}

/// Locate `<state_dir>/tools/<engine>/bin/python` when installed, falling back to `cfg.python`.
pub fn engine_python_bin(cfg: &Config, state_dir: &Path, engine: &str) -> String {
    let venv = crate::finder::tool_recipe::tool_venv_dir(state_dir, engine);
    let vpy = crate::finder::tool_recipe::venv_python_path(&venv);
    if vpy.is_file() {
        return vpy.to_string_lossy().to_string();
    }
    trimmed_nonempty(cfg.python.as_deref()).unwrap_or_else(|| "python3".to_string())
}

/// Build `argv` for a managed **KTransformers** GPU+CPU MoE server instance.
pub fn ktransformers_argv(
    cfg: &Config,
    state_dir: &Path,
    name: &str,
    m: &ModelSpec,
    port: u16,
    threads: Option<usize>,
) -> Vec<String> {
    let py = engine_python_bin(cfg, state_dir, RT_KTRANSFORMERS);
    let mut argv = vec![
        py,
        "-m".to_string(),
        "ktransformers.server.main".to_string(),
        "--host".to_string(),
        cfg.host.clone(),
        "--port".to_string(),
        port.to_string(),
        "--model_name".to_string(),
        name.to_string(),
        "--model_path".to_string(),
        m.source.clone().unwrap_or_default(),
    ];
    if let Some(gguf) = m.preset.get("gguf-path").and_then(Value::as_str) {
        if !gguf.trim().is_empty() {
            argv.push("--gguf_path".to_string());
            argv.push(expand_home(gguf.trim()).to_string_lossy().to_string());
        }
    }
    if let Some(ctx) = m.context {
        argv.push("--max_new_tokens".to_string());
        argv.push((ctx / 2).max(1024).to_string());
    }
    if let Some(t) = threads.filter(|&n| n > 0) {
        argv.push("--cpu_infer".to_string());
        argv.push(t.to_string());
    }
    argv.extend(m.args.iter().cloned());
    argv
}

/// Build `argv` for **AirLLM** layer-by-layer NVMe streaming (or `vllm` `--cpu-offload-gb`).
pub fn airllm_argv(
    cfg: &Config,
    state_dir: &Path,
    name: &str,
    m: &ModelSpec,
    slot: &SlotConfig,
    port: u16,
    storage_dir: Option<&Path>,
) -> Vec<String> {
    if let Some(offload_gb) = m.preset.get("cpu-offload-gb").and_then(Value::as_f64) {
        let mut single_seq_slot = slot.clone();
        single_seq_slot.max_concurrency = 1;
        let mut argv = vllm_argv(cfg, name, m, port, &single_seq_slot);
        argv.push("--cpu-offload-gb".to_string());
        argv.push(format!("{offload_gb}"));
        if let Some(dir) = storage_dir {
            argv.push("--download-dir".to_string());
            argv.push(dir.to_string_lossy().to_string());
        }
        return argv;
    }
    let py = engine_python_bin(cfg, state_dir, RT_AIRLLM);
    let mut argv = vec![
        py,
        "-m".to_string(),
        "airllm_openai_server".to_string(),
        "--host".to_string(),
        cfg.host.clone(),
        "--port".to_string(),
        port.to_string(),
        "--served-model-name".to_string(),
        name.to_string(),
        "--model".to_string(),
        m.source.clone().unwrap_or_default(),
    ];
    if let Some(comp) = m.preset.get("compression").and_then(Value::as_str) {
        if matches!(comp, "4bit" | "8bit") {
            argv.push("--compression".to_string());
            argv.push(comp.to_string());
        }
    }
    if let Some(dir) = storage_dir {
        argv.push("--layer-shards-dir".to_string());
        argv.push(dir.to_string_lossy().to_string());
    }
    if let Some(ctx) = m.context {
        argv.push("--max-len".to_string());
        argv.push(ctx.to_string());
    }
    argv.extend(m.args.iter().cloned());
    argv
}

/// Build split 4-tier [`crate::resources::ResourceNeed`] for `(model, slot, arm_mode)`.
pub fn build_split_resource_need(
    model_name: &str,
    model: &ModelSpec,
    slot_ref: Option<&SlotConfig>,
    slot_dev: &str,
    arm_mode: ExecutionMode,
    drive_id: Option<String>,
    max_drive_streams: usize,
) -> crate::resources::ResourceNeed {
    match arm_mode {
        ExecutionMode::Nvme => crate::resources::ResourceNeed {
            vram_gib: model.vram_need_gib,
            ram_gib: model.ram_need_gib,
            drive_id,
            max_drive_streams,
            device: "nvme".to_string(),
        },
        ExecutionMode::Cpu => crate::resources::ResourceNeed {
            vram_gib: None,
            ram_gib: model.ram_need_gib.or_else(|| {
                if model.allow_disk_offload {
                    None
                } else {
                    super::effective_load_memory_gib(model_name, model)
                }
            }),
            drive_id,
            max_drive_streams,
            device: "cpu".to_string(),
        },
        ExecutionMode::Hybrid => crate::resources::ResourceNeed {
            vram_gib: model.vram_need_gib.or_else(|| {
                if model.allow_disk_offload {
                    None
                } else {
                    slot_ref.and_then(|s| s.vram_budget_gib)
                }
            }),
            ram_gib: model.ram_need_gib.or_else(|| {
                if model.allow_disk_offload {
                    None
                } else {
                    super::effective_load_memory_gib(model_name, model)
                }
            }),
            drive_id,
            max_drive_streams,
            device: "hybrid".to_string(),
        },
        _ => {
            let mem = if model.allow_disk_offload {
                None
            } else {
                super::effective_load_memory_gib(model_name, model)
            };
            crate::resources::ResourceNeed {
                vram_gib: mem,
                ram_gib: mem,
                drive_id,
                max_drive_streams,
                device: slot_dev.to_string(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::*;

    #[test]
    fn isolated_ini_handles_hybrid_cpu_and_nvme_modes() {
        let mut cfg = Config::default();
        cfg.defaults.insert("device".into(), json!("Vulkan0"));
        cfg.defaults.insert("n-gpu-layers".into(), json!(99));
        cfg.models.insert(
            "moe".into(),
            ModelSpec {
                source: Some("unsloth/Qwen3-30B-A3B-GGUF:Q4_K_M".into()),
                context: Some(32768),
                preset: BTreeMap::from([
                    ("n-cpu-moe".into(), json!(24)),
                    ("override-tensor".into(), json!(".ffn_.*_exps.=CPU")),
                    ("mlock".into(), json!(true)),
                    ("no-mmap".into(), json!(true)),
                ]),
                ..ModelSpec::default()
            },
        );
        let hyb = render_isolated_models_ini(&cfg, "moe", ExecutionMode::Hybrid, None);
        assert!(hyb.contains("n-cpu-moe = 24"), "{hyb}");
        assert!(hyb.contains("override-tensor = .ffn_.*_exps.=CPU"), "{hyb}");
        assert!(hyb.contains("device = Vulkan0"), "{hyb}");

        let cpu = render_isolated_models_ini(&cfg, "moe", ExecutionMode::Cpu, None);
        assert!(cpu.contains("n-gpu-layers = 0"), "{cpu}");
        assert!(!cpu.contains("Vulkan0"), "{cpu}");

        let nvme = render_isolated_models_ini(&cfg, "moe", ExecutionMode::Nvme, None);
        assert!(
            !nvme.contains("\nmmap ="),
            "must not emit unrecognized mmap preset key: {nvme}"
        );
        assert!(nvme.contains("parallel = 1"), "{nvme}");
        assert!(nvme.contains("no-warmup = true"), "{nvme}");
        assert!(
            nvme.contains("n-gpu-layers = 0") && !nvme.contains("Vulkan0"),
            "isolated NVMe disk-streaming slot must strip GPU defaults so it never collides on VRAM with GPU slots: {nvme}"
        );
        assert!(!nvme.contains("mlock"), "{nvme}");
        assert!(!nvme.contains("no-mmap"), "{nvme}");
        let nvme_argv = isolated_llamacpp_argv(
            &cfg,
            None,
            Path::new("/tmp/m.ini"),
            18768,
            ExecutionMode::Nvme,
        );
        assert!(nvme_argv.windows(2).any(|w| w == ["--n-gpu-layers", "0"]));
    }

    #[test]
    fn builds_ktransformers_and_airllm_argvs() {
        let cfg = Config::default();
        let m = ModelSpec {
            source: Some("deepseek-ai/DeepSeek-V3".into()),
            context: Some(16384),
            preset: BTreeMap::from([
                ("gguf-path".into(), json!("/mnt/nvme/dsv3.gguf")),
                ("compression".into(), json!("4bit")),
            ]),
            ..ModelSpec::default()
        };
        let kt = ktransformers_argv(&cfg, Path::new("/tmp/st"), "dsv3", &m, 18770, Some(16));
        assert!(kt.contains(&"ktransformers.server.main".to_string()));
        assert!(kt.contains(&"--cpu_infer".to_string()));
        assert!(kt.contains(&"16".to_string()));

        let slot = SlotConfig::default();
        let air = airllm_argv(
            &cfg,
            Path::new("/tmp/st"),
            "dsv3",
            &m,
            &slot,
            18771,
            Some(Path::new("/mnt/nvme/shards")),
        );
        assert!(air.contains(&"airllm_openai_server".to_string()));
        assert!(air.contains(&"--compression".to_string()));
        assert!(air.contains(&"4bit".to_string()));
        assert!(air.contains(&"/mnt/nvme/shards".to_string()));
    }

    #[test]
    fn build_split_resource_need_honors_allow_disk_offload_and_drive_lane_on_cpu_and_hybrid() {
        let offload = ModelSpec {
            source: Some("unsloth/Qwen4-35B-A3B-GGUF:UD-IQ4_XS".into()),
            allow_disk_offload: true,
            memory_gib: 32.5,
            ..ModelSpec::default()
        };
        let cpu_need = build_split_resource_need(
            "qwen4",
            &offload,
            None,
            "cpu",
            ExecutionMode::Cpu,
            Some("nvme0n1".into()),
            2,
        );
        assert_eq!(cpu_need.ram_gib, None);
        assert_eq!(cpu_need.vram_gib, None);
        assert_eq!(cpu_need.drive_id.as_deref(), Some("nvme0n1"));
        assert_eq!(cpu_need.max_drive_streams, 2);

        let hyb_slot = SlotConfig {
            vram_budget_gib: Some(12.0),
            ..SlotConfig::default()
        };
        let hyb_need = build_split_resource_need(
            "qwen4",
            &offload,
            Some(&hyb_slot),
            "hybrid",
            ExecutionMode::Hybrid,
            Some("nvme0n1".into()),
            1,
        );
        assert_eq!(hyb_need.ram_gib, None);
        assert_eq!(hyb_need.vram_gib, None);
        assert_eq!(hyb_need.drive_id.as_deref(), Some("nvme0n1"));

        // Non-offload resident models still require full RAM on CPU slots.
        let resident = ModelSpec {
            source: Some("org/Qwen3-14B-GGUF:Q4_K_M".into()),
            allow_disk_offload: false,
            memory_gib: 11.6,
            ..ModelSpec::default()
        };
        let res_cpu = build_split_resource_need(
            "qwen3-14b",
            &resident,
            None,
            "cpu",
            ExecutionMode::Cpu,
            None,
            1,
        );
        assert_eq!(res_cpu.ram_gib, Some(11.6));
        assert_eq!(res_cpu.drive_id, None);
    }
}
