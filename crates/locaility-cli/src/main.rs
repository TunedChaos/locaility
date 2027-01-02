// crates/locaility-cli/src/main.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unified multi-call `locaility-gateway` executable (`locaility`,
//! `locaility-node`, `llm-use`, `llm-ask`, `llm-find`, `locaility-mcp`, and
//! Git `pre-push`).

mod bench;
#[path = "cli/mod.rs"]
mod cli_group;
mod mcp;
mod tui;

pub(crate) use cli_group::{
    cli_ask, cli_completions, cli_db, cli_entry, cli_install, cli_install_win, cli_kit, cli_node,
    cli_node_pairing, cli_pipe, cli_plan, cli_review, cli_rules, cli_run, cli_run_unload,
    cli_self_update, cli_top, cli_usage, cli_use, cli_wait, release_notes,
};
pub(crate) use locaility_core::config_group::{config, config_normalize};
pub(crate) use locaility_core::{
    clock, db_pragmas, error, error_slice, hardware, hardware_caps, http_client, kit, mem_diet,
    node_transport, resources, secrets_store, slot_identity, slot_migration, version,
};
pub(crate) use locaility_domain::{
    bandit_rightsize, db_ops, doctor, energy, facets, finder, harness, hooks, mode_display,
    model_display, monitor, optimization, planner, planner_sharded, profiles, rules, rules_audit,
    schema, scorecard, selector, service, setup, strategy, strategy_history, usage, usage_actors,
    verify_receipt,
};
pub(crate) use locaility_server::{
    admin, admin_licenses, admin_plan, control, events, gateway_boot, inflight_cancel, lan, node,
    node_staging, placement, runtime, sharding, state,
};

use cli_entry::{default_state_dir, dispatch_mode, gateway_worker_threads};
#[cfg(test)]
use gateway_boot::{parse_args, Args};

fn register_cross_tier_hooks() {
    hooks::git_hook::register_hook_cli_runners(
        |state_dir| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map(|rt| rt.block_on(cli_run_unload::drain_and_unload_local_for_run(state_dir)))
                .unwrap_or(false)
        },
        |run_args, state_dir, repo_root| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map(|rt| {
                    rt.block_on(cli_run::cmd_run_in_dir(
                        run_args,
                        state_dir,
                        Some(repo_root),
                    ))
                })
                .unwrap_or(1)
        },
    );
    service::register_pid_daemon_reloader(|cfg, cfg_path, state_dir| {
        cli_use::gw::stop_gateway_daemon(state_dir);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        rt.block_on(cli_use::start_gateway_daemon(cfg, cfg_path, state_dir))
    });
    bench::verify::register_auto_trial_runner(bench::trial::run_auto_trial_once_if_idle);
}

fn main() {
    let _ = mem_diet::init_allocator_bounds();
    cli_pipe::install_broken_pipe_handler();
    register_cross_tier_hooks();
    let mut raw_args = std::env::args();
    let argv0 = raw_args.next().unwrap_or_default();
    let rest: Vec<String> = raw_args.collect();
    let (mode, drop_first) = dispatch_mode(&argv0, rest.first().map(String::as_str));
    if rest.len() == 1 && matches!(rest[0].as_str(), "--version" | "-V") {
        let _ = mode;
        println!("{}", version::version_text(&default_state_dir()));
        return;
    }
    if mode == "mcp" && rest.iter().any(|a| a == "--version" || a == "-V") {
        println!("{}", version::version_text(&default_state_dir()));
        return;
    }
    let args_vec: Vec<String> = if drop_first {
        rest.into_iter().skip(1).collect()
    } else {
        rest
    };
    if args_vec.len() == 1 && matches!(args_vec[0].as_str(), "--version" | "-V") {
        println!("{}", version::version_text(&default_state_dir()));
        return;
    }

    if mode == "kit" {
        std::process::exit(cli_kit::run(args_vec, default_state_dir()));
    }
    if mode == "pre_push" {
        std::process::exit(hooks::git_hook::run_pre_push_entrypoint(default_state_dir()));
    }

    let rt = if matches!(mode, "gateway" | "node") {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(gateway_worker_threads())
            .max_blocking_threads(16)
            .enable_all()
            .build()
    } else {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
    };
    let rt = match rt {
        Ok(r) => r,
        Err(e) => {
            eprintln!("locaility-gateway: runtime error: {e}");
            std::process::exit(1);
        }
    };

    match mode {
        "node" => std::process::exit(rt.block_on(node::run(args_vec, default_state_dir()))),
        "find" => std::process::exit(rt.block_on(finder::run(args_vec, default_state_dir()))),
        "use" => std::process::exit(rt.block_on(cli_use::run(args_vec, default_state_dir()))),
        "ask" => std::process::exit(rt.block_on(cli_ask::run(args_vec, default_state_dir()))),
        "mcp" => std::process::exit(rt.block_on(mcp::run(args_vec, default_state_dir()))),
        "tts_serve" => {
            std::process::exit(rt.block_on(runtime::piper_tts::run_tts_server(args_vec)))
        }
        "tool_media_serve" => {
            std::process::exit(rt.block_on(runtime::tool_media::run_tool_media_server(args_vec)))
        }
        _ => rt.block_on(gateway_boot::run_gateway(args_vec)),
    }
}

#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;
