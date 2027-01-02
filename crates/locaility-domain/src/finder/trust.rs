// crates/locaility-domain/src/finder/trust.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Supply-chain trust boundaries for model discovery, downloads, and staging:
//! - Role-separated domain allowlists (OpenRouter metadata/priors vs Ollama/HF weights)
//! - Hugging Face publisher provenance checks (`router.discovery.trusted_hf_orgs`)
//! - Strict artifact format allowlist (`.gguf` and `.safetensors` only; pickle/PyTorch blocked)
//! - Commit revision and SHA-256 (`lfs.oid`) digest pinning helpers

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::DiscoveryTrustConfig;
use crate::http_client;
use crate::node::is_loopback_host;

/// Default OpenRouter public model catalog endpoint (metadata and pricing only, no auth key).
pub const DEFAULT_OPENROUTER_API: &str = "https://openrouter.ai/api/v1/models";

/// Allowed local weight file extensions (GGUF and SafeTensors only).
pub const ALLOWED_WEIGHT_EXTENSIONS: &[&str] = &[".gguf", ".safetensors"];

/// Explicitly prohibited executable or pickle-bearing model extensions.
pub const DISALLOWED_ARTIFACT_EXTENSIONS: &[&str] = &[
    ".pkl", ".pickle", ".pt", ".pth", ".bin", ".ckpt", ".onnx", ".msgpack", ".py", ".pyc", ".sh",
    ".exe", ".so", ".dylib",
];

const OPENROUTER_HOSTS: &[&str] = &["openrouter.ai"];
const EXTERNAL_INTEL_HOSTS: &[&str] = &[
    "openrouter.ai",
    "raw.githubusercontent.com",
    "github.com",
    "api.artificialanalysis.ai",
    "huggingface.co",
];
const LOCAL_WEIGHT_HOSTS: &[&str] = &[
    "ollama.com",
    "registry.ollama.ai",
    "huggingface.co",
    "cdn-lfs.huggingface.co",
    "cas-bridge.xethub.huggingface.co",
];

/// Separation of duties for remote discovery endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoveryRole {
    /// Cloud cost baselines, context/tool capability signals, and weak priors (`openrouter.ai`).
    CloudMetadataAndPriors,
    /// Local weight downloads and local model catalogs (`ollama.com`, `huggingface.co`).
    LocalArtifactAndCatalog,
    /// Weekly model and harness intelligence JSON feeds (metadata only, never weights).
    ExternalIntelFeed,
}

/// Hugging Face namespace verification status against `router.discovery.trusted_hf_orgs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum ProvenanceStatus {
    Trusted { org: String },
    Unverified { org: String, warning: String },
}

/// Normalized OpenRouter capability, pricing, facet, and weak-prior metadata entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenRouterPrior {
    pub id: String,
    pub context_length: usize,
    pub supports_tools: bool,
    #[serde(default)]
    pub supported_parameters: Vec<String>,
    #[serde(default)]
    pub facets: Vec<String>,
    #[serde(default)]
    pub modalities: Vec<String>,
    #[serde(default)]
    pub is_free_tier: bool,
    pub prompt_usd_per_1m: Option<f64>,
    pub completion_usd_per_1m: Option<f64>,
    pub weak_prior_score: f64,
}

fn parse_url_scheme_and_host(url: &str) -> Result<(&str, String), String> {
    let trimmed = url.trim();
    let (scheme, rest) = trimmed
        .split_once("://")
        .ok_or_else(|| format!("URL '{trimmed}' is missing a scheme (https:// required)"))?;
    let scheme_low = if scheme.eq_ignore_ascii_case("https") {
        "https"
    } else if scheme.eq_ignore_ascii_case("http") {
        "http"
    } else {
        return Err(format!("disallowed URL scheme '{scheme}' in '{trimmed}'"));
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(format!("invalid URL authority in '{trimmed}'"));
    }
    let host = if let Some(inner) = authority.strip_prefix('[') {
        inner
            .split(']')
            .next()
            .ok_or_else(|| format!("unclosed IPv6 host in '{trimmed}'"))?
            .to_ascii_lowercase()
    } else {
        authority
            .split(':')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
    };
    if host.is_empty() {
        return Err(format!("empty host in URL '{trimmed}'"));
    }
    Ok((scheme_low, host))
}

