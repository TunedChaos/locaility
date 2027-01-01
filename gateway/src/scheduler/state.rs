// gateway/src/scheduler/state.rs
//! The shared handler state (spec 3.2). One cloneable struct carries the
//! live config, the scheduler, the controller handle, the usage database,
//! the startup config path, and the reusable backend HTTP client.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use bytes::Bytes;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;

use crate::config::Config;
use crate::controller::Controller;
use crate::live::LiveTracker;
use crate::scheduler::Scheduler;
use crate::task_holds::TaskHolds;
use crate::usage::UsageDb;

/// The type of the shared backend HTTP client. Request bodies are fully
/// buffered; response bodies arrive as `hyper::body::Incoming`.
pub type BackendClient = Client<HttpConnector, http_body_util::Full<Bytes>>;

/// Build the reusable backend client (spec 3.4).
pub fn build_backend_client() -> BackendClient {
    Client::builder(TokioExecutor::new()).build_http()
}

/// Everything a handler needs. Cheap to clone: every field is an Arc or a
/// Clone wrapper.
#[derive(Clone)]
pub struct AppState {
    /// Live config. /admin/reload swaps `models` in place under the lock.
    pub config: Arc<RwLock<Config>>,
    pub scheduler: Scheduler,
    /// Kept for /admin/reload, which must tell the runtime to forget.
    pub controller: Controller,
    pub usage: Arc<UsageDb>,
    /// Persistent per-slot task holds and the FIFO task queue (spec: task
    /// holds). Own SQLite connection to the usage database.
    pub task_holds: TaskHolds,
    /// The path the gateway was started with, if any (needed by reload).
    pub config_path: Option<PathBuf>,
    pub client: BackendClient,
    /// In-memory live view of the slots that are serving right now (issue
    /// #17). Never persisted; gated by dashboard.live_content and the
    /// loopback/admin-token access rules in live::is_live_allowed.
    pub live: Arc<LiveTracker>,
    /// Per-node health monitor (issue #2): probe state for configured
    /// remote nodes, shown by /admin/nodes and the dashboard snapshot.
    pub node_health: Arc<crate::node_health::NodeHealth>,
    /// Live per-node hardware capability snapshots and capacity-failure
    /// blocks shared with the scheduler (issue #60).
    pub node_caps: Arc<crate::hardware_caps::NodeCapabilities>,
    /// Node names that came from a discovery source rather than the static
    /// config (issue #1). /admin/nodes labels them with source
    /// "discovered"; the set is rebuilt by every discovery run.
    pub discovered_nodes: Arc<Mutex<BTreeSet<String>>>,
    /// The gateway event bus (issue #34): ring buffer + broadcast channel of
    /// lifecycle events consumed by /events, /events/ws, webhooks, and the
    /// Unix socket stream.
    pub events: Arc<crate::events::EventBus>,
    /// Outbound webhook registry (issue #34): static webhooks from the
    /// config plus runtime additions via POST /admin/webhooks.
    pub webhooks: Arc<crate::events_io::WebhookRegistry>,
    /// Crash-durable queued and in-flight prompt store (issue #45).
    pub queue_store: Arc<crate::queue_store::QueueStore>,
    /// Temporary slot placement leases from `POST /admin/plan` (issue #48).
    pub placement_leases: Arc<crate::placement::PlacementLeaseTracker>,
    /// LLM-aware adaptive load balancer shared with the scheduler (issue #78).
    pub lb: Arc<crate::lb::LoadBalancer>,
    /// Execution-phase lock coordinator and staged-for-idle mutation queue.
    pub control: Arc<crate::control::ControlCoordinator>,
    /// Active in-flight generation abort registry (`POST /admin/live/{target}/cancel`).
    pub inflight: Arc<crate::inflight_cancel::InFlightRegistry>,
    /// Opt-in authenticated encrypted LAN listener and mDNS advertiser (issue #168).
    pub lan_runtime: Arc<crate::lan::runtime::LanRuntimeManager>,
    /// Managed interactive PTY harness installer session manager.
    pub install_sessions: &'static crate::harness::pty_session::InstallSessionManager,
}

impl AppState {
    pub fn new(
        config: Arc<RwLock<Config>>,
        scheduler: Scheduler,
        controller: Controller,
        usage: Arc<UsageDb>,
        task_holds: TaskHolds,
        config_path: Option<PathBuf>,
    ) -> Self {
        let (live_max_lines, static_webhooks, initial_nodes) = {
            let cfg = config.read().unwrap_or_else(|e| e.into_inner());
            (
                cfg.dashboard.live_max_lines(),
                cfg.webhooks.clone(),
                cfg.nodes.clone(),
            )
        };
        let node_health = crate::node_health::NodeHealth::new();
        node_health.sync_config(&initial_nodes);
        let node_caps = scheduler.node_capabilities();
        let lb = scheduler.load_balancer();
        Self {
            config,
            scheduler,
            controller,
            usage,
            task_holds,
            config_path,
            client: build_backend_client(),
            live: {
                let tracker = LiveTracker::new();
                let n = live_max_lines;
                tracker.set_max_lines(n);
                Arc::new(tracker)
            },
            node_health: Arc::new(node_health),
            node_caps,
            discovered_nodes: Arc::new(Mutex::new(BTreeSet::new())),
            events: Arc::new(crate::events::EventBus::new()),
            webhooks: Arc::new(crate::events_io::WebhookRegistry::new(static_webhooks)),
            queue_store: Arc::new(crate::queue_store::QueueStore::in_memory()),
            placement_leases: Arc::new(crate::placement::PlacementLeaseTracker::new()),
            lb,
            control: crate::control::ControlCoordinator::new(),
            inflight: crate::inflight_cancel::InFlightRegistry::new(),
            lan_runtime: Arc::new(crate::lan::runtime::LanRuntimeManager::new()),
            install_sessions: crate::harness::pty_session::global_session_manager(),
        }
    }

    pub fn with_queue_store(mut self, queue_store: Arc<crate::queue_store::QueueStore>) -> Self {
        self.queue_store = queue_store;
        self
    }
}
