// gateway/src/bench/mod.rs
//! Built-in hardware challenger benchmarks (`locaility bench`). Runs the
//! same deterministic suite against two configured models through the
//! running gateway, scores each with a strict verifier, records the run in
//! the benchmarks table, and applies the strict win rule: the challenger
//! only takes a role when its pass rate is strictly higher, or equal with
//! at least 10 percent higher throughput. With --promote a winning
//! challenger is written into config.json and the gateway is reloaded.

pub mod ab;
pub mod auto_probe;
pub mod auto_probe_facets;
pub mod calibrate;
pub mod calibrate_fleet;
pub mod calibrate_record;
pub mod charts;
mod charts_pareto;
pub mod charts_svg;
pub mod cloud;
mod cloud_args;
mod cloud_energy;
mod cloud_http;
mod cloud_profiles;
mod cloud_providers;
mod cloud_providers_alt;
mod cloud_selftest;
pub mod energy_window;
#[cfg(test)]
mod energy_window_tests;
pub mod ladder;
pub mod media_probe;
pub mod media_probe_3d_video;
mod promote;
mod report;
mod speed;
pub mod speed_export;
mod speed_parse;
mod speed_raw;
mod speed_render;
pub(crate) mod speed_safety;
mod speed_served;
pub mod speed_store;
pub mod store;
mod stream;
pub mod submit;
pub mod submit_scrub;
pub mod submit_suites;
mod suites;
pub mod task_verify;
pub mod trial;
mod verify;

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::bench::promote::{promote_role, stats_note};
use crate::bench::report::{aggregate, render_human, render_json, stats_json, Report};
use crate::bench::store::{insert_run, open as open_store, BenchRow};
use crate::bench::stream::{run_case, CaseResult};
use crate::bench::suites::{load_suites, BenchCase};
use crate::bench::verify::challenger_wins;
use crate::cli_kit::take_opt_val;
use crate::cli_use;
use crate::clock;
use crate::config::Config;
use crate::http_client;
use crate::state::build_backend_client;

const USAGE: &str = "locaility bench: benchmark a challenger model or measure model throughput.

  locaility bench INCUMBENT CHALLENGER --role ROLE [--suite PATH] [--promote] [--json]
  locaility bench -- speed CHALLENGER --role ROLE [--suite PATH] [--promote] [--json]
  locaility bench calibrate [--role ROLE] [--models M1,M2] [--nodes all|N1,N2] [--modes gpu,hybrid,cpu,nvme]
                            [--max-challengers 1..3] [--now] [--dry-run] [--json]
  locaility bench challenge [--role all|ROLE] [--cases N] [--quality-floor 0..1] [--full] [--promote] [--now] [--dry-run] [--json]
  locaility bench radar [--probe] [--json]
  locaility bench trial [--role ROLE] [--repo HF_REPO] [--cases 1..3] [--apply] [--yes] [--promote] [--keep-loser] [--json]
  locaility bench sync-priors [--file PATH] [--force] [--dry-run] [--json]
  locaility bench speed [MODEL...] [--mode raw|served|both] [--repeats N]
                        [--pp N] [--tg N] [--now] [--dry-run] [--json]
  locaility bench ab [--mode local|cloud] [--model M] [--tasks PATH] [--out PATH]
  locaility bench cloud (--self-test | --arm local|cloud|hybrid --provider P --model M [options])
  locaility bench charts [--in PATH] [--out-dir DIR] [--svg-only]
  locaility bench submit <REPORT_JSON> [--model MODEL] [--dry-run] [--no-pr] [--out PATH]

  --role ROLE      bench role: triage, code, writing, or reasoning
  --suite PATH     use a custom suite file instead of rules/bench_suites.json
  --promote        when the challenger wins, move the role to it in config.json
  --json           print the full result as JSON

