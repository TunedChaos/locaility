// gateway/src/bench/speed.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `locaility bench speed`: throughput benchmark CLI (issue #85).
//!
//! Milestone 2 implements raw mode (`llama-bench --offline`) with table and
//! JSON output and persistence in `speed_benchmarks`. Milestone 3 adds served
//! mode and switches the default mode to `both`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::bench::speed_parse;
use crate::bench::speed_raw;
use crate::bench::speed_safety;
use crate::bench::speed_served::{self, ServedLocalMeta};
use crate::bench::speed_store::{self, SpeedBenchRow};
use crate::cli_use;
use crate::clock;
use crate::config::{BenchSpeedConfig, Config, ModelSpec};
use crate::runtime::hf_hub_dir;
use crate::state::build_backend_client;

/// Parsed CLI flags for `locaility bench speed` before applying `bench.speed`
/// config defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeedOpts {
    pub models: Vec<String>,
    pub mode: Option<String>,
    pub repeats: Option<u32>,
    pub pp: Option<u32>,
    pub tg: Option<u32>,
    /// Allow running outside the configured overnight window.
    pub now: bool,
    /// Print the plan without executing benchmarks.
    pub dry_run: bool,
    /// Emit JSON instead of the human table.
    pub json_out: bool,
}

/// Effective `locaility bench speed` options after merging CLI overrides over
/// `config.json`'s `bench.speed` defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSpeedOpts {
    pub models: Vec<String>,
    pub mode: String,
    pub repeats: u32,
    pub pp: u32,
    pub tg: u32,
    pub now: bool,
    pub dry_run: bool,
    pub json_out: bool,
}

impl SpeedOpts {
    pub fn resolve(&self, scfg: &BenchSpeedConfig) -> Result<ResolvedSpeedOpts, String> {
        let mode = self.mode.clone().unwrap_or_else(|| scfg.modes.clone());
        match mode.as_str() {
            "raw" | "served" | "both" => {}
            other => {
                return Err(format!("unknown mode '{other}' (use raw, served, or both)"));
            }
        }
        let repeats = self.repeats.unwrap_or(scfg.repeats);
        let pp = self.pp.unwrap_or(scfg.pp);
        let tg = self.tg.unwrap_or(scfg.tg);
        if repeats < 1 {
            return Err("repeats must be at least 1".to_string());
        }
        if pp < 1 {
            return Err("pp must be at least 1".to_string());
        }
        if tg < 1 {
            return Err("tg must be at least 1".to_string());
        }
        Ok(ResolvedSpeedOpts {
            models: self.models.clone(),
            mode,
            repeats,
            pp,
            tg,
            now: self.now,
            dry_run: self.dry_run,
            json_out: self.json_out,
        })
    }
}

pub const USAGE: &str = "locaility bench speed: measure model throughput (raw and served).

  locaility bench speed [MODEL...] [--mode raw|served|both] [--repeats N]
                        [--pp N] [--tg N] [--now] [--dry-run] [--json]
  locaility bench speed show [MODEL...] [--json]
  locaility bench speed export --out PATH [--format json|csv] [MODEL...]

  --mode MODE     raw, served, or both (default: both)
  --repeats N     repetitions per test (default: 5)
  --pp N          prompt processing tokens (default: 512)
  --tg N          token generation tokens (default: 128)
  --now           allow running outside the overnight window
  --dry-run       print the plan without running benchmarks
  --json          print machine-readable JSON (schema 1)
  -h, --help      show this help

Missing cache files or tools skip the model without downloading anything.";

/// Parse `bench speed` arguments. Returns `Err(exit_code)` on help (0) or usage error (2).
pub fn parse_args(argv: &[String]) -> Result<SpeedOpts, i32> {
    let mut opts = SpeedOpts {
        models: Vec::new(),
        mode: None,
        repeats: None,
        pp: None,
        tg: None,
        now: false,
        dry_run: false,
        json_out: false,
    };
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        let next_val = |idx: &mut usize, inline: Option<&str>, flag: &str| -> Result<String, i32> {
            if let Some(v) = inline {
                return Ok(v.to_string());
            }
            *idx += 1;
            argv.get(*idx).cloned().ok_or_else(|| {
                eprintln!("locaility bench speed: {flag} needs a value");
                2
            })
        };
        match k {
            "-h" | "--help" | "help" => return Err(0),
            "--now" => opts.now = true,
            "--dry-run" => opts.dry_run = true,
            "--json" => opts.json_out = true,
            "--mode" => opts.mode = Some(next_val(&mut i, inline, k)?),
            "--repeats" => {
                let v = next_val(&mut i, inline, k)?;
                opts.repeats = Some(v.parse::<u32>().unwrap_or(0));
            }
            "--pp" => {
                let v = next_val(&mut i, inline, k)?;
                opts.pp = Some(v.parse::<u32>().unwrap_or(0));
            }
            "--tg" => {
                let v = next_val(&mut i, inline, k)?;
                opts.tg = Some(v.parse::<u32>().unwrap_or(0));
            }
            other if other.starts_with('-') => {
                eprintln!("locaility bench speed: unknown option '{other}'");
                return Err(2);
            }
            _ => opts.models.push(argv[i].clone()),
        }
        i += 1;
    }
    if opts.repeats == Some(0) {
        eprintln!("locaility bench speed: --repeats must be at least 1");
        return Err(2);
    }
    if opts.pp == Some(0) {
        eprintln!("locaility bench speed: --pp must be at least 1");
        return Err(2);
    }
    if opts.tg == Some(0) {
        eprintln!("locaility bench speed: --tg must be at least 1");
        return Err(2);
    }
    if let Some(other) = opts.mode.as_deref() {
        if !matches!(other, "raw" | "served" | "both") {
            eprintln!("locaility bench speed: unknown mode '{other}' (use raw, served, or both)");
            return Err(2);
        }
    }
    Ok(opts)
}

