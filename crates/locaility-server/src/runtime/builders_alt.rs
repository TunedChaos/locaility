// crates/locaility-server/src/runtime/builders_alt.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Command-line builders for `vllm`, `sglang`, and `mlx` runtimes plus builder unit tests.

use serde_json::Value;

use crate::config::{Config, ModelSpec, SlotConfig};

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
    let (vllm_src, lora_args) =
        crate::runtime::lora_media::resolve_vllm_source_and_lora_args(cfg, name, m);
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
    use std::path::Path;

    use serde_json::{json, Value};

    use super::*;
    use crate::runtime::builders::{
        llamacpp_argv, llamacpp_gpu_env, render_models_ini, slot_gpu_env,
    };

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
        assert!(argv.contains(&"198.51.100.20:50052".into()));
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
