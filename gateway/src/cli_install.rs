// gateway/src/cli_install.rs
//! Native Rust `locaility install` and `locaility update` subcommands.

use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Map, Value};

use crate::cli_kit::{
    load_config_json, load_platforms, render_rules_for, saved_rules_choice, select_platforms,
    take_opt_val, write_rules_list,
};
use crate::hardware;
use crate::kit;
use crate::planner::{self, LayoutOption, DEFAULT_CONTEXT};
use crate::rules;
use crate::runtime;
use crate::version;

/// Multi-call link name -> the gateway subcommand it dispatches to.
const MULTICALL_LINKS: &[(&str, &str)] = &[
    ("locaility", "kit"),
    ("locaility-node", "node"),
    ("llm-use", "use"),
    ("llm-ask", "ask"),
    ("llm-find", "find"),
    ("locaility-mcp", "mcp"),
];

#[cfg(any(windows, test))]
fn subcmd_for(name: &str) -> &'static str {
    MULTICALL_LINKS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, s)| *s)
        .unwrap_or("kit")
}

/// A `.cmd` shim that forwards every argument to the gateway subcommand.
#[cfg(any(windows, test))]
pub fn render_cmd_shim(exe_name: &str, subcmd: &str) -> String {
    format!("@echo off\r\n\"%~dp0{exe_name}\" {subcmd} %*\r\n")
}

/// Install one Windows multi-call entry point with a fallback chain:
/// 1. a symlink (needs Developer Mode or admin rights);
/// 2. an NTFS hardlink (no special rights, but same volume only);
/// 3. a `.cmd` shim next to the gateway binary (works across volumes).
///
/// `try_symlink` and `try_hardlink` receive the link path and the gateway
/// binary path and perform the real filesystem work, so the chain stays
/// unit-testable on any OS. Returns the tier that succeeded.
#[cfg(any(windows, test))]
pub fn install_windows_entry(
    bin_dir: &Path,
    gw_dest: &Path,
    name: &str,
    dry_run: bool,
    try_symlink: impl FnOnce(&Path, &Path) -> Result<(), String>,
    try_hardlink: impl FnOnce(&Path, &Path) -> Result<(), String>,
) -> Result<&'static str, String> {
    if dry_run {
        return Ok("would link");
    }
    let link = bin_dir.join(format!("{name}.exe"));
    if try_symlink(&link, gw_dest).is_ok() {
        return Ok("linked");
    }
    if try_hardlink(&link, gw_dest).is_ok() {
        return Ok("hardlinked");
    }
    let shim = bin_dir.join(format!("{name}.cmd"));
    kit::atomic_write(
        &shim,
        render_cmd_shim("locaility-gateway.exe", subcmd_for(name)).as_bytes(),
        None,
    )?;
    // A stale copy named <name>.exe from an older install would shadow the
    // shim (PATHEXT prefers .exe), so remove it.
    let _ = fs::remove_file(&link);
    Ok("shimmed")
}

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