fn host_in_list(host: &str, list: &[&str]) -> bool {
    list.iter()
        .any(|allowed| host.eq_ignore_ascii_case(allowed))
}

fn host_in_mirrors(host: &str, mirrors: &[String]) -> bool {
    mirrors
        .iter()
        .map(|m| m.trim())
        .filter(|m| !m.is_empty())
        .any(|m| host.eq_ignore_ascii_case(m))
}

/// Validate a discovery or artifact URL against the role-separated domain allowlist.
/// Rejects non-allowlisted domains, non-HTTPS non-loopback URLs, and OpenRouter weight fetches.
pub fn validate_discovery_url(
    url: &str,
    role: DiscoveryRole,
    cfg: &DiscoveryTrustConfig,
) -> Result<String, String> {
    let (scheme, host) = parse_url_scheme_and_host(url)?;
    let is_loopback = is_loopback_host(&host);
    if scheme != "https" && !is_loopback {
        return Err(format!(
            "discovery URL '{url}' must use https:// (plaintext http:// is restricted to loopback)"
        ));
    }
    let mirror_ok = host_in_mirrors(&host, &cfg.allowed_mirror_hosts) || is_loopback;
    match role {
        DiscoveryRole::CloudMetadataAndPriors => {
            if host_in_list(&host, OPENROUTER_HOSTS) || mirror_ok {
                Ok(host)
            } else {
                Err(format!(
                    "domain '{host}' is not allowlisted for cloud metadata/priors"
                ))
            }
        }
        DiscoveryRole::LocalArtifactAndCatalog => {
            if host_in_list(&host, OPENROUTER_HOSTS) {
                return Err(
                    "openrouter.ai is restricted to cloud cost/capability metadata and must never be used as a local weight source"
                        .to_string(),
                );
            }
            if host_in_list(&host, LOCAL_WEIGHT_HOSTS) || mirror_ok {
                Ok(host)
            } else {
                Err(format!(
                    "domain '{host}' is not in the local artifact allowlist (ollama.com, huggingface.co, or router.discovery.allowed_mirror_hosts)"
                ))
            }
        }
        DiscoveryRole::ExternalIntelFeed => {
            if host_in_list(&host, EXTERNAL_INTEL_HOSTS) || mirror_ok {
                Ok(host)
            } else {
                Err(format!(
                    "domain '{host}' is not allowlisted for external intelligence feeds"
                ))
            }
        }
    }
}

/// Validate a Hugging Face `<org>/<model>` repo identifier and check org provenance.
/// Rejects URLs, `openrouter.ai/...` identifiers, path traversal, and malformed slugs.
pub fn check_hf_repo_provenance(
    repo: &str,
    cfg: &DiscoveryTrustConfig,
) -> Result<ProvenanceStatus, String> {
    let trimmed = repo.trim();
    if trimmed.contains("://") {
        return Err(format!(
            "arbitrary URLs are not allowed as model repositories ('{trimmed}'); pass an allowlisted <org>/<repo> slug"
        ));
    }
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() != 2 {
        return Err(format!(
            "invalid Hugging Face repository '{trimmed}' (expected <org>/<model>)"
        ));
    }
    let (org, model) = (parts[0].trim(), parts[1].trim());
    if org.is_empty()
        || model.is_empty()
        || org.starts_with('-')
        || model.starts_with('-')
        || org.contains("..")
        || model.contains("..")
        || !org
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        || !model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!(
            "invalid characters in repository identifier '{trimmed}'"
        ));
    }
    if org.eq_ignore_ascii_case("openrouter") || org.eq_ignore_ascii_case("openrouter.ai") {
        return Err(
            "OpenRouter is a cloud metadata source only and cannot be used as a local weight repository"
                .to_string(),
        );
    }
    let is_trusted = cfg
        .trusted_hf_orgs
        .iter()
        .any(|t| t.trim().eq_ignore_ascii_case(org));
    if is_trusted {
        Ok(ProvenanceStatus::Trusted {
            org: org.to_string(),
        })
    } else {
        Ok(ProvenanceStatus::Unverified {
            org: org.to_string(),
            warning: format!(
                "UNVERIFIED_NAMESPACE: '{org}' is not in router.discovery.trusted_hf_orgs; review repository files before passing --allow-unverified-org --yes"
            ),
        })
    }
}

