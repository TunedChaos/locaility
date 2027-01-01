// gateway/src/finder/challengers_sources.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! External candidate providers (Hugging Face, Ollama, leaderboard/feed JSON)
//! and local/remote worker environment resolution for `llm-find challengers`.

use std::path::Path;

use serde::Deserialize;
use serde_json::{json, Value};

use super::ChallengerOpts;
use crate::cli_use::{admin_headers, gateway_url};
use crate::config::Config;
use crate::finder::actions::{derive_name, machine_state, normalized_models_map};
use crate::finder::estimate::SlotBudget;
use crate::finder::hf::load_catalog;
use crate::finder::hf_rank::{find_candidates, CandidateQuery};
use crate::finder::{FindError, DEFAULT_DISK_MARGIN_GIB, GIB};
use crate::http_client;

const DEFAULT_OLLAMA_API: &str = "https://ollama.com/api/tags";
const OLLAMA_TIMEOUT_SECS: f64 = 5.0;
const NODE_TIMEOUT_SECS: f64 = 8.0;

#[derive(Debug, Clone, Deserialize)]
pub(super) struct RawEntry {
    pub id: Option<String>,
    pub name: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub roles: Option<Vec<String>>,
    pub source: Option<String>,
    pub hf_repo: Option<String>,
    pub quant: Option<String>,
    pub params_b: Option<f64>,
    pub download_gib: Option<f64>,
    pub est_memory_gib: Option<f64>,
    pub external_score: Option<f64>,
    pub benchmark_label: Option<String>,
    pub summary: Option<String>,
}

pub(super) struct TargetEnv {
    pub target_node: String,
    pub slots: Vec<SlotBudget>,
    pub memory_budget_gib: f64,
    pub free_disk_gib: f64,
    pub disk_margin_gib: f64,
    pub usable_disk_gib: f64,
    pub ram_free_gib: f64,
    pub kv_factor: f64,
    pub models: Vec<(String, Value)>,
}

struct LeaderboardEntry {
    id: &'static str,
    role: &'static str,
    hf_repo: &'static str,
    quant: &'static str,
    params_b: f64,
    download_gib: f64,
    est_memory_gib: f64,
    external_score: f64,
    benchmark_label: &'static str,
    summary: &'static str,
}

