// crates/locaility-domain/src/finder/commands_write.rs
//! Write and execution subcommands for `llm-find` (`get`, `remove`, `pending`, `run-pending`).

use std::path::Path;

use serde_json::Value;

use crate::cli_kit::take_opt_val;
use crate::clock;
use crate::finder::actions::{
    acquire_download_lock, gguf_files, hf_cmd_argv, load_state_config, machine_state,
    notify_gateway, open_downloads_db, pending_rows, repo_slug, run_download_cmd,
    save_config_with_backup, sync_harness_msg, tool_files, PendingRow,
};
use crate::finder::commands::reject_unknown;
use crate::finder::get::{self, GetRequest};
use crate::finder::hf::{fetch_details, load_catalog};
use crate::finder::tool_recipe::{run_tool_steps, tool_steps_for_hw};
use crate::finder::{fmt_gib, FindError, GIB};
use crate::runtime;

pub async fn cmd_get(argv: &[String], state_dir: &Path) -> Result<i32, FindError> {
    let mut repo: Option<String> = None;
    let mut capability: Option<String> = None;
    let mut quant_arg: Option<String> = None;
    let mut name_arg: Option<String> = None;
    let mut ctx_arg: Option<usize> = None;
    let mut slot_arg: Option<String> = None;
    let mut agent_arg = std::env::var("LOCAILITY_AGENT")
        .ok()
        .filter(|s| !s.is_empty());
    let mut download = false;
    let mut now = false;
    let mut schedule = false;
    let mut yes = false;
    let mut as_json = false;
    let mut node_arg: Option<String> = None;
    let mut max_gb: Option<f64> = None;
    let mut includes = Vec::new();
    let mut pip_arg: Option<String> = None;
    let mut python_arg = "python3".to_string();
    let mut run_arg: Option<String> = None;
    let mut revision_arg: Option<String> = None;
    let mut allow_unverified_org = false;
    let mut accept_license = false;
    let mut runtime_arg: Option<String> = None;
    let mut adapter_of_arg: Option<String> = None;
    let mut lora_scale_arg: Option<f64> = None;
    let mut reinstall_venv = false;

    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--capability" => {
                capability =
                    Some(take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?)
            }
            "--quant" => {
                quant_arg =
                    Some(take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?)
            }
            "--name" => {
                name_arg =
                    Some(take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?)
            }
            "--ctx" => {
                let s = take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?;
                ctx_arg = Some(s.parse().map_err(|_| FindError::new("bad --ctx", 2))?);
            }
            "--slot" => {
                slot_arg =
                    Some(take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?)
            }
            "--agent" => {
                agent_arg =
                    Some(take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?)
            }
            "--download" => download = true,
            "--now" => now = true,
            "--schedule" => schedule = true,
            "--yes" => yes = true,
            "--json" => as_json = true,
            "--node" => {
                node_arg =
                    Some(take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?)
            }
            "--max-gb" => {
                let s = take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?;
                max_gb = Some(s.parse().map_err(|_| FindError::new("bad --max-gb", 2))?);
            }
            "--include" => includes
                .push(take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?),
            "--pip" => {
                pip_arg =
                    Some(take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?)
            }
            "--python" => {
                python_arg =
                    take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?
            }
            "--run" => {
                run_arg =
                    Some(take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?)
            }
            "--revision" => {
                revision_arg =
                    Some(take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?)
            }
            "--runtime" => {
                runtime_arg =
                    Some(take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?)
            }
            "--adapter-of" => {
                adapter_of_arg =
                    Some(take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?)
            }
            "--lora-scale" => {
                let s = take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?;
                lora_scale_arg = Some(
                    s.parse()
                        .map_err(|_| FindError::new("bad --lora-scale", 2))?,
                );
            }
            "--allow-unverified-org" => allow_unverified_org = true,
            "--accept-license" => accept_license = true,
            "--reinstall-venv" => reinstall_venv = true,
            _ if k.starts_with('-') => {
                return Err(FindError::new(format!("unknown option {k}"), 2))
            }
            _ if repo.is_none() => repo = Some(argv[i].clone()),
            _ => return Err(FindError::new(format!("unexpected arg {}", argv[i]), 2)),
        }
        i += 1;
    }

    let repo =
        repo.ok_or_else(|| FindError::new("usage: llm-find get <repo> --capability CAP", 2))?;
    let cap = capability.ok_or_else(|| FindError::new("--capability is required", 2))?;

    let allow_tty_prompt = !as_json
        && std::io::IsTerminal::is_terminal(&std::io::stdin())
        && std::io::IsTerminal::is_terminal(&std::io::stdout());

    let req = GetRequest {
        repo,
        capability: cap,
        quant: quant_arg,
        name: name_arg,
        ctx: ctx_arg,
        slot: slot_arg,
        agent: agent_arg,
        download,
        now,
        schedule,
        yes,
        max_gb,
        includes,
        pip: pip_arg,
        python: python_arg,
        run: run_arg,
        revision: revision_arg,
        allow_unverified_org,
        accept_license,
        allow_tty_prompt,
        runtime: runtime_arg,
        adapter_of: adapter_of_arg,
        lora_scale: lora_scale_arg,
        reinstall_venv,
    };

    if node_arg.is_some() && download {
        if let Err(msg) = crate::setup::enforce::check_download(state_dir, f64::INFINITY, yes) {
            return Err(FindError::new(msg, 8));
        }
    }
    if let Some(ref node) = node_arg {
        let (status, body) = crate::finder::remote::remote_get_json(node, &req, state_dir).await?;
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&body).unwrap_or_default()
            );
            let code = if status >= 400 && body.get("error").is_some() {
                body.get("error")
                    .and_then(|e| e.get("exit_code"))
                    .and_then(Value::as_i64)
                    .map(|c| c as i32)
                    .unwrap_or(1)
            } else {
                body.get("code").and_then(Value::as_i64).unwrap_or(0) as i32
            };
            return Ok(code);
        }
        return crate::finder::remote::render_remote_get(node, status, &body);
    }

    let out = get::execute_get(&req, state_dir).await?;
    if as_json {
        let mut body = out.to_json();
        body["code"] = serde_json::json!(out.code);
        println!(
            "{}",
            serde_json::to_string_pretty(&body).unwrap_or_default()
        );
        return Ok(out.code);
    }
    render_get_outcome(&out)
}