/// Validate a weight filename against the strict `.gguf` / `.safetensors` format allowlist.
pub fn validate_weight_filename(filename: &str) -> Result<(), String> {
    let trimmed = filename.trim();
    if trimmed.is_empty() || trimmed.contains("..") || trimmed.contains('\0') {
        return Err(format!("invalid artifact filename '{trimmed}'"));
    }
    let lower = trimmed.to_ascii_lowercase();
    for bad in DISALLOWED_ARTIFACT_EXTENSIONS {
        if lower.ends_with(bad) {
            return Err(format!(
                "disallowed artifact format '{bad}' in '{trimmed}' (only .gguf and .safetensors weights are permitted)"
            ));
        }
    }
    if ALLOWED_WEIGHT_EXTENSIONS
        .iter()
        .any(|ext| lower.ends_with(ext))
    {
        return Ok(());
    }
    Err(format!(
        "unsupported weight file extension in '{trimmed}' (only .gguf and .safetensors are permitted)"
    ))
}

/// Validate every selected file in a download plan (allowing companion `.json`/`.txt`/`.model`/`.md`
/// tokenizer files on tool recipes while strictly blocking all pickle/PyTorch/executable extensions).
pub fn validate_plan_files(files: &[String], allow_companion_meta: bool) -> Result<(), String> {
    if files.is_empty() {
        return Err("download plan selected zero files".to_string());
    }
    let mut has_weight = false;
    for f in files {
        let lower = f.trim().to_ascii_lowercase();
        for bad in DISALLOWED_ARTIFACT_EXTENSIONS {
            if lower.ends_with(bad) {
                return Err(format!(
                    "disallowed artifact format '{bad}' in '{f}' (pickle/PyTorch/executable artifacts are blocked)"
                ));
            }
        }
        if ALLOWED_WEIGHT_EXTENSIONS.iter().any(|e| lower.ends_with(e)) {
            has_weight = true;
            continue;
        }
        let base = lower.rsplit('/').next().unwrap_or(&lower);
        let is_meta = allow_companion_meta
            && (crate::finder::SMALL_SUFFIXES
                .iter()
                .any(|suf| lower.ends_with(suf))
                || base.starts_with("tokenizer"));
        if !is_meta {
            return Err(format!(
                "unsupported artifact file '{f}' (only .gguf and .safetensors weights are permitted)"
            ));
        }
    }
    if !has_weight {
        return Err("download plan contains no .gguf or .safetensors weight files".to_string());
    }
    Ok(())
}