const LEADERBOARD_ENTRIES: &[LeaderboardEntry] = &[
    LeaderboardEntry {
        id: "leaderboard/code-qwen25-coder-32b",
        role: "code",
        hf_repo: "bartowski/Qwen2.5-Coder-32B-Instruct-GGUF",
        quant: "Q4_K_M",
        params_b: 32.0,
        download_gib: 19.9,
        est_memory_gib: 23.5,
        external_score: 82.0,
        benchmark_label: "LiveCodeBench + EvalPlus",
        summary: "Strong open coding model with high test pass rates on code repair tasks.",
    },
    LeaderboardEntry {
        id: "leaderboard/code-qwen3-coder-30b",
        role: "code",
        hf_repo: "unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF",
        quant: "Q4_K_M",
        params_b: 30.0,
        download_gib: 17.5,
        est_memory_gib: 21.0,
        external_score: 84.0,
        benchmark_label: "LiveCodeBench + EvalPlus",
        summary:
            "Mixture-of-experts coding model with fast generation and strong benchmark scores.",
    },
    LeaderboardEntry {
        id: "leaderboard/code-qwen25-coder-7b",
        role: "code",
        hf_repo: "bartowski/Qwen2.5-Coder-7B-Instruct-GGUF",
        quant: "Q4_K_M",
        params_b: 7.6,
        download_gib: 4.7,
        est_memory_gib: 6.2,
        external_score: 70.0,
        benchmark_label: "EvalPlus",
        summary: "Compact coding model that fits 8 GiB GPU or fast CPU slots.",
    },
    LeaderboardEntry {
        id: "leaderboard/triage-qwen3-8b",
        role: "triage",
        hf_repo: "bartowski/Qwen3-8B-GGUF",
        quant: "Q4_K_M",
        params_b: 8.2,
        download_gib: 5.0,
        est_memory_gib: 6.5,
        external_score: 73.0,
        benchmark_label: "IFEval + MMLU-Pro",
        summary: "Fast compact model with strong instruction following for log triage and routing.",
    },
    LeaderboardEntry {
        id: "leaderboard/triage-llama31-8b",
        role: "triage",
        hf_repo: "bartowski/Llama-3.1-8B-Instruct-GGUF",
        quant: "Q5_K_M",
        params_b: 8.0,
        download_gib: 5.7,
        est_memory_gib: 7.4,
        external_score: 66.0,
        benchmark_label: "IFEval + MMLU-Pro",
        summary: "Lightweight model that follows structured output constraints cleanly.",
    },
    LeaderboardEntry {
        id: "leaderboard/code-qwen25-coder-14b",
        role: "code",
        hf_repo: "bartowski/Qwen2.5-Coder-14B-Instruct-GGUF",
        quant: "Q4_K_M",
        params_b: 14.7,
        download_gib: 8.9,
        est_memory_gib: 10.8,
        external_score: 79.0,
        benchmark_label: "LiveCodeBench + EvalPlus",
        summary: "Mid-tier coding workhorse that fills the 10-12 GiB medium tier with near-32B pass rates.",
    },
    LeaderboardEntry {
        id: "leaderboard/triage-qwen3-4b",
        role: "triage",
        hf_repo: "bartowski/Qwen3-4B-GGUF",
        quant: "Q4_K_M",
        params_b: 4.0,
        download_gib: 2.5,
        est_memory_gib: 3.4,
        external_score: 70.0,
        benchmark_label: "IFEval + MMLU-Pro",
        summary: "Compact 4B instruction model that fits 4-6 GiB worker GPU slots cleanly.",
    },
    LeaderboardEntry {
        id: "leaderboard/writing-qwen25-14b",
        role: "writing",
        hf_repo: "bartowski/Qwen2.5-14B-Instruct-GGUF",
        quant: "Q4_K_M",
        params_b: 14.7,
        download_gib: 8.9,
        est_memory_gib: 10.8,
        external_score: 74.0,
        benchmark_label: "IFEval + Arena Prose",
        summary: "Efficient medium-tier drafting and summarization model for 12+ GiB slots.",
    },
    LeaderboardEntry {
        id: "leaderboard/writing-mistral-small-24b",
        role: "writing",
        hf_repo: "bartowski/Mistral-Small-24B-Instruct-2501-GGUF",
        quant: "Q4_K_M",
        params_b: 24.0,
        download_gib: 14.0,
        est_memory_gib: 17.0,
        external_score: 75.0,
        benchmark_label: "IFEval + Arena Prose",
        summary: "Balanced mid-size model with strong prose clarity for drafting and summaries.",
    },
    LeaderboardEntry {
        id: "leaderboard/reasoning-deepseek-r1-distill-32b",
        role: "reasoning",
        hf_repo: "bartowski/DeepSeek-R1-Distill-Qwen-32B-GGUF",
        quant: "Q4_K_M",
        params_b: 32.0,
        download_gib: 19.9,
        est_memory_gib: 23.5,
        external_score: 78.0,
        benchmark_label: "GPQA + MATH-500",
        summary: "Distilled reasoning model with strong math and multi-step analysis scores.",
    },
    LeaderboardEntry {
        id: "leaderboard/reasoning-qwen3-30b-thinking",
        role: "reasoning",
        hf_repo: "unsloth/Qwen3-30B-A3B-Thinking-2507-GGUF",
        quant: "Q4_K_M",
        params_b: 30.0,
        download_gib: 17.5,
        est_memory_gib: 21.0,
        external_score: 81.0,
        benchmark_label: "GPQA + MATH-500",
        summary: "Fast mixture-of-experts reasoner with strong MATH-500 and GPQA results.",
    },
];

