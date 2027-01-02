// crates/locaility-cli/src/cli/cli_install_args.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! CLI option parser for `locaility install` and `locaility update`.

use std::path::PathBuf;

use crate::cli_kit::take_opt_val;
use crate::planner::DEFAULT_CONTEXT;
use crate::rules;
use crate::runtime;

pub(super) struct InstallCliOpts {
    pub(super) layout_arg: Option<String>,
    pub(super) profile_arg: Option<String>,
    pub(super) resources_arg: Option<String>,
    pub(super) runtime_arg: Option<String>,
    pub(super) context: usize,
    pub(super) platforms: Vec<String>,
    pub(super) worker_platforms: Vec<String>,
    pub(super) exclude_platforms: Vec<String>,
    pub(super) role_arg: Option<String>,
    pub(super) force_rules: bool,
    pub(super) no_rules: bool,
    pub(super) no_link: bool,
    pub(super) bin_dir: PathBuf,
    pub(super) level_arg: Option<&'static str>,
    pub(super) rounds_arg: Option<usize>,
    pub(super) send_backs_arg: Option<usize>,
    pub(super) prune_unused_arg: Option<bool>,
    pub(super) from_source: bool,
    pub(super) no_build: bool,
    pub(super) harness_arg: Option<String>,
    pub(super) install_harness: bool,
    pub(super) install_prereqs: bool,
    pub(super) yes: bool,
    pub(super) reconfigure: bool,
    pub(super) dry_run: bool,
    pub(super) offline: bool,
    pub(super) advertise_coordinator: bool,
    pub(super) enable_lan_listener: bool,
    pub(super) coordinator_arg: Option<String>,
    pub(super) coordinator_fp_arg: Option<String>,
    pub(super) self_update: bool,
    pub(super) self_version: Option<String>,
}

pub(super) fn parse_install_cli_args(
    argv: &[String],
    is_update: bool,
) -> Result<InstallCliOpts, i32> {
    let mut o = InstallCliOpts {
        layout_arg: None,
        profile_arg: None,
        resources_arg: None,
        runtime_arg: None,
        context: DEFAULT_CONTEXT,
        platforms: Vec::new(),
        worker_platforms: Vec::new(),
        exclude_platforms: Vec::new(),
        role_arg: None,
        force_rules: false,
        no_rules: false,
        no_link: false,
        bin_dir: runtime::expand_home("~/.local/bin"),
        level_arg: None,
        rounds_arg: None,
        send_backs_arg: None,
        prune_unused_arg: None,
        from_source: false,
        no_build: false,
        harness_arg: None,
        install_harness: false,
        install_prereqs: false,
        yes: false,
        reconfigure: false,
        dry_run: false,
        offline: false,
        advertise_coordinator: false,
        enable_lan_listener: false,
        coordinator_arg: None,
        coordinator_fp_arg: None,
        self_update: false,
        self_version: None,
    };

    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--layout" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => o.layout_arg = Some(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return Err(2);
                }
            },
            "--resources" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) if crate::resources::preset(&v).is_some() => o.resources_arg = Some(v),
                Ok(v) => {
                    eprintln!(
                        "locaility: --resources must be dedicated, shared, or light (got '{v}')"
                    );
                    return Err(2);
                }
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return Err(2);
                }
            },
            "--profile" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => o.profile_arg = Some(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return Err(2);
                }
            },
            "--runtime" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => o.runtime_arg = Some(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return Err(2);
                }
            },
            "--context" => match take_opt_val(argv, &mut i, inline, k)
                .and_then(|v| v.parse().map_err(|_| "bad --context".into()))
            {
                Ok(n) => o.context = n,
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return Err(2);
                }
            },
            "--platform" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => o.platforms.push(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return Err(2);
                }
            },
            "--worker-platform" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => o.worker_platforms.push(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return Err(2);
                }
            },
            "--exclude-platform" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => o.exclude_platforms.push(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return Err(2);
                }
            },
            "--bin-dir" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => o.bin_dir = runtime::expand_home(&v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return Err(2);
                }
            },
            "--iteration-level" => {
                let res =
                    take_opt_val(argv, &mut i, inline, k).and_then(|v| rules::normalize_level(&v));
                match res {
                    Ok(l) => o.level_arg = Some(l),
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return Err(2);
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
                    Ok(n) => o.rounds_arg = Some(n),
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return Err(2);
                    }
                }
            }
            "--max-send-backs" => {
                let res = take_opt_val(argv, &mut i, inline, k).and_then(|v| {
                    v.parse::<usize>()
                        .map_err(|_| format!("--max-send-backs must be >= 0, got {v}"))
                });
                match res {
                    Ok(n) => o.send_backs_arg = Some(n),
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return Err(2);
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
                    Ok(b) => o.prune_unused_arg = Some(b),
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return Err(2);
                    }
                }
            }
            "--gateway" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) if matches!(v.as_str(), "rust" | "auto") => {}
                Ok(v) if v == "python" => {
                    eprintln!(
                        "locaility: the Python backup gateway was removed in 0.7.2 (last shipped in v0.7.0); use the standalone Rust binary or --from-source"
                    );
                    return Err(2);
                }
                Ok(v) => {
                    eprintln!("locaility: invalid --gateway '{v}' (use rust or auto)");
                    return Err(2);
                }
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return Err(2);
                }
            },
            "--from-source" => o.from_source = true,
            "--no-build" => o.no_build = true,
            "--install-rust" => {}
            "--harness" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => o.harness_arg = Some(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return Err(2);
                }
            },
            "--install-harness" => o.install_harness = true,
            "--install-prereqs" => o.install_prereqs = true,
            "--role" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => o.role_arg = Some(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return Err(2);
                }
            },
            "--rules" => o.force_rules = true,
            "--no-rules" => o.no_rules = true,
            "--no-link" => o.no_link = true,
            "--yes" => o.yes = true,
            "--reconfigure" => o.reconfigure = true,
            "--dry-run" => o.dry_run = true,
            "--offline" => o.offline = true,
            "--advertise-coordinator" => o.advertise_coordinator = true,
            "--enable-lan-listener" => o.enable_lan_listener = true,
            "--coordinator" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => o.coordinator_arg = Some(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return Err(2);
                }
            },
            "--coordinator-fingerprint" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => o.coordinator_fp_arg = Some(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return Err(2);
                }
            },
            "--self" => {
                if !is_update {
                    eprintln!("locaility: --self is only valid with `locaility update`");
                    return Err(2);
                }
                o.self_update = true;
            }
            "--version" => {
                if !is_update {
                    eprintln!("locaility: --version is only valid with `locaility update --self`");
                    return Err(2);
                }
                match take_opt_val(argv, &mut i, inline, k) {
                    Ok(v) => o.self_version = Some(v),
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return Err(2);
                    }
                }
            }
            other => {
                eprintln!("locaility: unknown option {other}");
                return Err(2);
            }
        }
        i += 1;
    }
    if o.self_version.is_some() && !o.self_update {
        eprintln!("locaility: --version requires --self");
        return Err(2);
    }
    Ok(o)
}
