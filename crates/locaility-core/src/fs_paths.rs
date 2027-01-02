// crates/locaility-core/src/fs_paths.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure home-directory, Hugging Face Hub cache, and `PATH` / `~/.local/bin`
//! binary lookup helpers shared across core, domain, server, and CLI crates.

use std::path::{Path, PathBuf};

pub fn expand_home(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            let mut out = PathBuf::from(home);
            for seg in rest.split(['/', '\\']).filter(|s| !s.is_empty()) {
                out.push(seg);
            }
            #[cfg(windows)]
            let out = PathBuf::from(
                out.to_string_lossy()
                    .replace('/', std::path::MAIN_SEPARATOR_STR),
            );
            return out;
        }
    } else if raw == "~" {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            let out = PathBuf::from(home);
            #[cfg(windows)]
            let out = PathBuf::from(
                out.to_string_lossy()
                    .replace('/', std::path::MAIN_SEPARATOR_STR),
            );
            return out;
        }
    }
    PathBuf::from(raw)
}

pub fn hf_hub_dir() -> PathBuf {
    if let Some(v) = std::env::var_os("HF_HUB_CACHE").filter(|s| !s.is_empty()) {
        return PathBuf::from(v);
    }
    let base = std::env::var_os("HF_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| expand_home("~/.cache/huggingface"));
    let hub = base.join("hub");
    #[cfg(windows)]
    let hub = PathBuf::from(
        hub.to_string_lossy()
            .replace('/', std::path::MAIN_SEPARATOR_STR),
    );
    hub
}

pub fn resolve_binary_on_path_or_user_local(bin: &str) -> Option<PathBuf> {
    let p = Path::new(bin);
    if bin.contains(std::path::MAIN_SEPARATOR) || bin.contains('/') {
        return p.is_file().then(|| p.to_path_buf());
    }
    let mut search_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|pv| std::env::split_paths(&pv).collect())
        .unwrap_or_default();
    let user_local = expand_home("~/.local/bin");
    if !search_dirs.iter().any(|d| d == &user_local) {
        search_dirs.push(user_local);
    }
    for dir in search_dirs {
        let cand = dir.join(bin);
        if cand.is_file() {
            return Some(cand);
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{bin}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

pub fn which(bin: &str) -> Option<PathBuf> {
    resolve_binary_on_path_or_user_local(bin)
}

/// Directory holding local Mode B RPC shard weight caches (`<state_dir>/cache/rpc`).
pub fn rpc_cache_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("cache").join("rpc")
}

/// Candidate upstream binary names for llama.cpp's Mode B RPC worker server.
pub const RPC_SERVER_BIN_NAMES: &[&str] = &["rpc-server", "ggml-rpc-server", "llama-rpc-server"];

/// Locate an installed Mode B RPC server binary across env overrides, custom
/// paths, `server_bin`'s sibling directory, `PATH`, and `~/.local/bin`.
pub fn find_rpc_server_on_host(
    custom_bins: &[Option<&str>],
    cfg_server_bin: Option<&str>,
) -> Option<PathBuf> {
    if let Ok(ovr) = std::env::var("LOCAILITY_RPC_SERVER_BIN") {
        let t = ovr.trim();
        if !t.is_empty() {
            let p = expand_home(t);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    for custom in custom_bins.iter().copied().flatten() {
        let t = custom.trim();
        if !t.is_empty() {
            let p = expand_home(t);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    if let Some(sb) = cfg_server_bin.map(str::trim).filter(|s| !s.is_empty()) {
        let sb_path = expand_home(sb);
        if let Some(parent) = sb_path.parent() {
            for base in RPC_SERVER_BIN_NAMES {
                let cand = if cfg!(windows) {
                    parent.join(format!("{base}.exe"))
                } else {
                    parent.join(base)
                };
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    for base in RPC_SERVER_BIN_NAMES {
        if let Some(found) = which(base) {
            return Some(found);
        }
    }
    let user_local = expand_home("~/.local/bin");
    for base in RPC_SERVER_BIN_NAMES {
        let cand = if cfg!(windows) {
            user_local.join(format!("{base}.exe"))
        } else {
            user_local.join(base)
        };
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// Resolve an on-disk model weight file from a raw JSON model entry (`path`,
/// `gguf`, `file`, `source`, or Hugging Face Hub snapshot cache).
pub fn resolve_configured_model_file(entry: &serde_json::Value) -> Option<PathBuf> {
    for key in ["path", "gguf", "file", "source"] {
        if let Some(raw) = entry.get(key).and_then(serde_json::Value::as_str) {
            let p = expand_home(raw.trim());
            if p.is_file() {
                return Some(p);
            }
        }
    }
    crate::licensing::sidecar::resolve_hf_cached_weight_file(entry)
}

/// Directory storing pruned rule file backups (`<state_dir>/backups/rules`).
pub fn rule_backup_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("backups").join("rules")
}

/// Map `(os, arch)` to the prebuilt release target triple and archive extension.
pub fn target_triple_for(os: &str, arch: &str) -> Result<(&'static str, &'static str), String> {
    match (os, arch) {
        ("linux", "x86_64") => Ok(("x86_64-unknown-linux-gnu", "tar.gz")),
        ("linux", "aarch64") => Ok(("aarch64-unknown-linux-gnu", "tar.gz")),
        ("macos", "aarch64") => Ok(("aarch64-apple-darwin", "tar.gz")),
        ("windows", "x86_64") => Ok(("x86_64-pc-windows-msvc", "zip")),
        _ => Err(format!(
            "no prebuilt release binary for {os}/{arch}; build from source with `locaility update --from-source`"
        )),
    }
}

/// Prebuilt release target triple and archive extension for the current host.
pub fn current_target_triple() -> Result<(&'static str, &'static str), String> {
    target_triple_for(std::env::consts::OS, std::env::consts::ARCH)
}

/// Repository-override environment variables exported by Git hook runners.
pub const GIT_ENV_OVERRIDES: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_PREFIX",
    "GIT_QUARANTINE_PATH",
];

/// Strip inherited Git hook repository-override variables from a child `Command`
/// so explicit `-C <dir>` or `.current_dir(<dir>)` calls never leak into a parent hook's repo.
pub fn scrub_git_env_overrides(cmd: &mut std::process::Command) -> &mut std::process::Command {
    for &k in GIT_ENV_OVERRIDES {
        cmd.env_remove(k);
    }
    cmd
}
