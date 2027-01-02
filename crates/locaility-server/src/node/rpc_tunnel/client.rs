// crates/locaility-server/src/node/rpc_tunnel/client.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Coordinator local loopback TCP forwarder (`127.0.0.1:<ephemeral>`) dialing
//! worker `GET /rpc/tunnel?session=<id>&conn=<n>` over HTTP/1.1 Upgrade.

use std::net::SocketAddr;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Duration;

use axum::http::header::{CONNECTION, HOST, UPGRADE};
use axum::http::{Request, StatusCode, Uri};
use bytes::Bytes;
use http_body_util::Empty;
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

use super::protocol::{
    derive_tunnel_keys, validate_rpc_tunnel_node_url, HEADER_COORDINATOR_ID, HEADER_SERVER_NONCE,
    UPGRADE_PROTOCOL,
};
use super::server::{bridge_aead_tunnel, BridgeConfig};
use crate::node_auth::{parse_tokens, resolve_node_env, verify_worker_identity};
use crate::node_transport::{coordinator_headers, HEADER_NONCE};

#[derive(Debug, Clone)]
pub struct TunnelClientConfig {
    pub node_name: String,
    pub node_url: String,
    pub allow_plaintext: bool,
    pub token_env: String,
    pub signing_key_env: Option<String>,
    pub expected_node_id: Option<String>,
    pub coordinator_id: String,
    pub session_id: String,
    pub heartbeat_interval: Duration,
    pub dead_peer_timeout: Duration,
}

pub struct RpcTunnelForwarder {
    pub local_addr: SocketAddr,
    pub last_heartbeat_ms: Arc<AtomicU64>,
    shutdown_tx: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

fn parse_http_target(raw_url: &str) -> Result<(String, u16, String, String), String> {
    let uri: Uri = raw_url
        .trim()
        .parse()
        .map_err(|e| format!("invalid node url '{raw_url}': {e}"))?;
    let host = uri
        .host()
        .ok_or_else(|| format!("node url '{raw_url}' has no host"))?;
    let clean_host = host.trim_matches(|c| c == '[' || c == ']').to_string();
    let port = uri.port_u16().unwrap_or(80);
    let authority = if clean_host.contains(':') {
        format!("[{clean_host}]:{port}")
    } else {
        format!("{clean_host}:{port}")
    };
    let base_path = uri.path().trim_end_matches('/').to_string();
    Ok((clean_host, port, authority, base_path))
}

fn first_signing_key(cfg: &TunnelClientConfig) -> Result<String, String> {
    let key_env = cfg
        .signing_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(cfg.token_env.as_str());
    parse_tokens(&resolve_node_env(key_env))
        .into_iter()
        .next()
        .ok_or_else(|| {
            format!(
                "missing signing key in env '{key_env}' required for Mode B AEAD RPC tunnel to '{}'",
                cfg.node_name
            )
        })
}

async fn connect_and_bridge_one(
    local_stream: TcpStream,
    cfg: &TunnelClientConfig,
    conn_id: u64,
    hb_atom: Arc<AtomicU64>,
) -> Result<(), String> {
    let _ = local_stream.set_nodelay(true);
    let signing_key = first_signing_key(cfg)?;
    let (host, port, authority, base_path) = parse_http_target(&cfg.node_url)?;
    let path_and_q = format!(
        "{base_path}/rpc/tunnel?session={}&conn={conn_id}",
        crate::http_client::url_encode_component(&cfg.session_id)
    );
    let full_url = format!("http://{authority}{path_and_q}");

    let tcp = tokio::time::timeout(
        Duration::from_secs(10),
        TcpStream::connect((host.as_str(), port)),
    )
    .await
    .map_err(|_| {
        format!(
            "connect to worker '{}' ({authority}) timed out",
            cfg.node_name
        )
    })?
    .map_err(|e| {
        format!(
            "connect to worker '{}' ({authority}) failed: {e}",
            cfg.node_name
        )
    })?;
    let _ = tcp.set_nodelay(true);

    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tcp))
        .await
        .map_err(|e| format!("HTTP handshake with '{}' failed: {e}", cfg.node_name))?;
    tokio::spawn(async move {
        let _ = conn.with_upgrades().await;
    });

    let signed_hdrs = coordinator_headers(
        &cfg.token_env,
        cfg.signing_key_env.as_deref(),
        "GET",
        &full_url,
        &[],
    );
    let client_nonce = signed_hdrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(HEADER_NONCE))
        .map(|(_, v)| v.clone())
        .ok_or_else(|| "missing X-Locaility-Nonce in signed tunnel request".to_string())?;

    let mut builder = Request::builder()
        .method("GET")
        .uri(&path_and_q)
        .header(HOST, &authority)
        .header(CONNECTION, "Upgrade")
        .header(UPGRADE, UPGRADE_PROTOCOL)
        .header(HEADER_COORDINATOR_ID, &cfg.coordinator_id);
    for (k, v) in &signed_hdrs {
        builder = builder.header(k.as_str(), v.as_str());
    }
    let req = builder
        .body(Empty::<Bytes>::new())
        .map_err(|e| format!("failed building tunnel upgrade request: {e}"))?;

    let resp = tokio::time::timeout(Duration::from_secs(10), sender.send_request(req))
        .await
        .map_err(|_| format!("tunnel upgrade to '{}' timed out", cfg.node_name))?
        .map_err(|e| format!("tunnel upgrade to '{}' failed: {e}", cfg.node_name))?;

    if resp.status() != StatusCode::SWITCHING_PROTOCOLS {
        return Err(format!(
            "worker '{}' rejected /rpc/tunnel upgrade with HTTP {}",
            cfg.node_name,
            resp.status()
        ));
    }
    let echoed_node_id = resp
        .headers()
        .get("x-locaility-node-id")
        .and_then(|v| v.to_str().ok());
    verify_worker_identity(
        cfg.expected_node_id.as_deref(),
        echoed_node_id,
        None,
        &cfg.node_name,
    )?;
    let server_nonce = resp
        .headers()
        .get(HEADER_SERVER_NONCE)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            format!(
                "worker '{}' /rpc/tunnel response omitted {HEADER_SERVER_NONCE}",
                cfg.node_name
            )
        })?
        .to_string();

    let upgraded = hyper::upgrade::on(resp)
        .await
        .map_err(|e| format!("worker '{}' HTTP upgrade failed: {e}", cfg.node_name))?;
    let keys = derive_tunnel_keys(
        signing_key.as_bytes(),
        &cfg.session_id,
        conn_id,
        &client_nonce,
        &server_nonce,
    );

    bridge_aead_tunnel(
        TokioIo::new(upgraded),
        local_stream,
        BridgeConfig {
            send_key: keys.c2s_key,
            recv_key: keys.s2c_key,
            send_iv_prefix: keys.c2s_iv_prefix,
            recv_iv_prefix: keys.s2c_iv_prefix,
            heartbeat_interval: cfg.heartbeat_interval,
            dead_peer_timeout: cfg.dead_peer_timeout,
            last_heartbeat_ms: Some(hb_atom),
            fail_on_remote_close: true,
        },
    )
    .await
}

