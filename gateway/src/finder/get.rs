// gateway/src/finder/get.rs
//! Core `llm-find get` pipeline: guards, download, verification, and registration for both
//! gguf models and tool recipes. Deliberately print-free: every display string comes back
//! in the `GetOutcome` so the CLI text output and the MCP JSON result can share the code
//! without polluting a stdout stream (the MCP server owns stdout).

use std::path::Path;

use serde::Serialize;
use serde_json::{json, Value};

use crate::clock;
use crate::finder::actions::{
    acquire_download_lock, derive_name, gguf_files, hf_cmd_argv, hf_cmd_display, load_state_config,
    log_download, machine_state, name_taken, notify_gateway_msg, quant_size, queue_pending,
    register_gguf, repo_slug, run_download_cmd, sync_harness_msg, tool_files, verify_files,
    LogDownloadArgs, RegisterGgufArgs,
};
use crate::finder::estimate::parse_params;
use crate::finder::hf::{
    fetch_details, load_catalog, pick_quant, pick_quant_by_estimate, quant_groups, tool_size,
};
use crate::finder::tool_recipe::{register_tool, run_tool_steps, tool_steps, RegisterToolArgs};
use crate::finder::{fmt_gib, FindError, GIB};
use crate::planner::DEFAULT_CONTEXT;
use crate::runtime;

