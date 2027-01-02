// crates/locaility-domain/src/engines/engines.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Canonical 4-tier runtime engine identifiers, precedence resolution, and
//! storage pool lookup shared across domain routing and server runtimes.

use std::path::PathBuf;

use crate::config::{Config, ModelSpec, SlotConfig, StoragePoolConfig};
use locaility_core::fs_paths::expand_home;

pub const RT_LLAMACPP: &str = "llamacpp";
pub const RT_IK_LLAMACPP: &str = "ik_llamacpp";
pub const RT_BITNET: &str = "bitnet";
pub const RT_KTRANSFORMERS: &str = "ktransformers";
pub const RT_AIRLLM: &str = "airllm";
pub const RT_VLLM: &str = "vllm";
pub const RT_SGLANG: &str = "sglang";
pub const RT_MLX: &str = "mlx";
pub const RT_SDCPP: &str = "sdcpp";
pub const RT_WHISPERCPP: &str = "whispercpp";
pub const RT_PIPER: &str = "piper";
pub const RT_TOOL_VENV: &str = "tool_venv";
pub const RT_STATIC: &str = "static";

/// Canonicalize common runtime aliases while returning `None` for unknown strings.
pub fn canonical_runtime(raw: &str) -> Option<&'static str> {
    let norm: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    match norm.as_str() {
        "llamacpp" | "llama" | "llamaserver" => Some(RT_LLAMACPP),
        "ikllamacpp" | "ikllama" | "ikllamaserver" => Some(RT_IK_LLAMACPP),
        "bitnet" | "bitnetcpp" | "bitnetserver" => Some(RT_BITNET),
        "ktransformers" | "ktransformer" => Some(RT_KTRANSFORMERS),
        "airllm" => Some(RT_AIRLLM),
        "vllm" => Some(RT_VLLM),
        "sglang" => Some(RT_SGLANG),
        "mlx" | "mlxlm" => Some(RT_MLX),
        "sdcpp" | "stablediffusioncpp" | "sdserver" => Some(RT_SDCPP),
        "whispercpp" | "whisper" | "whisperserver" => Some(RT_WHISPERCPP),
        "piper" | "pipercpp" | "pipertts" => Some(RT_PIPER),
        "toolvenv" | "pythonvenv" | "toolmedia" => Some(RT_TOOL_VENV),
        "static" => Some(RT_STATIC),
        _ => None,
    }
}

/// True when the runtime speaks `llama-server`'s `--models-preset` INI protocol.
pub fn is_llamacpp_family(runtime: &str) -> bool {
    matches!(runtime, RT_LLAMACPP | RT_IK_LLAMACPP | RT_BITNET)
}

/// True when `runtime` is a dedicated non-chat generative media engine
/// (`whispercpp`, `sdcpp`, or `piper`) that does not serve `/v1/chat/completions`.
pub fn is_dedicated_media_runtime(runtime: Option<&str>) -> bool {
    matches!(
        runtime.and_then(canonical_runtime),
        Some(RT_WHISPERCPP | RT_SDCPP | RT_PIPER | RT_TOOL_VENV)
    )
}

fn trimmed_nonempty(v: Option<&str>) -> Option<String> {
    v.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Resolve effective `(runtime, server_bin)` with precedence `model > slot > config`.
pub fn resolve_effective_runtime(
    cfg: &Config,
    slot: Option<&SlotConfig>,
    model: &ModelSpec,
) -> (String, Option<String>) {
    let raw_rt = trimmed_nonempty(model.runtime.as_deref())
        .or_else(|| slot.and_then(|s| trimmed_nonempty(s.runtime.as_deref())))
        .unwrap_or_else(|| cfg.runtime.trim().to_string());
    let runtime = canonical_runtime(&raw_rt)
        .map(str::to_string)
        .unwrap_or_else(|| raw_rt.to_ascii_lowercase());

    let explicit_bin = trimmed_nonempty(model.server_bin.as_deref())
        .or_else(|| slot.and_then(|s| trimmed_nonempty(s.server_bin.as_deref())));
    let server_bin = explicit_bin.or_else(|| match runtime.as_str() {
        RT_IK_LLAMACPP => Some("ik_llama-server".to_string()),
        RT_BITNET => Some("bitnet-server".to_string()),
        RT_SDCPP => Some("sd-server".to_string()),
        RT_WHISPERCPP => Some("whisper-server".to_string()),
        RT_PIPER => Some("piper".to_string()),
        _ => trimmed_nonempty(cfg.server_bin.as_deref()),
    });
    (runtime, server_bin)
}

/// Resolve an optional named `storage_pools` entry for `(model, slot)`.
pub fn resolve_storage_pool(
    cfg: &Config,
    slot: Option<&SlotConfig>,
    model: &ModelSpec,
) -> Option<(String, StoragePoolConfig, PathBuf)> {
    let name = trimmed_nonempty(model.storage_pool.as_deref())
        .or_else(|| slot.and_then(|s| trimmed_nonempty(s.storage_pool.as_deref())))?;
    let pool = cfg.storage_pools.get(&name)?.clone();
    if pool.path.trim().is_empty() {
        return None;
    }
    let expanded = expand_home(pool.path.trim());
    Some((name, pool, expanded))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_runtime_precedence_and_default_binaries() {
        let cfg = Config {
            runtime: "llamacpp".into(),
            ..Config::default()
        };
        let slot = SlotConfig {
            runtime: Some("ik-llama".into()),
            ..SlotConfig::default()
        };
        let model = ModelSpec {
            runtime: Some("bitnet.cpp".into()),
            ..ModelSpec::default()
        };
        assert_eq!(
            resolve_effective_runtime(&cfg, Some(&slot), &model),
            ("bitnet".into(), Some("bitnet-server".into()))
        );
        let default_model = ModelSpec::default();
        assert_eq!(
            resolve_effective_runtime(&cfg, Some(&slot), &default_model),
            ("ik_llamacpp".into(), Some("ik_llama-server".into()))
        );
    }
}
