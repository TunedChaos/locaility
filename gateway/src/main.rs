// gateway/src/main.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! locaility-gateway: one local OpenAI-compatible endpoint that coordinates
//! model slots, per-model queues, swaps, and usage logging.
//! See docs/gateway-spec.md for the normative behavior.

#[path = "admin/mod.rs"]
mod admin_group;
mod bench;
#[path = "cli/mod.rs"]
mod cli_group;
mod control;
#[path = "events/mod.rs"]
mod events_group;
mod gateway_boot;
#[path = "http/mod.rs"]
mod http_group;
mod lan;
mod mcp;
#[path = "node/mod.rs"]
mod node_group;
mod protocols;
#[path = "proxy/mod.rs"]
mod proxy_group;
mod runtime;
#[path = "scheduler/mod.rs"]
mod scheduler_group;
mod sharding;
mod tui;

pub(crate) use admin_group::{
    admin, admin_bench, admin_energy, admin_licenses, admin_monitor, admin_node_models, admin_plan,
    admin_profiles, admin_queue, admin_scorecard_view, admin_tasks, dashboard, dashboard_ws,
    history, history_routing, live, openapi,
};
pub(crate) use cli_group::{
    cli_ask, cli_completions, cli_db, cli_entry, cli_install, cli_install_win, cli_kit, cli_node,
    cli_pipe, cli_plan, cli_review, cli_rules, cli_run, cli_run_unload, cli_self_update, cli_top,
    cli_usage, cli_use, cli_wait, release_notes,
};
pub(crate) use events_group::{
    events, events_admin, events_http, events_io, events_node, events_sched,
};
pub(crate) use http_group::http_security;
pub(crate) use locaility_core::config_group::{config, config_normalize};
#[cfg(test)]
pub(crate) use locaility_core::hardware_net;
#[cfg(test)]
pub(crate) use locaility_domain::bandit_priors;
pub(crate) use locaility_core::{
    app_guard, app_identity, clock, device, error, error_slice, hardware, hardware_caps,
    hardware_storage, http_client, kit, licensing, mem_diet, node_auth, node_transport,
    queue_store, resources, safe_json, sanitize, secrets, secrets_store, slot_identity,
    slot_migration, version,
};
pub(crate) use locaility_domain::{
    bandit_joint, bandit_rightsize, db_maint, db_ops, doctor, energy, facets, finder, harness,
    hooks, mode_display, model_display, monitor, optimization, planner, planner_sharded, profiles,
    rules, rules_audit, schema, scorecard, selector, service, setup, strategy, strategy_history,
    strategy_hybrid, task_holds, usage, usage_actors, verify_receipt,
};
pub(crate) use node_group::{
    node, node_busy, node_control, node_control_ops, node_discovery, node_distributed, node_energy,
    node_failover, node_handlers, node_health, node_models, node_rpc, node_staging, node_view,
    rpc_tunnel, staging,
};
pub(crate) use proxy_group::{inflight_cancel, lb, live_queue_track, loop_guard, proxy, strategy_proxy};
pub(crate) use scheduler_group::{
    contention, controller, hardware_caps_fleet, placement, pools, reaper, reserve_gate,
    sched_admin, sched_load_guard, sched_nodes, scheduler, state,
};

use axum::routing::{get, post};
use axum::Router;
use cli_entry::{default_state_dir, dispatch_mode, gateway_worker_threads};
pub(crate) use gateway_boot::shutdown_signal;
#[cfg(test)]
use gateway_boot::{parse_args, Args};

