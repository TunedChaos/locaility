// crates/locaility-server/src/node/rpc_tunnel/server.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bidirectional ChaCha20-Poly1305 AEAD pump with idle heartbeats and
//! dead-peer timeout shared by worker `/rpc/tunnel` and coordinator forwarder.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

use super::protocol::{
    read_opened_frame, write_sealed_frame, FRAME_KIND_CLOSE_ERROR, FRAME_KIND_DATA,
    FRAME_KIND_PING, FRAME_KIND_PONG, MAX_FRAME_PAYLOAD,
};

#[derive(Debug, Clone)]
pub struct BridgeConfig {
    pub send_key: [u8; 32],
    pub recv_key: [u8; 32],
    pub send_iv_prefix: [u8; 4],
    pub recv_iv_prefix: [u8; 4],
    pub heartbeat_interval: Duration,
    pub dead_peer_timeout: Duration,
    pub last_heartbeat_ms: Option<Arc<AtomicU64>>,
    pub fail_on_remote_close: bool,
}

pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn stamp_heartbeat(slot: &Option<Arc<AtomicU64>>) {
    if let Some(atom) = slot {
        atom.store(now_epoch_ms(), Ordering::Relaxed);
    }
}

pub async fn bridge_aead_tunnel<T, R>(
    tunnel_io: T,
    raw_tcp: R,
    cfg: BridgeConfig,
) -> Result<(), String>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    R: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    stamp_heartbeat(&cfg.last_heartbeat_ms);
    let (mut tun_rd, mut tun_wr) = tokio::io::split(tunnel_io);
    let (mut raw_rd, mut raw_wr) = tokio::io::split(raw_tcp);

    let (out_tx, mut out_rx) = mpsc::channel::<(u8, Vec<u8>)>(32);
    let ping_tx = out_tx.clone();
    let pong_tx = out_tx.clone();
    let local_closed_first = Arc::new(AtomicBool::new(false));
    let local_closed_check = Arc::clone(&local_closed_first);
    let fail_on_remote_close = cfg.fail_on_remote_close;

    let send_key = cfg.send_key;
    let send_iv = cfg.send_iv_prefix;
    let hb_interval = cfg.heartbeat_interval.max(Duration::from_millis(20));

    let writer_fut = async move {
        let mut send_seq = 0u64;
        while let Some((kind, payload)) = out_rx.recv().await {
            write_sealed_frame(
                &mut tun_wr,
                &send_key,
                &send_iv,
                &mut send_seq,
                kind,
                &payload,
            )
            .await?;
            if kind == FRAME_KIND_CLOSE_ERROR {
                let _ = tun_wr.shutdown().await;
                return Ok::<(), String>(());
            }
        }
        let _ = tun_wr.shutdown().await;
        Ok::<(), String>(())
    };

    let ping_fut = async move {
        let mut ticker = tokio::time::interval(hb_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            if ping_tx.try_send((FRAME_KIND_PING, Vec::new())).is_err() {
                // Outbound queue saturated with active data frames or closed.
                if ping_tx.is_closed() {
                    return Ok::<(), String>(());
                }
            }
        }
    };

    let raw_to_tun_fut = async move {
        let mut buf = vec![0u8; MAX_FRAME_PAYLOAD];
        loop {
            let n = raw_rd
                .read(&mut buf)
                .await
                .map_err(|e| format!("local rpc socket read error: {e}"))?;
            if n == 0 {
                local_closed_first.store(true, Ordering::Release);
                let _ = out_tx.send((FRAME_KIND_CLOSE_ERROR, Vec::new())).await;
                // Wait for writer_fut to drain all queued DATA frames and the
                // trailing CLOSE_ERROR frame before exiting select!.
                return std::future::pending::<Result<(), String>>().await;
            }
            if out_tx
                .send((FRAME_KIND_DATA, buf[..n].to_vec()))
                .await
                .is_err()
            {
                return Err("rpc tunnel writer closed unexpectedly".to_string());
            }
        }
    };

    let recv_key = cfg.recv_key;
    let recv_iv = cfg.recv_iv_prefix;
    let dead_timeout = cfg.dead_peer_timeout.max(Duration::from_millis(50));
    let hb_slot = cfg.last_heartbeat_ms.clone();

    let tun_to_raw_fut = async move {
        let mut recv_seq = 0u64;
        loop {
            let next_frame = tokio::time::timeout(
                dead_timeout,
                read_opened_frame(&mut tun_rd, &recv_key, &recv_iv, &mut recv_seq),
            )
            .await
            .map_err(|_| {
                format!(
                    "rpc tunnel dead-peer timeout ({}ms without frame)",
                    dead_timeout.as_millis()
                )
            })??;
            let Some(frame) = next_frame else {
                let _ = raw_wr.shutdown().await;
                if fail_on_remote_close && !local_closed_check.load(Ordering::Acquire) {
                    return Err("remote rpc worker closed tunnel unexpectedly (EOF)".to_string());
                }
                return Ok::<(), String>(());
            };
            stamp_heartbeat(&hb_slot);
            match frame.kind {
                FRAME_KIND_DATA => {
                    raw_wr
                        .write_all(&frame.payload)
                        .await
                        .map_err(|e| format!("local rpc socket write error: {e}"))?;
                    raw_wr
                        .flush()
                        .await
                        .map_err(|e| format!("local rpc socket flush error: {e}"))?;
                }
                FRAME_KIND_PING => {
                    let _ = pong_tx.try_send((FRAME_KIND_PONG, Vec::new()));
                }
                FRAME_KIND_PONG => {}
                FRAME_KIND_CLOSE_ERROR => {
                    let _ = raw_wr.shutdown().await;
                    if frame.payload.is_empty() {
                        if fail_on_remote_close && !local_closed_check.load(Ordering::Acquire) {
                            return Err("remote rpc worker closed session while client was active"
                                .to_string());
                        }
                        return Ok(());
                    }
                    return Err(format!(
                        "remote rpc peer closed with error: {}",
                        String::from_utf8_lossy(&frame.payload)
                    ));
                }
                other => {
                    return Err(format!("unexpected tunnel frame kind 0x{other:02x}"));
                }
            }
        }
    };

    tokio::select! {
        res = writer_fut => res,
        res = tun_to_raw_fut => res,
        res = raw_to_tun_fut => {
            // Give the writer task a brief window to flush the CLOSE_ERROR frame.
            res
        }
        res = ping_fut => res,
    }
}