pub(super) fn split_sources(raw: &str) -> Result<Vec<String>, FindError> {
    let mut out = Vec::new();
    for part in raw.split(',').map(|s| s.trim().to_ascii_lowercase()) {
        if part.is_empty() {
            continue;
        }
        match part.as_str() {
            "all" => {
                return Ok(vec![
                    "hf".to_string(),
                    "ollama".to_string(),
                    "leaderboard".to_string(),
                ]);
            }
            "hf" | "huggingface" => {
                if !out.contains(&"hf".to_string()) {
                    out.push("hf".to_string());
                }
            }
            "ollama" => {
                if !out.contains(&"ollama".to_string()) {
                    out.push("ollama".to_string());
                }
            }
            "leaderboard" | "bench" => {
                if !out.contains(&"leaderboard".to_string()) {
                    out.push("leaderboard".to_string());
                }
            }
            "openrouter" => {
                if !out.contains(&"openrouter".to_string()) {
                    out.push("openrouter".to_string());
                }
            }
            other => {
                return Err(FindError::new(
                    format!(
                        "unknown --source '{other}' (expected all, hf, ollama, leaderboard, openrouter)"
                    ),
                    2,
                ));
            }
        }
    }
    if out.is_empty() {
        Ok(vec![
            "hf".to_string(),
            "ollama".to_string(),
            "leaderboard".to_string(),
        ])
    } else {
        Ok(out)
    }
}

fn validate_node_name(node: &str) -> Result<&str, FindError> {
    let trimmed = node.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains("..")
    {
        return Err(FindError::new(format!("invalid node name '{node}'"), 2));
    }
    Ok(trimmed)
}

pub(super) async fn resolve_target_env(
    cfg: &Value,
    state_dir: &Path,
    opts: &ChallengerOpts,
) -> Result<TargetEnv, FindError> {
    if let Some(ref node) = opts.node {
        let node = validate_node_name(node)?;
        let gw_cfg = Config::load(&state_dir.join("config.json")).unwrap_or_default();
        let base = gateway_url(&gw_cfg);
        let hdrs = admin_headers(&gw_cfg);
        let url = format!("{base}/admin/nodes/{node}/models");
        let (status, inv) = http_client::get_json(&url, &hdrs, NODE_TIMEOUT_SECS)
            .await
            .map_err(|e| FindError::new(format!("cannot reach coordinator at {base}: {e}"), 1))?;
        if !(200..300).contains(&status) {
            let msg = inv
                .get("error")
                .and_then(|e| e.get("message").or(Some(e)))
                .and_then(Value::as_str)
                .unwrap_or("failed to query remote worker inventory");
            return Err(FindError::new(
                format!("node '{node}': {msg} (HTTP {status})"),
                1,
            ));
        }
        let disk_free_gib = inv
            .get("disk_free_gib")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let disk_margin_gib = inv
            .get("disk_margin_gib")
            .and_then(Value::as_f64)
            .unwrap_or(DEFAULT_DISK_MARGIN_GIB);
        let ram_free_gib = inv
            .get("ram_free_gib")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let kv_factor = inv.get("kv_factor").and_then(Value::as_f64).unwrap_or(0.5);
        let mut slots = Vec::new();
        if let Some(arr) = inv.get("slots").and_then(Value::as_array) {
            for s in arr {
                let name = s
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("slot")
                    .to_string();
                let role = s
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("general")
                    .to_string();
                let mem = opts
                    .max_gb
                    .or_else(|| s.get("memory_gib").and_then(Value::as_f64));
                slots.push(SlotBudget {
                    name,
                    role,
                    memory_gib: mem,
                });
            }
        }
        let memory_budget_gib = opts.max_gb.unwrap_or_else(|| {
            inv.get("memory_budget_gib")
                .and_then(Value::as_f64)
                .unwrap_or_else(|| {
                    slots
                        .iter()
                        .filter_map(|s| s.memory_gib)
                        .fold(0.0_f64, f64::max)
                })
        });
        let models = inv
            .get("models")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| Some((m.get("name")?.as_str()?.to_string(), m.clone())))
                    .collect()
            })
            .unwrap_or_default();
        return Ok(TargetEnv {
            target_node: node.to_string(),
            slots,
            memory_budget_gib,
            free_disk_gib: disk_free_gib,
            disk_margin_gib,
            usable_disk_gib: (disk_free_gib - disk_margin_gib).max(0.0),
            ram_free_gib,
            kv_factor,
            models,
        });
    }

    let st = machine_state(cfg, state_dir, opts.max_gb);
    Ok(TargetEnv {
        target_node: "local".to_string(),
        slots: st.slots,
        memory_budget_gib: opts.max_gb.unwrap_or(st.memory_budget_gib),
        free_disk_gib: st.disk_free_gib,
        disk_margin_gib: st.disk_margin_gib,
        usable_disk_gib: st.usable_disk_gib,
        ram_free_gib: st.ram_free_gib,
        kv_factor: st.kv_factor,
        models: normalized_models_map(cfg),
    })
}

