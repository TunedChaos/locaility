// crates/locaility-domain/src/harness/runner.rs
//! Shell-injection-safe argv prompt executor (`locaility harness run`) with
//! isolated `.env` profile loading, dynamic joint `(model, harness)` selection,
//! cross-harness retry failover, and SQLite v4 `harness_scorecards` feedback.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::bandit_joint::rank_joint_arms_for_facet;
use crate::bandit_rightsize::live_node_watts;
use crate::cli_kit::load_config_json;
use crate::config::Config;
use crate::facets::extract::extract_prompt_facets;
use crate::runtime;
use crate::scorecard::fingerprint::{build_node_fingerprints, local_hardware_fingerprint};
use crate::scorecard::harness_store::{record_harness_outcome, HarnessScorecardKey};
use crate::scorecard::store::open_readwrite;
use crate::selector::{self, BanditContext, PickRequest, SlotSnapshot};

use super::auto_select::{parse_auto_intent, resolve_auto_harness_pool, AutoHarnessIntent};
use super::bridge_verify::{
    run_closed_loop_if_applicable, snapshot_verifiable_files, BridgeVerifyMode,
    BridgeVerifyRoundReport,
};
use super::prereqs::{augmented_user_path, current_home_dir};
use super::{
    detect_binary, is_valid_auto_selector, load_harnesses, wire, HarnessEntry, WireStrategy,
};

#[cfg(test)]
#[path = "runner_tests.rs"]
mod tests;

#[derive(Debug, Clone, Default)]
pub struct RunHarnessOpts {
    pub harness: Option<String>,
    pub model: Option<String>,
    pub read_only: bool,
    pub cwd: Option<PathBuf>,
    pub task_id: Option<String>,
    pub dry_run: bool,
    pub rng_seed: Option<u64>,
    pub verify_bridge: BridgeVerifyMode,
    pub max_verify_rounds: Option<u32>,
    pub prompt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessAttemptSummary {
    pub harness: String,
    pub model: String,
    pub node: String,
    pub argv: Vec<String>,
    pub exit_code: i32,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunHarnessReport {
    pub selected_harness: String,
    pub selected_model: String,
    pub selected_node: String,
    pub harness_mode: String,
    pub failover_occurred: bool,
    pub dry_run: bool,
    pub final_exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub attempts: Vec<HarnessAttemptSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bridge_verification: Vec<BridgeVerifyRoundReport>,
}

fn tokenize_template(tpl: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = tpl.chars().peekable();

    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                cur.push(c);
            }
        } else if in_double {
            if c == '"' {
                in_double = false;
            } else if c == '\\' {
                if let Some(&nxt) = chars.peek() {
                    if matches!(nxt, '"' | '\\') {
                        cur.push(chars.next().unwrap());
                        continue;
                    }
                }
                cur.push(c);
            } else {
                cur.push(c);
            }
        } else {
            match c {
                '\'' => in_single = true,
                '"' => in_double = true,
                c if c.is_whitespace() => {
                    if !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                    }
                }
                _ => cur.push(c),
            }
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn parse_env_file(path: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Ok(raw) = fs::read_to_string(path) else {
        return out;
    };
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if key.is_empty() {
            continue;
        }
        let mut val = v.trim().to_string();
        if ((val.starts_with('"') && val.ends_with('"'))
            || (val.starts_with('\'') && val.ends_with('\'')))
            && val.len() >= 2
        {
            val = val[1..val.len() - 1]
                .replace("\\\"", "\"")
                .replace("\\\\", "\\");
        }
        out.insert(key.to_string(), val);
    }
    out
}

pub(super) type PreparedHarnessCmd = (PathBuf, Vec<String>, BTreeMap<String, String>);