/// Print the text form of a get outcome. Kept next to the CLI so the pipeline itself
/// stays print-free (the MCP server owns stdout).
fn render_get_outcome(out: &get::GetOutcome) -> Result<i32, FindError> {
    if out.scheduled {
        if let Some(m) = &out.scheduled_msg {
            println!("{m}");
        }
        return Ok(0);
    }
    println!("repo:        {}", out.repo);
    println!("capability:  {}", out.capability);
    println!("kind:        {}", out.kind);
    println!("name:        {}", out.name);
    if let Some(q) = &out.quant {
        println!("quant:       {q}");
    }
    if let Some(rev) = &out.pinned_revision {
        println!("revision:    {rev}");
    }
    if let Some(ref lic) = out.resolved_license {
        println!(
            "license:     {} ({}, commercial: {}, redistribution: {})",
            lic.display_name,
            lic.license_id,
            lic.commercial_use.as_str(),
            lic.redistribution.as_str()
        );
        if let Some(ref badge) = lic.required_ui_badge {
            println!("attribution: {badge} ({})", lic.official_url);
        }
    }
    if let Some(ref hints) = out.harness_hints {
        if !hints.recommended_harnesses.is_empty() {
            println!("harnesses:   {}", hints.recommended_harnesses.join(", "));
        }
    }
    if let Some(warn) = &out.provenance_warning {
        println!("WARNING:     {warn}");
    }
    for b in &out.blocked {
        println!("BLOCKED ({}): {}", b.code, b.message);
    }
    if out.code != 0 {
        return Ok(out.code);
    }
    if !out.downloaded {
        println!("\ndry run: nothing downloaded. Re-run with --download to fetch and register.");
        if out.commands.len() == 1 {
            println!("command:     {}", out.commands[0]);
        } else {
            println!("commands:");
            for c in &out.commands {
                println!("  + {c}");
            }
        }
        return Ok(0);
    }
    if let Some(m) = &out.registered_msg {
        println!("{m}");
    }
    if let Some(r) = &out.run_cmd {
        println!("run:         {r}");
    }
    if let Some(m) = &out.harness_msg {
        println!("{m}");
    }
    if let Some(m) = &out.notify_msg {
        println!("{m}");
    }
    if let Some(fam) = &out.profile_matched {
        println!("profile:     {fam}");
    }
    if let Some(hint) = &out.profile_contribute_hint {
        println!("hint:        {hint}");
    }
    Ok(0)
}