fn parse_entries_json(v: &Value, default_source: &str) -> Vec<RawEntry> {
    let mut out = Vec::new();
    if let Some(arr) = v.as_array() {
        for item in arr {
            if let Ok(mut e) = serde_json::from_value::<RawEntry>(item.clone()) {
                if e.source.is_none() {
                    e.source = Some(default_source.to_string());
                }
                out.push(e);
            }
        }
        return out;
    }
    for (key, src) in [
        ("huggingface", "huggingface"),
        ("ollama", "ollama"),
        ("leaderboard", "leaderboard"),
        ("candidates", default_source),
    ] {
        if let Some(arr) = v.get(key).and_then(Value::as_array) {
            for item in arr {
                if let Ok(mut e) = serde_json::from_value::<RawEntry>(item.clone()) {
                    if e.source.is_none() {
                        e.source = Some(src.to_string());
                    }
                    out.push(e);
                }
            }
        }
    }
    out
}

pub(super) fn load_json_entries(path: &str, default_source: &str) -> Result<Vec<RawEntry>, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))?;
    let val: Value =
        serde_json::from_str(&raw).map_err(|e| format!("invalid JSON in {path}: {e}"))?;
    Ok(parse_entries_json(&val, default_source))
}

pub(super) fn builtin_leaderboard_entries(roles: &[String]) -> Vec<RawEntry> {
    LEADERBOARD_ENTRIES
        .iter()
        .filter(|e| roles.iter().any(|r| r == e.role))
        .map(|e| RawEntry {
            id: Some(e.id.to_string()),
            name: Some(derive_name(e.hf_repo)),
            role: Some(e.role.to_string()),
            roles: Some(vec![e.role.to_string()]),
            source: Some("leaderboard".to_string()),
            hf_repo: Some(e.hf_repo.to_string()),
            quant: Some(e.quant.to_string()),
            params_b: Some(e.params_b),
            download_gib: Some(e.download_gib),
            est_memory_gib: Some(e.est_memory_gib),
            external_score: Some(e.external_score),
            benchmark_label: Some(e.benchmark_label.to_string()),
            summary: Some(e.summary.to_string()),
        })
        .collect()
}

pub(super) async fn collect_hf_entries(
    roles: &[String],
    env: &TargetEnv,
    state_dir: &Path,
) -> Result<Vec<RawEntry>, String> {
    let (caps, _) = load_catalog(state_dir).map_err(|e| e.msg)?;
    let roles_owned = roles.to_vec();
    let slots = env.slots.clone();
    let budget_bytes = (env.memory_budget_gib * GIB) as u64;
    let kv_factor = env.kv_factor;
    let ram_free_gib = env.ram_free_gib;
    let disk_free_gib = env.free_disk_gib;
    let disk_margin_gib = env.disk_margin_gib;

    tokio::task::spawn_blocking(move || {
        let mut out = Vec::new();
        for role in &roles_owned {
            let spec = caps
                .iter()
                .find(|(k, _)| k == role)
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| json!({"kind": "gguf", "search": role}));
            let kind = spec.get("kind").and_then(Value::as_str).unwrap_or("gguf");
            let rows = find_candidates(&CandidateQuery {
                cap_name: role,
                spec: &spec,
                kind,
                budget_bytes,
                gated: false,
                slots: &slots,
                kv_factor,
                ram_free_gib,
                disk_free_gib,
                disk_margin_gib,
            })
            .map_err(|e| e.msg)?;
            for r in rows.into_iter().take(8) {
                let est = r.est_gib.unwrap_or(r.size_gib * 1.2 + 0.8);
                let score = (r.score.clamp(0.0, 1.0) * 80.0 * 10.0).round() / 10.0;
                out.push(RawEntry {
                    id: Some(r.id.clone()),
                    name: Some(derive_name(&r.id)),
                    role: Some(role.clone()),
                    roles: Some(vec![role.clone()]),
                    source: Some("huggingface".to_string()),
                    hf_repo: Some(r.id),
                    quant: r.quant,
                    params_b: r.params_b,
                    download_gib: Some(r.size_gib),
                    est_memory_gib: Some(est),
                    external_score: Some(score),
                    benchmark_label: Some("Hugging Face metadata + fit".to_string()),
                    summary: Some(format!(
                        "HF repo (downloads={}, likes={}, updated {})",
                        r.downloads, r.likes, r.last_modified
                    )),
                });
            }
        }
        Ok(out)
    })
    .await
    .map_err(|e| format!("hf discovery task failed: {e}"))?
}

