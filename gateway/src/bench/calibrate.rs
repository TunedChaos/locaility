// gateway/src/bench/calibrate.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bootstrap scorecard calibration (`locaility bench calibrate`).
//!
//! Evaluates the baseline recommended model plus 1 to 3 hardware-eligible
//! installed challengers against a compact, deterministically verifiable task
//! set (`rules/bench_suites.json`), writing real pass/fail, latency, tok/s, and
//! measured Wh telemetry directly into `model_scorecards` with `is_seeded = true`.
//! Never downloads uninstalled challenger weights without user confirmation.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Value};

use crate::bench::energy_window;
use crate::bench::report::aggregate;
use crate::bench::speed_safety;
use crate::bench::stream::{build_bench_case_headers, run_case_with_headers, CaseResult};
use crate::bench::suites::{load_suites, BenchCase};
use crate::cli_kit::take_opt_val;
use crate::cli_use;
use crate::config::{Config, ModelSpec};
use crate::finder::actions::machine_state;
use crate::finder::challengers::{discover_challengers, ChallengerOpts};
use crate::reserve_gate;
use crate::runtime;
use crate::scorecard::fingerprint::local_hardware_fingerprint;
use crate::scorecard::store::{apply_task_outcome, open_readwrite};
use crate::scorecard::{ScorecardKey, TaskOutcome};
use crate::selector::{infer_tier, Tier};
use crate::state::build_backend_client;

const CALIBRATE_USAGE: &str =
    "locaility bench calibrate: bootstrap empirical scorecards on this node.

  locaility bench calibrate [--role ROLE] [--models M1,M2,...] [--max-challengers 1..3]
                            [--cases N] [--suite PATH] [--busy-timeout SECS]
                            [--now] [--dry-run] [--json]

Evaluates the baseline model plus 1 to 3 hardware-eligible installed challengers
against deterministic verification cases and seeds <state-dir>/locaility.db
`model_scorecards` (`is_seeded = true`). Uninstalled external challengers are
reported as dry-run suggestions only and are never downloaded automatically.";

#[derive(Debug, Clone)]
pub struct CalibrateOpts {
    pub role: String,
    pub models: Vec<String>,
    pub nodes: Vec<String>,
    pub modes: Vec<crate::config::ExecutionMode>,
    pub max_challengers: usize,
    pub max_cases: Option<usize>,
    pub suite: Option<PathBuf>,
    pub busy_timeout_s: u64,
    pub now: bool,
    pub dry_run: bool,
    pub json_out: bool,
}

