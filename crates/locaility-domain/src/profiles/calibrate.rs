// crates/locaility-domain/src/profiles/calibrate.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hardware-aware local profile calibration (`locaility profile calibrate`).
//! Reads local throughput and pass/truncation telemetry from
//! `<state_dir>/locaility.db` (`speed_benchmarks` and `usage`) and derives
//! per-model `max_rounds` and thinking-headroom overrides. Only writes to user
//! `<state_dir>/config.json` when `--apply` is passed (after creating a
//! timestamped backup and reloading the running gateway). Never touches repo
//! files.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use rusqlite::Connection;
use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::cli_use;
use crate::clock;
use crate::config::Config;
use crate::http_client;
use crate::kit;

use super::resolve::resolve_for_config;
use super::{ParamBounds, ProfilePolicy};

/// Measured local speed/latency summary for one configured model.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ModelTelemetry {
    pub tg_tok_s: Option<f64>,
    pub ttft_ms: Option<f64>,
    pub sample_count: i64,
    pub source: String,
}

/// One proposed calibration update for a configured local model.
#[derive(Debug, Clone, Serialize)]
pub struct CalibrationProposal {
    pub model: String,
    pub telemetry: ModelTelemetry,
    pub current_max_rounds: i64,
    pub recommended_max_rounds: i64,
    pub current_max_tokens: Option<u32>,
    pub recommended_max_tokens: Option<u32>,
    pub current_policy: String,
    pub recommended_policy: String,
    pub changed: bool,
    pub rationale: Vec<String>,
}

/// Derive a recommended fix-round cap from measured token-generation speed so
/// slow dense models escalate early while fast MoE/small models can iterate.
pub fn recommended_max_rounds_for_speed(tg_tok_s: f64, thinking_model: bool) -> i64 {
    if tg_tok_s < 55.0 {
        2
    } else if tg_tok_s < 110.0 {
        3
    } else if thinking_model {
        4
    } else {
        5
    }
}

/// Query local throughput telemetry for `model` from `<state_dir>/locaility.db`.
/// Prefers recent `speed_benchmarks` measurements, falling back to `usage`
/// history when no speed benchmark exists yet.
pub fn read_model_telemetry(db_path: &Path, model: &str) -> ModelTelemetry {
    let Ok(conn) = Connection::open(db_path) else {
        return ModelTelemetry::default();
    };
    if let Ok((tg, ttft, cnt)) = conn.query_row(
        "SELECT AVG(tg_tok_s), AVG(ttft_ms), COUNT(*) \
         FROM speed_benchmarks WHERE model = ?1 AND tg_tok_s > 0",
        [model],
        |r| {
            Ok((
                r.get::<_, Option<f64>>(0)?,
                r.get::<_, Option<f64>>(1)?,
                r.get::<_, i64>(2)?,
            ))
        },
    ) {
        if cnt > 0 && tg.is_some() {
            return ModelTelemetry {
                tg_tok_s: tg.map(round1),
                ttft_ms: ttft.map(round1),
                sample_count: cnt,
                source: "speed_benchmarks".to_string(),
            };
        }
    }

    if let Ok((comp, lat_ms, ttft, cnt)) = conn.query_row(
        "SELECT COALESCE(SUM(completion_tokens), 0), COALESCE(SUM(latency_ms), 0), \
         AVG(ttft_ms), COUNT(*) FROM usage \
         WHERE kind = 'local' AND model = ?1 AND (outcome IS NULL OR outcome = 'ok') \
         AND completion_tokens > 0 AND latency_ms > 0",
        [model],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<f64>>(2)?,
                r.get::<_, i64>(3)?,
            ))
        },
    ) {
        if cnt > 0 && lat_ms > 0 {
            let tps = (comp as f64) / (lat_ms as f64 / 1000.0);
            return ModelTelemetry {
                tg_tok_s: Some(round1(tps)),
                ttft_ms: ttft.map(round1),
                sample_count: cnt,
                source: "usage_history".to_string(),
            };
        }
    }

    ModelTelemetry::default()
}

/// Build calibration proposals for one model (or all local configured models).
pub fn build_proposals(
    cfg: &Config,
    state_dir: &Path,
    target_model: Option<&str>,
) -> Vec<CalibrationProposal> {
    let db_path = state_dir.join("locaility.db");
    let mut out = Vec::new();
    for (name, spec) in &cfg.models {
        if let Some(filter) = target_model {
            if name != filter {
                continue;
            }
        }
        if spec.has_external_url() {
            continue;
        }
        let telemetry = read_model_telemetry(&db_path, name);
        let resolved = resolve_for_config(cfg, Some(state_dir), name, None, None, None);
        let current_rounds = resolved.effective_max_rounds(cfg.gateway.task_fix_round_cap);
        let mut rec_rounds = current_rounds;
        let mut rec_max_tokens = resolved.params.max_tokens;
        let mut rec_policy = resolved.policy;
        let mut rationale = Vec::new();

        if let Some(tps) = telemetry.tg_tok_s {
            let speed_rounds = recommended_max_rounds_for_speed(tps, resolved.thinking_model);
            if speed_rounds != current_rounds {
                rec_rounds = speed_rounds;
                rationale.push(format!(
                    "measured {tps:.1} tok/s ({}) -> max_rounds={speed_rounds} (was {current_rounds})",
                    telemetry.source
                ));
            } else {
                rationale.push(format!(
                    "measured {tps:.1} tok/s ({}) already matches max_rounds={current_rounds}",
                    telemetry.source
                ));
            }
        } else {
            rationale.push(
                "no local speed or usage samples recorded yet (run `locaility bench speed` first)"
                    .to_string(),
            );
        }

        if resolved.thinking_model {
            let min_headroom = resolved.bounds.max_tokens_min.unwrap_or(8192);
            if rec_max_tokens.is_none_or(|t| t < min_headroom) {
                rec_max_tokens = Some(min_headroom);
                rationale.push(format!(
                    "thinking model headroom raised to max_tokens={min_headroom}"
                ));
            }
            if rec_policy == ProfilePolicy::FillMissing {
                rec_policy = ProfilePolicy::Clamp;
                rationale.push(format!(
                    "enable clamp guardrail (floor {min_headroom} above 256 tokens) so 4K client defaults do not truncate reasoning"
                ));
            }
        }

        let changed = rec_rounds != current_rounds
            || rec_max_tokens != resolved.params.max_tokens
            || rec_policy != resolved.policy;
        out.push(CalibrationProposal {
            model: name.clone(),
            telemetry,
            current_max_rounds: current_rounds,
            recommended_max_rounds: rec_rounds,
            current_max_tokens: resolved.params.max_tokens,
            recommended_max_tokens: rec_max_tokens,
            current_policy: resolved.policy.as_str().to_string(),
            recommended_policy: rec_policy.as_str().to_string(),
            changed,
            rationale,
        });
    }
    out
}

