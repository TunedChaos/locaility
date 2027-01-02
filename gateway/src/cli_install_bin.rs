// gateway/src/cli_install_bin.rs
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

pub(crate) fn link_multicall_rust(bin_dir: &Path, gw_dest: &Path, dry_run: bool) {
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
