// crates/locaility-cli/tests/common/ws.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

#![allow(dead_code)]

use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::http::{find_subslice, parse_response, HttpResponse};

/// Minimal RFC 6455 client over loopback TCP for WebSocket integration tests.
pub struct WsClient {
    stream: TcpStream,
    leftover: Vec<u8>,
}

impl WsClient {
    pub async fn connect(
        port: u16,
        path: &str,
        extra_headers: &[(&str, &str)],
    ) -> Result<Self, HttpResponse> {
        let mut stream = TcpStream::connect(format!("127.0.0.1:{port}"))
            .await
            .expect("ws connect");
        let mut req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: 127.0.0.1:{port}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n"
        );
        for (k, v) in extra_headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes()).await.expect("ws write");
        stream.flush().await.expect("ws flush");

        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let split = loop {
            let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut tmp))
                .await
                .expect("ws handshake timeout")
                .expect("ws handshake read");
            if n == 0 {
                return Err(parse_response(&buf));
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
                break pos;
            }
        };
        let resp = parse_response(&buf[..split + 4]);
        if resp.status != 101 {
            return Err(resp);
        }
        Ok(Self {
            stream,
            leftover: buf[split + 4..].to_vec(),
        })
    }

    async fn read_exact_buf(&mut self, n: usize, timeout: Duration) -> Option<Vec<u8>> {
        let deadline = Instant::now() + timeout;
        let mut tmp = [0u8; 4096];
        while self.leftover.len() < n {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return None;
            }
            let got = tokio::time::timeout(rem, self.stream.read(&mut tmp))
                .await
                .ok()?
                .ok()?;
            if got == 0 {
                return None;
            }
            self.leftover.extend_from_slice(&tmp[..got]);
        }
        Some(self.leftover.drain(..n).collect())
    }

    /// Receive the next text frame (skipping ping/pong control frames).
    pub async fn recv_text(&mut self, timeout: Duration) -> Option<String> {
        let deadline = Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            let hdr = self.read_exact_buf(2, rem).await?;
            let opcode = hdr[0] & 0x0f;
            let masked = (hdr[1] & 0x80) != 0;
            let len7 = (hdr[1] & 0x7f) as usize;
            let payload_len = match len7 {
                0..=125 => len7,
                126 => {
                    let b = self
                        .read_exact_buf(2, deadline.saturating_duration_since(Instant::now()))
                        .await?;
                    u16::from_be_bytes([b[0], b[1]]) as usize
                }
                127 => {
                    let b = self
                        .read_exact_buf(8, deadline.saturating_duration_since(Instant::now()))
                        .await?;
                    u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as usize
                }
                _ => return None,
            };
            let mask = if masked {
                self.read_exact_buf(4, deadline.saturating_duration_since(Instant::now()))
                    .await?
            } else {
                Vec::new()
            };
            let mut payload = self
                .read_exact_buf(
                    payload_len,
                    deadline.saturating_duration_since(Instant::now()),
                )
                .await?;
            if masked {
                for (i, byte) in payload.iter_mut().enumerate() {
                    *byte ^= mask[i % 4];
                }
            }
            match opcode {
                1 => return Some(String::from_utf8_lossy(&payload).into_owned()),
                8 => return None,
                9 => {
                    // Reply with masked Pong.
                    let _ = self.send_frame(0x8a, &payload).await;
                }
                _ => continue,
            }
        }
    }

    /// Send a masked text frame to the server.
    pub async fn send_text(&mut self, text: &str) -> std::io::Result<()> {
        self.send_frame(0x81, text.as_bytes()).await
    }

    async fn send_frame(&mut self, first: u8, payload: &[u8]) -> std::io::Result<()> {
        let mut frame = vec![first];
        let mask_key = [0x11u8, 0x22, 0x33, 0x44];
        if payload.len() < 126 {
            frame.push(0x80 | payload.len() as u8);
        } else {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        frame.extend_from_slice(&mask_key);
        for (i, b) in payload.iter().enumerate() {
            frame.push(b ^ mask_key[i % 4]);
        }
        self.stream.write_all(&frame).await?;
        self.stream.flush().await
    }
}
