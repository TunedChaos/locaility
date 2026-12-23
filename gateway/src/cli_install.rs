// gateway/src/cli_install.rs
//! Native Rust `locaility install` and `locaility update` subcommands.

use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Map, Value};

#[cfg(windows)]
use crate::cli_install_win::install_windows_entry;
use crate::cli_install_win::MULTICALL_LINKS;
use crate::cli_kit::{
    load_config_json, load_platforms, render_rules_for, saved_rules_choice, select_platforms,
    take_opt_val, write_rules_list,
};
use crate::config::Config;
use crate::hardware;
use crate::hardware_caps::{self, FleetDriftReport};
use crate::kit;
use crate::planner::{self, LayoutOption, DEFAULT_CONTEXT};
use crate::rules;
use crate::runtime;
use crate::version;

/// Prompt for a line, returning `default` on empty input or EOF.
pub fn prompt_line(prompt: &str, default: &str) -> String {
    if !io::stdin().is_terminal() {
        return default.to_string();
    }
    print!("{prompt} [{default}]: ");
    let _ = io::stdout().flush();
    let mut line = String::new();
    if io::stdin().read_line(&mut line).is_err() {
        return default.to_string();
    }
    let trimmed = line.trim();
    if trimmed.is_empty() {
        default.to_string()
    } else {
        trimmed.to_string()
    }
}

fn find_cargo_tool(name: &str) -> Option<PathBuf> {
    if let Some(p) = runtime::which(name) {
        return Some(p);
    }
    let ext = if cfg!(windows) { ".exe" } else { "" };
    let cand = runtime::expand_home(&format!("~/.cargo/bin/{name}{ext}"));
    cand.is_file().then_some(cand)
}

fn link_multicall_rust(bin_dir: &Path, gw_dest: &Path, dry_run: bool) {
    for &(name, _subcmd) in MULTICALL_LINKS {
        let link = bin_dir.join(format!("{name}{}", if cfg!(windows) { ".exe" } else { "" }));
        if dry_run {
            println!("  {:<9} {} (Rust multi-call)", "would link", link.display());
            continue;
        }
        let _ = fs::create_dir_all(bin_dir);
        let _ = fs::remove_file(&link);
        #[cfg(unix)]
        {
            println!("  {:<9} {} (Rust multi-call)", "linked", link.display());
            if let Err(e) = std::os::unix::fs::symlink(gw_dest.file_name().unwrap(), &link) {
                eprintln!("locaility: symlink {} failed: {e}", link.display());
            }
        }
        #[cfg(windows)]
        {
            match install_windows_entry(
                bin_dir,
                gw_dest,
                name,
                dry_run,
                |link_path, target| {
                    std::os::windows::fs::symlink_file(target, link_path).map_err(|e| e.to_string())
                },
                |link_path, target| {
                    std::fs::hard_link(target, link_path).map_err(|e| e.to_string())
                },
            ) {
                Ok(tier) => println!("  {:<9} {} (Rust multi-call)", tier, link.display()),
                Err(e) => eprintln!("locaility: {e}"),
            }
        }
    }
}

fn install_prebuilt_self(
    bin_dir: &Path,
    dry_run: bool,
    cfg: &mut Map<String, Value>,
) -> Result<(), String> {
    let exe_name = if cfg!(windows) {
        "locaility-gateway.exe"
    } else {
        "locaility-gateway"
    };
    let current = std::env::current_exe()
        .map_err(|e| format!("cannot locate current locaility-gateway executable: {e}"))?;
    let dest = bin_dir.join(exe_name);
    let same_file = fs::canonicalize(&current)
        .ok()
        .zip(fs::canonicalize(&dest).ok())
        .is_some_and(|(a, b)| a == b);

    println!("\n== Gateway");
    if dry_run {
        if same_file {
            println!("  would keep existing binary at {}", dest.display());
        } else {
            println!(
                "  would install standalone binary from {} to {}",
                current.display(),
                dest.display()
            );
        }
        link_multicall_rust(bin_dir, &dest, true);
        return Ok(());
    }
    if same_file {
        println!("  using {}", dest.display());
    } else {
        let bytes =
            fs::read(&current).map_err(|e| format!("cannot read {}: {e}", current.display()))?;
        kit::atomic_write(&dest, &bytes, None)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o755));
        }
        println!("  installed {}", dest.display());
    }
    link_multicall_rust(bin_dir, &dest, false);

    let gw_obj = cfg
        .entry("gateway")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .unwrap();
    gw_obj.insert("impl".into(), json!("rust"));
    gw_obj.insert("binary".into(), json!(dest.display().to_string()));
    Ok(())
}

