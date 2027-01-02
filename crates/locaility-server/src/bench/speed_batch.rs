// crates/locaility-server/src/bench/speed_batch.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Live gateway served-mode batch runner for `locaility bench speed`.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Value};

use super::ResolvedSpeedOpts;
use crate::bench::speed_raw;
use crate::bench::speed_served::{self, ServedLocalMeta};
use crate::bench::speed_store::SpeedBenchRow;
use crate::cli_use;
use crate::config::{Config, ModelSpec};
use crate::state::build_backend_client;

/// Run the served-mode batch against the live gateway.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_served_batch(
    cfg: &Config,
    opts: &ResolvedSpeedOpts,
    selected: &[(String, &ModelSpec)],
    hub_dir: &Path,
    measured_at: &str,
    local_hw: &(Option<String>, Option<f64>),
    raw_meta_by_model: &BTreeMap<String, ServedLocalMeta>,
    bench_task_id: Option<&str>,
    served_steps: Option<u32>,
) -> (Vec<SpeedBenchRow>, Vec<Value>) {
    let mut rows = Vec::new();
    let mut skipped = Vec::new();
    if !cli_use::gateway_is_up(cfg).await {
        for (name, _) in selected {
            skipped.push(json!({
                "model": name,
                "mode": "served",
                "reason": "gateway is not reachable",
            }));
        }
        return (rows, skipped);
    }
    let gateway = cli_use::gateway_url(cfg);
    let mut headers: Vec<(String, String)> = cli_use::admin_headers(cfg)
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    if let Some(task_id) = bench_task_id {
        headers.push(("X-LOCAILITY-Task".to_string(), task_id.to_string()));
        headers.push((
            "X-LOCAILITY-Task-Pid".to_string(),
            std::process::id().to_string(),
        ));
        if let Some(steps) = served_steps {
            headers.push(("X-LOCAILITY-Task-Steps".to_string(), steps.to_string()));
        }
    }
    let client = build_backend_client();
    let admin_hdrs = cli_use::admin_headers(cfg);
    let est_tokens_out = u64::from(opts.tg).saturating_mul(u64::from(opts.repeats));
    let mut node_tares: BTreeMap<String, (crate::bench::energy_window::IdleTare, Option<f64>)> =
        BTreeMap::new();
    for (name, spec) in selected {
        let local_meta = raw_meta_by_model.get(name).cloned().unwrap_or_else(|| {
            let file_bytes = speed_raw::resolve_local_gguf(spec, hub_dir)
                .ok()
                .map(|r| r.file_bytes);
            ServedLocalMeta {
                file_bytes,
                backend_build: None,
                gpu_class: local_hw.0.clone(),
                gpu_memory_gib: local_hw.1,
            }
        });
        let target_node = crate::bench::energy_window::resolve_target_node(cfg, name);
        let (tare, rate) = match node_tares.get(&target_node).copied() {
            Some(cached) => cached,
            None => {
                let measured = crate::bench::energy_window::measure_http_idle_tare(
                    &gateway,
                    &admin_hdrs,
                    &target_node,
                    4,
                )
                .await;
                node_tares.insert(target_node.clone(), measured);
                measured
            }
        };
        let pwin = crate::bench::energy_window::HttpPowerWindow::start(
            &gateway,
            &admin_hdrs,
            &target_node,
            tare,
            rate,
        )
        .await;
        let served_res = speed_served::measure_model_served(
            &client,
            &gateway,
            &headers,
            cfg,
            name,
            spec,
            opts.pp,
            opts.tg,
            opts.repeats,
            measured_at,
            &local_meta,
        )
        .await;
        let energy_summary = pwin.finish(est_tokens_out).await;
        match served_res {
            Ok(mut row) => {
                if let Some(en) = energy_summary {
                    if let Ok(en_val) = serde_json::to_value(en) {
                        if let Some(obj) = row.details.as_object_mut() {
                            obj.insert("energy".to_string(), en_val);
                        }
                    }
                }
                rows.push(row);
            }
            Err(reason) => {
                skipped.push(json!({"model": name, "mode": "served", "reason": reason}));
            }
        }
    }
    (rows, skipped)
}
