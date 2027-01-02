// crates/locaility-domain/src/finder/commands.rs
//! Read-only `llm-find` CLI subcommands (`status`, `installed`, `caps`, `need`).

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Value};

use crate::cli_kit::take_opt_val;
use crate::finder::actions::{
    load_state_config, machine_state, normalized_models_map, MachineState,
};
use crate::finder::hf::{
    is_model_downloaded, load_catalog, model_caps, providers, resolve, tool_installed,
};
use crate::finder::hf_rank::{find_candidates, fit_flag, CandidateQuery, CandidateRow};
use crate::finder::{fmt_gib, FindError, GIB};

/// Format a float the way Python str() does: whole numbers keep a trailing .0.
fn py_float(x: f64) -> String {
    if x.is_finite() && x.fract() == 0.0 && x.abs() < 1e16 {
        format!("{x:.1}")
    } else {
        format!("{x}")
    }
}

/// Reject arguments a llm-find subcommand does not accept (exit 2), matching the
/// Python backup argparse behavior. A flag whose key (the part before '=') is not
/// in allowed_flags is an unknown option; a positional beyond max_positional is
/// unexpected. Messages carry no "llm-find:" prefix; the dispatcher adds it.
pub fn reject_unknown(
    argv: &[String],
    allowed_flags: &[&str],
    max_positional: usize,
) -> Result<(), FindError> {
    let mut positionals = 0;
    for a in argv {
        if a.starts_with('-') && a.len() > 1 {
            let key = a.split_once('=').map(|(k, _)| k).unwrap_or(a.as_str());
            if !allowed_flags.contains(&key) {
                return Err(FindError::new(format!("unknown option {key}"), 2));
            }
        } else {
            positionals += 1;
            if positionals > max_positional {
                return Err(FindError::new(format!("unexpected arg {a}"), 2));
            }
        }
    }
    Ok(())
}

pub fn cmd_status(argv: &[String], state_dir: &Path) -> Result<i32, FindError> {
    reject_unknown(argv, &["--json"], 0)?;
    let as_json = argv.iter().any(|a| a == "--json");
    let cfg = load_state_config(state_dir);
    let st = machine_state(&cfg, state_dir, None);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&st).unwrap_or_default());
        return Ok(0);
    }
    println!("HF hub:        {}", st.hub);
    println!("profile:       {}", st.profile);
    println!("memory budget: {} GiB", fmt_gib(st.memory_budget_gib));
    if let Some(pooled) = st.pooled_vram_budget_gib {
        println!(
            "pooled VRAM:   {} GiB ({})",
            fmt_gib(pooled),
            st.pooled_shard_nodes.join(" + ")
        );
    }
    println!(
        "free disk:     {} GiB (margin {} GiB -> usable {} GiB)",
        fmt_gib(st.disk_free_gib),
        fmt_gib(st.disk_margin_gib),
        fmt_gib(st.usable_disk_gib)
    );
    println!("free RAM:      {} GiB", fmt_gib(st.ram_free_gib));
    let s_list: Vec<String> = st
        .slots
        .iter()
        .map(|s| format!("{}({} GiB)", s.name, fmt_gib(s.memory_gib.unwrap_or(0.0))))
        .collect();
    println!("slots:         {}", s_list.join(", "));
    println!(
        "download:      {}",
        if st.download_running {
            "RUNNING"
        } else {
            "idle"
        }
    );
    println!(
        "time:          {}  (quiet hours {}: {})",
        st.local_time,
        st.quiet_hours,
        if st.inside_quiet { "inside" } else { "outside" }
    );
    Ok(0)
}

