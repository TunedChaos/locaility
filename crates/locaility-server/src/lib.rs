// crates/locaility-server/src/lib.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Axum HTTP/WebSocket inference gateway, distributed worker node daemon,
//! multi-slot scheduler, native runtime orchestration, and admin control plane
//! for LocAIlity.

#[path = "admin/mod.rs"]
pub mod admin_group;
pub mod bench;
pub mod control;
#[path = "events/mod.rs"]
pub mod events_group;
pub mod gateway_boot;
#[path = "http/mod.rs"]
pub mod http_group;
pub mod lan;
#[path = "node/mod.rs"]
pub mod node_group;
pub mod protocols;
#[path = "proxy/mod.rs"]
pub mod proxy_group;
pub mod runtime;
#[path = "scheduler/mod.rs"]
pub mod scheduler_group;
pub mod sharding;

pub use admin_group::{
    admin, admin_bench, admin_energy, admin_licenses, admin_monitor, admin_node_models, admin_plan,
    admin_profiles, admin_queue, admin_scorecard_view, admin_scorecard_view_facets, admin_tasks,
    dashboard, dashboard_ws, history, history_routing, live, openapi,
};
pub use events_group::{events, events_admin, events_http, events_io, events_node, events_sched};
pub use gateway_boot::shutdown_signal;
pub use http_group::http_security;
pub use node_group::{
    node, node_busy, node_control, node_control_ops, node_discovery, node_distributed, node_energy,
    node_failover, node_handlers, node_health, node_models, node_rpc, node_staging, node_view,
    rpc_tunnel, staging,
};
pub use proxy_group::{inflight_cancel, lb, live_queue_track, loop_guard, proxy, strategy_proxy};
pub use scheduler_group::{
    contention, controller, hardware_caps_fleet, placement, pools, reaper, reserve_gate,
    sched_admin, sched_load_guard, sched_nodes, scheduler, state,
};

// Downward re-exports of `locaility-core` and `locaility-domain` so moved server
// modules retain 99% git rename similarity.
pub use locaility_core::config_group::{config, config_normalize};
pub use locaility_core::{
    app_guard, app_identity, cli_primitives, clock, crypto, db_pragmas, device, error, error_slice,
    fs_paths, hardware, hardware_caps, hardware_caps_drift, hardware_live, hardware_net,
    hardware_storage, http_client, kit, licensing, mem_diet, node_auth, node_transport,
    queue_store, resources, safe_json, sanitize, scrub, secrets, secrets_store, shared_types,
    slot_identity, slot_migration, version,
};
pub use locaility_domain::{
    bandit, bandit_facets, bandit_joint, bandit_priors, bandit_rightsize, db_maint, db_ops, doctor,
    energy, facets, finder, harness, hooks, mode_display, model_display, monitor, optimization,
    planner, planner_sharded, platforms, profiles, rules, rules_audit, schema, scorecard, selector,
    service, setup, strategy, strategy_history, strategy_hybrid, task_holds, usage, usage_actors,
    verify_receipt,
};

#[doc(hidden)]
pub mod cli_entry {
    pub use locaility_core::cli_primitives::{
        default_state_dir, dispatch_mode, gateway_worker_threads,
    };
}

#[doc(hidden)]
pub use locaility_domain::platforms as cli_kit;

#[doc(hidden)]
pub mod cli_use {
    pub use crate::runtime::collect_slot_snapshots;
    pub use locaility_core::cli_primitives::{admin_headers, gateway_is_up, gateway_url};
}

#[doc(hidden)]
pub mod cli_install {
    pub use locaility_core::cli_primitives::prompt_line;
    pub mod role {
        pub use locaility_core::crypto::{env_value, generate_hex_token_32b};
    }
}

#[doc(hidden)]
pub mod cli_rules {
    pub use locaility_core::fs_paths::rule_backup_dir;
}

#[doc(hidden)]
pub mod cli_self_update {
    pub use locaility_core::crypto::parse_sha256sums;
    pub use locaility_core::fs_paths::{current_target_triple, target_triple_for};
}

use axum::routing::{get, post};
use axum::Router;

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
            "/admin/nodes/pairing",
            get(lan::pairing::protocol_http::get_admin_pairing),
        )
        .route(
            "/admin/nodes/pairing/{id}/approve",
            post(lan::pairing::protocol_http::post_admin_pairing_approve),
        )
        .route(
            "/admin/nodes/pairing/{id}/reject",
            post(lan::pairing::protocol_http::post_admin_pairing_reject),
        )
        .route(
            "/admin/nodes/pairing/{id}/revoke",
            post(lan::pairing::protocol_http::post_admin_pairing_revoke),
        )
        .route(
            "/pair/request",
            post(lan::pairing::protocol_http::post_pair_request),
        )
        .route(
            "/pair/poll",
            post(lan::pairing::protocol_http::post_pair_poll),
        )
        .route(
            "/admin/coordinators",
            get(lan::admin_api::get_coordinators).post(lan::admin_api::post_coordinators),
        )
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
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            http_security::gateway_guard,
        ))
        .with_state(state)
}