Each case is streamed at temperature 0 through the local gateway. The
challenger wins only on a strictly higher pass rate, or an equal pass rate
with at least 10 percent higher tok/s. Every run is recorded in the
benchmarks table of <state-dir>/locaility.db. `speed` is reserved for
throughput benchmarks; use `--` before model names when the incumbent is
literally named `speed`.";

/// Parsed command line for one bench invocation.
struct Opts {
    incumbent: String,
    challenger: String,
    role: String,
    suite: Option<PathBuf>,
    promote: bool,
    json_out: bool,
}

/// Parse `bench` arguments. Two positional model names, one --role, and
/// optional --suite/--promote/--json. Usage errors are plain strings.
fn parse_args(argv: &[String]) -> Result<Opts, String> {
    let mut positional: Vec<String> = Vec::new();
    let mut role: Option<String> = None;
    let mut suite: Option<PathBuf> = None;
    let mut promote = false;
    let mut json_out = false;
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--role" => role = Some(take_opt_val(argv, &mut i, inline, k)?),
            "--suite" => {
                let v = take_opt_val(argv, &mut i, inline, k)?;
                if v.trim().is_empty() {
                    return Err("--suite needs a non-empty path".to_string());
                }
                suite = Some(PathBuf::from(v));
            }
            "--promote" => promote = true,
            "--json" => json_out = true,
            other if other.starts_with('-') => return Err(format!("unknown option {other}")),
            _ => positional.push(argv[i].clone()),
        }
        i += 1;
    }
    if positional.len() != 2 {
        return Err(format!(
            "bench needs exactly two model names (incumbent challenger), got {}",
            positional.len()
        ));
    }
    let role = role
        .filter(|r| !r.trim().is_empty())
        .ok_or_else(|| "--role is required".to_string())?;
    Ok(Opts {
        incumbent: positional[0].clone(),
        challenger: positional[1].clone(),
        role,
        suite,
        promote,
        json_out,
    })
}

/// Entry point from `locaility bench ...`. Returns the process exit code.
pub fn cmd_bench(argv: Vec<String>, state_dir: PathBuf) -> i32 {
    if argv.first().map(String::as_str) == Some("calibrate") {
        return calibrate::cmd_bench_calibrate(&argv[1..], state_dir);
    }
    if argv.first().map(String::as_str) == Some("challenge") {
        return ladder::cmd_bench_challenge(&argv[1..], state_dir);
    }
    if argv.first().map(String::as_str) == Some("radar") {
        return auto_probe::cmd_bench_radar(&argv[1..], state_dir);
    }
    if argv.first().map(String::as_str) == Some("trial") {
        return trial::cmd_bench_trial(&argv[1..], state_dir);
    }
    if argv.first().map(String::as_str) == Some("sync-priors") {
        return crate::scorecard::community_priors::cmd_bench_sync_priors(&argv[1..], state_dir);
    }
    if argv.first().map(String::as_str) == Some("speed") {
        return speed::cmd_bench_speed(&argv[1..], state_dir);
    }
    if argv.first().map(String::as_str) == Some("ab") {
        return ab::cmd_bench_ab(&argv[1..], state_dir);
    }
    if argv.first().map(String::as_str) == Some("cloud") {
        return cloud::cmd_bench_cloud(&argv[1..], state_dir);
    }
    if argv.first().map(String::as_str) == Some("charts") {
        return charts::cmd_bench_charts(&argv[1..], state_dir);
    }
    if argv.first().map(String::as_str) == Some("submit") {
        return submit::cmd_bench_submit(&argv[1..], state_dir);
    }
    let challenger_argv = if argv.first().map(String::as_str) == Some("--") {
        &argv[1..]
    } else {
        &argv[..]
    };
    if challenger_argv.is_empty()
        || challenger_argv
            .iter()
            .any(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        println!("{USAGE}");
        return 0;
    }
    let opts = match parse_args(challenger_argv) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("locaility: {e}\n\n{USAGE}");
            return 2;
        }
    };
    let cfg_path = state_dir.join("config.json");
    let cfg = match Config::load(&cfg_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("locaility: cannot load {}: {e}", cfg_path.display());
            return 1;
        }
    };
    for name in [&opts.incumbent, &opts.challenger] {
        if !cfg.models.contains_key(name) {
            eprintln!("locaility: model '{name}' is not in {}", cfg_path.display());
            return 2;
        }
    }
    let suites = match load_suites(&state_dir, opts.suite.as_deref()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    let cases = match suites.cases_for(&opts.role) {
        Ok(c) => c.clone(),
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("locaility: runtime error: {e}");
            return 1;
        }
    };
    rt.block_on(run_bench(&opts, &state_dir, &cfg, cases))
}