fn build_rust_gateway(
    state_dir: &Path,
    bin_dir: &Path,
    dry_run: bool,
    cfg: &mut Map<String, Value>,
) -> Result<(), String> {
    let kit_root = kit::find_kit_root(state_dir).ok_or_else(|| {
        "kit checkout not found; pass --gateway python or run inside the repo".to_string()
    })?;
    let cargo = find_cargo_tool("cargo").ok_or_else(|| {
        "cargo not found on PATH or ~/.cargo/bin (pass --gateway python for backup)".to_string()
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
    let mut gw_mode: Option<String> = None;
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
            "--gateway" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) if matches!(v.as_str(), "rust" | "python" | "auto") => gw_mode = Some(v),
                Ok(v) => {
                    eprintln!("locaility: invalid --gateway '{v}' (use rust, python, or auto)");
                    return 2;
                }
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            },
            "--no-build" => gw_mode = Some("python".into()),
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

    let info = match hardware::detect_info() {
        Ok(i) => i,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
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

    let (saved_level, saved_rounds) = saved_rules_choice(state_dir);
    let level = level_arg.unwrap_or(saved_level);
    let rounds = rounds_arg.unwrap_or(saved_rounds);

    let obj = cfg_val.as_object_mut().unwrap();
    let effective_rt = runtime_arg.unwrap_or_else(|| chosen.runtime.clone());
    obj.insert("runtime".into(), json!(effective_rt));
    obj.insert("profile".into(), json!(profile));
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
    obj.insert(
        "layout".into(),
        json!({"id": chosen.id, "name": chosen.name, "context": chosen.context, "examples": chosen.examples}),
    );
    let slots_json: Vec<Value> = planner::build_slots(chosen)
        .into_iter()
        .map(|s| {
            json!({
                "name": s.name, "role": s.role, "memory_gib": s.memory_gib,
                "max_concurrency": s.max_concurrency, "tensor_parallel_size": s.tensor_parallel_size
            })
        })
        .collect();
    obj.insert("slots".into(), Value::Array(slots_json));
    obj.entry("models").or_insert_with(|| json!({}));
    obj.insert(
        "rules".into(),
        json!({"iteration_level": level, "max_rounds": rounds}),
    );

    println!(
        "\n== Config: {} ({}, {} slot(s) x {:.1} GiB)",
        state_dir.join("config.json").display(),
        chosen.name,
        chosen.slots,
        chosen.slot_memory_gib
    );
    if !dry_run {
        match version::backup_config(state_dir) {
            Ok(Some(b)) => println!("  written  backup: {}", b.display()),
            Ok(None) => println!("  written"),
            Err(e) => eprintln!("  backup warning: {e}"),
        }
    }

    let mode = gw_mode.unwrap_or_else(|| "rust".to_string());
    if mode == "python" {
        let gw_obj = obj
            .entry("gateway")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .unwrap();
        gw_obj.insert("impl".into(), json!("python"));
        gw_obj.remove("binary");
    } else if !no_link {
        if let Err(e) = build_rust_gateway(state_dir, &bin_dir, dry_run, obj) {
            if mode == "rust" {
                eprintln!("  ERROR: Rust gateway required (--gateway rust): {e}");
                return 4;
            }
            eprintln!("  WARNING: {e}; using Python backup gateway");
            let gw_obj = obj
                .entry("gateway")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .unwrap();
            gw_obj.insert("impl".into(), json!("python"));
            gw_obj.remove("binary");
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
                if let Ok(text) = render_rules_for(state_dir, level, rounds) {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_bin_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("locaility-cli-install-{tag}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn maps_link_names_to_subcommands() {
        assert_eq!(subcmd_for("locaility"), "kit");
        assert_eq!(subcmd_for("llm-use"), "use");
        assert_eq!(subcmd_for("llm-ask"), "ask");
        assert_eq!(subcmd_for("llm-find"), "find");
        assert_eq!(subcmd_for("locaility-mcp"), "mcp");
    }

    #[test]
    fn renders_cmd_shim_with_crlf_and_args() {
        assert_eq!(
            render_cmd_shim("locaility-gateway.exe", "use"),
            "@echo off\r\n\"%~dp0locaility-gateway.exe\" use %*\r\n"
        );
    }

    #[test]
    fn windows_entry_prefers_symlink() {
        let dir = temp_bin_dir("symlink");
        let gw = dir.join("locaility-gateway.exe");
        let tier = install_windows_entry(
            &dir,
            &gw,
            "llm-use",
            false,
            |link, _target| fs::write(link, b"symlink stand-in").map_err(|e| e.to_string()),
            |_, _| Err("hardlink must not run".to_string()),
        );
        assert_eq!(tier.unwrap(), "linked");
        assert!(dir.join("llm-use.exe").is_file());
        assert!(!dir.join("llm-use.cmd").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_entry_falls_back_to_hardlink() {
        let dir = temp_bin_dir("hardlink");
        let gw = dir.join("locaility-gateway.exe");
        let tier = install_windows_entry(
            &dir,
            &gw,
            "llm-ask",
            false,
            |_, _| Err("no symlink rights".to_string()),
            |link, _target| fs::write(link, b"hardlink stand-in").map_err(|e| e.to_string()),
        );
        assert_eq!(tier.unwrap(), "hardlinked");
        assert!(dir.join("llm-ask.exe").is_file());
        assert!(!dir.join("llm-ask.cmd").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_entry_falls_back_to_cmd_shim() {
        let dir = temp_bin_dir("shim");
        let gw = dir.join("locaility-gateway.exe");
        // A stale .exe copy from an older install must not shadow the shim.
        fs::write(dir.join("locaility-mcp.exe"), b"stale copy").unwrap();
        let tier = install_windows_entry(
            &dir,
            &gw,
            "locaility-mcp",
            false,
            |_, _| Err("no symlink rights".to_string()),
            |_, _| Err("cross-volume link".to_string()),
        );
        assert_eq!(tier.unwrap(), "shimmed");
        assert!(!dir.join("locaility-mcp.exe").exists());
        assert_eq!(
            fs::read_to_string(dir.join("locaility-mcp.cmd")).unwrap(),
            "@echo off\r\n\"%~dp0locaility-gateway.exe\" mcp %*\r\n"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_entry_dry_run_writes_nothing() {
        let dir = temp_bin_dir("dry");
        let gw = dir.join("locaility-gateway.exe");
        let tier = install_windows_entry(
            &dir,
            &gw,
            "llm-find",
            true,
            |_, _| panic!("symlink must not run in dry run"),
            |_, _| panic!("hardlink must not run in dry run"),
        );
        assert_eq!(tier.unwrap(), "would link");
        assert!(!dir.join("llm-find.exe").exists());
        assert!(!dir.join("llm-find.cmd").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
