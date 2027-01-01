// gateway/src/cli/cli_install_bin.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Prebuilt and source Rust gateway binary installation helpers for `locaility install`.

use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Map, Value};

#[cfg(windows)]
use crate::cli_install_win::install_windows_entry;
use crate::cli_install_win::MULTICALL_LINKS;
use crate::kit;
use crate::runtime;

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

pub(super) fn find_cargo_tool(name: &str) -> Option<PathBuf> {
    if let Some(p) = runtime::which(name) {
        return Some(p);
    }
    let ext = if cfg!(windows) { ".exe" } else { "" };
    let cand = runtime::expand_home(&format!("~/.cargo/bin/{name}{ext}"));
    cand.is_file().then_some(cand)
}

const STAGED_LICENSE_DOCS: &[&str] = &[
    "LICENSE",
    "LICENSE-APACHE",
    "NOTICE",
    "ATTRIBUTIONS.md",
    "DISCLAIMER.md",
    "THIRD_PARTY_NOTICES.md",
];

fn default_bin_only_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(local_app) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return PathBuf::from(local_app).join("LocAIlity").join("bin");
        }
    }
    runtime::expand_home("~/.local/bin")
}

pub(super) fn stage_license_docs(src_dir: &Path, state_dir: &Path) -> Result<usize, String> {
    if !src_dir.is_dir() {
        return Err(format!(
            "--stage-licenses-from directory does not exist: {}",
            src_dir.display()
        ));
    }
    let lic_dir = state_dir.join("licenses");
    let mut copied = 0usize;
    for doc in STAGED_LICENSE_DOCS {
        let src = src_dir.join(doc);
        if !src.is_file() {
            continue;
        }
        let bytes = fs::read(&src).map_err(|e| format!("cannot read {}: {e}", src.display()))?;
        let dest = lic_dir.join(doc);
        kit::atomic_write(&dest, &bytes, None)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o644));
        }
        copied += 1;
    }
    Ok(copied)
}

pub(super) fn maybe_run_bin_only(
    argv: &[String],
    state_dir: &Path,
    is_update: bool,
) -> Option<i32> {
    if !argv.iter().any(|a| a == "--bin-only") {
        return None;
    }
    if is_update {
        eprintln!("locaility: --bin-only is only valid with `locaility install`");
        return Some(2);
    }
    let mut bin_dir = default_bin_only_dir();
    let mut stage_from: Option<PathBuf> = None;
    let mut dry_run = false;
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "-h" | "--help" => {
                println!(
                    "Usage: locaility install --bin-only [--bin-dir DIR] [--stage-licenses-from DIR] [--dry-run] [--yes]"
                );
                return Some(0);
            }
            "--bin-only" | "--yes" | "-y" => {}
            "--dry-run" => dry_run = true,
            "--bin-dir" => match crate::cli_kit::take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => bin_dir = runtime::expand_home(&v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return Some(2);
                }
            },
            "--stage-licenses-from" => {
                match crate::cli_kit::take_opt_val(argv, &mut i, inline, k) {
                    Ok(v) => stage_from = Some(runtime::expand_home(&v)),
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return Some(2);
                    }
                }
            }
            other => {
                eprintln!("locaility: unknown option {other} with --bin-only");
                return Some(2);
            }
        }
        i += 1;
    }

    let mut dummy = Map::new();
    if let Err(e) = install_prebuilt_self(&bin_dir, dry_run, &mut dummy) {
        eprintln!("locaility: {e}");
        return Some(1);
    }
    if let Some(src_dir) = stage_from {
        if dry_run {
            println!("  would stage license notices from {}", src_dir.display());
        } else if let Err(e) = stage_license_docs(&src_dir, state_dir) {
            eprintln!("locaility: {e}");
            return Some(1);
        }
    }
    Some(0)
}

pub(crate) fn link_multicall_rust(
    bin_dir: &Path,
    gw_dest: &Path,
    dry_run: bool,
) -> Result<(), String> {
    for &(name, _subcmd) in MULTICALL_LINKS {
        let link = bin_dir.join(format!("{name}{}", if cfg!(windows) { ".exe" } else { "" }));
        if dry_run {
            println!("  {:<9} {} (Rust multi-call)", "would link", link.display());
            continue;
        }
        fs::create_dir_all(bin_dir)
            .map_err(|e| format!("cannot create {}: {e}", bin_dir.display()))?;
        #[cfg(unix)]
        {
            let tmp = bin_dir.join(format!(
                ".locaility-link-{name}-{}-{}",
                std::process::id(),
                kit::random_hex(4)
            ));
            let _ = fs::remove_file(&tmp);
            let target_name = gw_dest
                .file_name()
                .ok_or_else(|| format!("invalid gateway binary path: {}", gw_dest.display()))?;
            std::os::unix::fs::symlink(target_name, &tmp)
                .map_err(|e| format!("symlink {} failed: {e}", tmp.display()))?;
            if let Err(e) = fs::rename(&tmp, &link) {
                let _ = fs::remove_file(&tmp);
                return Err(format!("symlink {} failed: {e}", link.display()));
            }
            println!("  {:<9} {} (Rust multi-call)", "linked", link.display());
        }
        #[cfg(windows)]
        {
            let _ = fs::remove_file(&link);
            let tier = install_windows_entry(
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
            )?;
            println!("  {:<9} {} (Rust multi-call)", tier, link.display());
        }
    }
    Ok(())
}

pub(super) fn install_prebuilt_self(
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
        link_multicall_rust(bin_dir, &dest, true)?;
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
    link_multicall_rust(bin_dir, &dest, false)?;

    let gw_obj = cfg
        .entry("gateway")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .unwrap();
    gw_obj.insert("impl".into(), json!("rust"));
    gw_obj.insert("binary".into(), json!(dest.display().to_string()));
    Ok(())
}

pub(super) fn build_rust_gateway(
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
    let build_dir = if kit_root.join("Cargo.toml").is_file() {
        kit_root.clone()
    } else {
        kit_root.join("gateway")
    };
    let exe_name = if cfg!(windows) {
        "locaility-gateway.exe"
    } else {
        "locaility-gateway"
    };
    let rel_bin = build_dir.join("target").join("release").join(exe_name);
    let dest = bin_dir.join(exe_name);

    println!("\n== Gateway");
    println!(
        "  Building the Rust gateway from source: cargo build --release --locked -j {jobs} in {}",
        build_dir.display()
    );
    if dry_run {
        println!("  would install binary to {}", dest.display());
        link_multicall_rust(bin_dir, &dest, true)?;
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
        .current_dir(&build_dir)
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
    link_multicall_rust(bin_dir, &dest, false)?;

    let gw_obj = cfg
        .entry("gateway")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .unwrap();
    gw_obj.insert("impl".into(), json!("rust"));
    gw_obj.insert("binary".into(), json!(dest.display().to_string()));
    Ok(())
}