/// Run every case for the incumbent, then for the challenger (so each model
/// loads once), score, store, optionally promote, and print the result.
async fn run_bench(opts: &Opts, state_dir: &Path, cfg: &Config, cases: Vec<BenchCase>) -> i32 {
    let gateway = cli_use::gateway_url(cfg);
    if !cli_use::gateway_is_up(cfg).await {
        eprintln!("locaility: gateway is not reachable at {gateway}; start it with: llm-use up");
        return 1;
    }
    let client = build_backend_client();
    let quiet = opts.json_out;
    let admin_hdrs = cli_use::admin_headers(cfg);
    let inc_node = energy_window::resolve_target_node(cfg, &opts.incumbent);
    let (inc_tare, inc_rate) =
        energy_window::measure_http_idle_tare(&gateway, &admin_hdrs, &inc_node, 4).await;
    let inc_pwin =
        energy_window::HttpPowerWindow::start(&gateway, &admin_hdrs, &inc_node, inc_tare, inc_rate)
            .await;

    let mut inc_results = Vec::with_capacity(cases.len());
    for (n, case) in cases.iter().enumerate() {
        let res = run_case(&client, &gateway, &opts.incumbent, case).await;
        if !quiet {
            println!(
                "  {}/{} {} {}: {}",
                n + 1,
                cases.len(),
                opts.incumbent,
                res.case_id,
                if res.passed { "pass" } else { "fail" }
            );
        }
        inc_results.push(res);
    }
    let inc_stats = aggregate(&inc_results);
    let inc_energy = inc_pwin
        .finish(inc_stats.total_tokens)
        .await
        .and_then(|e| serde_json::to_value(e).ok());

    let ch_node = energy_window::resolve_target_node(cfg, &opts.challenger);
    let (ch_tare, ch_rate) = if ch_node == inc_node {
        (inc_tare, inc_rate)
    } else {
        energy_window::measure_http_idle_tare(&gateway, &admin_hdrs, &ch_node, 4).await
    };
    let ch_pwin =
        energy_window::HttpPowerWindow::start(&gateway, &admin_hdrs, &ch_node, ch_tare, ch_rate)
            .await;

    let mut ch_results = Vec::with_capacity(cases.len());
    for (n, case) in cases.iter().enumerate() {
        let res = run_case(&client, &gateway, &opts.challenger, case).await;
        if !quiet {
            println!(
                "  {}/{} {} {}: {}",
                n + 1,
                cases.len(),
                opts.challenger,
                res.case_id,
                if res.passed { "pass" } else { "fail" }
            );
        }
        ch_results.push(res);
    }

    let ch_stats = aggregate(&ch_results);
    let ch_energy = ch_pwin
        .finish(ch_stats.total_tokens)
        .await
        .and_then(|e| serde_json::to_value(e).ok());
    let challenger_won = challenger_wins(
        inc_stats.pass_rate,
        ch_stats.pass_rate,
        inc_stats.tok_s,
        ch_stats.tok_s,
    );
    let winner = if challenger_won {
        "challenger"
    } else {
        "incumbent"
    };

    // Record the run before any promotion so the table always has history.
    let mut details = json!({
        "gateway": gateway,
        "incumbent_stats": stats_json(&inc_stats),
        "challenger_stats": stats_json(&ch_stats),
        "cases": {
            "incumbent": inc_results.iter().map(CaseResult::to_json).collect::<Vec<_>>(),
            "challenger": ch_results.iter().map(CaseResult::to_json).collect::<Vec<_>>(),
        },
    });
    if let Some(ref ie) = inc_energy {
        details["incumbent_energy"] = ie.clone();
    }
    if let Some(ref ce) = ch_energy {
        details["challenger_energy"] = ce.clone();
    }
    let row = BenchRow {
        ts: clock::utc_now_iso(),
        role: opts.role.clone(),
        incumbent: opts.incumbent.clone(),
        challenger: opts.challenger.clone(),
        incumbent_pass_rate: inc_stats.pass_rate,
        challenger_pass_rate: ch_stats.pass_rate,
        incumbent_tok_s: inc_stats.tok_s,
        challenger_tok_s: ch_stats.tok_s,
        incumbent_ttft_ms: inc_stats.avg_ttft_ms,
        challenger_ttft_ms: ch_stats.avg_ttft_ms,
        winner: winner.to_string(),
        promoted: false,
        details,
    };
    match open_store(state_dir).and_then(|conn| insert_run(&conn, &row)) {
        Ok(id) => {
            if !quiet {
                println!("recorded benchmark run #{id}");
            }
        }
        Err(e) => eprintln!("locaility: warning: cannot record run: {e}"),
    }
    let bench_tier = calibrate::role_to_tier(&opts.role);
    let hw_fp = crate::scorecard::fingerprint::local_hardware_fingerprint(cfg, &[]);
    calibrate::record_bench_cases_with_role(
        state_dir,
        cfg,
        &crate::scorecard::ScorecardKey::new(&inc_node, &hw_fp, &opts.incumbent, bench_tier),
        Some(&opts.role),
        &inc_results,
        inc_energy.as_ref(),
    );
    calibrate::record_bench_cases_with_role(
        state_dir,
        cfg,
        &crate::scorecard::ScorecardKey::new(&ch_node, &hw_fp, &opts.challenger, bench_tier),
        Some(&opts.role),
        &ch_results,
        ch_energy.as_ref(),
    );

    let mut promoted = false;
    if opts.promote {
        if challenger_won {
            let note = stats_note(
                inc_stats.pass_rate,
                ch_stats.pass_rate,
                inc_stats.tok_s,
                ch_stats.tok_s,
            );
            match promote_role(
                state_dir,
                &opts.role,
                &opts.incumbent,
                &opts.challenger,
                &note,
            ) {
                Ok(res) => {
                    promoted = true;
                    if let Some(backup) = &res.backup {
                        if !quiet {
                            println!("backed up config to {}", backup.display());
                        }
                    }
                    match &res.harness_synced {
                        Some(id) if !quiet => println!("re-synced harness {id}"),
                        _ => {}
                    }
                    if let Some(err) = &res.harness_error {
                        eprintln!("locaility: warning: harness sync: {err}");
                    }
                    reload_gateway(&gateway, cfg).await;
                }
                Err(e) => eprintln!("locaility: promote failed: {e}"),
            }
        } else {
            eprintln!("locaility: --promote ignored: the incumbent keeps the role");
        }
    }

    let report = Report {
        role: &opts.role,
        incumbent: &opts.incumbent,
        challenger: &opts.challenger,
        winner,
        promoted,
        inc_stats,
        ch_stats,
        inc_results: &inc_results,
        ch_results: &ch_results,
        inc_energy,
        ch_energy,
    };
    if opts.json_out {
        println!("{}", render_json(&report));
    } else {
        println!("{}", render_human(&report));
    }
    0
}

