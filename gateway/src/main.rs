// gateway/src/main.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! locaility-gateway: one local OpenAI-compatible endpoint that coordinates
//! model slots, per-model queues, swaps, and usage logging.
//! See docs/gateway-spec.md for the normative behavior.

mod admin;
mod admin_bench;
mod admin_licenses;
mod admin_node_models;
mod admin_plan;
mod admin_queue;
mod admin_tasks;
mod app_guard;
#[cfg(test)]
mod app_guard_tests;
mod app_identity;
mod bandit;
mod bandit_facets;
mod bandit_joint;
mod bandit_priors;
mod bandit_rightsize;
mod bench;
mod cli_ask;
mod cli_completions;
mod cli_db;
mod cli_entry;
mod cli_install;
pub(crate) mod cli_install_win;
mod cli_kit;
mod cli_pipe;
mod cli_plan;
mod cli_review;
mod cli_rules;
mod cli_run;
mod cli_run_unload;
mod cli_self_update;
mod cli_top;
mod cli_usage;
mod cli_use;
mod cli_wait;
mod clock;
mod config;
mod config_normalize;
mod contention;
mod control;
mod controller;
#[cfg(test)]
#[path = "cpu_slot_tests.rs"]
mod cpu_slot_tests;
mod dashboard;
mod dashboard_ws;
mod db_maint;
mod db_ops;
mod db_pragmas;
mod device;
mod doctor;
mod energy;
mod error;
mod error_slice;
mod events;
mod events_admin;
mod events_http;
mod events_io;
mod events_node;
mod events_sched;
#[cfg(test)]
#[path = "events_tests.rs"]
mod events_tests;
mod facets;
mod finder;
mod gateway_boot;
mod hardware;
mod hardware_caps;
mod hardware_caps_fleet;
#[cfg(test)]
#[path = "hardware_caps_sched_tests.rs"]
mod hardware_caps_sched_tests;
#[cfg(test)]
#[path = "hardware_caps_tests.rs"]
mod hardware_caps_tests;
mod hardware_live;
mod hardware_net;
mod hardware_storage;
mod harness;
mod history;
mod history_routing;
mod hooks;
mod http_client;
mod http_security;
mod inflight_cancel;
mod kit;
mod lan;
mod lb;
mod licensing;
mod live;
#[cfg(test)]
mod loop_cancel_e2e_tests;
mod loop_guard;
mod mcp;
mod mem_diet;
mod mode_display;
mod model_display;
mod monitor;
mod node;
mod node_auth;
mod node_busy;
mod node_control;
mod node_control_ops;
#[cfg(test)]
mod node_control_tests;
mod node_discovery;
mod node_distributed;
mod node_energy;
mod node_failover;
mod node_handlers;
mod node_health;
mod node_models;
mod node_rpc;
#[cfg(test)]
mod node_rpc_tests;
mod node_staging;
mod node_transport;
mod node_view;
mod openapi;
mod optimization;
mod placement;
mod planner;
mod planner_sharded;
mod pools;
mod profiles;
mod protocols;
mod proxy;
mod queue_store;
mod reaper;
mod release_notes;
mod reserve_gate;
mod resources;
mod rpc_tunnel;
mod rules;
mod rules_audit;
mod runtime;
mod safe_json;
mod sanitize;
mod sched_admin;
mod sched_load_guard;
mod sched_nodes;
mod scheduler;
mod schema;
mod scorecard;
mod secrets;
mod secrets_store;
mod selector;
mod service;
mod setup;
mod sharding;
mod slot_identity;
mod slot_migration;
mod staging;
mod state;
mod strategy;
mod strategy_history;
mod strategy_hybrid;
mod task_holds;
mod tui;
mod usage;
mod usage_actors;
mod verify_receipt;
mod version;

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
        .route("/admin/version", get(schema::admin_version))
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
            get(profiles::admin::list).post(profiles::admin::update),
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
        .route("/admin/monitor", get(monitor::handle))
        .route(
            "/admin/energy",
            get(energy::handle).post(energy::config_api::handle_update_config),
        )
        .route(
            "/admin/energy/sample",
            get(energy::live_sample::handle_live_sample),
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

fn main() {
    let _ = mem_diet::init_allocator_bounds();
    cli_pipe::install_broken_pipe_handler();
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
mod node_energy_tests;
#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;