pub fn cmd_installed(argv: &[String], state_dir: &Path) -> Result<i32, FindError> {
    reject_unknown(argv, &["--json"], 0)?;
    let as_json = argv.iter().any(|a| a == "--json");
    let cfg = load_state_config(state_dir);
    let mut rows = Vec::new();
    for (name, m) in normalized_models_map(&cfg) {
        let caps: Vec<String> = model_caps(&m).into_iter().collect();
        rows.push(json!({
            "type": "model",
            "name": name,
            "installed": is_model_downloaded(&m),
            "source": m.get("source"),
            "context": m.get("context"),
            "memory_gib": m.get("memory_gib"),
            "capabilities": caps,
            "added_by": m.get("added_by"),
        }));
    }
    if let Some(tools) = cfg.get("tools").and_then(Value::as_object) {
        for (name, t) in tools {
            rows.push(json!({
                "type": "tool",
                "name": name,
                "installed": tool_installed(t),
                "model_repo": t.get("model_repo"),
                "venv": t.get("venv"),
                "size_gib": t.get("size_gib"),
                "capabilities": t.get("capabilities").cloned().unwrap_or_else(|| json!([])),
                "run": t.get("run").and_then(Value::as_str).unwrap_or(""),
                "added_by": t.get("added_by"),
            }));
        }
    }
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&rows).unwrap_or_default()
        );
        return Ok(0);
    }
    for r in &rows {
        let flag = if r["installed"].as_bool() == Some(true) {
            "yes"
        } else {
            "no"
        };
        let caps: Vec<&str> = r["capabilities"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if r["type"] == "model" {
            println!(
                "{:<20} [model] installed={:<3} ctx={} mem={}GiB caps={}",
                r["name"].as_str().unwrap_or(""),
                flag,
                r["context"],
                fmt_gib(r["memory_gib"].as_f64().unwrap_or(0.0)),
                caps.join(", ")
            );
        } else {
            println!(
                "{:<20} [tool]  installed={:<3} size={}GiB caps={}",
                r["name"].as_str().unwrap_or(""),
                flag,
                fmt_gib(r["size_gib"].as_f64().unwrap_or(0.0)),
                caps.join(", ")
            );
        }
    }
    Ok(0)
}

pub fn cmd_caps(argv: &[String], state_dir: &Path) -> Result<i32, FindError> {
    reject_unknown(argv, &["--json"], 0)?;
    let as_json = argv.iter().any(|a| a == "--json");
    let cfg = load_state_config(state_dir);
    let (caps, _) = load_catalog(state_dir)?;
    let mut out = Vec::new();
    for (name, spec) in &caps {
        let kws: Vec<String> = spec
            .get("keywords")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .take(4)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        out.push(json!({
            "name": name,
            "kind": spec.get("kind"),
            "pipeline": spec.get("pipeline"),
            "desc": spec.get("desc"),
            "keywords": kws,
            "covered_by": providers(name, &cfg),
        }));
    }
    if as_json {
        println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
        return Ok(0);
    }
    for r in &out {
        let cov: Vec<&str> = r["covered_by"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let cover_s = if cov.is_empty() {
            "NOT COVERED".to_string()
        } else {
            format!("COVERED by {}", cov.join(", "))
        };
        println!(
            "{:<20} [{}] {:<28} {cover_s}",
            r["name"].as_str().unwrap_or(""),
            r["kind"].as_str().unwrap_or(""),
            r["pipeline"].as_str().unwrap_or("")
        );
    }
    Ok(0)
}

/// Options for `need_report`, shared by `cmd_need` and the MCP `locaility_need` tool.
#[derive(Debug, Clone, Default)]
pub struct NeedOpts {
    pub max_gb: Option<f64>,
    pub all: bool,
    pub gated: bool,
}

/// The resolved capabilities, coverage, candidates, and machine budget for a `need` query.
#[derive(Debug, Clone, serde::Serialize)]
pub struct NeedReport {
    pub query: String,
    pub resolved: Vec<String>,
    pub covered: BTreeMap<String, Vec<String>>,
    pub candidates: BTreeMap<String, Vec<CandidateRow>>,
    pub budget: Value,
}

/// Resolve a workload description to capabilities and collect candidates for the
/// uncovered ones. Shared by the CLI `need` subcommand and MCP `locaility_need`.
pub fn need_report(
    words: &[String],
    opts: &NeedOpts,
    state_dir: &Path,
) -> Result<NeedReport, FindError> {
    let cfg = load_state_config(state_dir);
    let (caps, _) = load_catalog(state_dir)?;
    let st: MachineState = machine_state(&cfg, state_dir, opts.max_gb);
    let budget_gib = opts.max_gb.unwrap_or_else(|| {
        st.pooled_vram_budget_gib
            .unwrap_or(st.memory_budget_gib)
            .max(st.memory_budget_gib)
    });
    let resolved = resolve(words, &caps)?;

    let mut covered = BTreeMap::new();
    let mut candidates = BTreeMap::new();
    for cap in &resolved {
        let who = providers(cap, &cfg);
        let skip = !who.is_empty() && !opts.all;
        covered.insert(cap.clone(), who);
        if skip {
            continue;
        }
        let spec = caps
            .iter()
            .find(|(k, _)| k == cap)
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| json!({}));
        let kind = spec.get("kind").and_then(Value::as_str).unwrap_or("gguf");
        let rows = find_candidates(&CandidateQuery {
            cap_name: cap,
            spec: &spec,
            kind,
            budget_bytes: (budget_gib * GIB) as u64,
            gated: opts.gated,
            slots: &st.slots,
            kv_factor: st.kv_factor,
            ram_free_gib: st.ram_free_gib,
            disk_free_gib: st.disk_free_gib,
            disk_margin_gib: st.disk_margin_gib,
        })?;
        candidates.insert(cap.clone(), rows);
    }

    Ok(NeedReport {
        query: words.join(" "),
        resolved,
        covered,
        candidates,
        budget: json!({
            "memory_budget_gib": st.memory_budget_gib,
            "pooled_vram_budget_gib": st.pooled_vram_budget_gib,
            "free_disk_gib": st.disk_free_gib,
            "disk_margin_gib": st.disk_margin_gib,
            "quiet_hours": st.quiet_hours,
            "inside_quiet": st.inside_quiet,
        }),
    })
}