fn build_rust_gateway(
    state_dir: &Path,
    bin_dir: &Path,
    from_source: bool,
    no_build: bool,
    dry_run: bool,
    cfg: &mut Map<String, Value>,
) -> Result<(), String> {
    if no_build && !from_source {
        return install_prebuilt_self(bin_dir, dry_run, cfg);
    }
    let kit_root = kit::find_kit_root(state_dir);
    let cargo = find_cargo_tool("cargo");
    if !from_source && (kit_root.is_none() || cargo.is_none()) {
        return install_prebuilt_self(bin_dir, dry_run, cfg);
    }
    let kit_root = kit_root.ok_or_else(|| {
        "kit checkout not found; run inside the repository or omit --from-source to use the standalone binary".to_string()
    })?;
    let cargo = cargo.ok_or_else(|| {
        "cargo not found on PATH or ~/.cargo/bin (install Rust via rustup or omit --from-source to use a prebuilt release binary)".to_string()
    })?;
    let jobs = std::thread::available_parallelism()
        .map(|n| (n.get() / 2).clamp(1, 8))
        .unwrap_or(1);
    let gw_dir = kit_root.join("gateway");
    let exe_name = if cfg!(windows) {
        "locaility-gateway.exe"
    } else {
        "locaility-gateway"
    };
    let rel_bin = gw_dir.join("target").join("release").join(exe_name);
    let dest = bin_dir.join(exe_name);

    println!("\n== Gateway");
    println!(
        "  Building the Rust gateway from source: cargo build --release --locked -j {jobs} in gateway/"
    );
    if dry_run {
        println!("  would install binary to {}", dest.display());
        link_multicall_rust(bin_dir, &dest, true);
        return Ok(());
    }

    let mut cmd = if runtime::which("nice").is_some() {
        let mut c = Command::new("nice");
        c.arg("-n").arg("19").arg(&cargo);
        c
    } else {
        Command::new(&cargo)
    };
    let out = cmd
        .args(["build", "--release", "--locked", "-j", &jobs.to_string()])
        .current_dir(&gw_dir)
        .output()
        .map_err(|e| format!("failed to run cargo build: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("cargo build failed:\n{err}"));
    }
    if !rel_bin.is_file() {
        return Err(format!(
            "cargo build finished but {} is missing",
            rel_bin.display()
        ));
    }
    let bytes =
        fs::read(&rel_bin).map_err(|e| format!("cannot read {}: {e}", rel_bin.display()))?;
    kit::atomic_write(&dest, &bytes, None)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o755));
    }
    println!("  installed {}", dest.display());
    link_multicall_rust(bin_dir, &dest, false);

    let gw_obj = cfg
        .entry("gateway")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .unwrap();
    gw_obj.insert("impl".into(), json!("rust"));
    gw_obj.insert("binary".into(), json!(dest.display().to_string()));
    Ok(())
}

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
    let mut no_rules = false;
    let mut no_link = false;
    let mut bin_dir = runtime::expand_home("~/.local/bin");
    let mut level_arg: Option<&'static str> = None;
    let mut rounds_arg: Option<usize> = None;
    let mut send_backs_arg: Option<usize> = None;
    let mut from_source = false;
    let mut no_build = false;
    let mut harness_arg: Option<String> = None;
    let mut install_harness = false;
    let mut yes = false;
    let mut reconfigure = false;
    let mut dry_run = false;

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
            "--no-rules" => no_rules = true,
            "--no-link" => no_link = true,
            "--yes" => yes = true,
            "--reconfigure" => reconfigure = true,
            "--dry-run" => dry_run = true,
            other => {
                eprintln!("locaility: unknown option {other}");
                return 2;
            }
        }
        i += 1;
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
        if yes || (is_update && !reconfigure) {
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
    if !yes && !is_update && io::stdin().is_terminal() {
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
    let mut rules_map = Map::new();
    rules_map.insert("iteration_level".into(), json!(level));
    rules_map.insert("max_rounds".into(), json!(rounds));
    // On update, only carry max_send_backs forward when it was already
    // configured or the user just set it; a fresh install always writes it.
    if !is_update || send_backs_arg.is_some() || saved_has_send_backs {
        rules_map.insert("max_send_backs".into(), json!(send_backs));
    }
    obj.insert("rules".into(), Value::Object(rules_map));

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

    let setup_opts = crate::setup::ProgressiveOpts {
        yes,
        dry_run,
        reconfigure,
        harness_arg: harness_arg.as_deref(),
        install_harness,
    };
    if let Err(e) = crate::setup::run_progressive(state_dir, &mut cfg_val, &profile, &setup_opts) {
        eprintln!("locaility: setup step failed: {e}");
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
    let has_remote_nodes = cfg_val
        .get("nodes")
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty());
    if !drift_report.warnings.is_empty()
        || !drift_report.probe_errors.is_empty()
        || has_remote_nodes
    {
        println!("\n== Hardware capability check");
        for w in &drift_report.warnings {
            println!("  WARNING: {}", w.message);
        }
        for (node, err) in &drift_report.probe_errors {
            println!(
                "  WARNING: node '{node}': live hardware probe failed ({err}); keeping configured slot budgets"
            );
        }
        if drift_report.warnings.is_empty() && drift_report.probe_errors.is_empty() {
            println!(
                "  all {} configured node(s) match live hardware",
                drift_report.probed_nodes
            );
        }
    }

    if !dry_run {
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
    }

    if !no_rules {
        if let Ok(all_plats) = load_platforms(state_dir) {
            if let Ok(selected) = select_platforms(all_plats, &platforms, false) {
                if let Ok(text) = render_rules_for(state_dir, level, rounds, final_send_backs) {
                    println!("\n== Rule files");
                    write_rules_list(&selected, &text, None, dry_run);
                }
            }
        }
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

fn build_layout_slots_json(chosen: &LayoutOption) -> Vec<Value> {
    planner::build_slots(chosen)
        .into_iter()
        .map(|s| {
            let mut slot = json!({
                "name": s.name,
                "role": s.role,
                "memory_gib": s.memory_gib,
                "max_concurrency": s.max_concurrency,
                "tensor_parallel_size": s.tensor_parallel_size,
            });
            if let Some(dev) = s.device {
                slot["device"] = json!(dev);
            }
            if s.keep_warm {
                slot["keep_warm"] = json!(true);
            }
            if let Some(idle) = s.idle_timeout_s {
                slot["idle_timeout_s"] = json!(idle);
            }
            slot
        })
        .collect()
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
