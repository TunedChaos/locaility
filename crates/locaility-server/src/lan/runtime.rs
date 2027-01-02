// crates/locaility-server/src/lan/runtime.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Live gateway lifecycle manager for the opt-in `gateway.lan` authenticated
//! encrypted listener and `_locaility._tcp.local.` mDNS advertiser.

use std::path::Path;
use std::time::Duration;

use tokio::sync::Mutex;

use crate::config::LanGatewayConfig;
use crate::lan::dns_wire::sanitize_display_text;
use crate::lan::identity::{IdentityRole, NodeIdentity};
use crate::lan::mdns::{should_advertise_coordinator, CoordinatorAdSpec, MdnsAdvertiserHandle};
use crate::lan::net_ifaces::select_lan_interfaces;
use crate::lan::transport::spawn_lan_listener;
use crate::setup::enforce::networked_nodes_enabled;
use crate::state::AppState;

const ADVERTISE_INTERVAL: Duration = Duration::from_secs(45);

struct ActiveLanRuntime {
    applied_cfg: LanGatewayConfig,
    listener_task: tokio::task::JoinHandle<()>,
    advertiser: Option<MdnsAdvertiserHandle>,
}

#[derive(Default)]
pub struct LanRuntimeManager {
    inner: Mutex<Option<ActiveLanRuntime>>,
}

impl LanRuntimeManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reconcile the running LAN listener and mDNS advertiser against the live
    /// gateway configuration (`run_gateway` startup and `/admin/reload`).
    pub async fn reconcile(&self, state: &AppState, state_dir: &Path) {
        let (lan_cfg, nodes_configured) = {
            let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
            (cfg.gateway.lan.clone(), !cfg.nodes.is_empty())
        };
        let raw_cfg = crate::cli_kit::load_config_json(state_dir);
        let is_worker = raw_cfg
            .pointer("/setup/machine_role")
            .and_then(|v| v.as_str())
            .is_some_and(|r| r.eq_ignore_ascii_case("worker"));
        let net_enabled = networked_nodes_enabled(state_dir, nodes_configured);
        let want_listener = lan_cfg.enabled && !is_worker && net_enabled;
        let want_advertise = should_advertise_coordinator(
            want_listener && lan_cfg.advertise,
            is_worker,
            net_enabled,
        );

        let mut guard = self.inner.lock().await;
        if let Some(active) = guard.as_ref() {
            if want_listener
                && active.applied_cfg == lan_cfg
                && active.advertiser.is_some() == want_advertise
            {
                return;
            }
        }
        if let Some(mut old) = guard.take() {
            if let Some(mut adv) = old.advertiser.take() {
                adv.stop_with_goodbye().await;
            }
            old.listener_task.abort();
        }
        if !want_listener {
            return;
        }

        let identity = match NodeIdentity::load_or_generate(state_dir, IdentityRole::Coordinator) {
            Ok(id) => id,
            Err(e) => {
                eprintln!("locaility-gateway: LAN identity initialization failed: {e}");
                return;
            }
        };
        let inner_router = crate::router(state.clone());
        let (bound_addr, listener_task) = match spawn_lan_listener(
            &lan_cfg.host,
            lan_cfg.port,
            identity.clone(),
            lan_cfg.allowed_cidrs.clone(),
            Some(inner_router),
        )
        .await
        {
            Ok(pair) => pair,
            Err(e) => {
                eprintln!(
                    "locaility-gateway: failed to bind LAN listener {}:{}: {e}",
                    lan_cfg.host, lan_cfg.port
                );
                return;
            }
        };
        eprintln!(
            "locaility-gateway: authenticated encrypted LAN listener active on {bound_addr} (id={})",
            identity.id()
        );

        let advertiser = if want_advertise {
            let interfaces = select_lan_interfaces(&lan_cfg.interfaces);
            let short_id = &identity.id()[..8];
            let default_name = format!("coordinator-{short_id}");
            let display = lan_cfg
                .display_name
                .as_deref()
                .map(sanitize_display_text)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| default_name.clone());
            let host_fqdn = lan_cfg
                .advertise_host
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("locaility-{short_id}.local."));
            let spec = CoordinatorAdSpec {
                instance_label: default_name,
                display_name: display,
                host_fqdn,
                port: bound_addr.port(),
                version: crate::kit::VERSION.to_string(),
                identity,
                interfaces,
            };
            match MdnsAdvertiserHandle::spawn_udp_advertiser(
                spec,
                state.events.clone(),
                ADVERTISE_INTERVAL,
            ) {
                Ok(h) => Some(h),
                Err(e) => {
                    eprintln!("locaility-gateway: mDNS advertiser failed to start: {e}");
                    None
                }
            }
        } else {
            None
        };

        *guard = Some(ActiveLanRuntime {
            applied_cfg: lan_cfg,
            listener_task,
            advertiser,
        });
    }

    /// Stop the LAN advertiser (sending TTL=0 goodbye) and close the LAN listener.
    pub async fn shutdown(&self) {
        let mut guard = self.inner.lock().await;
        if let Some(mut old) = guard.take() {
            if let Some(mut adv) = old.advertiser.take() {
                adv.stop_with_goodbye().await;
            }
            old.listener_task.abort();
        }
    }
}