/// Apply changed calibration proposals into `<state_dir>/config.json` under
/// `models.<name>.profile` (creating a backup first), then notify the running
/// gateway via `POST /admin/reload`.
pub fn apply_proposals(
    state_dir: &Path,
    cfg: &Config,
    proposals: &[CalibrationProposal],
) -> Result<(usize, bool), String> {
    let changed: Vec<&CalibrationProposal> = proposals.iter().filter(|p| p.changed).collect();
    if changed.is_empty() {
        return Ok((0, false));
    }
    let cfg_path = state_dir.join("config.json");
    let raw = fs::read_to_string(&cfg_path)
        .map_err(|e| format!("cannot read {}: {e}", cfg_path.display()))?;
    let mut doc: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid JSON in {}: {e}", cfg_path.display()))?;
    let Some(root) = doc.as_object_mut() else {
        return Err("config.json root must be a JSON object".to_string());
    };
    let models_val = root
        .entry("models".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(models_map) = models_val.as_object_mut() else {
        return Err(
            "config.json models must be a JSON object to apply per-model calibration".to_string(),
        );
    };

    let mut applied_count = 0usize;
    for p in changed {
        let Some(model_obj) = models_map.get_mut(&p.model).and_then(Value::as_object_mut) else {
            continue;
        };
        let profile_obj = model_obj
            .entry("profile".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        let Some(prof) = profile_obj.as_object_mut() else {
            continue;
        };
        prof.insert("policy".to_string(), json!(p.recommended_policy));
        let defaults = prof
            .entry("defaults".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(dmap) = defaults.as_object_mut() {
            dmap.insert("max_rounds".to_string(), json!(p.recommended_max_rounds));
            if let Some(mt) = p.recommended_max_tokens {
                dmap.insert("max_tokens".to_string(), json!(mt));
            }
        }
        if p.recommended_policy == "clamp" {
            if let Some(mt) = p.recommended_max_tokens {
                let bounds = ParamBounds {
                    max_tokens_min: Some(mt),
                    max_tokens_floor_above: Some(super::DEFAULT_MAX_TOKENS_FLOOR_ABOVE),
                    ..ParamBounds::default()
                };
                if let Ok(bval) = serde_json::to_value(bounds) {
                    prof.insert("bounds".to_string(), bval);
                }
            }
        }
        applied_count += 1;
    }

    if applied_count == 0 {
        return Ok((0, false));
    }

    let stamp = clock::utc_now_iso().replace([':', '-'], "");
    let _ = kit::backup_file(&cfg_path, Some(&state_dir.join("backups")), &stamp);
    let formatted = serde_json::to_string_pretty(&doc)
        .map_err(|e| format!("serialize config.json: {e}"))?
        + "\n";
    kit::atomic_write(&cfg_path, formatted.as_bytes(), Some(&cfg_path))?;

    let reloaded = reload_gateway_best_effort(cfg);
    Ok((applied_count, reloaded))
}

pub fn reload_gateway_best_effort(cfg: &Config) -> bool {
    // Never attempt to spin up a nested Tokio runtime from inside an async handler
    // (for example `POST /admin/profiles`, which reloads directly via AppState).
    if tokio::runtime::Handle::try_current().is_ok() {
        return false;
    }
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return false;
    };
    rt.block_on(async {
        if !cli_use::gateway_is_up(cfg).await {
            return false;
        }
        let url = format!("{}/admin/reload", cli_use::gateway_url(cfg));
        let headers = cli_use::admin_headers(cfg);
        matches!(
            http_client::post_json(&url, &headers, &json!({}), 10.0).await,
            Ok((200..=299, _))
        )
    })
}

/// Convert a `BTreeMap` of calibration summaries into a JSON payload.
pub fn proposals_json(proposals: &[CalibrationProposal], applied: usize, reloaded: bool) -> Value {
    let mut map = BTreeMap::new();
    for p in proposals {
        map.insert(p.model.clone(), json!(p));
    }
    json!({
        "proposals": proposals,
        "by_model": map,
        "applied": applied,
        "reloaded": reloaded,
    })
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}
