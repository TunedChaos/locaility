// crates/locaility-domain/src/hooks/install_cli.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! CLI entry point and reporting for `locaility hooks <install|check|remove>`.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::{run_platform_action, HookPlatform, HOOKS_USAGE};
use crate::cli_kit::take_opt_val;
use crate::hooks::subagent_profiles::{run_subagent_profiles_action, SubagentProfilePlatform};
use crate::runtime;

pub fn cmd_hooks(argv: &[String], state_dir: &Path) -> i32 {
    if argv.is_empty() || matches!(argv[0].as_str(), "-h" | "--help" | "help") {
        println!("{HOOKS_USAGE}");
        return 0;
    }
    let action = argv[0].as_str();
    if !matches!(action, "install" | "check" | "remove") {
        eprintln!("locaility hooks: expected install | check | remove (got '{action}')");
        return 2;
    }
    let mut plats: Vec<HookPlatform> = Vec::new();
    let mut profile_plats: Vec<SubagentProfilePlatform> = Vec::new();
    let mut want_git = false;
    let mut all = false;
    let mut dry_run = false;
    let mut as_json = false;
    let mut out_path: Option<PathBuf> = None;
    let mut project: Option<PathBuf> = None;

    let mut i = 1;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--platform" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) if v.trim().eq_ignore_ascii_case("git") => want_git = true,
                Ok(v) if v.trim().eq_ignore_ascii_case("opencode") => {
                    profile_plats.push(SubagentProfilePlatform::Opencode);
                }
                Ok(v) => match HookPlatform::parse(&v) {
                    Some(p) => {
                        plats.push(p);
                        if let Some(sp) = SubagentProfilePlatform::parse(&v) {
                            profile_plats.push(sp);
                        }
                    }
                    None => {
                        eprintln!(
                            "locaility hooks: unknown platform '{v}' (expected claude|antigravity|cursor|gemini|opencode|generic|git)"
                        );
                        return 2;
                    }
                },
                Err(e) => {
                    eprintln!("locaility hooks: {e}");
                    return 2;
                }
            },
            "--project" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => project = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("locaility hooks: {e}");
                    return 2;
                }
            },
            "--out" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => out_path = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("locaility hooks: {e}");
                    return 2;
                }
            },
            "--all" => all = true,
            "--dry-run" => dry_run = true,
            "--json" => as_json = true,
            other => {
                eprintln!("locaility hooks: unknown option {other}");
                return 2;
            }
        }
        i += 1;
    }

    if out_path.is_some() && plats.is_empty() && profile_plats.is_empty() && !want_git {
        plats.push(HookPlatform::Generic);
    }
    let explicit_filter = !plats.is_empty() || !profile_plats.is_empty() || want_git;
    let selected: Vec<HookPlatform> = if explicit_filter {
        plats
    } else if all {
        HookPlatform::all().to_vec()
    } else {
        HookPlatform::all()
            .iter()
            .copied()
            .filter(|p| p.is_detected())
            .collect()
    };
    let selected_profiles: Vec<SubagentProfilePlatform> = if out_path.is_some() {
        Vec::new()
    } else if explicit_filter {
        profile_plats
    } else if all {
        SubagentProfilePlatform::all().to_vec()
    } else {
        SubagentProfilePlatform::all()
            .iter()
            .copied()
            .filter(|p| p.is_detected(None))
            .collect()
    };

    let mut results = Vec::new();
    let mut all_ok = true;
    let mut any_changed = false;
    if want_git
        && !crate::hooks::git_hook::append_git_cli_result(
            project.as_deref(),
            out_path.as_deref(),
            state_dir,
            action,
            dry_run,
            as_json,
            &mut results,
        )
    {
        all_ok = false;
    }
    for p in selected.iter().copied() {
        let target = if let Some(ref o) = out_path {
            o.clone()
        } else {
            p.target_for(project.as_deref())
        };
        match run_platform_action(p, &target, action, dry_run) {
            Ok(res) => {
                if action == "check" && res["status"].as_str() != Some("ok") {
                    all_ok = false;
                }
                if matches!(res["action"].as_str(), Some("create" | "update" | "remove"))
                    && !dry_run
                {
                    any_changed = true;
                }
                if !as_json {
                    let verb = res
                        .get("status")
                        .or_else(|| res.get("action"))
                        .and_then(Value::as_str)
                        .unwrap_or("ok");
                    let prefix = if dry_run && verb != "unchanged" && action != "check" {
                        format!("would {verb}")
                    } else {
                        verb.to_string()
                    };
                    println!("  {prefix:<12} {:<12} {}", p.id(), target.display());
                }
                results.push(res);
            }
            Err(e) => {
                all_ok = false;
                if !as_json {
                    eprintln!("  ERROR        {:<12} {}: {e}", p.id(), target.display());
                }
                results.push(json!({
                    "platform": p.id(),
                    "path": target.display().to_string(),
                    "status": "error",
                    "error": e,
                }));
            }
        }
    }

    for sp in selected_profiles {
        let agents_dir = sp.agents_dir(project.as_deref(), None);
        match run_subagent_profiles_action(sp, &agents_dir, action, dry_run) {
            Ok(items) => {
                for item in items {
                    if action == "check"
                        && !matches!(item["status"].as_str(), Some("ok" | "preserved_user_file"))
                    {
                        all_ok = false;
                    }
                    if matches!(
                        item["action"].as_str(),
                        Some("create" | "update" | "remove")
                    ) && !dry_run
                    {
                        any_changed = true;
                    }
                    if !as_json {
                        let verb = item
                            .get("status")
                            .or_else(|| item.get("action"))
                            .and_then(Value::as_str)
                            .unwrap_or("ok");
                        let prefix = if dry_run
                            && !matches!(verb, "unchanged" | "preserved_user_file")
                            && action != "check"
                        {
                            format!("would {verb}")
                        } else {
                            verb.to_string()
                        };
                        let shown = item.get("path").and_then(Value::as_str).unwrap_or("");
                        println!("  {prefix:<12} {:<12} {shown}", sp.id());
                    }
                    results.push(item);
                }
            }
            Err(e) => {
                all_ok = false;
                if !as_json {
                    eprintln!(
                        "  ERROR        {:<12} {}: {e}",
                        sp.id(),
                        agents_dir.display()
                    );
                }
                results.push(json!({
                    "kind": "subagent_profile",
                    "platform": sp.id(),
                    "path": agents_dir.display().to_string(),
                    "status": "error",
                    "error": e,
                }));
            }
        }
    }

    let audit_rep = if action == "check" && out_path.is_none() && !(want_git && selected.is_empty())
    {
        let home = runtime::expand_home("~");
        let cur_cli =
            runtime::which("cursor-agent").is_some() || runtime::which("cursor").is_some();
        let rep = crate::hooks::audit::audit_hooks_and_mcp(&home, project.as_deref(), cur_cli);
        if !rep.ok {
            all_ok = false;
            if !as_json {
                for f in &rep.findings {
                    println!(
                        "  warn         {:<12} [{}] {}",
                        f.platform, f.code, f.message
                    );
                }
            }
        }
        Some(rep)
    } else {
        None
    };

    if as_json {
        let mut body = json!({
            "ok": all_ok,
            "action": action,
            "dry_run": dry_run,
            "results": results,
            "reload_reminder": crate::hooks::audit::RELOAD_TRUST_REMINDER,
        });
        if let Some(rep) = audit_rep {
            body["findings"] = serde_json::to_value(rep.findings).unwrap_or_else(|_| json!([]));
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&body).unwrap_or_default()
        );
    } else if dry_run && action != "check" {
        println!("(dry run: nothing was written)");
    } else if any_changed || (action == "check" && !all_ok) {
        println!("note: {}", crate::hooks::audit::RELOAD_TRUST_REMINDER);
    }

    if action == "check" && !all_ok {
        1
    } else {
        0
    }
}