pub(super) fn build_argv_and_env(
    entry: &HarnessEntry,
    model: &str,
    prompt: &str,
    read_only: bool,
    cfg_json: &Value,
    task_id: Option<&str>,
) -> Result<PreparedHarnessCmd, String> {
    let tpl = if read_only {
        entry
            .read_only_template
            .as_deref()
            .unwrap_or(&entry.run_template)
    } else {
        entry.run_template.as_str()
    };
    let raw_tokens = tokenize_template(tpl);
    if raw_tokens.is_empty() {
        return Err(format!("empty run_template on harness '{}'", entry.id));
    }

    let gw_base = wire::gateway_base_url(cfg_json);
    let gw_root = wire::gateway_root_url(cfg_json);
    let sub_non_prompt = |s: &str| {
        s.replace("{model}", model)
            .replace("{gw_base}", &gw_base)
            .replace("{gw_root}", &gw_root)
    };

    let mut env_map = BTreeMap::new();
    if entry.effective_wire_strategy() == WireStrategy::EnvProfile {
        env_map.extend(parse_env_file(&runtime::expand_home(&entry.config_path)));
    } else {
        let fallback_env =
            runtime::expand_home(&format!("~/.config/locaility/harnesses/{}.env", entry.id));
        if fallback_env.is_file() {
            env_map.extend(parse_env_file(&fallback_env));
        }
    }
    for (k, v) in &entry.env_vars {
        env_map.insert(k.clone(), sub_non_prompt(v));
    }
    env_map.insert("LOCAILITY_API_KEY".into(), "locaility".into());
    env_map.insert("LOCAILITY_AGENT".into(), entry.id.clone());
    if let Some(tid) = task_id.filter(|s| !s.trim().is_empty()) {
        env_map.insert("LOCAILITY_TASK_ID".into(), tid.to_string());
    }

    let mut idx = 0usize;
    while idx < raw_tokens.len() {
        let tok = &raw_tokens[idx];
        if let Some((k, v)) = tok.split_once('=') {
            if !k.is_empty()
                && !tok.contains("{prompt}")
                && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                env_map.insert(k.to_string(), sub_non_prompt(v));
                idx += 1;
                continue;
            }
        }
        break;
    }
    if idx >= raw_tokens.len() {
        return Err(format!(
            "run_template for '{}' contains no executable",
            entry.id
        ));
    }

    let exe_tok = sub_non_prompt(&raw_tokens[idx]);
    let exe_path = detect_binary(entry).unwrap_or_else(|| PathBuf::from(&exe_tok));

    let mut args = Vec::with_capacity(raw_tokens.len() - idx - 1);
    for tok in &raw_tokens[idx + 1..] {
        if tok == "{prompt}" {
            // Discrete OsString/String argument: zero shell parsing!
            args.push(prompt.to_string());
        } else if tok.contains("{prompt}") {
            let prefix_sub = sub_non_prompt(tok);
            args.push(prefix_sub.replace("{prompt}", prompt));
        } else {
            args.push(sub_non_prompt(tok));
        }
    }

    Ok((exe_path, args, env_map))
}

pub(super) fn run_command_bounded(
    mut cmd: Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
) -> std::io::Result<Output> {
    let mut child = cmd.spawn()?;
    if let Some(bytes) = stdin_bytes {
        if let Some(mut sin) = child.stdin.take() {
            let _ = sin.write_all(bytes);
        }
    }
    let out_pipe = child.stdout.take();
    let err_pipe = child.stderr.take();
    let out_h = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = out_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });
    let err_h = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = err_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("subprocess timed out after {}s", timeout.as_secs()),
            ));
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    Ok(Output {
        status,
        stdout: out_h.join().unwrap_or_default(),
        stderr: err_h.join().unwrap_or_default(),
    })
}

pub(super) fn static_slot_snapshots(cfg: &Config) -> Vec<SlotSnapshot> {
    cfg.slots
        .iter()
        .map(|s| SlotSnapshot {
            name: s.name.clone(),
            memory_gib: s.memory_gib,
            model: None,
            ready: false,
            device: s.device.clone().unwrap_or_else(|| "gpu".to_string()),
            node: s.node.clone().unwrap_or_else(|| "local".to_string()),
            in_flight: 0,
            max_concurrency: s.max_concurrency,
            node_healthy: true,
            node_tags: Vec::new(),
        })
        .collect()
}

