// gateway/src/scorecard/feedback.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Passive online outcome feedback hooks connecting `usage`, `cloud_usage`,
//! and `energy_samples` to node-local empirical `model_scorecards`.

use std::path::Path;

use rusqlite::{params, Connection};

use super::fingerprint::{
    build_node_fingerprints, compute_arm_fingerprint, compute_hardware_fingerprint,
    derive_config_sharded_fingerprint, local_hardware_fingerprint,
};
use super::store::{apply_task_outcome, record_retroactive_cloud_feedback, record_retry_telemetry};
use super::{ScorecardKey, TaskOutcome};
use crate::config::Config;
use crate::selector::{self, SlotSnapshot, Tier};
use crate::usage::{CloudUsageRecord, UsageRecord};

fn record_petition_or_retry(
    conn: &Connection,
    key: &ScorecardKey,
    latency_ms: Option<f64>,
    tok_s: Option<f64>,
    wh: Option<f64>,
    cfg: &Config,
) {
    let _ = record_retry_telemetry(conn, key, latency_ms, tok_s, wh, &cfg.router);
}

fn load_cfg_best_effort(state_dir: &Path) -> Config {
    let path = state_dir.join("config.json");
    Config::load(&path).unwrap_or_default()
}

fn resolve_slot_node_and_fingerprint(
    cfg: &Config,
    slot_name: Option<&str>,
    model_name: Option<&str>,
) -> (String, String, bool) {
    let slot_cfg = slot_name.and_then(|sn| cfg.slots.iter().find(|s| s.name == sn));
    let node_id = slot_cfg
        .and_then(|s| s.node.as_deref())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or("local")
        .to_string();

    let base_fp = if node_id == "local" {
        local_hardware_fingerprint(cfg, &[])
    } else {
        let remote_slots: Vec<SlotSnapshot> = cfg
            .slots
            .iter()
            .filter(|s| s.node.as_deref() == Some(node_id.as_str()))
            .map(|s| SlotSnapshot {
                name: s.name.clone(),
                memory_gib: s.memory_gib,
                device: s.device.clone().unwrap_or_else(|| "gpu".to_string()),
                node: node_id.clone(),
                ..SlotSnapshot::default()
            })
            .collect();
        let refs: Vec<&SlotSnapshot> = remote_slots.iter().collect();
        compute_hardware_fingerprint(&cfg.runtime, None, &refs)
    };
    let Some(spec) = model_name.and_then(|m| cfg.models.get(m)) else {
        return (node_id, base_fp, false);
    };
    let slot_dev = slot_cfg
        .map(|s| crate::device::effective_device(s, cfg.profile.as_deref().unwrap_or("gpu")))
        .unwrap_or("gpu");
    let arm_mode = crate::device::resolve_arm_mode(spec, slot_dev);
    let (eff_rt, _) = crate::runtime::engines::resolve_effective_runtime(cfg, slot_cfg, spec);
    let is_dedicated_media = crate::runtime::engines::is_dedicated_media_runtime(Some(&eff_rt));
    if let Some(sc) = slot_cfg.filter(|s| s.is_sharded()) {
        let node_fps = build_node_fingerprints(cfg, &[], None);
        let fp = derive_config_sharded_fingerprint(cfg, sc, &eff_rt, &node_fps);
        return ("local".to_string(), fp, is_dedicated_media);
    }
    let fp = compute_arm_fingerprint(&base_fp, arm_mode, &eff_rt, &cfg.runtime);
    (node_id, fp, is_dedicated_media)
}

fn infer_record_tier(cfg: &Config, model: &str, tag: Option<&str>) -> Tier {
    if let Some(raw_tag) = tag.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(t) = Tier::parse(raw_tag) {
            return t;
        }
        // Ignore internal routing tags like "m1-bandit-core" unless they match known task words.
        let (task_tier, kws) = selector::task_target_tier(raw_tag);
        if kws.len() > 1 {
            return task_tier;
        }
        if let Some((_, Some(seed))) = crate::facets::resolve_freeform_facet(raw_tag) {
            return seed.default_tier;
        }
    }
    match cfg.models.get(model) {
        Some(spec) => selector::infer_tier(model, spec),
        None => Tier::Medium,
    }
}