pub fn router(state: state::AppState) -> Router {
    Router::new()
        .route("/", get(dashboard::redirect_root))
        .route("/docs", get(openapi::redirect_docs))
        .route("/api-docs", get(openapi::redirect_docs))
        .route("/openapi.json", get(openapi::handle_openapi_json))
        .route("/llms.txt", get(openapi::handle_llms_txt))
        .route("/llms-full.txt", get(openapi::handle_llms_txt))
        .route("/LLM.txt", get(openapi::handle_llms_txt))
        .route("/llm.txt", get(openapi::handle_llms_txt))
        .route("/health", get(admin::health))
        .route("/dashboard", get(dashboard::handle))
        .route("/dashboard/ws", get(dashboard_ws::handle))
        .route("/dashboard/{*path}", get(dashboard::handle_subpath))
        // Event bus HTTP surface (issue #34): SSE stream, WebSocket stream,
        // and the blocking wait endpoint.
        .route("/events", get(events_http::events_sse))
        .route("/events/ws", get(events_http::events_ws))
        .route("/events/wait", get(events_http::events_wait))
        .route(
            "/admin/webhooks",
            get(events_admin::webhooks_list).post(events_admin::webhook_add),
        )
        .route(
            "/admin/webhooks/{id}",
            axum::routing::delete(events_admin::webhook_remove),
        )
        .route(
            "/admin/nodes/events",
            post(events_admin::node_events_intake),
        )
        .route("/v1/models", get(admin::models))
        .route("/v1/chat/completions", post(proxy::proxy))
        .route("/v1/completions", post(proxy::proxy))
        .route("/v1/embeddings", post(proxy::proxy))
        .merge(protocols::media::media_router())
        .route("/v1/messages", post(protocols::anthropic::handle))
        .route("/v1/responses", post(protocols::responses::handle))
        .route("/admin/version", get(admin::admin_version))
        .route("/admin/slots", get(admin::slots))
        .route("/admin/nodes", get(admin::nodes))
        .route("/admin/nodes/discover", post(admin::nodes_discover))
        .route(
            "/admin/nodes/{name}/control/backups/restore",
            post(control::remote_node_api::restore_backup),
        )
        .route(
            "/admin/nodes/{name}/control/config",
            post(control::remote_node_api::update_config),
        )
        .route(
            "/admin/nodes/{name}/control/models",
            get(control::remote_node_exec::get_models).post(control::remote_node_exec::post_models),
        )
        .route(
            "/admin/nodes/{name}/control/service/restart",
            post(control::remote_node_exec::restart_service),
        )
        .route(
            "/admin/nodes/{name}/control/state",
            get(control::remote_node_api::get_state),
        )
        .route(
            "/admin/nodes/{name}/control/system",
            get(control::remote_node_exec::get_system),
        )
        .route(
            "/admin/nodes/{name}/models",
            get(admin_node_models::node_models),
        )
        .route(
            "/admin/nodes/{name}/download/plan",
            post(admin_node_models::node_download_plan),
        )
        .route(
            "/admin/nodes/{name}/download",
            post(admin_node_models::node_download),
        )
        .route(
            "/admin/nodes/{name}/stage",
            post(staging::stage_model_to_node),
        )
        .route("/admin/plan", post(admin_plan::admin_plan))
        .route(
            "/admin/profiles",
            get(admin_profiles::list).post(admin_profiles::update),
        )
        .route(
            "/admin/plan/{task_id}/release",
            post(admin_plan::admin_plan_release),
        )
        .route("/admin/resources", get(admin::resources))
        .route("/admin/licenses", get(admin_licenses::get_licenses))
        .route("/admin/live", get(admin::live))
        .route(
            "/admin/live/{target}/cancel",
            post(inflight_cancel::admin_live_cancel),
        )
        .route("/admin/queue", get(admin::queue))
        .route(
            "/admin/queue/dismiss",
            post(admin_queue::queue_dismiss_batch),
        )
        .route("/admin/queue/retry", post(admin_queue::queue_retry_batch))
        .route(
            "/admin/queue/{request_id}/cancel",
            post(admin_queue::queue_cancel),
        )
        .route(
            "/admin/queue/{request_id}/dismiss",
            post(admin_queue::queue_dismiss),
        )
        .route(
            "/admin/queue/{request_id}/retry",
            post(admin_queue::queue_retry),
        )
        .route("/admin/bench/speed", get(admin_bench::speed))
        .route(
            "/admin/bench/calibrate",
            get(admin_bench::calibrate_get).post(admin_bench::calibrate_post),
        )
        .route("/admin/bench/challenge", post(admin_bench::challenge_post))
        .route(
            "/admin/find/challengers",
            get(admin_bench::find_challengers_get),
        )
        .route(
            "/admin/find/fit",
            get(admin_bench::find_fit_get).post(admin_bench::find_fit_post),
        )
        .route(
            "/admin/router/decide",
            post(admin_bench::router_decide_post),
        )
        .route("/admin/router/radar", get(admin_bench::router_radar_get))
        .route(
            "/admin/router/radar/probe",
            post(admin_bench::router_radar_probe_post),
        )
        .route("/admin/usage", get(admin::usage))
        .route("/admin/history", get(history::handle))
        .route("/admin/monitor", get(admin_monitor::handle))
        .route(
            "/admin/energy",
            get(admin_energy::handle).post(admin_energy::handle_update_config),
        )
        .route(
            "/admin/energy/sample",
            get(admin_energy::handle_live_sample),
        )
        .route("/admin/usage/skip", post(admin::usage_skip))
        .route("/admin/usage/cloud", post(admin::usage_cloud))
        .route("/admin/load", post(admin::load))
        .route("/admin/unload", post(admin::unload))
        .route("/admin/reload", post(admin::reload))
        .route("/admin/tasks/release-all", post(admin_tasks::release_all))
        .route("/admin/tasks/{id}/hold", post(admin_tasks::hold))
        .route("/admin/tasks/{id}/release", post(admin_tasks::release))
        .route("/admin/tasks/{id}/heartbeat", post(admin_tasks::heartbeat))
        .route("/admin/control/state", get(control::config_api::get_state))
        .route(
            "/admin/control/config",
            post(control::config_api::update_config),
        )
        .route(
            "/admin/control/db",
            get(control::db_api::get_db).post(control::db_api::post_db),
        )
        .route(
            "/admin/control/staged/{id}/cancel",
            post(control::config_api::cancel_staged),
        )
        .route(
            "/admin/control/backups/restore",
            post(control::config_api::restore_backup),
        )
        .route(
            "/admin/control/nodes",
            post(control::nodes_api::handle_nodes),
        )
        .route(
            "/admin/control/models",
            get(control::models_api::get_models).post(control::models_api::post_models),
        )
        .route(
            "/admin/control/system",
            get(control::system_api::get_system).post(control::system_api::post_system),
        )
        .fallback(
            |method: axum::http::Method, uri: axum::http::Uri| async move {
                if matches!(method, axum::http::Method::GET | axum::http::Method::HEAD)
                    && uri.path() == "/dashboard/"
                {
                    dashboard::handle().await
                } else {
                    error::not_found_response(uri.path())
                }
            },
        )
        // Issue #53: Host allowlist + CSRF + JSON Content-Type enforcement
        // for every request (mutating methods and WS upgrades get the full
        // gauntlet). State carries the live config so reloads apply.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            http_security::gateway_guard,
        ))
        .with_state(state)
}

fn register_cross_tier_hooks() {
    hooks::git_hook::register_hook_cli_runners(
        |state_dir| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map(|rt| {
                    rt.block_on(cli_run_unload::drain_and_unload_local_for_run(state_dir))
                })
                .unwrap_or(false)
        },
        |run_args, state_dir, repo_root| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map(|rt| {
                    rt.block_on(cli_run::cmd_run_in_dir(run_args, state_dir, Some(repo_root)))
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
    // Every entry point answers --version / -V with the same text.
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
