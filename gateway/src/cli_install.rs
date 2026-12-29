// gateway/src/cli_install.rs
//! Native Rust `locaility install` and `locaility update` subcommands.

use std::io::{self, IsTerminal};
use std::path::Path;

use serde_json::{json, Value};

use crate::cli_kit::{
    load_config_json, load_platforms, render_rules_for, saved_rules_choice, select_platforms,
    take_opt_val,
};
use crate::cli_rules::write_rules_list_with_roles;
use crate::config::Config;
use crate::hardware;
use crate::hardware_caps::{self, FleetDriftReport};
use crate::kit;
use crate::planner::{self, LayoutOption, DEFAULT_CONTEXT};
use crate::rules;
use crate::runtime;
use crate::version;

#[path = "cli_install_bin.rs"]
mod bin_install;
#[path = "cli_install_role.rs"]
pub(crate) mod role;

use bin_install::build_rust_gateway;
pub(crate) use bin_install::link_multicall_rust;
pub use bin_install::prompt_line;
pub(crate) use role::build_layout_slots_json;
use role::MachineRole;

pub fn cmd_install(argv: &[String], state_dir: &Path, is_update: bool) -> i32 {
    cmd_install_with_info(argv, state_dir, is_update, None)
}

pub(crate) fn cmd_install_with_info(
    argv: &[String],
    state_dir: &Path,
    is_update: bool,
    override_info: Option<hardware::HardwareInfo>,
) -> i32 {
    if is_update {
        if !state_dir.join("config.json").is_file() {
            println!("no existing install found; running install");
        }
        let inst = version::installed_version(state_dir);
        println!(
            "== Update: installed {}, repository {}",
            inst.as_deref().unwrap_or("unknown"),
            version::kit_version(state_dir)
        );
    }
    let mut layout_arg: Option<String> = None;
    let mut profile_arg: Option<String> = None;
    let mut resources_arg: Option<String> = None;
    let mut runtime_arg: Option<String> = None;
    let mut context = DEFAULT_CONTEXT;
    let mut platforms = Vec::new();
    let mut worker_platforms = Vec::new();
    let mut exclude_platforms = Vec::new();
    let mut role_arg: Option<String> = None;
    let mut force_rules = false;
    let mut no_rules = false;
    let mut no_link = false;
    let mut bin_dir = runtime::expand_home("~/.local/bin");
    let mut level_arg: Option<&'static str> = None;
    let mut rounds_arg: Option<usize> = None;
    let mut send_backs_arg: Option<usize> = None;
    let mut prune_unused_arg: Option<bool> = None;
    let mut from_source = false;
    let mut no_build = false;
    let mut harness_arg: Option<String> = None;
    let mut install_harness = false;
    let mut yes = false;
    let mut reconfigure = false;
    let mut dry_run = false;
    let mut offline = false;
    let mut self_update = false;
    let mut self_version: Option<String> = None;

    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--layout" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => layout_arg = Some(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            },
            "--resources" => {
                match take_opt_val(argv, &mut i, inline, k) {
                    Ok(v) if crate::resources::preset(&v).is_some() => resources_arg = Some(v),
                    Ok(v) => {
                        eprintln!("locaility: --resources must be dedicated, shared, or light (got '{v}')");
                        return 2;
                    }
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return 2;
                    }
                }
            }
            "--profile" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => profile_arg = Some(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            },
            "--runtime" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => runtime_arg = Some(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            },
            "--context" => match take_opt_val(argv, &mut i, inline, k)
                .and_then(|v| v.parse().map_err(|_| "bad --context".into()))
            {
                Ok(n) => context = n,
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            },
            "--platform" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => platforms.push(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            },
            "--worker-platform" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => worker_platforms.push(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            },
            "--exclude-platform" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => exclude_platforms.push(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            },
            "--bin-dir" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => bin_dir = runtime::expand_home(&v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            },
            "--iteration-level" => {
                let res =
                    take_opt_val(argv, &mut i, inline, k).and_then(|v| rules::normalize_level(&v));
                match res {
                    Ok(l) => level_arg = Some(l),
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return 2;
                    }
                }
            }
            "--max-rounds" => {
                let res = take_opt_val(argv, &mut i, inline, k).and_then(|v| {
                    v.parse::<usize>()
                        .ok()
                        .filter(|&n| n >= 1)
                        .ok_or_else(|| format!("--max-rounds must be >= 1, got {v}"))
                });
                match res {
                    Ok(n) => rounds_arg = Some(n),
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return 2;
                    }
                }
            }
            "--max-send-backs" => {
                let res = take_opt_val(argv, &mut i, inline, k).and_then(|v| {
                    v.parse::<usize>()
                        .map_err(|_| format!("--max-send-backs must be >= 0, got {v}"))
                });
                match res {
                    Ok(n) => send_backs_arg = Some(n),
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return 2;
                    }
                }
            }
            "--prune-unused" => {
                let res = take_opt_val(argv, &mut i, inline, k).and_then(|v| {
                    match v.trim().to_ascii_lowercase().as_str() {
                        "true" | "yes" | "on" | "1" => Ok(true),
                        "false" | "no" | "off" | "0" => Ok(false),
                        _ => Err(format!("--prune-unused must be true or false, got '{v}'")),
                    }
                });
                match res {
                    Ok(b) => prune_unused_arg = Some(b),
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return 2;
                    }
                }
            }
            "--gateway" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) if matches!(v.as_str(), "rust" | "auto") => {}
                Ok(v) if v == "python" => {
                    eprintln!(
                        "locaility: the Python backup gateway was removed in 0.7.2 (last shipped in v0.7.0); use the standalone Rust binary or --from-source"
                    );
                    return 2;
                }
                Ok(v) => {
                    eprintln!("locaility: invalid --gateway '{v}' (use rust or auto)");
                    return 2;
                }
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            },
            "--from-source" => from_source = true,
            "--no-build" => no_build = true,
            "--install-rust" => {}
            "--harness" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => harness_arg = Some(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            },
            "--install-harness" => install_harness = true,
            "--role" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => role_arg = Some(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            },
            "--rules" => force_rules = true,
            "--no-rules" => no_rules = true,
            "--no-link" => no_link = true,
            "--yes" => yes = true,
            "--reconfigure" => reconfigure = true,
            "--dry-run" => dry_run = true,
            "--offline" => offline = true,
            "--self" => {
                if !is_update {
                    eprintln!("locaility: --self is only valid with `locaility update`");
                    return 2;
                }
                self_update = true;
            }
            "--version" => {
                if !is_update {
                    eprintln!("locaility: --version is only valid with `locaility update --self`");
                    return 2;
                }
                match take_opt_val(argv, &mut i, inline, k) {
                    Ok(v) => self_version = Some(v),
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return 2;
                    }
                }
            }
            other => {
                eprintln!("locaility: unknown option {other}");
                return 2;
            }
        }
        i += 1;
    }

    if is_update && !dry_run && !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        if let Err(msg) = crate::setup::enforce::check_unattended_update(state_dir, yes) {
            eprintln!("locaility: {msg}");
            return 3;
        }
    }
    if self_version.is_some() && !self_update {
        eprintln!("locaility: --version requires --self");
        return 2;
    }
    if self_update {
        return crate::cli_self_update::handle_self_update_cmd(
            argv,
            state_dir,
            &bin_dir,
            self_version,
            dry_run,
        );
    }

    let profile_arg_present = profile_arg.is_some();
    let layout_arg_present = layout_arg.is_some();
    let info = match override_info {
        Some(i) => i,
        None => match hardware::detect_info() {
            Ok(i) => i,
            Err(e) => {
                eprintln!("locaility: {e}");
                return 2;
            }
        },
    };
    let profile = profile_arg.unwrap_or_else(|| info.profile.clone());
    let options = planner::plan_layouts(&info, Some(&profile), context);
    if options.is_empty() {
        println!("no layout fits this machine; see profiles/{profile}.md");
        return 3;
    }
    println!("== Hardware: profile {profile}");
    for r in &info.reasons {
        println!("  - {r}");
    }
    println!("\n== Layouts that fit, with headroom\n");
    print!("{}", planner::format_options(&options));

    let mut cfg_val = load_config_json(state_dir);
    let interactive_role =
        !yes && !dry_run && (!is_update || reconfigure) && io::stdin().is_terminal();
    let machine_role = match role::resolve_role(role_arg.as_deref(), &cfg_val, interactive_role) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    if machine_role == MachineRole::Worker && !force_rules && platforms.is_empty() {
        no_rules = true;
    }
    let saved_id = cfg_val
        .pointer("/layout/id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut default_id = options
        .iter()
        .find(|o| o.recommended)
        .unwrap_or(&options[0])
        .id
        .clone();
    if let Some(sid) = saved_id.filter(|id| options.iter().any(|o| &o.id == id)) {
        default_id = sid;
    }
    let answer = layout_arg.unwrap_or_else(|| {
        if yes || dry_run || (is_update && !reconfigure) {
            default_id.clone()
        } else {
            prompt_line("Choose a layout", &default_id)
        }
    });
    let chosen: &LayoutOption = match planner::choose_layout(&options, &answer) {
        Ok(o) => o,
        Err(e) => {
            println!("{e}");
            return 2;
        }
    };

    let (saved_level, saved_rounds, saved_send_backs) = saved_rules_choice(state_dir);
    let saved_has_send_backs = cfg_val
        .pointer("/rules/max_send_backs")
        .and_then(Value::as_u64)
        .is_some();

    // A fresh interactive install asks for the iteration level and, for
    // iterate, the fix-round and send-back caps; explicit flags always win.
    // Dry runs never block waiting for stdin prompts.
    if !yes
        && !dry_run
        && !is_update
        && machine_role != MachineRole::Worker
        && io::stdin().is_terminal()
    {
        if level_arg.is_none() {
            let answer = prompt_line(
                "Iteration level (1=single, 2=iterate, 3=local-only)",
                saved_level,
            );
            match rules::normalize_level(&answer) {
                Ok(l) => level_arg = Some(l),
                Err(e) => {
                    println!("{e}");
                    return 2;
                }
            }
        }
        if level_arg.unwrap_or(saved_level) == "iterate" {
            if rounds_arg.is_none() {
                let answer = prompt_line("Max local fix rounds", &saved_rounds.to_string());
                match answer.parse::<usize>().ok().filter(|&n| n >= 1) {
                    Some(n) => rounds_arg = Some(n),
                    None => {
                        println!("--max-rounds must be >= 1");
                        return 2;
                    }
                }
            }
            if send_backs_arg.is_none() {
                let answer = prompt_line(
                    "Max cloud-to-local send-backs (0=disable)",
                    &saved_send_backs.to_string(),
                );
                match answer.parse::<usize>() {
                    Ok(n) => send_backs_arg = Some(n),
                    Err(_) => {
                        println!("--max-send-backs must be >= 0");
                        return 2;
                    }
                }
            }
        }
        if prune_unused_arg.is_none() {
            let answer = prompt_line(
                "Enable unused-model pruning recommendations? (true/false)",
                "true",
            );
            match answer.trim().to_ascii_lowercase().as_str() {
                "" | "true" | "yes" | "on" | "1" => prune_unused_arg = Some(true),
                "false" | "no" | "off" | "0" => prune_unused_arg = Some(false),
                _ => {
                    println!("--prune-unused must be true or false");
                    return 2;
                }
            }
        }
    }
    let level = level_arg.unwrap_or(saved_level);
    let rounds = rounds_arg.unwrap_or(saved_rounds);
    let send_backs = send_backs_arg.unwrap_or(saved_send_backs);

    let existing_slots: Vec<Value> = cfg_val
        .get("slots")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let preserve_existing_slots = is_update
        && !reconfigure
        && !layout_arg_present
        && !profile_arg_present
        && !existing_slots.is_empty();
    let obj = cfg_val.as_object_mut().unwrap();
    if preserve_existing_slots {
        if let Some(rt) = runtime_arg {
            obj.insert("runtime".into(), json!(rt));
        } else {
            obj.entry("runtime")
                .or_insert_with(|| json!(chosen.runtime));
        }
        obj.entry("profile").or_insert_with(|| json!(profile));
    } else {
        let effective_rt = runtime_arg.unwrap_or_else(|| chosen.runtime.clone());
        obj.insert("runtime".into(), json!(effective_rt));
        obj.insert("profile".into(), json!(profile));
    }
    obj.entry("host").or_insert_with(|| json!("127.0.0.1"));
    obj.entry("backend_port").or_insert_with(|| json!(18766));
    let gw = obj
        .entry("gateway")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .unwrap();
    for (k, v) in [
        ("enabled", json!(true)),
        ("host", json!("127.0.0.1")),
        ("port", json!(18765)),
        ("queue_timeout_s", json!(600)),
        ("max_queue", json!(64)),
        ("load_timeout_s", json!(900)),
        ("admin_token_env", json!("LOCAILITY_ADMIN_TOKEN")),
    ] {
        gw.entry(k).or_insert(v);
    }
    if !preserve_existing_slots {
        obj.insert(
            "layout".into(),
            json!({"id": chosen.id, "name": chosen.name, "context": chosen.context, "examples": chosen.examples}),
        );
        let mut slots_json = build_layout_slots_json(chosen);
        // Never drop configured remote worker slots when rebuilding local slots.
        for slot in &existing_slots {
            if slot
                .get("node")
                .and_then(Value::as_str)
                .is_some_and(|n| !n.is_empty() && n != "local")
            {
                slots_json.push(slot.clone());
            }
        }
        obj.insert("slots".into(), Value::Array(slots_json));
    }
    obj.entry("models").or_insert_with(|| json!({}));
    let mut rules_map = obj
        .get("rules")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    rules_map.insert("iteration_level".into(), json!(level));
    rules_map.insert("max_rounds".into(), json!(rounds));
    // On update, only carry max_send_backs forward when it was already
    // configured or the user just set it; a fresh install always writes it.
    if !is_update || send_backs_arg.is_some() || saved_has_send_backs {
        rules_map.insert("max_send_backs".into(), json!(send_backs));
    }
    if !worker_platforms.is_empty() || !exclude_platforms.is_empty() {
        let roles_val = rules_map
            .entry("platform_roles".to_string())
            .or_insert_with(|| json!({}));
        if !roles_val.is_object() {
            *roles_val = json!({});
        }
        let roles_map = roles_val.as_object_mut().unwrap();
        for id in &worker_platforms {
            roles_map.insert(id.clone(), json!("worker"));
        }
        for id in &exclude_platforms {
            roles_map.insert(id.clone(), json!("skip"));
        }
    }
    obj.insert("rules".into(), Value::Object(rules_map));
    if !is_update || prune_unused_arg.is_some() {
        let prune_enabled = prune_unused_arg.unwrap_or(true);
        let cleanup_val = obj.entry("models_cleanup").or_insert_with(|| json!({}));
        if !cleanup_val.is_object() {
            *cleanup_val = json!({});
        }
        cleanup_val["prune_unused"] = json!(prune_enabled);
    }

    if preserve_existing_slots {
        println!(
            "\n== Config: {} (preserved {} existing slot(s); pass --reconfigure to rebuild local slots)",
            state_dir.join("config.json").display(),
            existing_slots.len()
        );
    } else {
        println!(
            "\n== Config: {} ({}, {} slot(s) x {:.1} GiB)",
            state_dir.join("config.json").display(),
            chosen.name,
            chosen.slots,
            chosen.slot_memory_gib
        );
    }

    if !dry_run {
        match version::backup_config(state_dir) {
            Ok(Some(b)) => println!("  written  backup: {}", b.display()),
            Ok(None) => println!("  written"),
            Err(e) => eprintln!("  backup warning: {e}"),
        }
    }

    let gw_obj = obj
        .entry("gateway")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .unwrap();
    gw_obj.insert("impl".into(), json!("rust"));

    if !no_link {
        if let Err(e) = build_rust_gateway(state_dir, &bin_dir, from_source, no_build, dry_run, obj)
        {
            eprintln!("  ERROR: Rust gateway install failed: {e}");
            return 4;
        }
    }

    if machine_role != MachineRole::Worker {
        let setup_opts = crate::setup::ProgressiveOpts {
            yes,
            dry_run,
            reconfigure,
            harness_arg: harness_arg.as_deref(),
            install_harness,
        };
        if let Err(e) =
            crate::setup::run_progressive(state_dir, &mut cfg_val, &profile, &setup_opts)
        {
            eprintln!("locaility: setup step failed: {e}");
            return 2;
        }
    }
    {
        let setup_obj = cfg_val
            .as_object_mut()
            .unwrap()
            .entry("setup")
            .or_insert_with(|| json!({}));
        if !setup_obj.is_object() {
            *setup_obj = json!({});
        }
        setup_obj["machine_role"] = json!(machine_role.as_str());
    }

    if is_update {
        let interactive = !yes && !dry_run && io::stdin().is_terminal();
        if let Err(e) = crate::setup::options::run_post_update_option_prompts(
            state_dir,
            &mut cfg_val,
            interactive,
            dry_run,
        ) {
            eprintln!("locaility: option prompt step failed: {e}");
            return 2;
        }
    } else if !dry_run {
        let _ = crate::setup::options::mark_all_seen(state_dir, &cfg_val);
    }

    let prefs_interactive = !yes && !dry_run && io::stdin().is_terminal();
    if let Err(e) = crate::setup::after_install(state_dir, &mut cfg_val, prefs_interactive, dry_run)
    {
        eprintln!("locaility: preferences step failed: {e}");
        return 2;
    }

    // Setup may have adjusted rules.max_send_backs, so re-read the final
    // value before rendering the rule files.
    let final_send_backs = cfg_val
        .pointer("/rules/max_send_backs")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(send_backs);
    if level == "iterate" {
        println!(
            "== Iteration level: {level} (max_rounds: {rounds}, max_send_backs: {final_send_backs})"
        );
    } else {
        println!("== Iteration level: {level}");
    }

    if let Some(preset) = resources_arg.as_deref() {
        if !cfg_val.is_object() {
            cfg_val = serde_json::json!({});
        }
        let res = cfg_val
            .as_object_mut()
            .unwrap()
            .entry("resources")
            .or_insert_with(|| serde_json::json!({}));
        if !res.is_object() {
            *res = serde_json::json!({});
        }
        res["preset"] = serde_json::json!(preset);
        println!(
            "== Resources: preset {preset}{}",
            if dry_run { " (dry run)" } else { "" }
        );
    }

    let drift_report = check_fleet_hardware_drift(&cfg_val, &info);
    role::print_fleet_drift(&drift_report, &cfg_val);

    if !dry_run {
        crate::schema::stamp_config_schema_version(&mut cfg_val);
        if let Err(e) = kit::atomic_write(
            &state_dir.join("config.json"),
            serde_json::to_string_pretty(&cfg_val)
                .unwrap_or_default()
                .as_bytes(),
            None,
        ) {
            eprintln!("locaility: {e}");
            return 2;
        }
        if let Some(root) = kit::find_kit_root(state_dir) {
            let _ = kit::save_kit_root(state_dir, &root);
        }
        let _ = version::record_installed(state_dir, &version::kit_version(state_dir));
        crate::profiles::sync::sync_on_install_best_effort(state_dir, offline);
    }
    if is_update && !no_link {
        crate::service::restart_after_update_if_idle(
            state_dir,
            &version::kit_version(state_dir),
            dry_run,
        );
    }

    if !no_rules {
        if let Ok(all_plats) = load_platforms(state_dir) {
            if let Ok(selected) = select_platforms(all_plats, &platforms, false) {
                if let Ok(text) = render_rules_for(state_dir, level, rounds, final_send_backs) {
                    println!("\n== Rule files");
                    let backup_dir = crate::cli_rules::rule_backup_dir(state_dir);
                    write_rules_list_with_roles(
                        &selected,
                        &text,
                        None,
                        dry_run,
                        &cfg_val,
                        &worker_platforms,
                        &exclude_platforms,
                        Some(&backup_dir),
                    );
                }
            }
        }
    }
    let role_code = role::finish_worker_role(
        state_dir,
        machine_role,
        !yes && !dry_run && !is_update && io::stdin().is_terminal(),
        dry_run,
    );
    if role_code != 0 {
        return role_code;
    }
    println!(
        "\n== Version: {}{}",
        version::kit_version(state_dir),
        if dry_run {
            " (dry run: not recorded)"
        } else {
            " (recorded as installed)"
        }
    );
    0
}

/// Probe live hardware for the local host and all configured remote nodes in
/// `cfg_val`, returning drift warnings without rewriting `config.json`.
pub(crate) fn check_fleet_hardware_drift(
    cfg_val: &Value,
    local_info: &hardware::HardwareInfo,
) -> FleetDriftReport {
    let cfg = Config::from_value(cfg_val).unwrap_or_default();
    hardware_caps::probe_configured_nodes_drift(&cfg, Some(local_info), 3.0)
}

#[cfg(test)]
#[path = "cli_install_tests.rs"]
mod tests;