impl RpcTunnelForwarder {
    pub async fn start(
        cfg: TunnelClientConfig,
        drop_tx: Option<mpsc::UnboundedSender<(String, String)>>,
    ) -> Result<Arc<Self>, String> {
        validate_rpc_tunnel_node_url(&cfg.node_url, cfg.allow_plaintext)?;
        let _ = first_signing_key(&cfg)?;
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("cannot bind local loopback RPC forwarder: {e}"))?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| format!("cannot inspect loopback RPC forwarder address: {e}"))?;
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let last_heartbeat_ms = Arc::new(AtomicU64::new(super::server::now_epoch_ms()));
        let hb_loop = Arc::clone(&last_heartbeat_ms);

        let task = tokio::spawn(async move {
            let mut next_conn_id = 0u64;
            loop {
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        let Ok((stream, _peer)) = accepted else {
                            break;
                        };
                        let conn_id = next_conn_id;
                        next_conn_id = next_conn_id.saturating_add(1);
                        let cfg_clone = cfg.clone();
                        let hb_clone = Arc::clone(&hb_loop);
                        let drop_clone = drop_tx.clone();
                        let mut conn_shutdown = shutdown_rx.clone();
                        tokio::spawn(async move {
                            tokio::select! {
                                _ = conn_shutdown.changed() => {}
                                res = connect_and_bridge_one(stream, &cfg_clone, conn_id, hb_clone) => {
                                    if let Err(reason) = res {
                                        if !*conn_shutdown.borrow() {
                                            if let Some(tx) = drop_clone {
                                                let _ = tx.send((cfg_clone.node_name.clone(), reason));
                                            }
                                        }
                                    }
                                }
                            }
                        });
                    }
                }
            }
        });

        Ok(Arc::new(Self {
            local_addr,
            last_heartbeat_ms,
            shutdown_tx,
            task,
        }))
    }

    pub fn local_endpoint(&self) -> String {
        format!("127.0.0.1:{}", self.local_addr.port())
    }

    pub fn last_heartbeat_epoch_ms(&self) -> u64 {
        self.last_heartbeat_ms
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn stop(&self) {
        let _ = self.shutdown_tx.send(true);
        self.task.abort();
    }
}

impl Drop for RpcTunnelForwarder {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        self.task.abort();
    }
}
