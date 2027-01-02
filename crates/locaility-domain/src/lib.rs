// crates/locaility-domain/src/lib.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Core routing, model profiles, facets, scorecards, Thompson-sampling bandit,
//! energy, monitor, rules, hooks, setup, service, finder, and harness logic
//! for LocAIlity.

#[path = "bandit/mod.rs"]
pub mod bandit_group;
pub mod bench;
#[path = "config/mod.rs"]
pub mod config_group;
#[path = "db/mod.rs"]
pub mod db_group;
#[path = "display/mod.rs"]
pub mod display_group;
pub mod doctor;
pub mod energy;
pub mod engines;
pub mod facets;
pub mod finder;
pub mod harness;
pub mod hooks;
pub mod monitor;
pub mod platforms;
pub mod profiles;
#[path = "rules/mod.rs"]
pub mod rules_group;
pub mod scorecard;
pub mod service;
pub mod setup;

pub use bandit_group::{
    bandit, bandit_facets, bandit_joint, bandit_priors, bandit_rightsize, optimization, selector,
    strategy, strategy_history, strategy_hybrid,
};
pub use config_group::{planner, planner_sharded, schema};
pub use db_group::{db_maint, db_ops, task_holds, usage, usage_actors};
pub use display_group::{mode_display, model_display};
pub use rules_group::{rules, rules_audit, verify_receipt};

// Downward re-exports of `locaility-core` primitives so moved domain modules
// keep clean `crate::*` paths and 99% git rename similarity.
pub use locaility_core::config_group::{config, config_normalize};
pub use locaility_core::{
    app_guard, app_identity, cli_primitives, clock, crypto, db_pragmas, device, error, error_slice,
    fs_paths, hardware, hardware_caps, hardware_caps_drift, hardware_live, hardware_net,
    hardware_storage, http_client, kit, licensing, mem_diet, node_auth, node_transport,
    queue_store, resources, safe_json, sanitize, scrub, secrets, secrets_store, shared_types,
    slot_identity, slot_migration, version,
};

#[doc(hidden)]
pub use engines as runtime;
#[doc(hidden)]
pub use platforms as cli_kit;

#[doc(hidden)]
pub mod cli_use {
    pub use locaility_core::cli_primitives::{admin_headers, gateway_is_up, gateway_url};
}

#[doc(hidden)]
pub mod cli_install {
    pub use locaility_core::cli_primitives::prompt_line;
}

#[doc(hidden)]
pub mod cli_self_update {
    pub use locaility_core::crypto::parse_sha256sums;
}

#[doc(hidden)]
pub mod admin {
    pub use locaility_core::crypto::configured_token;
    pub use locaility_core::kit::VERSION;
}

#[doc(hidden)]
pub mod control {
    pub use locaility_core::shared_types::resolve_dry_run;
}

#[doc(hidden)]
pub mod node {
    pub use locaility_core::config::is_loopback_host;
    pub use locaility_core::shared_types::DEFAULT_NODE_PORT as DEFAULT_PORT;
}

#[doc(hidden)]
pub mod node_staging {
    pub use locaility_core::crypto::sha256_file;
    pub use locaility_core::fs_paths::resolve_configured_model_file;
}

#[doc(hidden)]
pub mod node_rpc {
    pub use locaility_core::fs_paths::{
        find_rpc_server_on_host, rpc_cache_dir, RPC_SERVER_BIN_NAMES,
    };
}

#[doc(hidden)]
pub mod rpc_tunnel {
    pub mod protocol {
        pub use locaility_core::shared_types::validate_rpc_tunnel_node_url;
    }
}

#[doc(hidden)]
pub mod sched_nodes {
    pub use locaility_core::shared_types::{node_tags, pin_matches_slot};
}

#[doc(hidden)]
pub mod scheduler {
    pub use locaility_core::shared_types::epoch_now;
}

#[doc(hidden)]
pub mod sharding {
    pub mod split {
        pub use locaility_core::shared_types::normalize_shard_nodes;
    }
}

#[doc(hidden)]
pub mod state {
    pub use locaility_core::http_client::{build_backend_client, BackendClient};
}