pub async fn cmd_remove(argv: &[String], state_dir: &Path) -> Result<i32, FindError> {
    reject_unknown(argv, &["--yes"], 1)?;
    let yes = argv.iter().any(|a| a == "--yes");
    let name = argv
        .iter()
        .find(|a| !a.starts_with('-'))
        .ok_or_else(|| FindError::new("usage: llm-find remove NAME [--yes]", 2))?
        .to_string();
    let mut cfg = load_state_config(state_dir);
    let in_models = cfg
        .get("models")
        .and_then(Value::as_object)
        .is_some_and(|m| m.contains_key(&name));
    let in_tools = cfg
        .get("tools")
        .and_then(Value::as_object)
        .is_some_and(|t| t.contains_key(&name));
    if !in_models && !in_tools {
        return Err(FindError::new(format!("'{name}' is not in the config"), 2));
    }
    let section = if in_models { "models" } else { "tools" };
    let entry = cfg[section][&name].clone();
    if entry.get("added_by").and_then(Value::as_str) != Some("llm-find") {
        return Err(FindError::new(
            format!("'{name}' was not added by llm-find; remove it by hand"),
            8,
        ));
    }
    let repo = if in_models {
        entry
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or("")
            .rsplit_once(':')
            .map_or("", |(r, _)| r)
            .to_string()
    } else {
        entry
            .get("model_repo")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let hub_dir = (!repo.is_empty()).then(|| runtime::hf_hub_dir().join(repo_slug(&repo)));
    println!(
        "remove:    {name} ({})",
        if in_models { "model" } else { "tool" }
    );
    if !yes {
        println!("\ndry run: nothing removed. Re-run with --yes.");
        return Ok(0);
    }
    cfg[section].as_object_mut().unwrap().remove(&name);
    save_config_with_backup(state_dir, &cfg)?;
    if let Some(m) = sync_harness_msg(state_dir) {
        println!("{m}");
    }
    if let Some(hd) = hub_dir.filter(|p| p.is_dir()) {
        let _ = std::fs::remove_dir_all(hd);
    }
    notify_gateway(state_dir).await;
    println!(
        "removed {} '{name}'",
        if in_models { "model" } else { "tool" }
    );
    Ok(0)
}

pub fn cmd_pending(argv: &[String], state_dir: &Path) -> Result<i32, FindError> {
    reject_unknown(argv, &["--json"], 0)?;
    let as_json = argv.iter().any(|a| a == "--json");
    let rows = pending_rows(state_dir)?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&rows).unwrap_or_default()
        );
        return Ok(0);
    }
    if rows.is_empty() {
        println!("no pending downloads");
        return Ok(0);
    }
    for r in &rows {
        println!(
            "#{} {:<20} {:<8} {} GiB",
            r.id,
            r.model,
            r.state,
            fmt_gib(r.bytes_total as f64 / GIB)
        );
    }
    Ok(0)
}