/// Everything `llm-find get` can be told, after CLI or MCP argument parsing.
#[derive(Debug, Clone, Default)]
pub struct GetRequest {
    pub repo: String,
    pub capability: String,
    pub quant: Option<String>,
    pub name: Option<String>,
    pub ctx: Option<usize>,
    pub slot: Option<String>,
    pub agent: Option<String>,
    pub download: bool,
    pub now: bool,
    pub schedule: bool,
    /// Explicit user confirmation (--yes) for the download policy.
    pub yes: bool,
    pub max_gb: Option<f64>,
    pub includes: Vec<String>,
    pub pip: Option<String>,
    pub python: String,
    pub run: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlockedItem {
    pub code: i32,
    pub message: String,
}

/// The structured result of the get pipeline. `code` is the CLI exit code: 0 on success or
/// dry run, the first blocker code (4/5/6/7) when blocked, and errors come back as Err.
#[derive(Debug, Clone)]
pub struct GetOutcome {
    pub code: i32,
    pub repo: String,
    pub capability: String,
    pub kind: String,
    pub name: String,
    pub quant: Option<String>,
    pub size_bytes: u64,
    pub files: Vec<String>,
    pub blocked: Vec<BlockedItem>,
    /// Display strings for the commands this get would run (dry run and scheduling).
    pub commands: Vec<String>,
    pub scheduled: bool,
    pub scheduled_msg: Option<String>,
    pub downloaded: bool,
    pub registered: bool,
    pub registered_msg: Option<String>,
    /// Tool only: the run command recorded in the config entry.
    pub run_cmd: Option<String>,
    pub harness_msg: Option<String>,
    pub notify_msg: Option<String>,
    pub profile_matched: Option<String>,
    pub profile_contribute_hint: Option<String>,
    /// Memory/disk/quiet-hours snapshot from evaluation (issue #59).
    pub est_memory_gib: Option<f64>,
    pub memory_budget_gib: f64,
    pub disk_free_gib: f64,
    pub disk_margin_gib: f64,
    pub quiet_hours: String,
    pub inside_quiet: bool,
    pub large_download_gib: f64,
    pub download_running: bool,
}

impl GetOutcome {
    /// The structured JSON result for MCP `locaility_find_get` and `--json` consumers.
    pub fn to_json(&self) -> Value {
        let size_gib = ((self.size_bytes as f64 / GIB) * 100.0).round() / 100.0;
        let disk_before = (self.disk_free_gib * 100.0).round() / 100.0;
        let disk_after = ((self.disk_free_gib - (self.size_bytes as f64 / GIB)).max(0.0) * 100.0)
            .round()
            / 100.0;
        let mem_est = self
            .est_memory_gib
            .map(|v| (v * 100.0).round() / 100.0)
            .unwrap_or(size_gib);
        let slot_budget = (self.memory_budget_gib * 100.0).round() / 100.0;
        json!({
            "repo": self.repo,
            "capability": self.capability,
            "kind": self.kind,
            "name": self.name,
            "quant": self.quant,
            "size_gib": size_gib,
            "download_size_gib": size_gib,
            "download_size_bytes": self.size_bytes,
            "memory_estimate_gib": mem_est,
            "slot_budget_gib": slot_budget,
            "disk_free_before_gib": disk_before,
            "disk_free_after_gib": disk_after,
            "disk_margin_gib": (self.disk_margin_gib * 100.0).round() / 100.0,
            "quiet_hours": self.quiet_hours,
            "inside_quiet": self.inside_quiet,
            "large_download_gib": self.large_download_gib,
            "download_running": self.download_running,
            "fits": self.blocked.is_empty(),
            "files": self.files,
            "blocked": self.blocked,
            "commands": self.commands,
            "downloaded": self.downloaded,
            "scheduled": self.scheduled,
            "registered": self.registered,
            "dry_run": self.code == 0 && !self.downloaded && !self.scheduled,
            "run": self.run_cmd,
            "profile_matched": self.profile_matched,
            "profile_contribute_hint": self.profile_contribute_hint,
        })
    }
}

/// Run the whole `get` pipeline. Returns the outcome; guard failures that should exit
/// non-zero without downloading come back as Ok with the blocker code set.
pub async fn execute_get(req: &GetRequest, state_dir: &Path) -> Result<GetOutcome, FindError> {
    let mut cfg = load_state_config(state_dir);
    let (caps, recipes) = load_catalog(state_dir)?;
    let cap = req.capability.as_str();
    let spec = caps
        .iter()
        .find(|(k, _)| k == cap)
        .map(|(_, v)| v)
        .ok_or_else(|| {
            let known: Vec<&str> = caps.iter().map(|(k, _)| k.as_str()).collect();
            FindError::new(
                format!("unknown capability '{cap}'. Known: {}", known.join(", ")),
                2,
            )
        })?;
    let kind = spec.get("kind").and_then(Value::as_str).unwrap_or("gguf");
    let date = clock::utc_today_iso();
    let name = req.name.clone().unwrap_or_else(|| derive_name(&req.repo));

    // guard 1: repo must exist and not be gated (fetch_details raises exit 3 otherwise)
    let detail = fetch_details(&req.repo)?;
    if detail
        .get("gated")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Err(FindError::new(
            format!(
                "repo {} is gated; llm-find does not download gated models",
                req.repo
            ),
            3,
        ));
    }
    // guard 2: the name must not collide with a configured model or tool
    if name_taken(&name, &cfg) {
        return Err(FindError::new(
            format!("name '{name}' is already taken (config models or tools)"),
            8,
        ));
    }

    let mut st = machine_state(&cfg, state_dir, req.max_gb);
    if let Some(ref want_slot) = req.slot {
        st.slots.retain(|s| &s.name == want_slot);
        if st.slots.is_empty() {
            return Err(FindError::new(format!("unknown slot '{want_slot}'"), 2));
        }
    }
    let budget_gib = req.max_gb.unwrap_or(st.memory_budget_gib);
    let siblings = detail
        .get("siblings")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let params = parse_params(&req.repo, &detail);
    let ctx = req.ctx.unwrap_or(DEFAULT_CONTEXT);