/// Estimate Wh consumed during a request of `latency_ms` on `node_id` from the
/// latest `energy_samples` (local) or `node_energy_samples` (remote worker).
/// Returns `None` when sensors or tables are absent so callers fall back cleanly.
pub fn estimate_measured_wh(
    conn: &Connection,
    node_id: &str,
    latency_ms: Option<i64>,
) -> Option<f64> {
    let ms = latency_ms.filter(|&v| v > 0)? as f64;
    let hours = ms / 3_600_000.0;
    let watts: Option<f64> = if node_id == "local" {
        conn.query_row(
            "SELECT COALESCE(wall_w, total_w, gpu_w + COALESCE(cpu_w, 0.0), gpu_w, cpu_w)
             FROM energy_samples ORDER BY ts DESC LIMIT 1",
            [],
            |r| r.get::<_, Option<f64>>(0),
        )
        .ok()
        .flatten()
    } else {
        conn.query_row(
            "SELECT COALESCE(wall_w, total_w, gpu_w + COALESCE(cpu_w, 0.0), gpu_w, cpu_w)
             FROM node_energy_samples WHERE node = ?1 ORDER BY ts DESC LIMIT 1",
            params![node_id],
            |r| r.get::<_, Option<f64>>(0),
        )
        .ok()
        .flatten()
    };
    watts
        .filter(|w| w.is_finite() && *w > 0.0)
        .map(|w| (w * hours).max(0.0))
}

/// Canonical specialty facet path for first-class binary media endpoints when
/// the caller omitted an explicit `X-LOCAILITY-Task-Kind` header.
pub(crate) fn default_media_facet_for_endpoint(endpoint: Option<&str>) -> Option<&'static str> {
    match endpoint.map(str::trim) {
        Some("/v1/audio/speech") => Some("audio/speech/tts"),
        Some("/v1/audio/transcriptions" | "/v1/audio/translations") => Some("audio/speech/stt"),
        Some("/v1/images/generations") => Some("art-2d/raster/illustration"),
        Some("/v1/3d/generations") => Some("spatial-3d/mesh/generation"),
        Some("/v1/videos/generations") => Some("video/generative/clip"),
        _ => None,
    }
}