pub fn cmd_run_pending(argv: &[String], state_dir: &Path) -> Result<i32, FindError> {
    reject_unknown(argv, &["--json", "--force", "--yes"], 0)?;
    let force = argv.iter().any(|a| a == "--force");
    let rows = pending_rows(state_dir)?;
    if rows.is_empty() {
        println!("no pending downloads");
        return Ok(0);
    }
    let row = &rows[0];
    let plan: Value = serde_json::from_str(&row.source).unwrap_or(Value::Null);
    let cfg = load_state_config(state_dir);
    let st = machine_state(&cfg, state_dir, None);
    let size_gib = row.bytes_total as f64 / GIB;
    if let Err(msg) = crate::setup::enforce::check_download(
        state_dir,
        size_gib,
        force || argv.iter().any(|a| a == "--yes"),
    ) {
        return Err(FindError::new(msg, 8));
    }
    if !(force || st.inside_quiet || size_gib < st.large_download_gib) {
        return Err(FindError::new(
            format!(
                "{} is {} GiB outside quiet hours ({}); pass --force",
                row.model,
                fmt_gib(size_gib),
                st.quiet_hours
            ),
            7,
        ));
    }
    if !force && st.download_running {
        return Err(FindError::new("another download is in progress", 4));
    }
    let _lock = acquire_download_lock(state_dir)?;
    let conn = open_downloads_db(state_dir)?;
    let _ = conn.execute(
        "UPDATE downloads SET state='running', started_at=?1 WHERE id=?2",
        rusqlite::params![clock::utc_now_iso(), row.id],
    );
    let repo = plan["repo"].as_str().unwrap_or("");
    let kind = plan["kind"].as_str().unwrap_or("gguf");
    let mut files: Vec<String> = plan["files"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    // Rebuild the file list from the repo when the queue predates it (or has no files).
    if files.is_empty() && !repo.is_empty() {
        let detail = match fetch_details(repo) {
            Ok(d) => d,
            Err(e) => {
                mark_pending_failed(&conn, row.id, &e.msg);
                return Err(e);
            }
        };
        let siblings = detail
            .get("siblings")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        files = if kind == "gguf" {
            gguf_files(siblings, plan["quant"].as_str().unwrap_or("Q4_K_M"), false)
        } else {
            tool_files(siblings, &[])
        };
    }
    let result = if kind == "gguf" {
        let rc = run_download_cmd(
            &hf_cmd_argv(repo, &files),
            &[("HF_XET_NUM_CONCURRENT_RANGE_GETS", "4")],
            None,
        );
        if rc == 0 {
            Ok(())
        } else {
            Err(FindError::new("download command failed", 3))
        }
    } else {
        run_pending_tool(&plan, row, repo, &files, state_dir)
    };
    if let Err(e) = result {
        mark_pending_failed(&conn, row.id, &e.msg);
        return Err(e);
    }
    let _ = conn.execute(
        "UPDATE downloads SET state='done', finished_at=?1, bytes_done=bytes_total WHERE id=?2",
        rusqlite::params![clock::utc_now_iso(), row.id],
    );
    println!("pending #{} ({}) completed.", row.id, row.model);
    let cap = plan["capability"].as_str().unwrap_or("");
    if !cap.is_empty() {
        println!(
            "note: this only downloads; run \"llm-find get {repo} --capability {cap} --download\" to register it."
        );
    }
    Ok(0)
}

fn mark_pending_failed(conn: &rusqlite::Connection, id: i64, error: &str) {
    let _ = conn.execute(
        "UPDATE downloads SET state='failed', finished_at=?1, error=?2 WHERE id=?3",
        rusqlite::params![clock::utc_now_iso(), error, id],
    );
}

/// Run the tool recipe steps for a queued tool download: venv (uv when available),
/// optional pip install with recipe defaults, then the weight download.
fn run_pending_tool(
    plan: &Value,
    row: &PendingRow,
    repo: &str,
    files: &[String],
    state_dir: &Path,
) -> Result<(), FindError> {
    let name = plan["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(row.model.as_str())
        .to_string();
    let cap = plan["capability"].as_str().unwrap_or("");
    let (_, recipes) = load_catalog(state_dir)?;
    let recipe = recipes.get(cap).cloned().unwrap_or_default();
    let mut pip = plan["pip"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if pip.is_none() {
        pip = recipe
            .get("pip")
            .and_then(Value::as_str)
            .map(str::to_string);
    }
    let mut python = plan["python"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("python3")
        .to_string();
    if python == "python3" && runtime::which("uv").is_some() {
        if let Some(rp) = recipe.get("python").and_then(Value::as_str) {
            python = rp.to_string();
        }
    }
    let hw = crate::hardware::detect_info().unwrap_or_default();
    let steps = tool_steps_for_hw(
        &name,
        &python,
        pip.as_deref(),
        repo,
        files,
        state_dir,
        true,
        false,
        &hw,
    );
    run_tool_steps(&steps)
}