/// True when `rev` is a valid pinned Git commit SHA (`7..=64` ASCII hex characters).
pub fn is_valid_pinned_revision(rev: &str) -> bool {
    let s = rev.trim();
    (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Resolve the pinned commit SHA from `--revision` or Hugging Face `detail["sha"]`.
pub fn resolve_pinned_revision(
    explicit_rev: Option<&str>,
    detail: &Value,
) -> Result<Option<String>, String> {
    if let Some(raw) = explicit_rev.map(str::trim).filter(|s| !s.is_empty()) {
        if !is_valid_pinned_revision(raw) {
            return Err(format!(
                "invalid --revision '{raw}' (expected 7..64 hex commit SHA, not a floating branch/tag)"
            ));
        }
        return Ok(Some(raw.to_ascii_lowercase()));
    }
    let sha = detail
        .get("sha")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| is_valid_pinned_revision(s))
        .map(str::to_ascii_lowercase);
    Ok(sha)
}

/// Extract expected 64-hex SHA-256 digests (`lfs.oid`) for `files` from HF `siblings` metadata.
pub fn extract_expected_sha256(siblings: &[Value], files: &[String]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for f in files {
        let Some(sib) = siblings
            .iter()
            .find(|s| s.get("rfilename").and_then(Value::as_str) == Some(f.as_str()))
        else {
            continue;
        };
        let oid = sib
            .pointer("/lfs/oid")
            .and_then(Value::as_str)
            .or_else(|| sib.get("sha256").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
        if let Some(sha) = oid {
            out.insert(f.clone(), sha.to_ascii_lowercase());
        }
    }
    out
}

fn parse_openrouter_models(val: &Value) -> Vec<OpenRouterPrior> {
    let arr = val
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| val.as_array())
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for item in arr {
        let Some(id) = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let context_length = item
            .get("context_length")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let supported_parameters: Vec<String> = item
            .get("supported_parameters")
            .and_then(Value::as_array)
            .map(|params| {
                params
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let supports_tools = supported_parameters
            .iter()
            .any(|p| p == "tools" || p == "tool_choice");
        let raw_prompt = item.pointer("/pricing/prompt").and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .or_else(|| v.as_f64())
        });
        let raw_completion = item.pointer("/pricing/completion").and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .or_else(|| v.as_f64())
        });
        let is_free_tier = id.ends_with(":free")
            || (raw_prompt.is_some_and(|v| v == 0.0) && raw_completion.is_some_and(|v| v == 0.0));
        let prompt_usd_per_1m = raw_prompt
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|per_tok| per_tok * 1_000_000.0);
        let completion_usd_per_1m = raw_completion
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|per_tok| per_tok * 1_000_000.0);
        let harvested = crate::facets::harvest_from_openrouter_entry(&item);
        // Conservative weak prior signal in [0.45, 0.78] from context + tool support.
        let mut score: f64 = 55.0;
        if supports_tools {
            score += 12.0;
        }
        if context_length >= 128_000 {
            score += 8.0;
        } else if context_length >= 32_768 {
            score += 4.0;
        }
        out.push(OpenRouterPrior {
            id: id.to_string(),
            context_length,
            supports_tools,
            supported_parameters,
            facets: harvested.facets,
            modalities: harvested.modalities,
            is_free_tier,
            prompt_usd_per_1m,
            completion_usd_per_1m,
            weak_prior_score: score.clamp(45.0, 80.0),
        });
    }
    out
}

