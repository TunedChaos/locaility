// gateway/src/bench/speed.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `locaility bench speed`: throughput benchmark CLI (issue #85).
//!
//! Milestone 2 implements raw mode (`llama-bench --offline`) with table and
//! JSON output and persistence in `speed_benchmarks`. Milestone 3 adds served
//! mode and switches the default mode to `both`.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::bench::speed_raw;
use crate::bench::speed_safety;
use crate::bench::speed_served;
use crate::bench::speed_store::{self, SpeedBenchRow};
use crate::cli_use;
use crate::clock;
use crate::config::{Config, ModelSpec};
use crate::runtime::hf_hub_dir;
use crate::state::build_backend_client;

/// Parsed `locaility bench speed` options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeedOpts {
    pub models: Vec<String>,
    pub mode: String,
    pub repeats: u32,
    pub pp: u32,
    pub tg: u32,
    /// Allow running outside the configured overnight window (wired in M4).
    pub now: bool,
    /// Print the plan without executing benchmarks.
    pub dry_run: bool,
    /// Emit JSON instead of the human table.
    pub json_out: bool,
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
        mode: "both".to_string(),
        repeats: 5,
        pp: 512,
        tg: 128,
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
            "--mode" => opts.mode = next_val(&mut i, inline, k)?,
            "--repeats" => {
                let v = next_val(&mut i, inline, k)?;
                opts.repeats = v.parse::<u32>().unwrap_or(0);
            }
            "--pp" => {
                let v = next_val(&mut i, inline, k)?;
                opts.pp = v.parse::<u32>().unwrap_or(0);
            }
            "--tg" => {
                let v = next_val(&mut i, inline, k)?;
                opts.tg = v.parse::<u32>().unwrap_or(0);
            }
            other if other.starts_with('-') => {
                eprintln!("locaility bench speed: unknown option '{other}'");
                return Err(2);
            }
            _ => opts.models.push(argv[i].clone()),
        }
        i += 1;
    }
    if opts.repeats < 1 {
        eprintln!("locaility bench speed: --repeats must be at least 1");
        return Err(2);
    }
    if opts.pp < 1 {
        eprintln!("locaility bench speed: --pp must be at least 1");
        return Err(2);
    }
    if opts.tg < 1 {
        eprintln!("locaility bench speed: --tg must be at least 1");
        return Err(2);
    }
    match opts.mode.as_str() {
        "raw" | "served" | "both" => {}
        other => {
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

/// Render the spec table for measured rows plus skip notes.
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

/// Injectable raw benchmark command runner for tests.
pub type RawRunner<'a> = dyn FnMut(&Path, &[String]) -> Result<String, String> + 'a;

/// Run the raw batch with an injectable runner (used by unit tests).
pub fn run_raw_batch(
    cfg: &Config,
    opts: &SpeedOpts,
    selected: &[(String, &ModelSpec)],
    hub_dir: &Path,
    measured_at: &str,
    runner: &mut RawRunner<'_>,
) -> (Vec<SpeedBenchRow>, Vec<Value>) {
    let mut rows = Vec::new();
    let mut skipped = Vec::new();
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
        let output = match runner(&resolved.path, &argv) {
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
        rows.push(speed_raw::build_speed_row(
            name,
            measured_at,
            &resolved,
            &metrics,
            ctx,
            cfg.profile.clone(),
            &settings,
            None,
        ));
    }
    (rows, skipped)
}

/// Entry point for `locaility bench speed ...`.
pub fn cmd_bench_speed(argv: &[String], state_dir: PathBuf) -> i32 {
    if argv.first().map(String::as_str) == Some("show") {
        return crate::bench::speed_export::cmd_show(&argv[1..], &state_dir);
    }
    if argv.first().map(String::as_str) == Some("export") {
        return crate::bench::speed_export::cmd_export(&argv[1..], &state_dir);
    }
    let opts = match parse_args(argv) {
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
    let selected = match select_models(&cfg, &opts.models) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("locaility bench speed: {e}");
            return 2;
        }
    };
    let scfg = &cfg.bench.speed;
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
        let win = speed_safety::check_window(&scfg.window_start, &scfg.window_end, opts.now);
        println!(
            "bench speed dry-run (mode={}, repeats={}, pp={}, tg={}, nice={}, window={}..{}, {} model(s)):",
            opts.mode,
            opts.repeats,
            opts.pp,
            opts.tg,
            scfg.nice,
            scfg.window_start,
            scfg.window_end,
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

    if crate::setup::enforce::pref_str(&state_dir, "heavy_gpu") == "anytime" {
        // preferences.heavy_gpu=anytime lifts the quiet-hours window.
    } else if let Err(reason) = crate::setup::enforce::check_heavy(
        &state_dir,
        "bench speed",
        opts.now,
        crate::setup::enforce::local_minute_of_day(),
    ) {
        eprintln!("locaility bench speed: {reason}");
        return 2;
    } else if let Err(reason) =
        speed_safety::check_window(&scfg.window_start, &scfg.window_end, opts.now)
    {
        eprintln!("locaility bench speed: {reason}");
        return 2;
    }

    let measured_at = clock::utc_now_iso();
    let wants_raw = opts.mode == "raw" || opts.mode == "both";
    let wants_served = opts.mode == "served" || opts.mode == "both";
    let mut rows = Vec::new();
    let mut skipped = Vec::new();

    let gateway_up = rt.block_on(cli_use::gateway_is_up(&cfg));
    let gw_url = cli_use::gateway_url(&cfg);
    let gw_headers = cli_use::admin_headers(&cfg);
    let mut saved_local_slots = Vec::new();
    if gateway_up {
        if let Err(reason) = rt.block_on(speed_safety::wait_until_idle(
            &gw_url,
            &gw_headers,
            scfg.busy_timeout_s,
        )) {
            eprintln!("locaility bench speed: {reason}");
            return 1;
        }
        if let Ok((_, slots_json)) = rt.block_on(crate::http_client::get_json(
            &format!("{}/admin/slots", gw_url.trim_end_matches('/')),
            &gw_headers,
            10.0,
        )) {
            saved_local_slots = speed_safety::snapshot_local_loaded_slots(&slots_json);
        }
    }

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
                    let (r, s) = run_raw_batch(
                        &cfg,
                        &opts,
                        &selected,
                        &hub_dir,
                        &measured_at,
                        &mut |_path, argv| {
                            speed_safety::exec_llama_bench_niced(&bench_bin, argv, nice)
                        },
                    );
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
        let (r, s) = rt.block_on(run_served_batch(&cfg, &opts, &selected, &measured_at));
        rows.extend(r);
        skipped.extend(s);
    }

    if gateway_up && !saved_local_slots.is_empty() {
        let cur_slots = rt
            .block_on(crate::http_client::get_json(
                &format!("{}/admin/slots", gw_url.trim_end_matches('/')),
                &gw_headers,
                10.0,
            ))
            .map(|(_, v)| v)
            .unwrap_or(Value::Null);
        for w in rt.block_on(speed_safety::restore_local_slots(
            &gw_url,
            &gw_headers,
            &saved_local_slots,
            &cur_slots,
        )) {
            eprintln!("locaility bench speed: warning: {w}");
        }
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
async fn run_served_batch(
    cfg: &Config,
    opts: &SpeedOpts,
    selected: &[(String, &ModelSpec)],
    measured_at: &str,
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
    let headers: Vec<(String, String)> = cli_use::admin_headers(cfg)
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    let client = build_backend_client();
    for (name, spec) in selected {
        match speed_served::measure_model_served(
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
        )
        .await
        {
            Ok(row) => rows.push(row),
            Err(reason) => {
                skipped.push(json!({"model": name, "mode": "served", "reason": reason}));
            }
        }
    }
    (rows, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parse_defaults_and_flags() {
        let d = parse_args(&[]).unwrap();
        assert_eq!(d.mode, "both");
        assert_eq!(d.repeats, 5);
        assert_eq!(d.pp, 512);
        assert_eq!(d.tg, 128);
        assert!(!d.now);
        assert!(!d.dry_run);
        assert!(!d.json_out);

        let o = parse_args(&args(&[
            "qwen4",
            "--mode=raw",
            "--repeats",
            "3",
            "--pp=256",
            "--tg",
            "64",
            "--now",
            "--dry-run",
            "--json",
        ]))
        .unwrap();
        assert_eq!(o.models, vec!["qwen4"]);
        assert_eq!(o.repeats, 3);
        assert_eq!(o.pp, 256);
        assert_eq!(o.tg, 64);
        assert!(o.now);
        assert!(o.dry_run);
        assert!(o.json_out);
    }

    #[test]
    fn parse_rejects_bad_flags() {
        assert_eq!(parse_args(&args(&["--help"])), Err(0));
        assert_eq!(
            parse_args(&args(&["--mode", "served"])).unwrap().mode,
            "served"
        );
        assert_eq!(parse_args(&args(&["--mode", "both"])).unwrap().mode, "both");
        assert_eq!(parse_args(&args(&["--mode", "invalid"])), Err(2));
        assert_eq!(parse_args(&args(&["--repeats", "0"])), Err(2));
        assert_eq!(parse_args(&args(&["--nope"])), Err(2));
    }

    #[test]
    fn batch_isolates_failures_and_renders_output() {
        let dir = crate::kit::test_env::unique_temp_dir("locaility-speed-batch");
        let gguf = dir.join("qwen4-IQ4_XS.gguf");
        std::fs::write(&gguf, b"gguf-bytes").unwrap();
        let mut models = BTreeMap::new();
        models.insert(
            "qwen4".to_string(),
            ModelSpec {
                source: Some(gguf.to_string_lossy().into_owned()),
                context: Some(131072),
                ..Default::default()
            },
        );
        models.insert(
            "missing".to_string(),
            ModelSpec {
                source: Some("org/missing:Q4_K_M".to_string()),
                ..Default::default()
            },
        );
        let cfg = Config {
            models,
            profile: Some("llamacpp-single".to_string()),
            ..Default::default()
        };
        let opts = parse_args(&args(&["--mode", "raw"])).unwrap();
        let selected = select_models(&cfg, &[]).unwrap();
        let fake_json = json!([
            {
                "build_number": 13146,
                "backends": "Vulkan",
                "gpu_info": "Generic RDNA3 GPU",
                "model_type": "qwen4 35B-A3B IQ4_XS",
                "model_filename": "qwen4-IQ4_XS.gguf",
                "n_prompt": 512,
                "n_gen": 0,
                "avg_ts": 2899.1
            },
            {
                "build_number": 13146,
                "backends": "Vulkan",
                "gpu_info": "Generic RDNA3 GPU",
                "model_type": "qwen4 35B-A3B IQ4_XS",
                "model_filename": "qwen4-IQ4_XS.gguf",
                "n_prompt": 0,
                "n_gen": 128,
                "avg_ts": 128.7,
                "stddev_ts": 0.19
            }
        ])
        .to_string();

        let (rows, skipped) = run_raw_batch(
            &cfg,
            &opts,
            &selected,
            &dir,
            "2026-12-26T07:32:00Z",
            &mut |_p, _a| Ok(fake_json.clone()),
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(skipped.len(), 1);
        let table = render_table(&rows, &skipped);
        assert!(table.contains("raw"));
        assert!(table.contains("qwen4"));
        assert!(table.contains("MoE"));
        assert!(table.contains("128.7"));
        assert!(table.contains("skipped missing"));

        let out_json: Value = serde_json::from_str(&render_json(&rows, &skipped)).unwrap();
        assert_eq!(out_json["schema"], 1);
        assert_eq!(out_json["results"][0]["model"], "qwen4");
        assert_eq!(out_json["results"][0]["hardware"]["gpu_class"], "RDNA3");
        assert_eq!(out_json["skipped"][0]["model"], "missing");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