/// Best-effort gateway reload after promotion so the new roles take effect
/// without restarting the service.
async fn reload_gateway(gateway: &str, cfg: &Config) {
    let url = format!("{}/admin/reload", gateway.trim_end_matches('/'));
    match http_client::post_json(&url, &cli_use::admin_headers(cfg), &json!({}), 5.0).await {
        Ok((status, _)) if (200..300).contains(&status) => {}
        Ok((status, _)) => {
            eprintln!("locaility: warning: /admin/reload returned HTTP {status}")
        }
        Err(e) => eprintln!("locaility: warning: /admin/reload failed: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parse_args_full_command() {
        let o = parse_args(&args(&[
            "qwen4",
            "qwen3-coder",
            "--role",
            "code",
            "--promote",
            "--json",
        ]))
        .unwrap();
        assert_eq!(o.incumbent, "qwen4");
        assert_eq!(o.challenger, "qwen3-coder");
        assert_eq!(o.role, "code");
        assert!(o.promote);
        assert!(o.json_out);
        assert!(o.suite.is_none());
    }

    #[test]
    fn parse_args_inline_and_suite() {
        let o = parse_args(&args(&["a", "b", "--role=triage", "--suite=/tmp/s.json"])).unwrap();
        assert_eq!(o.role, "triage");
        assert_eq!(o.suite.unwrap(), PathBuf::from("/tmp/s.json"));
        assert!(!o.promote);
        assert!(!o.json_out);
    }

    #[test]
    fn parse_args_rejects_bad_shapes() {
        assert!(parse_args(&args(&["only-one", "--role", "code"])).is_err());
        assert!(parse_args(&args(&["a", "b", "c", "--role", "code"])).is_err());
        assert!(parse_args(&args(&["a", "b"])).is_err());
        assert!(parse_args(&args(&["a", "b", "--role", "  "])).is_err());
        assert!(parse_args(&args(&["a", "b", "--role"])).is_err());
        assert!(parse_args(&args(&["a", "b", "--nope"])).is_err());
    }

    #[test]
    fn help_exits_zero_without_touching_config() {
        let dir = std::env::temp_dir().join("locaility-bench-help-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(cmd_bench(vec![], dir.clone()), 0);
        assert_eq!(cmd_bench(args(&["--help"]), dir.clone()), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn usage_documents_the_win_rule() {
        assert!(USAGE.contains("strictly higher pass rate"));
        assert!(USAGE.contains("10 percent"));
        assert!(USAGE.contains("locaility bench speed"));
        assert!(USAGE.contains("-- speed CHALLENGER"));
    }

    #[test]
    fn double_dash_escape_reaches_challenger_for_speed_incumbent() {
        let dir = crate::kit::test_env::unique_temp_dir("locaility-bench-dashdash");
        // Missing config proves we bypassed the speed subcommand and entered challenger validation.
        let rc = cmd_bench(
            args(&["--", "speed", "qwen3-coder", "--role", "code"]),
            dir.clone(),
        );
        assert_eq!(rc, 1);
        let help_rc = cmd_bench(args(&["speed", "--help"]), dir.clone());
        assert_eq!(help_rc, 0);
        let bad_rc = cmd_bench(args(&["speed", "--nope"]), dir.clone());
        assert_eq!(bad_rc, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bench_ab_cloud_and_charts_subcommands_dispatch_and_run_selftest() {
        let dir = crate::kit::test_env::unique_temp_dir("locaility-bench-subcmds");
        assert_eq!(cmd_bench(args(&["ab", "--help"]), dir.clone()), 0);
        assert_eq!(cmd_bench(args(&["ab", "--bogus"]), dir.clone()), 2);
        assert_eq!(cmd_bench(args(&["cloud", "--help"]), dir.clone()), 0);
        assert_eq!(cmd_bench(args(&["cloud", "--self-test"]), dir.clone()), 0);
        assert_eq!(cmd_bench(args(&["charts", "--help"]), dir.clone()), 0);
        assert_eq!(cmd_bench(args(&["charts", "--bogus"]), dir.clone()), 2);
        let chart_in = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("docs/benchmarks/cloud-comparison-v0.11.json");
        let chart_out = dir.join("charts");
        assert_eq!(
            cmd_bench(
                args(&[
                    "charts",
                    "--in",
                    chart_in.to_str().unwrap(),
                    "--out-dir",
                    chart_out.to_str().unwrap(),
                    "--svg-only",
                ]),
                dir.clone()
            ),
            0
        );
        assert!(chart_out.join("bench-pareto-cost-quality.svg").is_file());
        assert!(chart_out.join("bench-routine-vs-hard.svg").is_file());
        assert!(chart_out.join("bench-latency-throughput.svg").is_file());
        assert!(chart_out.join("bench-token-thinking.svg").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bench_cloud_out_write_error_and_hybrid_ledger_and_unique_task_tag() {
        let dir = crate::kit::test_env::unique_temp_dir("locaility-bench-p2-fixes");
        let selftest_src = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/bench/cloud_selftest.rs"),
        )
        .unwrap();
        assert!(
            !selftest_src.contains("set_var") && !selftest_src.contains("remove_var"),
            "cloud_selftest.rs must not mutate process-wide env vars during multi-threaded tests"
        );

        // Unwritable --out parent (regular file instead of directory) must exit 1, not 0.
        let blocker_file = dir.join("not-a-dir");
        std::fs::write(&blocker_file, "file").unwrap();
        let bad_out = blocker_file.join("report.json");

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen_task_hdr = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let seen_release = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let seen_bg = std::sync::Arc::clone(&seen_task_hdr);
        let rel_bg = std::sync::Arc::clone(&seen_release);
        let srv = std::thread::spawn(move || {
            use std::io::{Read, Write};
            for _ in 0..8 {
                let Ok((mut s, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let req_line = req.lines().next().unwrap_or("");
                if req_line.contains("/admin/energy/sample") {
                    let _ = s.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                    );
                    continue;
                }
                if req_line.contains("/v1/chat/completions") {
                    for line in req.lines() {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.trim().eq_ignore_ascii_case("x-locaility-task") {
                                *seen_bg.lock().unwrap() = v.trim().to_string();
                            }
                        }
                    }
                    let body = "data: {\"choices\":[{\"delta\":{\"content\":\"## Added\\n- ok\\n\"}}],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":4}}\n\ndata: [DONE]\n\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes());
                    continue;
                }
                if req_line.contains("/admin/tasks/") {
                    *rel_bg.lock().unwrap() = req_line.to_string();
                    let _ = s.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                    );
                    break;
                }
                let _ = s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                );
            }
        });

        let rc = cmd_bench(
            args(&[
                "cloud",
                "--arm",
                "local",
                "--provider",
                "local",
                "--gateway-url",
                &format!("http://127.0.0.1:{port}"),
                "--model",
                "qwen4",
                "--suite",
                "routine",
                "--max-rounds",
                "1",
                "--task",
                "docs-changelog",
                "--out",
                bad_out.to_str().unwrap(),
            ]),
            dir.clone(),
        );
        let _ = srv.join();
        assert_eq!(rc, 1, "unwritable --out path must fail with exit 1");
        let task_hdr = seen_task_hdr.lock().unwrap().clone();
        assert!(
            task_hdr.starts_with("bench-")
                && task_hdr.ends_with("-docs-changelog")
                && task_hdr.len() > "bench--docs-changelog".len() + 6,
            "expected per-run bench-<run_id>-docs-changelog header (#158), got '{task_hdr}'"
        );
        let rel_line = seen_release.lock().unwrap().clone();
        assert!(
            rel_line.contains(&format!("/admin/tasks/{task_hdr}/release")),
            "expected release_local_task to use same per-run tag {task_hdr}, got '{rel_line}'"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