impl Default for CalibrateOpts {
    fn default() -> Self {
        Self {
            role: "code".to_string(),
            models: Vec::new(),
            nodes: Vec::new(),
            modes: Vec::new(),
            max_challengers: 3,
            max_cases: None,
            suite: None,
            busy_timeout_s: 30,
            now: false,
            dry_run: false,
            json_out: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CalibratedModelSummary {
    pub model: String,
    pub node: String,
    pub task_tier: String,
    pub cases_run: usize,
    pub cases_passed: usize,
    pub pass_rate: f64,
    pub avg_latency_ms: f64,
    pub tok_s: f64,
    pub measured_wh: Option<f64>,
    pub is_seeded: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UninstalledSuggestion {
    pub name: String,
    pub source: String,
    pub hf_repo: Option<String>,
    pub download_gib: f64,
    pub est_memory_gib: f64,
    pub requires_user_confirmation: bool,
    pub dry_run_command: String,
}

pub fn role_to_tier(role: &str) -> Tier {
    match role.trim().to_ascii_lowercase().as_str() {
        "triage" | "small" | "fast" | "audio-stt" | "audio-tts" => Tier::Small,
        "writing" | "medium" | "prose" | "general" | "gui-control" | "vector-2d" | "analytics"
        | "accounting" | "vision-vqa" | "audio-speech" | "image-gen" => Tier::Medium,
        _ => Tier::Large,
    }
}

pub fn parse_calibrate_args(argv: &[String]) -> Result<CalibrateOpts, String> {
    let mut opts = CalibrateOpts::default();
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--role" => {
                let r = take_opt_val(argv, &mut i, inline, k)?;
                if r.trim().is_empty() {
                    return Err("--role requires a non-empty role name".to_string());
                }
                opts.role = r.trim().to_ascii_lowercase();
            }
            "--models" => {
                let raw = take_opt_val(argv, &mut i, inline, k)?;
                opts.models = raw
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            "--nodes" => {
                let raw = take_opt_val(argv, &mut i, inline, k)?;
                opts.nodes = raw
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            "--modes" => {
                let raw = take_opt_val(argv, &mut i, inline, k)?;
                opts.modes = crate::bench::calibrate_fleet::parse_modes_csv(&raw)?;
            }
            "--max-challengers" => {
                let s = take_opt_val(argv, &mut i, inline, k)?;
                let n: usize = s
                    .parse()
                    .ok()
                    .filter(|&v| (1..=3).contains(&v))
                    .ok_or_else(|| {
                        format!("--max-challengers must be between 1 and 3, got '{s}'")
                    })?;
                opts.max_challengers = n;
            }
            "--cases" => {
                let s = take_opt_val(argv, &mut i, inline, k)?;
                let n: usize = s
                    .parse()
                    .ok()
                    .filter(|&v| v > 0)
                    .ok_or_else(|| format!("--cases must be >= 1, got '{s}'"))?;
                opts.max_cases = Some(n);
            }
            "--suite" => {
                let s = take_opt_val(argv, &mut i, inline, k)?;
                if s.trim().is_empty() {
                    return Err("--suite requires a non-empty path".to_string());
                }
                opts.suite = Some(PathBuf::from(s));
            }
            "--busy-timeout" => {
                let s = take_opt_val(argv, &mut i, inline, k)?;
                opts.busy_timeout_s = s
                    .parse()
                    .map_err(|_| format!("invalid --busy-timeout '{s}'"))?;
            }
            "--now" => opts.now = true,
            "--dry-run" => opts.dry_run = true,
            "--json" => opts.json_out = true,
            other => return Err(format!("unknown calibrate option '{other}'")),
        }
        i += 1;
    }
    Ok(opts)
}

fn model_fits_any_slot(cfg: &Config, spec: &ModelSpec, fallback_budget_gib: f64) -> bool {
    if spec.bypasses_mem_cap(&cfg.runtime)
        || matches!(
            spec.effective_execution_mode(),
            crate::config::ExecutionMode::Hybrid
                | crate::config::ExecutionMode::Cpu
                | crate::config::ExecutionMode::Nvme
        )
    {
        return true;
    }
    let sz = spec.size_gib.unwrap_or(0.0);
    let need = if spec.memory_gib > 0.0 {
        spec.memory_gib
    } else if sz > 0.0 {
        sz
    } else {
        0.0
    };
    if need <= 0.0 {
        return true;
    }
    if cfg.slots.is_empty() {
        return fallback_budget_gib <= 0.0 || need <= fallback_budget_gib;
    }
    cfg.slots
        .iter()
        .any(|s| s.memory_gib <= 0.0 || need <= s.memory_gib)
}

fn model_matches_role(name: &str, spec: &ModelSpec, role: &str, tier: Tier) -> bool {
    let has_cap = spec.capabilities.iter().chain(spec.roles.iter()).any(|c| {
        c.eq_ignore_ascii_case(role) || (role == "code" && c.eq_ignore_ascii_case("coding"))
    });
    let has_facet = crate::bench::auto_probe_facets::bench_role_to_canonical_facet(role)
        .and_then(|f| crate::facets::FacetPath::parse(&f))
        .is_some_and(|fp| {
            crate::facets::facet_affinity_score(
                &fp,
                &crate::facets::effective_model_facets(name, spec),
            ) > 0.0
        });
    has_cap || has_facet || infer_tier(name, spec) == tier
}

/// True when `spec` is runtime- and modality-compatible with benchmark `role`.
pub(crate) fn model_eligible_for_bench_role(role: &str, name: &str, spec: &ModelSpec) -> bool {
    if !(spec.has_external_url() && spec.runtime.is_none())
        && !crate::bench::auto_probe_facets::runtime_matches_specialty_role(
            spec.runtime.as_deref(),
            role,
        )
    {
        return false;
    }
    let req_mods = crate::bench::auto_probe_facets::bench_role_required_modalities(role);
    let model_mods = crate::facets::effective_model_modalities(name, spec);
    crate::facets::model_satisfies_modalities(&model_mods, req_mods)
}

/// Select baseline + up to `max_challengers` hardware-eligible installed models.
pub fn pick_calibration_models(
    cfg: &Config,
    role: &str,
    explicit_models: &[String],
    max_challengers: usize,
    fallback_budget_gib: f64,
) -> Result<Vec<String>, String> {
    if !explicit_models.is_empty() {
        let mut out = Vec::new();
        for m in explicit_models {
            let Some(spec) = cfg.models.get(m) else {
                return Err(format!("model '{m}' is not configured in config.json"));
            };
            if !model_fits_any_slot(cfg, spec, fallback_budget_gib) {
                return Err(format!(
                    "model '{m}' ({:.1} GiB) exceeds configured slot memory budgets",
                    spec.memory_gib.max(spec.size_gib.unwrap_or(0.0))
                ));
            }
            if !out.contains(m) {
                out.push(m.clone());
            }
        }
        return Ok(out);
    }

    let tier = role_to_tier(role);
    let req_mods = crate::bench::auto_probe_facets::bench_role_required_modalities(role);
    let mut eligible: Vec<(bool, bool, String)> = Vec::new();
    for (name, spec) in &cfg.models {
        if !model_eligible_for_bench_role(role, name, spec) {
            continue;
        }
        if !model_fits_any_slot(cfg, spec, fallback_budget_gib) {
            continue;
        }
        // Static/URL-backed test models count as installed alongside downloaded GGUF files.
        let installed =
            cfg.runtime == "static" || spec.url.is_some() || runtime::is_downloaded(spec);
        if !installed {
            continue;
        }
        let is_default = cfg.default_model.as_deref() == Some(name.as_str());
        let role_match = model_matches_role(name, spec, role, tier);
        eligible.push((is_default, role_match, name.clone()));
    }
    eligible.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    let max_total = 1 + max_challengers.clamp(1, 3);
    Ok(eligible
        .into_iter()
        .take(max_total)
        .map(|(_, _, n)| n)
        .collect())
}

/// True when a benchmark case failed before generating any tokens due to an HTTP,
/// load, or hardware-capacity refusal rather than a model answer failure.
pub fn is_pre_inference_transport_error(r: &CaseResult) -> bool {
    !r.passed && r.error.is_some() && r.completion_tokens == 0
}

/// Record benchmark case outcomes into `model_scorecards` and, when `role` maps to
/// a canonical specialty facet, into `facet_scorecards` across its ancestor lineage.
pub fn record_bench_cases_with_role(
    state_dir: &Path,
    cfg: &Config,
    base_key: &ScorecardKey,
    role: Option<&str>,
    results: &[CaseResult],
    energy_json: Option<&Value>,
) {
    let evaluable: Vec<&CaseResult> = results
        .iter()
        .filter(|r| !is_pre_inference_transport_error(r))
        .collect();
    if evaluable.is_empty() {
        return;
    }
    let Ok(conn) = open_readwrite(state_dir) else {
        return;
    };
    let total_wh = energy_json
        .and_then(|e| {
            e.get("net_wh")
                .and_then(Value::as_f64)
                .or_else(|| e.get("total_wh").and_then(Value::as_f64))
        })
        .filter(|v| v.is_finite() && *v >= 0.0);
    let per_case_wh = total_wh.map(|w| w / (evaluable.len() as f64));
    let canonical_facet =
        role.and_then(crate::bench::auto_probe_facets::bench_role_to_canonical_facet);
    let skip_base_card = cfg
        .models
        .get(&base_key.model_id)
        .is_some_and(|s| crate::runtime::engines::is_dedicated_media_runtime(s.runtime.as_deref()));
    for r in evaluable {
        let latency_ms = (r.elapsed_ms > 0.0).then_some(r.elapsed_ms);
        let tok_s = (r.tok_s > 0.0).then_some(r.tok_s);
        if !skip_base_card {
            let _ = apply_task_outcome(
                &conn,
                &TaskOutcome {
                    key: base_key.clone(),
                    local_passed: r.passed,
                    cloud_reviews: 0,
                    escalated_to_cloud: false,
                    latency_ms,
                    tok_s,
                    measured_wh: per_case_wh,
                    is_bootstrap_seed: true,
                    prior_source: Some("bench_calibrate".to_string()),
                },
                &cfg.router,
            );
        }
        if let Some(ref facet) = canonical_facet {
            let _ = crate::scorecard::facet_store::record_facet_lineage_outcome(
                &conn,
                &base_key.node_id,
                &base_key.hardware_fingerprint,
                &base_key.model_id,
                Some(facet.as_str()),
                base_key.task_tier,
                r.passed,
                false,
                latency_ms,
                tok_s,
                per_case_wh,
                &cfg.router,
            );
        }
    }
}

/// Record specialty idle-probe case outcomes strictly into `facet_scorecards` so
/// cross-tier specialty probing updates Empirical-Bayes facet posteriors without
/// skewing out-of-tier `model_scorecards` escalation thresholds.
pub fn record_facet_only_cases(
    state_dir: &Path,
    cfg: &Config,
    base_key: &ScorecardKey,
    role_or_facet: &str,
    results: &[CaseResult],
) {
    let evaluable: Vec<&CaseResult> = results
        .iter()
        .filter(|r| !is_pre_inference_transport_error(r))
        .collect();
    if evaluable.is_empty() {
        return;
    }
    let Some(facet) = crate::bench::auto_probe_facets::bench_role_to_canonical_facet(role_or_facet)
    else {
        return;
    };
    let Ok(conn) = open_readwrite(state_dir) else {
        return;
    };
    for r in evaluable {
        let latency_ms = (r.elapsed_ms > 0.0).then_some(r.elapsed_ms);
        let tok_s = (r.tok_s > 0.0).then_some(r.tok_s);
        let _ = crate::scorecard::facet_store::record_facet_lineage_outcome(
            &conn,
            &base_key.node_id,
            &base_key.hardware_fingerprint,
            &base_key.model_id,
            Some(facet.as_str()),
            base_key.task_tier,
            r.passed,
            false,
            latency_ms,
            tok_s,
            None,
            &cfg.router,
        );
    }
}

pub fn cmd_bench_calibrate(argv: &[String], state_dir: PathBuf) -> i32 {
    if argv
        .iter()
        .any(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        println!("{CALIBRATE_USAGE}");
        return 0;
    }
    let opts = match parse_calibrate_args(argv) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("locaility: {e}\n\n{CALIBRATE_USAGE}");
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
    let suites = match load_suites(&state_dir, opts.suite.as_deref()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    let mut cases = match suites.cases_for(&opts.role) {
        Ok(c) => c.clone(),
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    if let Some(limit) = opts.max_cases {
        cases.truncate(limit);
    }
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
    rt.block_on(run_calibrate(&opts, &state_dir, &cfg, cases))
}

async fn collect_uninstalled_suggestions(
    opts: &CalibrateOpts,
    state_dir: &Path,
) -> Vec<UninstalledSuggestion> {
    let ch_opts = ChallengerOpts {
        role: Some(opts.role.clone()),
        source: "leaderboard".to_string(),
        node: None,
        limit: opts.max_challengers,
        max_gb: None,
        seed_priors: !opts.dry_run,
    };
    let Ok(rep) = discover_challengers(&ch_opts, state_dir).await else {
        return Vec::new();
    };
    rep.roles
        .into_iter()
        .flat_map(|r| r.candidates)
        .filter(|c| c.fits_memory && c.fits_disk && !c.already_installed)
        .take(opts.max_challengers)
        .map(|c| UninstalledSuggestion {
            name: c.name,
            source: c.source,
            hf_repo: c.hf_repo,
            download_gib: c.download_gib,
            est_memory_gib: c.est_memory_gib,
            requires_user_confirmation: true,
            dry_run_command: c.dry_run_command,
        })
        .collect()
}

async fn run_calibrate(
    opts: &CalibrateOpts,
    state_dir: &Path,
    cfg: &Config,
    cases: Vec<BenchCase>,
) -> i32 {
    let raw_cfg = crate::finder::actions::load_state_config(state_dir);
    let ms = machine_state(&raw_cfg, state_dir, None);
    let selected = match pick_calibration_models(
        cfg,
        &opts.role,
        &opts.models,
        opts.max_challengers,
        ms.memory_budget_gib,
    ) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    let suggestions = collect_uninstalled_suggestions(opts, state_dir).await;
    let tier = role_to_tier(&opts.role);
    let hw_fp = local_hardware_fingerprint(cfg, &[]);
    let fleet_matrix = (!opts.nodes.is_empty() || !opts.modes.is_empty()).then(|| {
        crate::bench::calibrate_fleet::build_calibration_matrix(
            cfg,
            state_dir,
            &opts.nodes,
            &selected,
            &opts.modes,
        )
    });

    if opts.dry_run {
        let mut payload = json!({
            "dry_run": true,
            "role": opts.role,
            "task_tier": tier.as_str(),
            "hardware_fingerprint": hw_fp,
            "selected_installed_models": selected,
            "cases": cases.iter().map(|c| &c.id).collect::<Vec<_>>(),
            "free_disk_gib": (ms.disk_free_gib * 10.0).round() / 10.0,
            "uninstalled_suggestions": suggestions,
        });
        if let Some(ref cells) = fleet_matrix {
            payload["fleet_matrix"] = json!(cells);
        }
        if opts.json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&payload).unwrap_or_default()
            );
        } else {
            println!(
                "calibrate dry-run (role={}, tier={}, models={}): {}",
                opts.role,
                tier.as_str(),
                selected.len(),
                selected.join(", ")
            );
            if let Some(ref cells) = fleet_matrix {
                let fitting = cells.iter().filter(|c| c.fits).count();
                println!(
                    "fleet matrix: {fitting}/{} fitting (node x model x mode) cells",
                    cells.len()
                );
            }
        }
        return 0;
    }

    if selected.is_empty() {
        eprintln!(
            "locaility: no installed hardware-eligible models found for role '{}'",
            opts.role
        );
        return 2;
    }
    if let Err(e) = speed_safety::effective_window_check(state_dir, &cfg.bench.speed, opts.now) {
        eprintln!("locaility: {e}");
        return 7;
    }
    if ms.download_running {
        eprintln!("locaility: download lock is active; deferring calibration");
        return 4;
    }
    if cfg.runtime != "static" || raw_cfg.get("resources").is_some() {
        let first_model = &selected[0];
        let need_gib = cfg
            .models
            .get(first_model)
            .map(|s| s.memory_gib.max(s.size_gib.unwrap_or(0.0)))
            .filter(|&v| v > 0.0);
        if let Err(e) = reserve_gate::acquire_for(
            state_dir,
            first_model,
            need_gib,
            opts.busy_timeout_s.max(1) as f64,
            "gpu",
        )
        .await
        {
            eprintln!("locaility: resource reserve gate blocked calibration: {e}");
            return 4;
        }
    }

    let gateway = cli_use::gateway_url(cfg);
    if !cli_use::gateway_is_up(cfg).await {
        eprintln!("locaility: gateway is not reachable at {gateway}; start it with: llm-use up");
        return 1;
    }
    let admin_hdrs = cli_use::admin_headers(cfg);
    let hold_id = format!("bench-calibrate-{}", std::process::id());
    let total_steps = (selected.len() * cases.len()) as u32 + 2;
    let held = match speed_safety::acquire_local_bench_hold(
        &gateway,
        &admin_hdrs,
        &hold_id,
        Some(total_steps),
        opts.busy_timeout_s,
    )
    .await
    {
        Ok(h) => h,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 4;
        }
    };

    let client = build_backend_client();
    let mut summaries = Vec::with_capacity(selected.len());
    for model in &selected {
        let node = energy_window::resolve_target_node(cfg, model);
        let case_hdrs = build_bench_case_headers(
            &admin_hdrs,
            held.then_some(hold_id.as_str()),
            Some(total_steps),
            Some(node.as_str()),
        );
        // Tag calibration samples as benchmark traffic so they never count as
        // agent retries or savings. The shared hold id is kept for the slot hold.
        let mut case_hdrs = case_hdrs;
        case_hdrs.retain(|(k, _)| !k.eq_ignore_ascii_case("X-LOCAILITY-Agent"));
        case_hdrs.push((
            "X-LOCAILITY-Agent".to_string(),
            crate::bench::speed_served::BENCH_AGENT.to_string(),
        ));
        let (tare, rate) =
            energy_window::measure_http_idle_tare(&gateway, &admin_hdrs, &node, 2).await;
        let pwin =
            energy_window::HttpPowerWindow::start(&gateway, &admin_hdrs, &node, tare, rate).await;
        let mut results = Vec::with_capacity(cases.len());
        for case in &cases {
            results.push(run_case_with_headers(&client, &gateway, &case_hdrs, model, case).await);
        }
        let stats = aggregate(&results);
        let energy_val = pwin
            .finish(stats.total_tokens)
            .await
            .and_then(|e| serde_json::to_value(e).ok());
        record_bench_cases_with_role(
            state_dir,
            cfg,
            &ScorecardKey::new(&node, &hw_fp, model, tier),
            Some(&opts.role),
            &results,
            energy_val.as_ref(),
        );
        let avg_latency_ms = if results.is_empty() {
            0.0
        } else {
            results.iter().map(|r| r.elapsed_ms).sum::<f64>() / (results.len() as f64)
        };
        let measured_wh = energy_val.as_ref().and_then(|e| {
            e.get("net_wh")
                .and_then(Value::as_f64)
                .or_else(|| e.get("total_wh").and_then(Value::as_f64))
        });
        summaries.push(CalibratedModelSummary {
            model: model.clone(),
            node,
            task_tier: tier.as_str().to_string(),
            cases_run: stats.total,
            cases_passed: stats.passed,
            pass_rate: stats.pass_rate,
            avg_latency_ms: (avg_latency_ms * 10.0).round() / 10.0,
            tok_s: (stats.tok_s * 10.0).round() / 10.0,
            measured_wh,
            is_seeded: true,
        });
    }
    if held {
        speed_safety::release_bench_hold(&gateway, &admin_hdrs, &hold_id).await;
    }

    let report = json!({
        "role": opts.role,
        "task_tier": tier.as_str(),
        "hardware_fingerprint": hw_fp,
        "calibrated": summaries,
        "uninstalled_suggestions": suggestions,
    });
    if opts.json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    } else {
        for s in &summaries {
            println!(
                "calibrated {:<22} tier={} pass={}/{} ({:.0}%) {:.1} tok/s {:.1} ms",
                s.model,
                s.task_tier,
                s.cases_passed,
                s.cases_run,
                s.pass_rate * 100.0,
                s.tok_s,
                s.avg_latency_ms
            );
        }
    }
    0
}

#[cfg(test)]
#[path = "calibrate_tests.rs"]
mod tests;