    // Tool recipes are data in rules/capabilities.json: fill pip/run/python from the
    // recipe when the caller did not pass them (uv can fetch a recipe Python version).
    let recipe = recipes.get(cap).cloned().unwrap_or_default();
    let mut pip = req.pip.clone().filter(|s| !s.is_empty());
    let mut run_cmd = req.run.clone().filter(|s| !s.is_empty());
    let mut python = req.python.clone();
    if kind != "gguf" {
        if pip.is_none() {
            pip = recipe
                .get("pip")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        if run_cmd.is_none() {
            run_cmd = recipe
                .get("run")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        if (python.is_empty() || python == "python3") && runtime::which("uv").is_some() {
            if let Some(rp) = recipe.get("python").and_then(Value::as_str) {
                python = rp.to_string();
            }
        }
    }

    let (quant, size_bytes, files, est, fitres) = if kind == "gguf" {
        let (groups, _) = quant_groups(siblings);
        let picked = if let Some(ref q) = req.quant {
            let sz = quant_size(siblings, q);
            if sz == 0 {
                return Err(FindError::new(
                    format!("quant '{q}' not found in {}", req.repo),
                    2,
                ));
            }
            let mut one = std::collections::BTreeMap::new();
            one.insert(q.clone(), sz);
            pick_quant_by_estimate(&one, &params, &st.slots, st.kv_factor, st.ram_free_gib, ctx)
        } else {
            pick_quant_by_estimate(
                &groups,
                &params,
                &st.slots,
                st.kv_factor,
                st.ram_free_gib,
                ctx,
            )
        };
        if let Some((q, sz, _, e, fr)) = picked {
            let fl = gguf_files(siblings, &q, cap == "vision");
            (Some(q), sz, fl, Some(e), Some(fr))
        } else if let Some((q, sz, _)) = pick_quant(&groups, (budget_gib * GIB) as u64) {
            let fl = gguf_files(siblings, &q, cap == "vision");
            (Some(q), sz, fl, None, None)
        } else {
            return Err(FindError::new(format!("no gguf files in {}", req.repo), 2));
        }
    } else {
        let fl = tool_files(siblings, &req.includes);
        if fl.is_empty() {
            return Err(FindError::new(
                format!("no weight files found in {}", req.repo),
                2,
            ));
        }
        (None, tool_size(siblings), fl, None, None)
    };

    let commands: Vec<String> = if kind == "gguf" {
        vec![hf_cmd_display(&req.repo, &files)]
    } else {
        tool_steps(&name, &python, pip.as_deref(), &req.repo, &files, state_dir)
            .into_iter()
            .map(|s| s.display)
            .collect()
    };

    let size_gib = size_bytes as f64 / GIB;
    let mut blocked: Vec<BlockedItem> = Vec::new();
    // guard 3: memory budget (the user can raise it with --max-gb)
    if let (Some(e), Some(fr)) = (&est, &fitres) {
        if fr.fits != "slot" && fr.fits != "offload" {
            blocked.push(BlockedItem {
                code: 6,
                message: format!("estimated {} GiB fits no slot", fmt_gib(e.total_gib)),
            });
        }
    } else if size_gib > budget_gib {
        blocked.push(BlockedItem {
            code: 6,
            message: format!(
                "size {} GiB exceeds memory budget {} GiB",
                fmt_gib(size_gib),
                fmt_gib(budget_gib)
            ),
        });
    }
    // guard 4: disk (size + margin must fit the free disk)
    if size_gib + st.disk_margin_gib > st.disk_free_gib {
        blocked.push(BlockedItem {
            code: 5,
            message: format!(
                "not enough free disk: need {} GiB, {} GiB free",
                fmt_gib(size_gib + st.disk_margin_gib),
                fmt_gib(st.disk_free_gib)
            ),
        });
    }
    // guard 5: quiet hours for large downloads
    if !(size_gib < st.large_download_gib || st.inside_quiet || req.now) {
        blocked.push(BlockedItem {
            code: 7,
            message: format!(
                "large download: run inside quiet hours ({}), pass --now, or --schedule",
                st.quiet_hours
            ),
        });
    }
    // guard 6: one download at a time
    if st.download_running {
        blocked.push(BlockedItem {
            code: 4,
            message: "another download is in progress".into(),
        });
    }

    let base = GetOutcome {
        code: 0,
        repo: req.repo.clone(),
        capability: cap.to_string(),
        kind: kind.to_string(),
        name: name.clone(),
        quant: quant.clone(),
        size_bytes,
        files: files.clone(),
        blocked,
        commands,
        scheduled: false,
        scheduled_msg: None,
        downloaded: false,
        registered: false,
        registered_msg: None,
        run_cmd: None,
        harness_msg: None,
        notify_msg: None,
        profile_matched: None,
        profile_contribute_hint: None,
        est_memory_gib: est.as_ref().map(|e| e.total_gib),
        memory_budget_gib: budget_gib,
        disk_free_gib: st.disk_free_gib,
        disk_margin_gib: st.disk_margin_gib,
        quiet_hours: st.quiet_hours.clone(),
        inside_quiet: st.inside_quiet,
        large_download_gib: st.large_download_gib,
        download_running: st.download_running,
    };

    // --schedule queues the download for the next quiet-hours window when the only blockers
    // are quiet hours or a running download; real problems (memory, disk) still fail.
    if req.schedule && base.blocked.iter().all(|b| b.code == 4 || b.code == 7) {
        let plan = json!({
            "repo": req.repo, "capability": cap, "kind": kind, "name": name, "quant": quant,
            "files": files, "size_bytes": size_bytes, "ctx": ctx, "slot": req.slot,
            "pip": pip, "python": python, "run": run_cmd, "agent": req.agent,
        });
        queue_pending(state_dir, &name, &plan, size_bytes)?;
        let mut out = base;
        out.scheduled = true;
        out.scheduled_msg = Some(format!(
            "scheduled: {name} ({} GiB) for the quiet hours {}; see \"llm-find pending\"",
            fmt_gib(size_gib),
            st.quiet_hours
        ));
        return Ok(out);
    }

    if !base.blocked.is_empty() {
        let mut out = base;
        out.code = out.blocked[0].code;
        return Ok(out);
    }
    if !req.download {
        return Ok(base);
    }
    if let Err(msg) = crate::setup::enforce::check_download(state_dir, size_gib, req.yes) {
        return Err(FindError::new(msg, 8));
    }

    // Guards passed: take the lock and hold it for the whole operation.
    let _lock = acquire_download_lock(state_dir)?;
    let expected: Vec<(String, u64)> = files
        .iter()
        .map(|f| {
            let sz = siblings
                .iter()
                .find(|s| s.get("rfilename").and_then(Value::as_str) == Some(f.as_str()))
                .and_then(|s| s.get("size").and_then(Value::as_u64))
                .unwrap_or(0);
            (f.clone(), sz)
        })
        .collect();

    let mut out = base;
    out.downloaded = true;
    if kind == "gguf" {
        let q_str = quant.as_deref().unwrap_or("Q4_K_M");
        let rc = run_download_cmd(
            &hf_cmd_argv(&req.repo, &files),
            &[("HF_XET_NUM_CONCURRENT_RANGE_GETS", "4")],
            None,
        );
        if rc != 0 {
            return Err(FindError::new("hf download failed; nothing registered", 3));
        }
        verify_files(&repo_slug(&req.repo), &expected)?;
        register_gguf(
            &mut cfg,
            &RegisterGgufArgs {
                state_dir,
                name: &name,
                repo: &req.repo,
                quant: q_str,
                size_bytes,
                cap,
                date: &date,
                ctx,
                est: est.as_ref(),
                slot: req.slot.as_deref(),
                params_b: params.total_b,
            },
        )?;
        out.registered = true;
        out.registered_msg = Some(format!(
            "registered:  {name} (model id for llm-ask, llm-use, and the gateway)"
        ));
        log_download(&LogDownloadArgs {
            state_dir,
            name: &name,
            repo: &req.repo,
            cap,
            kind,
            size_bytes,
            quant: Some(q_str),
            agent: req.agent.as_deref(),
        });
        let _ = crate::profiles::sync::sync_if_due(state_dir, false, false);
        let (matched, hint) =
            crate::profiles::contribute::post_download_profile_status(state_dir, &name, &req.repo);
        out.profile_matched = matched;
        out.profile_contribute_hint = hint;
    } else {
        let steps = tool_steps(&name, &python, pip.as_deref(), &req.repo, &files, state_dir);
        run_tool_steps(&steps)?;
        verify_files(&repo_slug(&req.repo), &expected)?;
        let run_final =
            run_cmd.unwrap_or_else(|| format!("see https://huggingface.co/{}", req.repo));
        register_tool(
            &mut cfg,
            &RegisterToolArgs {
                state_dir,
                name: &name,
                repo: &req.repo,
                size_bytes,
                cap,
                run: &run_final,
                date: &date,
            },
        )?;
        out.registered = true;
        out.registered_msg = Some(format!("registered:  {name} (tool)"));
        out.run_cmd = Some(run_final);
        log_download(&LogDownloadArgs {
            state_dir,
            name: &name,
            repo: &req.repo,
            cap,
            kind,
            size_bytes,
            quant: None,
            agent: req.agent.as_deref(),
        });
    }
    out.harness_msg = sync_harness_msg(state_dir);
    out.notify_msg = notify_gateway_msg(state_dir).await;
    Ok(out)
}

/// Structured entry point for MCP `locaility_find_get`: runs the pipeline and returns
/// the exit code plus the JSON result.
pub async fn execute_get_json(
    req: GetRequest,
    state_dir: &Path,
) -> Result<(i32, Value), FindError> {
    let out = execute_get(&req, state_dir).await?;
    Ok((out.code, out.to_json()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finder::estimate::in_window_hm;
    use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};
    use std::path::PathBuf;

    /// Write the model fixtures the blocker tests need into `fx`. Each test
    /// owns a unique fixture dir (via unique_temp_dir) and points
    /// LOCAILITY_HF_FIXTURES at it under lock_env() + EnvGuard, so parallel
    /// tests never share, truncate, or overwrite each other's JSON files.
    fn write_hf_fixtures(fx: &Path) {
        std::fs::write(
            fx.join("model_acme_test-tool.json"),
            json!({
                "id": "acme/test-tool",
                "gated": false,
                "downloads": 10,
                "siblings": [{"rfilename": "model.safetensors", "size": 104857600}]
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            fx.join("model_acme_gated-tool.json"),
            json!({
                "id": "acme/gated-tool",
                "gated": true,
                "downloads": 1,
                "siblings": [{"rfilename": "model.safetensors", "size": 209715200}]
            })
            .to_string(),
        )
        .unwrap();
    }

    /// Write a hardware fixture with generous RAM and the given free disk into
    /// `fx` and return its path for LOCAILITY_HARDWARE_JSON. The generous RAM
    /// keeps the memory guard quiet for every test that sets this env var.
    fn write_hardware_json(fx: &Path, disk_free_bytes: u64) -> PathBuf {
        let path = fx.join("hardware.json");
        std::fs::write(
            &path,
            json!({
                "profile": "cpu",
                "ram_total_bytes": 64u64 * 1024 * 1024 * 1024,
                "ram_available_bytes": 48u64 * 1024 * 1024 * 1024,
                "disk_free_bytes": disk_free_bytes
            })
            .to_string(),
        )
        .unwrap();
        path
    }

    /// A quiet-hours window three hours ahead of now, so the current instant is
    /// guaranteed to fall outside it at any time of day.
    fn quiet_window_outside_now() -> String {
        let (hh, _) = crate::clock::local_hh_mm();
        let start = (hh + 3) % 24;
        let end = (hh + 5) % 24;
        format!("{start:02}:00-{end:02}:00")
    }

    fn state_dir(name: &str, finder: Value) -> PathBuf {
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.json"),
            json!({"finder": finder}).to_string(),
        )
        .unwrap();
        dir
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// A gated repo fails guard 1 with exit code 3 before anything else runs.
    #[test]
    fn gated_repo_exits_3() {
        let _lock = lock_env();
        let fx = unique_temp_dir("locaility-get-test-gated-fx");
        write_hf_fixtures(&fx);
        let _fixtures = EnvGuard::set("LOCAILITY_HF_FIXTURES", &fx);
        let hw = write_hardware_json(&fx, 500u64 * 1024 * 1024 * 1024);
        let _hardware = EnvGuard::set("LOCAILITY_HARDWARE_JSON", &hw);
        let dir = state_dir(
            "locaility-get-test-gated",
            json!({"disk_margin_gib": 0.0, "large_download_gib": 1000.0}),
        );
        let req = GetRequest {
            repo: "acme/gated-tool".to_string(),
            capability: "speech-to-text".to_string(),
            ..Default::default()
        };
        let err = rt().block_on(execute_get(&req, &dir)).unwrap_err();
        assert_eq!(err.code, 3);
        assert!(err.msg.contains("gated"));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&fx);
    }

    /// A held download lock surfaces as blocker code 4. The lock File must stay
    /// alive across the pipeline call, so it is bound, not dropped.
    #[test]
    fn held_download_lock_blocks_with_4() {
        let _lock = lock_env();
        let fx = unique_temp_dir("locaility-get-test-lock-fx");
        write_hf_fixtures(&fx);
        let _fixtures = EnvGuard::set("LOCAILITY_HF_FIXTURES", &fx);
        let hw = write_hardware_json(&fx, 500u64 * 1024 * 1024 * 1024);
        let _hardware = EnvGuard::set("LOCAILITY_HARDWARE_JSON", &hw);
        let dir = state_dir(
            "locaility-get-test-lock",
            json!({"disk_margin_gib": 0.0, "large_download_gib": 1000.0}),
        );
        let lock = crate::finder::actions::acquire_download_lock(&dir).unwrap();
        let req = GetRequest {
            repo: "acme/test-tool".to_string(),
            capability: "speech-to-text".to_string(),
            max_gb: Some(1000.0),
            ..Default::default()
        };
        let out = rt().block_on(execute_get(&req, &dir)).unwrap();
        assert_eq!(out.code, 4);
        assert_eq!(out.blocked.len(), 1);
        assert_eq!(out.blocked[0].code, 4);
        drop(lock);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&fx);
    }

    /// A large download outside quiet hours is blocked with code 7. The window
    /// is computed from the current UTC time so the guard fires at any hour.
    #[test]
    fn large_download_outside_quiet_hours_blocks_with_7() {
        let _lock = lock_env();
        let fx = unique_temp_dir("locaility-get-test-quiet-fx");
        write_hf_fixtures(&fx);
        let _fixtures = EnvGuard::set("LOCAILITY_HF_FIXTURES", &fx);
        let hw = write_hardware_json(&fx, 500u64 * 1024 * 1024 * 1024);
        let _hardware = EnvGuard::set("LOCAILITY_HARDWARE_JSON", &hw);
        let window = quiet_window_outside_now();
        let (hh, mm) = crate::clock::local_hh_mm();
        assert!(!in_window_hm(hh, mm, &window));
        let dir = state_dir(
            "locaility-get-test-quiet",
            json!({
                "quiet_hours": window,
                "large_download_gib": 0.001,
                "disk_margin_gib": 0.0
            }),
        );
        let req = GetRequest {
            repo: "acme/test-tool".to_string(),
            capability: "speech-to-text".to_string(),
            max_gb: Some(1000.0),
            ..Default::default()
        };
        let out = rt().block_on(execute_get(&req, &dir)).unwrap();
        assert_eq!(out.code, 7);
        assert_eq!(out.blocked.len(), 1);
        assert_eq!(out.blocked[0].code, 7);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&fx);
    }

    /// A free disk smaller than size + margin is blocked with code 5. The
    /// hardware fixture is generous on RAM so only the disk guard can fire.
    #[test]
    fn tight_disk_blocks_with_5() {
        let _lock = lock_env();
        let fx = unique_temp_dir("locaility-get-test-disk-fx");
        write_hf_fixtures(&fx);
        let _fixtures = EnvGuard::set("LOCAILITY_HF_FIXTURES", &fx);
        let hw = write_hardware_json(&fx, 10u64 * 1024 * 1024 * 1024);
        let _hardware = EnvGuard::set("LOCAILITY_HARDWARE_JSON", &hw);
        let dir = state_dir(
            "locaility-get-test-disk",
            json!({"large_download_gib": 1000.0}),
        );
        let req = GetRequest {
            repo: "acme/test-tool".to_string(),
            capability: "speech-to-text".to_string(),
            ..Default::default()
        };
        let out = rt().block_on(execute_get(&req, &dir)).unwrap();
        assert_eq!(out.code, 5);
        assert_eq!(out.blocked.len(), 1);
        assert_eq!(out.blocked[0].code, 5);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&fx);
    }
}