/// Normalize non-token binary media outputs into comparable synthetic work units
/// (`3.2 KiB` per unit for WAV/PCM audio, `16x16` tile units for images, or
/// estimated transcript tokens for STT) so `ewma_tok_s` reflects real throughput.
pub(crate) fn estimate_media_output_units(
    path: &str,
    req_json: Option<&serde_json::Value>,
    resp_bytes: &[u8],
) -> Option<i64> {
    if resp_bytes.is_empty() {
        return None;
    }
    match path.trim() {
        "/v1/audio/speech" => Some(((resp_bytes.len() / 3200).max(1)) as i64),
        "/v1/3d/generations" => Some(((resp_bytes.len() / 4096).max(1)) as i64),
        "/v1/videos/generations" => Some(((resp_bytes.len() / 16384).max(1)) as i64),
        "/v1/images/generations" => {
            let (w, h) = req_json
                .and_then(|v| v.get("size"))
                .and_then(serde_json::Value::as_str)
                .and_then(|s| s.trim().split_once(['x', 'X']))
                .and_then(|(ws, hs)| Some((ws.parse::<u64>().ok()?, hs.parse::<u64>().ok()?)))
                .filter(|&(w, h)| w > 0 && h > 0 && w <= 8192 && h <= 8192)
                .unwrap_or((512, 512));
            Some(((w.saturating_mul(h) / 256).max(1)) as i64)
        }
        "/v1/audio/transcriptions" | "/v1/audio/translations" => {
            let txt = serde_json::from_slice::<serde_json::Value>(resp_bytes)
                .ok()
                .and_then(|v| {
                    v.get("text")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| String::from_utf8_lossy(resp_bytes).to_string());
            let chars = txt.trim().chars().count();
            let units = chars.div_ceil(4);
            (units > 0).then_some(units as i64)
        }
        _ => None,
    }
}

/// Passive hook invoked whenever a `UsageRecord` finishes in `usage.rs`.
/// Never panics or fails the request log path.
pub fn on_local_usage_recorded(conn: &Connection, state_dir: &Path, record: &UsageRecord) {
    on_local_usage_recorded_with_joint(conn, state_dir, record, None);
}

pub fn on_local_usage_recorded_with_joint(
    conn: &Connection,
    state_dir: &Path,
    record: &UsageRecord,
    passive_joint: Option<&(String, String)>,
) {
    if record.kind == "skip" {
        return;
    }
    if record.endpoint.as_deref() == Some("/v1/embeddings") {
        return;
    }
    if record.agent.as_deref() == Some("locaility-bench") {
        return;
    }
    let Some(model_id) = record.model.as_deref().filter(|s| !s.is_empty()) else {
        return;
    };
    // Queue cancellations or client disconnects are user/client actions, not model failures.
    if matches!(
        record.outcome.as_deref(),
        Some("cancelled" | "disconnected" | "queue_full")
    ) {
        return;
    }

    let cfg = load_cfg_best_effort(state_dir);
    let (node_id, fp, is_dedicated_media) =
        resolve_slot_node_and_fingerprint(&cfg, record.slot.as_deref(), Some(model_id));
    let default_media_facet = default_media_facet_for_endpoint(record.endpoint.as_deref());
    let effective_tag = record
        .tag
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(default_media_facet);
    let skip_base_scorecard = is_dedicated_media || default_media_facet.is_some();
    let tier = infer_record_tier(&cfg, model_id, effective_tag);
    let key = ScorecardKey::new(node_id.clone(), fp, model_id, tier);

    let latency_ms = record.latency_ms.filter(|&v| v > 0).map(|v| v as f64);
    let tok_s = match (record.completion_tokens, record.latency_ms) {
        (Some(tok), Some(ms)) if tok > 0 && ms > 0 => Some((tok as f64 * 1000.0) / (ms as f64)),
        _ => None,
    };
    let slot_cfg = record
        .slot
        .as_deref()
        .and_then(|sn| cfg.slots.iter().find(|s| s.name == sn));
    let measured_wh = if let Some(sc) = slot_cfg.filter(|s| s.is_sharded()) {
        crate::energy::fleet::estimate_sharded_measured_wh(conn, &sc.shard_nodes, record.latency_ms)
    } else {
        estimate_measured_wh(conn, &node_id, record.latency_ms)
    };
    let ok = record.outcome.as_deref().is_none_or(|o| o == "ok");
    let passive_harness_bridge = passive_joint
        .filter(|(b, f)| !b.trim().is_empty() && !f.trim().is_empty())
        .and_then(|(b, f)| {
            let hid = record
                .agent
                .as_deref()
                .and_then(|a| super::joint_arm_store::resolve_canonical_harness_id(state_dir, a))?;
            Some((hid, b.as_str(), f.as_str()))
        });

    if !ok {
        if !skip_base_scorecard {
            let outcome = TaskOutcome {
                key: key.clone(),
                local_passed: false,
                cloud_reviews: 0,
                escalated_to_cloud: false,
                latency_ms,
                tok_s,
                measured_wh,
                is_bootstrap_seed: false,
                prior_source: None,
            };
            let _ = apply_task_outcome(conn, &outcome, &cfg.router);
        }
        let _ = super::facet_store::record_facet_lineage_outcome(
            conn,
            &key.node_id,
            &key.hardware_fingerprint,
            &key.model_id,
            effective_tag,
            tier,
            false,
            false,
            latency_ms,
            tok_s,
            measured_wh,
            &cfg.router,
        );
        if let Some((ref hid, bid, fstr)) = passive_harness_bridge {
            let _ = super::joint_arm_store::record_joint_arm_lineage_outcome(
                conn,
                &key.node_id,
                &key.hardware_fingerprint,
                &key.model_id,
                hid,
                bid,
                Some(fstr),
                tier,
                false,
                false,
                latency_ms,
                tok_s,
                measured_wh,
                cfg.router.ewma_alpha,
            );
        }
        super::cache::invalidate_state_dir(state_dir);
        return;
    }

    let rounds = record.rounds.unwrap_or(1);
    let is_retry = record.is_retry.unwrap_or(i64::from(rounds > 1)) != 0 || rounds > 1;
    if is_retry {
        if !skip_base_scorecard {
            record_petition_or_retry(conn, &key, latency_ms, tok_s, measured_wh, &cfg);
        }
        if let Some((ref hid, bid, fstr)) = passive_harness_bridge {
            let _ = super::joint_arm_store::record_joint_arm_lineage_outcome(
                conn,
                &key.node_id,
                &key.hardware_fingerprint,
                &key.model_id,
                hid,
                bid,
                Some(fstr),
                tier,
                false,
                false,
                latency_ms,
                tok_s,
                measured_wh,
                cfg.router.ewma_alpha,
            );
        }
        super::cache::invalidate_state_dir(state_dir);
        return;
    }

    if !skip_base_scorecard {
        let outcome = TaskOutcome {
            key: key.clone(),
            local_passed: true,
            cloud_reviews: 0,
            escalated_to_cloud: false,
            latency_ms,
            tok_s,
            measured_wh,
            is_bootstrap_seed: false,
            prior_source: None,
        };
        let _ = apply_task_outcome(conn, &outcome, &cfg.router);
    }
    let _ = super::facet_store::record_facet_lineage_outcome(
        conn,
        &key.node_id,
        &key.hardware_fingerprint,
        &key.model_id,
        effective_tag,
        tier,
        true,
        false,
        latency_ms,
        tok_s,
        measured_wh,
        &cfg.router,
    );
    if let Some((ref hid, bid, fstr)) = passive_harness_bridge {
        let _ = super::joint_arm_store::record_joint_arm_lineage_outcome(
            conn,
            &key.node_id,
            &key.hardware_fingerprint,
            &key.model_id,
            hid,
            bid,
            Some(fstr),
            tier,
            true,
            false,
            latency_ms,
            tok_s,
            measured_wh,
            cfg.router.ewma_alpha,
        );
    }
    super::cache::invalidate_state_dir(state_dir);
}

/// Passive hook invoked whenever a `CloudUsageRecord` is logged in `usage.rs`.
/// Attributes cloud review loops and escalations back to the local model that
/// most recently served `record.task_id`.
pub fn on_cloud_usage_recorded(
    conn: &Connection,
    state_dir: &Path,
    record: &CloudUsageRecord,
    is_escalation: bool,
) {
    let Some(task_id) = record
        .task_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    type PrevLocalUsageRow = (String, Option<String>, Option<String>, Option<String>);
    let prev: Option<PrevLocalUsageRow> = conn
        .query_row(
            "SELECT model, slot, tag, agent FROM usage
             WHERE task_id = ?1 AND kind = 'local' AND model IS NOT NULL
             ORDER BY id DESC LIMIT 1",
            params![task_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .ok();
    let Some((model_id, slot, tag, prev_agent)) = prev else {
        return;
    };
    if model_id.is_empty() {
        return;
    };
    let cfg = load_cfg_best_effort(state_dir);
    let (node_id, fp, is_dedicated_media) =
        resolve_slot_node_and_fingerprint(&cfg, slot.as_deref(), Some(model_id.as_str()));
    let effective_tag = tag.as_deref().or(record.tag.as_deref());
    let effective_agent = prev_agent.as_deref().or(record.agent.as_deref());
    let tier = infer_record_tier(&cfg, &model_id, effective_tag);
    let key = ScorecardKey::new(node_id, fp, model_id, tier);
    if !is_dedicated_media {
        let _ = record_retroactive_cloud_feedback(conn, &key, 1, is_escalation, &cfg.router);
    }
    let _ = super::facet_store::record_retroactive_facet_escalation(
        conn,
        &key.node_id,
        &key.hardware_fingerprint,
        &key.model_id,
        effective_tag,
        tier,
        is_escalation,
        &cfg.router,
    );
    let _ = super::joint_arm_store::record_retroactive_joint_escalation(
        conn,
        state_dir,
        &key.node_id,
        &key.hardware_fingerprint,
        &key.model_id,
        effective_agent,
        effective_tag,
        tier,
        is_escalation,
        cfg.router.ewma_alpha,
    );
    super::cache::invalidate_state_dir(state_dir);
}