pub fn run_harness(state_dir: &Path, opts: &RunHarnessOpts) -> Result<RunHarnessReport, String> {
    if opts.prompt.trim().is_empty() {
        return Err("prompt cannot be empty".to_string());
    }
    let raw_cfg = load_config_json(state_dir);
    let mut parsed_cfg = Config::from_value(&raw_cfg).unwrap_or_default();
    parsed_cfg.source_path = Some(state_dir.join("config.json"));
    let (gw_online, live_slots) = crate::hooks::probe::probe_live_slots(&parsed_cfg);
    let slots = if gw_online && !live_slots.is_empty() {
        live_slots
    } else {
        static_slot_snapshots(&parsed_cfg)
    };

    let selector_str = opts
        .harness
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            raw_cfg
                .pointer("/harness/id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "auto".to_string());

    let is_auto = is_valid_auto_selector(&selector_str);
    let harness_mode = if is_auto { "auto" } else { "pinned" }.to_string();
    let entries = load_harnesses(state_dir)?;

    let (target_tier, _) = selector::task_target_tier("code");
    let facet_analysis = extract_prompt_facets(&opts.prompt, None, None);

    // Build ordered `(HarnessEntry, model_name, node_name)` attempt plan.
    let mut plan: Vec<(HarnessEntry, String, String)> = Vec::new();
    if is_auto {
        let pool = resolve_auto_harness_pool(state_dir, &raw_cfg);
        if pool.eligible.is_empty() {
            return Err(
                "no installed and LocAIlity-wired harnesses in auto pool; run 'locaility harness select <id> --install' first"
                    .to_string(),
            );
        }
        let intent = parse_auto_intent(
            Some(&selector_str),
            None,
            Some(&opts.prompt),
            opts.read_only,
        )
        .unwrap_or(AutoHarnessIntent::General);
        let rng_seed = opts
            .rng_seed
            .or_else(|| opts.dry_run.then_some(0x5eed_cafe));
        let ranked = rank_joint_arms_for_facet(
            &parsed_cfg,
            &slots,
            &pool.eligible,
            state_dir,
            intent,
            target_tier,
            Some("code"),
            Some(&facet_analysis),
            opts.read_only,
            rng_seed,
        );
        let max_attempts = if !opts.dry_run && parsed_cfg.router.auto_step_up_on_retry {
            2usize
        } else {
            1usize
        };
        for arm in ranked {
            if let Some(explicit_m) = opts
                .model
                .as_deref()
                .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("auto"))
            {
                if arm.model != explicit_m {
                    continue;
                }
            }
            let Some(h_entry) = pool.eligible.iter().find(|h| h.id == arm.harness) else {
                continue;
            };
            if plan
                .iter()
                .any(|(eh, em, _)| eh.id == h_entry.id && em == &arm.model)
            {
                continue;
            }
            plan.push((h_entry.clone(), arm.model, arm.node));
            if plan.len() >= max_attempts {
                break;
            }
        }
        if plan.is_empty() {
            let fallback_m = opts
                .model
                .clone()
                .unwrap_or_else(|| "auto:code".to_string());
            plan.push((pool.eligible[0].clone(), fallback_m, "local".to_string()));
        }
    } else {
        let entry = entries
            .iter()
            .find(|e| e.id == selector_str)
            .cloned()
            .ok_or_else(|| format!("unknown harness '{selector_str}'"))?;
        let model = match opts
            .model
            .as_deref()
            .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("auto"))
        {
            Some(m) => m.to_string(),
            None => {
                let req = PickRequest {
                    task: Some("code".to_string()),
                    require_downloaded: false,
                    ..PickRequest::default()
                };
                let bctx = BanditContext {
                    state_dir: Some(state_dir.to_path_buf()),
                    ..BanditContext::default()
                };
                selector::select_model_with_bandit(&parsed_cfg, &slots, &|_| true, &req, &bctx)
                    .map(|p| p.model)
                    .or_else(|_| parsed_cfg.default_model.clone().ok_or(()))
                    .unwrap_or_else(|_| "auto:code".to_string())
            }
        };
        plan.push((entry, model, "local".to_string()));
    }

    if opts.dry_run {
        let (ref entry, ref model, ref node) = plan[0];
        let (exe, args, _) = build_argv_and_env(
            entry,
            model,
            &opts.prompt,
            opts.read_only,
            &raw_cfg,
            opts.task_id.as_deref(),
        )?;
        let mut argv = vec![exe.display().to_string()];
        argv.extend(args);
        return Ok(RunHarnessReport {
            selected_harness: entry.id.clone(),
            selected_model: model.clone(),
            selected_node: node.clone(),
            harness_mode,
            failover_occurred: false,
            dry_run: true,
            final_exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
            attempts: vec![HarnessAttemptSummary {
                harness: entry.id.clone(),
                model: model.clone(),
                node: node.clone(),
                argv,
                exit_code: 0,
                duration_ms: 0,
            }],
            bridge_verification: Vec::new(),
        });
    }

    let default_fp = local_hardware_fingerprint(&parsed_cfg, &slots);
    let node_fps = build_node_fingerprints(&parsed_cfg, &slots, None);
    let aug_path = augmented_user_path(current_home_dir().as_deref());
    let work_cwd = opts
        .cwd
        .clone()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let max_verify_rounds = opts.max_verify_rounds.unwrap_or(3).clamp(1, 5);
    let mut attempts = Vec::new();
    let mut bridge_verification = Vec::new();
    let mut last_stdout = String::new();
    let mut last_stderr = String::new();
    let mut final_code = 1;
    let mut chosen_h = plan[0].0.id.clone();
    let mut chosen_m = plan[0].1.clone();
    let mut chosen_n = plan[0].2.clone();

    for (entry, model, node) in plan {
        let before_files = snapshot_verifiable_files(&work_cwd);
        let (exe, args, env_map) = build_argv_and_env(
            &entry,
            &model,
            &opts.prompt,
            opts.read_only,
            &raw_cfg,
            opts.task_id.as_deref(),
        )?;
        let mut argv_disp = vec![exe.display().to_string()];
        argv_disp.extend(args.clone());

        let mut cmd = Command::new(&exe);
        cmd.args(&args)
            .env("PATH", &aug_path)
            .envs(&env_map)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(ref cwd) = opts.cwd {
            cmd.current_dir(cwd);
        }
        if entry.stdin_prompt {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }

        let started = Instant::now();
        let out_res = if entry.stdin_prompt {
            cmd.spawn().and_then(|mut child| {
                if let Some(mut sin) = child.stdin.take() {
                    let _ = sin.write_all(opts.prompt.as_bytes());
                }
                child.wait_with_output()
            })
        } else {
            cmd.output()
        };

        let (mut code, mut stdout_s, mut stderr_s) = match out_res {
            Ok(out) => (
                out.status.code().unwrap_or(1),
                String::from_utf8_lossy(&out.stdout).into_owned(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            ),
            Err(e) => (127, String::new(), format!("spawn error: {e}")),
        };

        let mut used_bridge_id = String::new();
        if code == 0 {
            let verify_out = run_closed_loop_if_applicable(
                state_dir,
                &raw_cfg,
                &parsed_cfg,
                &entry,
                &model,
                &opts.prompt,
                &work_cwd,
                &before_files,
                is_auto,
                opts.read_only,
                opts.verify_bridge,
                max_verify_rounds,
                opts.task_id.as_deref(),
            );
            stdout_s.push_str(&verify_out.extra_stdout);
            stderr_s.push_str(&verify_out.extra_stderr);
            if !verify_out.final_passed {
                code = 1;
            }
            if let Some(bid) = verify_out.bridge_id {
                used_bridge_id = bid;
            }
            bridge_verification = verify_out.rounds;
        }
        if used_bridge_id.is_empty() {
            if let Some(first_hint) = facet_analysis.bridge_hints.first() {
                used_bridge_id = first_hint.clone();
            }
        }
        let dur_ms = started.elapsed().as_millis() as u64;

        if let Ok(conn) = open_readwrite(state_dir) {
            let node_fp = node_fps
                .get(&node)
                .map(String::as_str)
                .unwrap_or(&default_fp);
            let dev = slots
                .iter()
                .find(|s| s.norm_node() == node)
                .map_or("gpu", |s| s.device.as_str());
            let wh_opt = live_node_watts(Some(&conn), &node, dev)
                .map(|w| (w * (dur_ms as f64 / 3_600_000.0)).max(0.0));
            let key = HarnessScorecardKey::new(&node, node_fp, &model, &entry.id, target_tier);
            let _ = record_harness_outcome(
                &conn,
                &key,
                code == 0,
                code != 0,
                Some(dur_ms as f64),
                None,
                wh_opt,
                parsed_cfg.router.ewma_alpha,
            );
            if facet_analysis.primary_facet.as_str() != "general" {
                let _ = crate::scorecard::joint_arm_store::record_joint_arm_lineage_outcome(
                    &conn,
                    &node,
                    node_fp,
                    &model,
                    &entry.id,
                    &used_bridge_id,
                    Some(facet_analysis.primary_facet.as_str()),
                    target_tier,
                    code == 0,
                    code != 0,
                    Some(dur_ms as f64),
                    None,
                    wh_opt,
                    parsed_cfg.router.ewma_alpha,
                );
            }
            crate::scorecard::cache::invalidate_state_dir(state_dir);
        }

        chosen_h = entry.id.clone();
        chosen_m = model.clone();
        chosen_n = node.clone();
        final_code = code;
        last_stdout = stdout_s;
        last_stderr = stderr_s;

        attempts.push(HarnessAttemptSummary {
            harness: entry.id,
            model,
            node,
            argv: argv_disp,
            exit_code: code,
            duration_ms: dur_ms,
        });

        if code == 0 {
            break;
        }
    }

    Ok(RunHarnessReport {
        selected_harness: chosen_h,
        selected_model: chosen_m,
        selected_node: chosen_n,
        harness_mode,
        failover_occurred: attempts.len() > 1,
        dry_run: false,
        final_exit_code: final_code,
        stdout: last_stdout,
        stderr: last_stderr,
        attempts,
        bridge_verification,
    })
}
