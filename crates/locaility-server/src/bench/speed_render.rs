// crates/locaility-server/src/bench/speed_render.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Human table and `schema: 1` JSON formatters for `locaility bench speed`
//! (including optional measured wall-power `W`, `Wh`, and `J/tok` notes).

use std::path::Path;

use serde_json::{json, Value};

use crate::bench::speed::ResolvedSpeedOpts;
use crate::bench::speed_raw;
use crate::bench::speed_safety;
use crate::bench::speed_store::SpeedBenchRow;
use crate::config::{BenchSpeedConfig, Config, ModelSpec};

/// Render `--dry-run --json` output (`schema: 1`).
pub fn render_dry_run_json_cfg(
    cfg: &Config,
    opts: &ResolvedSpeedOpts,
    scfg: &BenchSpeedConfig,
    window_label: &str,
    win: &Result<(), String>,
    selected: &[(String, &ModelSpec)],
    hub_dir: &Path,
) -> String {
    let models: Vec<Value> = selected
        .iter()
        .map(|(name, spec)| {
            if speed_safety::model_requires_sharded_served_bench(cfg, name, spec) {
                return json!({
                    "model": name,
                    "raw_ready": false,
                    "raw_skip_reason": "sharded model requires --mode served (raw llama-bench --rpc is unauthenticated)",
                });
            }
            match speed_raw::resolve_local_gguf(spec, hub_dir) {
                Ok(r) => json!({
                    "model": name,
                    "raw_ready": true,
                    "path": r.path.display().to_string(),
                    "file_bytes": r.file_bytes,
                    "quant": r.quant,
                }),
                Err(reason) => json!({
                    "model": name,
                    "raw_ready": false,
                    "raw_skip_reason": reason,
                }),
            }
        })
        .collect();
    serde_json::to_string_pretty(&json!({
        "schema": 1,
        "dry_run": true,
        "mode": opts.mode,
        "repeats": opts.repeats,
        "pp": opts.pp,
        "tg": opts.tg,
        "nice": scfg.nice,
        "window": {
            "range": window_label,
            "allowed": win.is_ok(),
            "reason": win.as_ref().err(),
        },
        "models": models,
    }))
    .unwrap_or_else(|_| "{\"schema\":1,\"dry_run\":true}".to_string())
}

/// Render the spec table for measured rows plus skip notes (and measured wall
/// energy summary lines when UPS telemetry was captured).
pub fn render_table(rows: &[SpeedBenchRow], skipped: &[Value]) -> String {
    let mut out = format!(
        "{:<7} {:<13} {:<8} {:<6} {:<7} {:<8} {:<6} {:>9} {:>9} {:>7}\n",
        "mode",
        "model",
        "quant",
        "type",
        "ctx",
        "backend",
        "build",
        "pp tok/s",
        "tg tok/s",
        "ttft ms"
    );
    for r in rows {
        let arch = match r.arch.as_deref() {
            Some("moe") => "MoE",
            Some("dense") => "dense",
            Some(other) => other,
            None => "-",
        };
        let ctx = r.ctx.map_or_else(|| "-".to_string(), |v| v.to_string());
        let pp = r
            .pp_tok_s
            .map_or_else(|| "-".to_string(), |v| format!("{v:.1}"));
        let tg = r
            .tg_tok_s
            .map_or_else(|| "-".to_string(), |v| format!("{v:.1}"));
        let ttft = r
            .ttft_ms
            .map_or_else(|| "-".to_string(), |v| format!("{v:.1}"));
        out.push_str(&format!(
            "{:<7} {:<13} {:<8} {:<6} {:<7} {:<8} {:<6} {:>9} {:>9} {:>7}\n",
            r.mode,
            r.model,
            r.quant.as_deref().unwrap_or("-"),
            arch,
            ctx,
            r.backend.as_deref().unwrap_or("-"),
            r.backend_build.as_deref().unwrap_or("-"),
            pp,
            tg,
            ttft,
        ));
        if let Some(en) = r.details.get("energy").and_then(Value::as_object) {
            if let Some(med_w) = en.get("median_wall_w").and_then(Value::as_f64) {
                let act_w = en
                    .get("active_wall_w")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                let wh = en.get("wall_wh").and_then(Value::as_f64).unwrap_or(0.0);
                let jpt = en
                    .get("joules_per_token")
                    .and_then(Value::as_f64)
                    .map(|v| format!(", {v:.2} J/tok"))
                    .unwrap_or_default();
                let elec = crate::bench::energy_window::format_electricity_cost_note(en);
                out.push_str(&format!(
                    "        wall power: {med_w:.1} W (active +{act_w:.1} W, {wh:.4} Wh{jpt}{elec})\n"
                ));
            }
        }
    }
    for s in skipped {
        let model = s.get("model").and_then(Value::as_str).unwrap_or("?");
        let reason = s.get("reason").and_then(Value::as_str).unwrap_or("skipped");
        out.push_str(&format!("skipped {model}: {reason}\n"));
    }
    out
}

/// Render the `schema: 1` JSON envelope.
pub fn render_json(rows: &[SpeedBenchRow], skipped: &[Value]) -> String {
    let results: Vec<Value> = rows.iter().map(SpeedBenchRow::to_json).collect();
    serde_json::to_string_pretty(&json!({
        "schema": 1,
        "results": results,
        "skipped": skipped,
    }))
    .unwrap_or_else(|_| "{\"schema\":1,\"results\":[],\"skipped\":[]}".to_string())
}