/// Fetch OpenRouter capability/cost/weak-prior signals (offline fixture or allowlisted HTTPS).
/// Never returns weight URLs or download commands.
pub async fn collect_openrouter_priors(
    cfg: &DiscoveryTrustConfig,
) -> Result<Vec<OpenRouterPrior>, String> {
    if let Ok(fixture) = std::env::var("LOCAILITY_OPENROUTER_FIXTURE") {
        let p = fixture.trim();
        if !p.is_empty() {
            let raw = std::fs::read_to_string(Path::new(p))
                .map_err(|e| format!("cannot read OpenRouter fixture {p}: {e}"))?;
            let val: Value = serde_json::from_str(&raw)
                .map_err(|e| format!("invalid OpenRouter fixture JSON: {e}"))?;
            return Ok(parse_openrouter_models(&val));
        }
    }
    let url = std::env::var("LOCAILITY_OPENROUTER_API")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_OPENROUTER_API.to_string());
    validate_discovery_url(&url, DiscoveryRole::CloudMetadataAndPriors, cfg)?;
    let (status, val) = http_client::get_json(&url, &[], 6.0).await?;
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status} from {url}"));
    }
    Ok(parse_openrouter_models(&val))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_separated_domain_allowlist_blocks_openrouter_weights_and_unknown_hosts() {
        let mut cfg = DiscoveryTrustConfig::default();
        assert!(validate_discovery_url(
            "https://openrouter.ai/api/v1/models",
            DiscoveryRole::CloudMetadataAndPriors,
            &cfg
        )
        .is_ok());
        // OpenRouter is hard-blocked as a local weight source.
        assert!(validate_discovery_url(
            "https://openrouter.ai/models/weights.gguf",
            DiscoveryRole::LocalArtifactAndCatalog,
            &cfg
        )
        .is_err());
        // Ollama and Hugging Face are allowlisted for local weights.
        assert!(validate_discovery_url(
            "https://ollama.com/api/tags",
            DiscoveryRole::LocalArtifactAndCatalog,
            &cfg
        )
        .is_ok());
        assert!(validate_discovery_url(
            "https://huggingface.co/api/models/bartowski/Qwen3-8B-GGUF",
            DiscoveryRole::LocalArtifactAndCatalog,
            &cfg
        )
        .is_ok());
        // Arbitrary third-party domains and plaintext non-loopback HTTP are blocked.
        assert!(validate_discovery_url(
            "https://evil-weights.example.com/model.gguf",
            DiscoveryRole::LocalArtifactAndCatalog,
            &cfg
        )
        .is_err());
        assert!(validate_discovery_url(
            "http://huggingface.co/api/models/Qwen/Qwen3-8B",
            DiscoveryRole::LocalArtifactAndCatalog,
            &cfg
        )
        .is_err());
        // Explicit enterprise mirror over HTTPS is honored when configured.
        cfg.allowed_mirror_hosts
            .push("mirror.corp.internal".to_string());
        assert!(validate_discovery_url(
            "https://mirror.corp.internal/hf/model.gguf",
            DiscoveryRole::LocalArtifactAndCatalog,
            &cfg
        )
        .is_ok());
    }

    #[test]
    fn provenance_and_format_allowlist_gate_unverified_orgs_and_pickle_files() {
        let cfg = DiscoveryTrustConfig::default();
        assert!(matches!(
            check_hf_repo_provenance("bartowski/Qwen3-8B-GGUF", &cfg).unwrap(),
            ProvenanceStatus::Trusted { .. }
        ));
        assert!(matches!(
            check_hf_repo_provenance("random-user/Mystery-Coder-GGUF", &cfg).unwrap(),
            ProvenanceStatus::Unverified { .. }
        ));
        assert!(check_hf_repo_provenance("https://evil.example/a/b", &cfg).is_err());
        assert!(check_hf_repo_provenance("openrouter/qwen-coder", &cfg).is_err());

        assert!(validate_weight_filename("model-Q4_K_M.gguf").is_ok());
        assert!(validate_weight_filename("model.safetensors").is_ok());
        for bad in [
            "pytorch_model.bin",
            "weights.pt",
            "weights.pth",
            "checkpoint.ckpt",
            "payload.pkl",
            "payload.pickle",
            "hook.py",
        ] {
            assert!(
                validate_weight_filename(bad).is_err(),
                "expected {bad} to be rejected"
            );
            assert!(validate_plan_files(&[bad.to_string()], true).is_err());
        }
        assert!(is_valid_pinned_revision(
            "0123456789abcdef0123456789abcdef01234567"
        ));
        assert!(!is_valid_pinned_revision("main"));
    }

    #[test]
    fn loopback_ipv6_userinfo_org_case_and_lfs_oid_digests_are_handled() {
        let cfg = DiscoveryTrustConfig::default();
        // Plaintext http is permitted for IPv6 loopback local catalogs.
        assert!(validate_discovery_url(
            "http://[::1]:8080/api/tags",
            DiscoveryRole::LocalArtifactAndCatalog,
            &cfg
        )
        .is_ok());
        // Userinfo in the authority is rejected even on an allowlisted host.
        assert!(validate_discovery_url(
            "https://user@huggingface.co/api",
            DiscoveryRole::LocalArtifactAndCatalog,
            &cfg
        )
        .is_err());
        // trusted_hf_orgs matching is case-insensitive and preserves the given org.
        assert_eq!(
            check_hf_repo_provenance("BARTOWSKI/Model-GGUF", &cfg).unwrap(),
            ProvenanceStatus::Trusted {
                org: "BARTOWSKI".to_string()
            }
        );
        // Only well-formed 64-hex lfs.oid digests are extracted (upper-case is folded).
        let good = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let siblings = serde_json::json!([
            {"rfilename": "good.gguf", "lfs": {"oid": good}},
            {"rfilename": "upper.gguf", "lfs": {"oid": good.to_ascii_uppercase()}},
            {"rfilename": "short.gguf", "lfs": {"oid": "abc123"}},
            {"rfilename": "nonhex.gguf", "lfs": {"oid": "z".repeat(64)}},
            {"rfilename": "missing.gguf"}
        ]);
        let files: Vec<String> = [
            "good.gguf",
            "upper.gguf",
            "short.gguf",
            "nonhex.gguf",
            "missing.gguf",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let out = extract_expected_sha256(siblings.as_array().unwrap(), &files);
        assert_eq!(out.len(), 2);
        assert_eq!(out["good.gguf"], good);
        assert_eq!(out["upper.gguf"], good);
    }

    #[test]
    fn openrouter_sentinel_and_zero_prices_are_filtered_from_paid_baselines_and_intel_allowlist_works(
    ) {
        let cfg = DiscoveryTrustConfig::default();
        assert!(validate_discovery_url(
            "https://raw.githubusercontent.com/RyanAlberts/best-of-Agent-Harnesses/main/data/harnesses.json",
            DiscoveryRole::ExternalIntelFeed,
            &cfg
        )
        .is_ok());
        assert!(validate_discovery_url(
            "https://api.artificialanalysis.ai/api/v2/data/llms/models",
            DiscoveryRole::ExternalIntelFeed,
            &cfg
        )
        .is_ok());
        assert!(validate_discovery_url(
            "https://evil-feed.example.com/intel.json",
            DiscoveryRole::ExternalIntelFeed,
            &cfg
        )
        .is_err());

        let payload = serde_json::json!({
            "data": [
                {
                    "id": "openrouter/auto",
                    "context_length": 128000,
                    "supported_parameters": ["tools"],
                    "pricing": {"prompt": "-1", "completion": "-1"}
                },
                {
                    "id": "qwen/qwen3-coder:free",
                    "context_length": 65536,
                    "supported_parameters": ["tools", "structured_outputs"],
                    "pricing": {"prompt": "0", "completion": "0.0"}
                },
                {
                    "id": "anthropic/claude-sonnet-4",
                    "context_length": 200000,
                    "supported_parameters": ["tools", "reasoning"],
                    "pricing": {"prompt": "0.000003", "completion": "0.000015"}
                }
            ]
        });
        let parsed = parse_openrouter_models(&payload);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].prompt_usd_per_1m, None);
        assert_eq!(parsed[0].completion_usd_per_1m, None);
        assert!(!parsed[0].is_free_tier);

        // ":free" / "0" must NOT set paid $0.00 baseline; it must be None + is_free_tier = true.
        assert_eq!(parsed[1].prompt_usd_per_1m, None);
        assert_eq!(parsed[1].completion_usd_per_1m, None);
        assert!(parsed[1].is_free_tier);
        assert_eq!(
            parsed[1].supported_parameters,
            vec!["tools".to_string(), "structured_outputs".to_string()]
        );

        assert_eq!(parsed[2].prompt_usd_per_1m, Some(3.0));
        assert_eq!(parsed[2].completion_usd_per_1m, Some(15.0));
        assert!(!parsed[2].is_free_tier);
    }
}