pub async fn cmd_need(argv: &[String], state_dir: &Path) -> Result<i32, FindError> {
    let mut limit = 8usize;
    let mut all = false;
    let mut as_json = false;
    let mut gated = false;
    let mut max_gb: Option<f64> = None;
    let mut node_arg: Option<String> = None;
    let mut explain = false;
    let mut words = Vec::new();

    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--limit" => {
                let s = take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?;
                limit = s.parse().map_err(|_| FindError::new("bad --limit", 2))?;
            }
            "--max-gb" => {
                let s = take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?;
                max_gb = Some(s.parse().map_err(|_| FindError::new("bad --max-gb", 2))?);
            }
            "--node" => {
                node_arg =
                    Some(take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?);
            }
            "--all" => all = true,
            "--json" => as_json = true,
            "--gated" => gated = true,
            "--explain" => explain = true,
            _ if k.starts_with('-') => {
                return Err(FindError::new(format!("unknown option {k}"), 2))
            }
            _ => words.push(argv[i].clone()),
        }
        i += 1;
    }
    if words.is_empty() {
        return Err(FindError::new("usage: llm-find need <words...>", 2));
    }

    let opts = NeedOpts { max_gb, all, gated };
    let report = if let Some(ref node) = node_arg {
        crate::finder::remote::remote_need_report(node, &words, &opts, state_dir).await?
    } else {
        need_report(&words, &opts, state_dir)?
    };

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
        return Ok(0);
    }

    for cap in &report.resolved {
        let who = &report.covered[cap];
        if who.is_empty() {
            println!("{cap}: NOT COVERED");
        } else {
            println!("{cap}: COVERED by {}", who.join(", "));
        }
    }
    for cap in &report.resolved {
        let Some(rows) = report.candidates.get(cap) else {
            continue;
        };
        println!("\n{cap} candidates:");
        let fitting: Vec<_> = rows.iter().filter(|r| fit_flag(r) == "FITS").collect();
        for r in fitting.iter().take(limit) {
            let q = r
                .quant
                .as_deref()
                .map(|x| format!("  quant={x}"))
                .unwrap_or_default();
            let sz = if r.size_known {
                fmt_gib(r.size_gib)
            } else {
                "?".into()
            };
            println!(
                "  {:<52} {:>6} GiB{}  dl={} likes={}  {}  [FITS, fit={}]",
                r.id, sz, q, r.downloads, r.likes, r.last_modified, r.fit.fits
            );
            if explain {
                // Same line as the Python backup: plain numbers, no Debug wrappers.
                // Unknown est prints "?" like the candidate line's size; unknown
                // method/params print "None" the way Python %s formats None.
                let est = r.est_gib.map(py_float).unwrap_or_else(|| "?".to_string());
                let method = r.est_method.clone().unwrap_or_else(|| "None".to_string());
                let params = r
                    .params_b
                    .map(py_float)
                    .unwrap_or_else(|| "None".to_string());
                let moe = match (r.moe, r.active_params_b) {
                    (true, Some(a)) => format!(", active {}B (MoE)", py_float(a)),
                    _ => String::new(),
                };
                println!(
                    "      score {:.3} = 0.40 fit {:.2} + 0.30 capability {:.2} + 0.20 recency {:.2} + 0.10 popularity {:.2}; est {est} GiB ({method}), params {params}B{moe}",
                    r.score,
                    r.score_parts.fit,
                    r.score_parts.capability,
                    r.score_parts.recency,
                    r.score_parts.popularity
                );
            }
        }
        if let Some(ref node) = node_arg {
            println!(
                "  reminder: dry run first with \"llm-find get <repo> --capability {cap} --node {node}\""
            );
        } else {
            println!("  reminder: dry run first with \"llm-find get <repo> --capability {cap}\"");
        }
    }
    Ok(0)
}