/// Select named models (validating each exists) or every configured model.
pub fn select_models<'a>(
    cfg: &'a Config,
    names: &[String],
) -> Result<Vec<(String, &'a ModelSpec)>, String> {
    if names.is_empty() {
        return Ok(cfg.models.iter().map(|(k, v)| (k.clone(), v)).collect());
    }
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        match cfg.models.get(name) {
            Some(spec) => out.push((name.clone(), spec)),
            None => return Err(format!("unknown model '{name}'")),
        }
    }
    Ok(out)
}

pub use crate::bench::speed_render::{render_json, render_table};

/// Injectable raw benchmark command runner for tests.
pub type RawRunner<'a> = dyn FnMut(&Path, &[String]) -> Result<String, String> + 'a;

#[allow(clippy::too_many_arguments)]
pub(super) fn run_raw_batch_with_energy(
    cfg: &Config,
    opts: &ResolvedSpeedOpts,
    selected: &[(String, &ModelSpec)],
    hub_dir: &Path,
    measured_at: &str,
    local_hw: &(Option<String>, Option<f64>),
    energy_ctx: Option<(
        &crate::energy::EnergyConfig,
        crate::bench::energy_window::IdleTare,
    )>,
    runner: &mut RawRunner<'_>,
) -> (Vec<SpeedBenchRow>, Vec<Value>) {
    let mut rows = Vec::new();
    let mut skipped = Vec::new();
    let est_tokens_out = u64::from(opts.tg).saturating_mul(u64::from(opts.repeats));
    for (name, spec) in selected {
        let resolved = match speed_raw::resolve_local_gguf(spec, hub_dir) {
            Ok(r) => r,
            Err(reason) => {
                skipped.push(json!({"model": name, "mode": "raw", "reason": reason}));
                continue;
            }
        };
        let settings = speed_raw::derive_raw_settings(cfg, spec, opts.pp, opts.tg, opts.repeats);
        let argv = speed_raw::llama_bench_argv(&resolved.path, &settings);
        let pwin = energy_ctx.map(|(ecfg, tare)| {
            crate::bench::energy_window::LocalRawPowerWindow::start(ecfg.clone(), tare)
        });
        let run_res = runner(&resolved.path, &argv);
        let energy_summary = match (pwin, energy_ctx) {
            (Some(w), Some((ecfg, _))) => w.finish(ecfg, est_tokens_out),
            _ => None,
        };
        let output = match run_res {
            Ok(o) => o,
            Err(reason) => {
                skipped.push(json!({"model": name, "mode": "raw", "reason": reason}));
                continue;
            }
        };
        let metrics = match speed_raw::parse_llama_bench_json(&output) {
            Ok(m) => m,
            Err(reason) => {
                skipped.push(json!({"model": name, "mode": "raw", "reason": reason}));
                continue;
            }
        };
        let ctx = spec.context.map(|c| c as i64);
        let mut row = speed_raw::build_speed_row(
            name,
            measured_at,
            &resolved,
            &metrics,
            ctx,
            cfg.profile.clone(),
            &settings,
            local_hw.0.clone(),
            local_hw.1,
        );
        if let Some(en) = energy_summary {
            if let Ok(en_val) = serde_json::to_value(en) {
                if let Some(obj) = row.details.as_object_mut() {
                    obj.insert("energy".to_string(), en_val);
                }
            }
        }
        rows.push(row);
    }
    (rows, skipped)
}