pub(super) async fn collect_ollama_entries(
    cfg_val: &Value,
    roles: &[String],
) -> Result<Vec<RawEntry>, String> {
    let api = std::env::var("LOCAILITY_OLLAMA_API")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_OLLAMA_API.to_string());
    let parsed_cfg = Config::from_value(cfg_val).unwrap_or_default();
    crate::finder::trust::validate_discovery_url(
        &api,
        crate::finder::trust::DiscoveryRole::LocalArtifactAndCatalog,
        &parsed_cfg.router.discovery,
    )?;
    // Never transmit local admin headers to external endpoints.
    let (status, val) = http_client::get_json(&api, &[], OLLAMA_TIMEOUT_SECS).await?;
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status} from {api}"));
    }
    let mut out = Vec::new();
    if let Some(arr) = val.get("models").and_then(Value::as_array) {
        for m in arr {
            let name = m.get("name").and_then(Value::as_str).unwrap_or("");
            if name.is_empty() {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            let harvested = crate::facets::harvest_from_ollama_entry(m);
            let h_facets: Vec<crate::facets::FacetPath> = harvested
                .facets
                .iter()
                .filter_map(|s| crate::facets::FacetPath::parse(s))
                .collect();
            let matched_role = roles.iter().find(|r| {
                let by_facet = crate::facets::resolve_freeform_facet(r).is_some_and(|(fp, _)| {
                    crate::facets::facet_affinity_score(&fp, &h_facets) >= 0.45
                });
                by_facet
                    || match r.as_str() {
                        "code" => lower.contains("code") || lower.contains("devstral"),
                        "reasoning" => {
                            lower.contains("r1")
                                || lower.contains("reason")
                                || lower.contains("think")
                        }
                        "triage" => {
                            lower.contains("mini")
                                || lower.contains("small")
                                || lower.contains("8b")
                        }
                        "writing" => {
                            lower.contains("mistral")
                                || lower.contains("gemma")
                                || lower.contains("llama")
                        }
                        other => lower.contains(other),
                    }
            });
            let Some(role) = matched_role else {
                continue;
            };
            let dl_gib = m.get("size").and_then(Value::as_u64).unwrap_or(0) as f64 / GIB;
            out.push(RawEntry {
                id: Some(format!("ollama/{name}")),
                name: Some(name.to_string()),
                role: Some(role.clone()),
                roles: Some(vec![role.clone()]),
                source: Some("ollama".to_string()),
                hf_repo: None,
                quant: None,
                params_b: None,
                download_gib: Some((dl_gib * 100.0).round() / 100.0),
                est_memory_gib: Some(((dl_gib * 1.2 + 0.8) * 100.0).round() / 100.0),
                external_score: Some(68.0),
                benchmark_label: Some("Ollama library".to_string()),
                summary: Some(format!(
                    "Ollama catalog model '{name}' matched for role {role}."
                )),
            });
        }
    }
    Ok(out)
}