fn render_dry_run_json(
    opts: &ResolvedSpeedOpts,
    scfg: &BenchSpeedConfig,
    window_label: &str,
    win: &Result<(), String>,
    selected: &[(String, &ModelSpec)],
    hub_dir: &Path,
) -> String {
    let models: Vec<Value> = selected
        .iter()
        .map(
            |(name, spec)| match speed_raw::resolve_local_gguf(spec, hub_dir) {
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
            },
        )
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

/// Entry point for `locaility bench speed ...`.
pub fn cmd_bench_speed(argv: &[String], state_dir: PathBuf) -> i32 {
    if argv.first().map(String::as_str) == Some("show") {
        return crate::bench::speed_export::cmd_show(&argv[1..], &state_dir);
    }
    if argv.first().map(String::as_str) == Some("export") {
        return crate::bench::speed_export::cmd_export(&argv[1..], &state_dir);
    }
    let parsed = match parse_args(argv) {
        Ok(o) => o,
        Err(0) => {
            println!("{USAGE}");
            return 0;
        }
        Err(code) => {
            eprintln!("\n{USAGE}");
            return code;
        }
    };
    let cfg_path = state_dir.join("config.json");
    let cfg = match Config::load(&cfg_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!(
                "locaility bench speed: cannot load {}: {e}",
                cfg_path.display()
            );
            return 1;
        }
    };
    let scfg = &cfg.bench.speed;
    let opts = match parsed.resolve(scfg) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("locaility bench speed: {e}");
            return 2;
        }
    };
    let selected = match select_models(&cfg, &opts.models) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("locaility bench speed: {e}");
            return 2;
        }
    };
    let hub_dir = hf_hub_dir();
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("locaility bench speed: runtime error: {e}");
            return 1;
        }
    };

    if opts.dry_run {
        let win = speed_safety::effective_window_check(&state_dir, scfg, opts.now);
        let window_label = speed_safety::effective_window_label(&state_dir, scfg);
        if opts.json_out {
            println!(
                "{}",
                render_dry_run_json(&opts, scfg, &window_label, &win, &selected, &hub_dir)
            );
            return 0;
        }
        println!(
            "bench speed dry-run (mode={}, repeats={}, pp={}, tg={}, nice={}, window={}, {} model(s)):",
            opts.mode,
            opts.repeats,
            opts.pp,
            opts.tg,
            scfg.nice,
            window_label,
            selected.len()
        );
        match win {
            Ok(()) => println!("  window: ok"),
            Err(reason) => println!("  window: {reason}"),
        }
        for (name, spec) in &selected {
            match speed_raw::resolve_local_gguf(spec, &hub_dir) {
                Ok(r) => println!("  {name}: {} ({} bytes)", r.path.display(), r.file_bytes),
                Err(reason) => println!("  {name}: raw skipped ({reason})"),
            }
        }
        return 0;
    }

    if let Err(reason) = speed_safety::effective_window_check(&state_dir, scfg, opts.now) {
        eprintln!("locaility bench speed: {reason}");
        return 2;
    }

    let measured_at = clock::utc_now_iso();
    let local_hw = speed_parse::local_hardware_summary();
    let wants_raw = opts.mode == "raw" || opts.mode == "both";
    let wants_served = opts.mode == "served" || opts.mode == "both";
    let mut rows = Vec::new();
    let mut skipped = Vec::new();

    let gateway_up = rt.block_on(cli_use::gateway_is_up(&cfg));
    let gw_url = cli_use::gateway_url(&cfg);
    let gw_headers = cli_use::admin_headers(&cfg);
    let bench_task_id = format!("locaility-bench-{}", std::process::id());
    let served_steps = wants_served.then_some((selected.len() as u32) * (1 + opts.repeats * 2) + 2);
    let mut bench_hold_acquired = false;
    let mut saved_local_slots = Vec::new();
    if gateway_up {
        match rt.block_on(speed_safety::acquire_local_bench_hold(
            &gw_url,
            &gw_headers,
            &bench_task_id,
            served_steps,
            scfg.busy_timeout_s,
        )) {
            Ok(held) => bench_hold_acquired = held,
            Err(reason) => {
                eprintln!("locaility bench speed: {reason}");
                return 1;
            }
        }
        if let Ok((_, slots_json)) = rt.block_on(crate::http_client::get_json(
            &format!("{}/admin/slots", gw_url.trim_end_matches('/')),
            &gw_headers,
            10.0,
        )) {
            saved_local_slots = speed_safety::snapshot_local_loaded_slots(&slots_json);
        }
    }

    let mut raw_meta_by_model: BTreeMap<String, ServedLocalMeta> = BTreeMap::new();
    if wants_raw {
        if gateway_up && !saved_local_slots.is_empty() {
            if let Err(e) = rt.block_on(speed_safety::unload_local_slots(
                &gw_url,
                &gw_headers,
                &saved_local_slots,
            )) {
                eprintln!("locaility bench speed: warning: pre-raw unload failed: {e}");
            }
        }
        match speed_raw::raw_profile_support(&cfg) {
            speed_raw::RawProfileSupport::Skip(reason) => {
                for (n, _) in &selected {
                    skipped.push(json!({"model": n, "mode": "raw", "reason": reason}));
                }
            }
            speed_raw::RawProfileSupport::ExternalTool { tool } => {
                let reason = if speed_raw::find_in_path_tool(tool).is_some() {
                    format!(
                        "raw backend tool '{tool}' detected; use --mode served for unified gateway measurements"
                    )
                } else {
                    format!("raw tool '{tool}' not installed (never installed automatically); use --mode served")
                };
                for (n, _) in &selected {
                    skipped.push(json!({"model": n, "mode": "raw", "reason": reason}));
                }
            }
            speed_raw::RawProfileSupport::LlamaBench => match speed_raw::find_llama_bench(&cfg) {
                Some(bench_bin) => {
                    let nice = scfg.nice;
                    let ecfg = crate::energy::load_config(Some(&cfg_path));
                    let idle_tare = crate::bench::energy_window::measure_local_idle_tare(&ecfg, 4);
                    let (r, s) = run_raw_batch_with_energy(
                        &cfg,
                        &opts,
                        &selected,
                        &hub_dir,
                        &measured_at,
                        &local_hw,
                        Some((&ecfg, idle_tare)),
                        &mut |_path, argv| {
                            speed_safety::exec_llama_bench_niced(&bench_bin, argv, nice)
                        },
                    );
                    for row in &r {
                        raw_meta_by_model.insert(
                            row.model.clone(),
                            ServedLocalMeta {
                                file_bytes: row.file_bytes,
                                backend_build: row.backend_build.clone(),
                                gpu_class: row.gpu_class.clone().or_else(|| local_hw.0.clone()),
                                gpu_memory_gib: row.gpu_memory_gib.or(local_hw.1),
                            },
                        );
                    }
                    rows.extend(r);
                    skipped.extend(s);
                }
                None => {
                    for (n, _) in &selected {
                        skipped.push(
                            json!({"model": n, "mode": "raw", "reason": "llama-bench not found"}),
                        );
                    }
                }
            },
        }
    }

    if wants_served {
        let task_opt = bench_hold_acquired.then_some(bench_task_id.as_str());
        let (r, s) = rt.block_on(run_served_batch(
            &cfg,
            &opts,
            &selected,
            &hub_dir,
            &measured_at,
            &local_hw,
            &raw_meta_by_model,
            task_opt,
            served_steps,
        ));
        rows.extend(r);
        skipped.extend(s);
    }

    if gateway_up && (!saved_local_slots.is_empty() || wants_served) {
        let cur_slots = rt
            .block_on(crate::http_client::get_json(
                &format!("{}/admin/slots", gw_url.trim_end_matches('/')),
                &gw_headers,
                10.0,
            ))
            .map(|(_, v)| v)
            .unwrap_or(Value::Null);
        let warnings = if !saved_local_slots.is_empty() {
            rt.block_on(speed_safety::restore_local_slots(
                &gw_url,
                &gw_headers,
                &saved_local_slots,
                &cur_slots,
            ))
        } else {
            if bench_hold_acquired {
                rt.block_on(speed_safety::release_bench_hold(
                    &gw_url,
                    &gw_headers,
                    &bench_task_id,
                ));
                bench_hold_acquired = false;
            }
            rt.block_on(speed_safety::cleanup_bench_local_slots(
                &gw_url,
                &gw_headers,
                &cur_slots,
            ))
        };
        for w in warnings {
            eprintln!("locaility bench speed: warning: {w}");
        }
    }
    if gateway_up && bench_hold_acquired {
        rt.block_on(speed_safety::release_bench_hold(
            &gw_url,
            &gw_headers,
            &bench_task_id,
        ));
    }

    if !rows.is_empty() {
        match speed_store::open(&state_dir) {
            Ok(conn) => {
                for row in &rows {
                    if let Err(e) = speed_store::insert_speed_run(&conn, row) {
                        eprintln!(
                            "locaility bench speed: warning: cannot record {}: {e}",
                            row.model
                        );
                    }
                }
            }
            Err(e) => eprintln!("locaility bench speed: warning: cannot open speed store: {e}"),
        }
    }

    if opts.json_out {
        println!("{}", render_json(&rows, &skipped));
    } else {
        print!("{}", render_table(&rows, &skipped));
    }
    0
}

/// Run the served-mode batch against the live gateway.
#[allow(clippy::too_many_arguments)]
async fn run_served_batch(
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

#[cfg(test)]
#[path = "speed_tests.rs"]
mod tests;