/// Collect OpenRouter metadata entries strictly for cloud baseline comparison and weak priors.
pub(super) async fn collect_openrouter_entries(
    cfg_val: &Value,
    roles: &[String],
) -> Result<Vec<RawEntry>, String> {
    let parsed_cfg = Config::from_value(cfg_val).unwrap_or_default();
    let priors =
        crate::finder::trust::collect_openrouter_priors(&parsed_cfg.router.discovery).await?;
    let mut out = Vec::new();
    for p in priors {
        let lower = p.id.to_ascii_lowercase();
        let p_facets: Vec<crate::facets::FacetPath> = p
            .facets
            .iter()
            .filter_map(|s| crate::facets::FacetPath::parse(s))
            .collect();
        let matched_role = roles.iter().find(|r| {
            let by_facet = crate::facets::resolve_freeform_facet(r)
                .is_some_and(|(fp, _)| crate::facets::facet_affinity_score(&fp, &p_facets) >= 0.45);
            by_facet
                || match r.as_str() {
                    "code" => {
                        lower.contains("code") || lower.contains("qwen") || lower.contains("claude")
                    }
                    "reasoning" => {
                        lower.contains("r1") || lower.contains("reason") || lower.contains("think")
                    }
                    "triage" => {
                        lower.contains("mini") || lower.contains("flash") || lower.contains("8b")
                    }
                    "writing" => {
                        lower.contains("mistral")
                            || lower.contains("llama")
                            || lower.contains("gemma")
                    }
                    other => lower.contains(other),
                }
        });
        let Some(role) = matched_role else {
            continue;
        };
        out.push(RawEntry {
            id: Some(p.id.clone()),
            name: Some(derive_name(&p.id)),
            role: Some(role.clone()),
            roles: Some(vec![role.clone()]),
            source: Some("openrouter".to_string()),
            hf_repo: None,
            quant: None,
            params_b: None,
            download_gib: None,
            est_memory_gib: None,
            external_score: Some(p.weak_prior_score),
            benchmark_label: Some(format!(
                "OpenRouter metadata (ctx={}, tools={})",
                p.context_length, p.supports_tools
            )),
            summary: Some(
                "Cloud metadata/weak-prior signal only (never a local weight source)".to_string(),
            ),
        });
    }
    Ok(out)
}

/// Seed weak priors (`alpha + beta = router.prior_strength`, `is_seeded = false`) into
/// `model_scorecards` for configured local models matching external discovery metadata.
pub(super) fn seed_installed_weak_priors(
    state_dir: &Path,
    cfg_val: &Value,
    models: &[(String, Value)],
    pool: &[RawEntry],
) {
    if models.is_empty() || pool.is_empty() {
        return;
    }
    let mut parsed_cfg = Config::from_value(cfg_val).unwrap_or_default();
    if !parsed_cfg.router.enabled {
        return;
    }
    parsed_cfg.source_path = Some(state_dir.join("config.json"));
    let _ = crate::scorecard::community_priors::seed_priors_from_cached_bundle(
        state_dir,
        &parsed_cfg,
        false,
    );
    let Ok(conn) = crate::scorecard::store::open_readwrite(state_dir) else {
        return;
    };
    let hw_fp = crate::scorecard::fingerprint::local_hardware_fingerprint(&parsed_cfg, &[]);
    let now_iso = crate::clock::utc_now_iso();
    for (name, m) in models {
        let src = m.get("source").and_then(Value::as_str).unwrap_or("");
        let probe = if src.is_empty() { name.as_str() } else { src };
        let Some(score_100) = super::match_external_score(name, src, pool).or_else(|| {
            crate::finder::challengers_intel::lookup_cached_quality_score(state_dir, probe, "code")
        }) else {
            continue;
        };
        let spec: crate::config::ModelSpec = serde_json::from_value(m.clone()).unwrap_or_default();
        let tier = crate::selector::infer_tier(name, &spec);
        let card = crate::scorecard::ModelScorecard::weak_prior_from_score(
            crate::scorecard::ScorecardKey::new("local", &hw_fp, name, tier),
            (score_100 / 100.0).clamp(0.10, 0.90),
            parsed_cfg.router.prior_strength,
            "challengers_weak_prior",
            &now_iso,
        );
        let _ = crate::scorecard::store::seed_prior_if_absent(&conn, &card);
    }
}

pub(super) fn compare_candidates(
    a: &super::ChallengerCandidate,
    b: &super::ChallengerCandidate,
) -> std::cmp::Ordering {
    (b.fits_memory && b.fits_disk)
        .cmp(&(a.fits_memory && a.fits_disk))
        .then_with(|| b.fits_memory.cmp(&a.fits_memory))
        .then_with(|| b.beats_incumbent_claim.cmp(&a.beats_incumbent_claim))
        .then_with(|| {
            super::pareto::compare_pareto(
                a.challenger_kind
                    .unwrap_or(super::pareto::ChallengerKind::Standard),
                a.external_score,
                a.est_memory_gib,
                a.fits_memory,
                a.source == "ollama",
                &a.name,
                b.challenger_kind
                    .unwrap_or(super::pareto::ChallengerKind::Standard),
                b.external_score,
                b.est_memory_gib,
                b.fits_memory,
                b.source == "ollama",
                &b.name,
            )
        })
}
