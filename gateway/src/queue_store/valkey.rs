// gateway/src/queue_store/valkey.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Optional BSD-3-Clause Valkey (RESP2) backend for `QueueStoreBackend` (issue #45).
//!
//! Zero new Cargo dependencies: speaks RESP2 over `std::net::TcpStream` for
//! `valkey://` (and `redis://`), and over `openssl s_client` with certificate
//! verification for `valkeys://` (and `rediss://`). Credentials are never
//! permitted in the URL; auth tokens are read strictly from `auth_token_env`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use super::{
    now_ms, validate_url, PromptStatus, QueueBackendKind, QueueStoreBackend, QueueStoreConfig,
    QueueStoreError, QueuedPromptRecord,
};

const DEFAULT_PORT: u16 = 6379;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const IO_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
struct ParsedValkeyUrl {
    tls: bool,
    host: String,
    port: u16,
    db: u16,
}

fn parse_valkey_url(url: &str) -> Result<ParsedValkeyUrl, QueueStoreError> {
    validate_url(QueueBackendKind::Valkey, url)?;
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| QueueStoreError::Config("missing URL scheme".into()))?;
    let tls = matches!(scheme.to_ascii_lowercase().as_str(), "valkeys" | "rediss");
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], Some(&rest[idx + 1..])),
        None => (rest, None),
    };
    if authority.is_empty() {
        return Err(QueueStoreError::Config("empty valkey host".into()));
    }
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let (h, after) = bracketed
            .split_once(']')
            .ok_or_else(|| QueueStoreError::Config("unclosed IPv6 host".into()))?;
        let p = match after.strip_prefix(':') {
            Some(ps) => ps
                .parse::<u16>()
                .map_err(|_| QueueStoreError::Config("invalid valkey port".into()))?,
            None if after.is_empty() => DEFAULT_PORT,
            None => return Err(QueueStoreError::Config("invalid IPv6 authority".into())),
        };
        (h.to_string(), p)
    } else if let Some((h, ps)) = authority.rsplit_once(':') {
        let p = ps
            .parse::<u16>()
            .map_err(|_| QueueStoreError::Config("invalid valkey port".into()))?;
        (h.to_string(), p)
    } else {
        (authority.to_string(), DEFAULT_PORT)
    };
    if host.is_empty() {
        return Err(QueueStoreError::Config("empty valkey host".into()));
    }
    let db = match path.map(|p| p.split(['?', '#']).next().unwrap_or("")) {
        None | Some("") => 0,
        Some(raw) => raw
            .parse::<u16>()
            .map_err(|_| QueueStoreError::Config("invalid valkey database index".into()))?,
    };
    Ok(ParsedValkeyUrl {
        tls,
        host,
        port,
        db,
    })
}

fn resolve_auth_token(cfg: &QueueStoreConfig) -> Result<Option<String>, QueueStoreError> {
    let Some(env_name) = cfg.auth_token_env.as_deref() else {
        return Ok(None);
    };
    match std::env::var(env_name) {
        Ok(tok) if !tok.trim().is_empty() => Ok(Some(tok)),
        Ok(_) => Err(QueueStoreError::Config(format!(
            "valkey auth env var '{env_name}' is empty"
        ))),
        Err(_) => Err(QueueStoreError::Config(format!(
            "valkey auth env var '{env_name}' is not set"
        ))),
    }
}

#[derive(Debug)]
enum RespReply {
    Simple(String),
    Int(i64),
    Bulk(Option<String>),
    Array(Option<Vec<RespReply>>),
}

impl RespReply {
    fn into_text(self) -> Result<Option<String>, QueueStoreError> {
        match self {
            Self::Simple(s) => Ok(Some(s)),
            Self::Bulk(opt) => Ok(opt),
            Self::Int(n) => Ok(Some(n.to_string())),
            other => Err(QueueStoreError::Backend(format!(
                "unexpected RESP2 text reply: {other:?}"
            ))),
        }
    }

    fn into_int(self) -> Result<i64, QueueStoreError> {
        match self {
            Self::Int(n) => Ok(n),
            Self::Simple(s) => s
                .parse::<i64>()
                .map_err(|_| QueueStoreError::Backend(format!("non-integer reply '{s}'"))),
            other => Err(QueueStoreError::Backend(format!(
                "unexpected RESP2 int reply: {other:?}"
            ))),
        }
    }

    fn into_array(self) -> Result<Vec<RespReply>, QueueStoreError> {
        match self {
            Self::Array(Some(items)) => Ok(items),
            Self::Array(None) => Ok(Vec::new()),
            other => Err(QueueStoreError::Backend(format!(
                "unexpected RESP2 array reply: {other:?}"
            ))),
        }
    }
}

struct ValkeyConn {
    reader: BufReader<Box<dyn Read + Send>>,
    writer: Box<dyn Write + Send>,
    child: Option<Child>,
}

impl Drop for ValkeyConn {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl ValkeyConn {
    fn cmd(&mut self, args: &[&[u8]]) -> Result<RespReply, QueueStoreError> {
        let mut buf = format!("*{}\r\n", args.len()).into_bytes();
        for arg in args {
            buf.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
            buf.extend_from_slice(arg);
            buf.extend_from_slice(b"\r\n");
        }
        self.writer.write_all(&buf)?;
        self.writer.flush()?;
        read_reply(&mut self.reader)
    }
}

fn read_line(reader: &mut BufReader<Box<dyn Read + Send>>) -> Result<String, QueueStoreError> {
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        return Err(QueueStoreError::Backend(
            "valkey connection closed unexpectedly".into(),
        ));
    }
    Ok(line)
}

fn read_reply(reader: &mut BufReader<Box<dyn Read + Send>>) -> Result<RespReply, QueueStoreError> {
    let line = read_line(reader)?;
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let mut bytes = trimmed.bytes();
    let prefix = bytes
        .next()
        .ok_or_else(|| QueueStoreError::Backend("empty RESP2 line".into()))?;
    let body = &trimmed[1..];
    match prefix {
        b'+' => Ok(RespReply::Simple(body.to_string())),
        b'-' => Err(QueueStoreError::Backend(format!("valkey error: {body}"))),
        b':' => body
            .parse::<i64>()
            .map(RespReply::Int)
            .map_err(|_| QueueStoreError::Backend(format!("invalid RESP2 int '{body}'"))),
        b'$' => {
            let len: i64 = body.parse().map_err(|_| {
                QueueStoreError::Backend(format!("invalid RESP2 bulk len '{body}'"))
            })?;
            if len < 0 {
                return Ok(RespReply::Bulk(None));
            }
            let mut data = vec![0u8; len as usize];
            reader.read_exact(&mut data)?;
            let mut crlf = [0u8; 2];
            reader.read_exact(&mut crlf)?;
            let text = String::from_utf8(data)
                .map_err(|_| QueueStoreError::Backend("non-UTF-8 RESP2 bulk string".into()))?;
            Ok(RespReply::Bulk(Some(text)))
        }
        b'*' => {
            let count: i64 = body.parse().map_err(|_| {
                QueueStoreError::Backend(format!("invalid RESP2 array len '{body}'"))
            })?;
            if count < 0 {
                return Ok(RespReply::Array(None));
            }
            let mut items = Vec::with_capacity(count as usize);
            for _ in 0..count {
                items.push(read_reply(reader)?);
            }
            Ok(RespReply::Array(Some(items)))
        }
        _ => Err(QueueStoreError::Backend(format!(
            "unexpected RESP2 prefix in '{trimmed}'"
        ))),
    }
}

fn connect(
    cfg: &QueueStoreConfig,
    parsed: &ParsedValkeyUrl,
) -> Result<ValkeyConn, QueueStoreError> {
    let target = format!("{}:{}", parsed.host, parsed.port);
    let mut conn = if parsed.tls {
        let mut cmd = Command::new("openssl");
        cmd.args([
            "s_client",
            "-quiet",
            "-verify_return_error",
            "-servername",
            &parsed.host,
            "-connect",
            &target,
        ]);
        if let Some(ca) = cfg.ca_cert.as_deref() {
            cmd.arg("-CAfile").arg(ca);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(|e| {
            QueueStoreError::Backend(format!(
                "failed to start openssl s_client for valkeys://: {e}"
            ))
        })?;
        let writer = child
            .stdin
            .take()
            .ok_or_else(|| QueueStoreError::Backend("openssl stdin missing".into()))?;
        let reader = child
            .stdout
            .take()
            .ok_or_else(|| QueueStoreError::Backend("openssl stdout missing".into()))?;
        ValkeyConn {
            reader: BufReader::new(Box::new(reader)),
            writer: Box::new(writer),
            child: Some(child),
        }
    } else {
        let addr = target
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| QueueStoreError::Backend(format!("cannot resolve {target}")))?;
        let stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)?;
        stream.set_read_timeout(Some(IO_TIMEOUT))?;
        stream.set_write_timeout(Some(IO_TIMEOUT))?;
        let _ = stream.set_nodelay(true);
        let reader_stream = stream.try_clone()?;
        reader_stream.set_read_timeout(Some(IO_TIMEOUT))?;
        ValkeyConn {
            reader: BufReader::new(Box::new(reader_stream)),
            writer: Box::new(stream),
            child: None,
        }
    };
    if let Some(tok) = resolve_auth_token(cfg)? {
        conn.cmd(&[b"AUTH", tok.as_bytes()])?.into_text()?;
    }
    if parsed.db != 0 {
        let db_s = parsed.db.to_string();
        conn.cmd(&[b"SELECT", db_s.as_bytes()])?.into_text()?;
    }
    Ok(conn)
}

pub struct ValkeyQueueStore {
    cfg: QueueStoreConfig,
    parsed: ParsedValkeyUrl,
    conn: Mutex<Option<ValkeyConn>>,
}

impl ValkeyQueueStore {
    pub fn new(cfg: QueueStoreConfig) -> Result<Self, QueueStoreError> {
        let url = cfg
            .url
            .as_deref()
            .ok_or_else(|| QueueStoreError::Config("missing queue_store.url for valkey".into()))?;
        let parsed = parse_valkey_url(url)?;
        // Verify connectivity and auth upfront on startup.
        let initial = connect(&cfg, &parsed)?;
        Ok(Self {
            cfg,
            parsed,
            conn: Mutex::new(Some(initial)),
        })
    }

    fn items_key(&self) -> String {
        format!("{}items", self.cfg.key_prefix)
    }

    fn with_conn<T, F>(&self, mut op: F) -> Result<T, QueueStoreError>
    where
        F: FnMut(&mut ValkeyConn) -> Result<T, QueueStoreError>,
    {
        let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(connect(&self.cfg, &self.parsed)?);
        }
        let first = op(guard.as_mut().expect("connected"));
        match first {
            Ok(val) => Ok(val),
            Err(QueueStoreError::Io(_)) | Err(QueueStoreError::Backend(_)) => {
                // Reconnect once on dropped TCP/TLS socket.
                *guard = Some(connect(&self.cfg, &self.parsed)?);
                op(guard.as_mut().expect("reconnected"))
            }
            Err(other) => Err(other),
        }
    }

    fn load_all_and_prune(
        &self,
        conn: &mut ValkeyConn,
    ) -> Result<Vec<QueuedPromptRecord>, QueueStoreError> {
        let key = self.items_key();
        let flat = conn.cmd(&[b"HGETALL", key.as_bytes()])?.into_array()?;
        let mut iter = flat.into_iter();
        let now = now_ms();
        let cutoff = if self.cfg.interrupted_ttl_s > 0 {
            Some(now.saturating_sub((self.cfg.interrupted_ttl_s * 1000) as i64))
        } else {
            None
        };
        let mut keep = Vec::new();
        let mut expired_ids: Vec<String> = Vec::new();
        while let Some(k) = iter.next() {
            let v = iter
                .next()
                .ok_or_else(|| QueueStoreError::Backend("odd HGETALL array".into()))?;
            let key_id = k.into_text()?.unwrap_or_default();
            let Some(raw) = v.into_text()? else {
                continue;
            };
            let Ok(rec) = serde_json::from_str::<QueuedPromptRecord>(&raw) else {
                expired_ids.push(key_id);
                continue;
            };
            if rec.status == PromptStatus::Interrupted
                && cutoff.is_some_and(|c| rec.updated_at_ms < c)
            {
                expired_ids.push(rec.request_id);
                continue;
            }
            keep.push(rec);
        }
        if !expired_ids.is_empty() {
            let mut owned: Vec<Vec<u8>> = vec![b"HDEL".to_vec(), key.into_bytes()];
            for id in expired_ids {
                owned.push(id.into_bytes());
            }
            let refs: Vec<&[u8]> = owned.iter().map(Vec::as_slice).collect();
            let _ = conn.cmd(&refs)?;
        }
        Ok(keep)
    }

    fn enforce_bounds(&self, conn: &mut ValkeyConn) -> Result<(), QueueStoreError> {
        let all = self.load_all_and_prune(conn)?;
        let mut to_drop: Vec<String> = Vec::new();
        for status in [PromptStatus::Queued, PromptStatus::Interrupted] {
            let mut group: Vec<&QueuedPromptRecord> =
                all.iter().filter(|r| r.status == status).collect();
            if group.len() > self.cfg.max_entries {
                group.sort_by(|a, b| {
                    a.enqueued_at_ms
                        .cmp(&b.enqueued_at_ms)
                        .then_with(|| a.request_id.cmp(&b.request_id))
                });
                for rec in group.into_iter().skip(self.cfg.max_entries) {
                    to_drop.push(rec.request_id.clone());
                }
            }
        }
        if !to_drop.is_empty() {
            let key = self.items_key();
            let mut owned: Vec<Vec<u8>> = vec![b"HDEL".to_vec(), key.into_bytes()];
            for id in to_drop {
                owned.push(id.into_bytes());
            }
            let refs: Vec<&[u8]> = owned.iter().map(Vec::as_slice).collect();
            let _ = conn.cmd(&refs)?;
        }
        Ok(())
    }
}

impl QueueStoreBackend for ValkeyQueueStore {
    fn enqueue(&self, record: &QueuedPromptRecord) -> Result<(), QueueStoreError> {
        let bounded = record.bounded(self.cfg.max_prompt_bytes);
        let payload = serde_json::to_vec(&bounded)?;
        let key = self.items_key();
        self.with_conn(|conn| {
            conn.cmd(&[
                b"HSET",
                key.as_bytes(),
                bounded.request_id.as_bytes(),
                payload.as_slice(),
            ])?
            .into_int()?;
            self.enforce_bounds(conn)
        })
    }

    fn mark_running(
        &self,
        request_id: &str,
        slot: &str,
        node: &str,
    ) -> Result<(), QueueStoreError> {
        let key = self.items_key();
        self.with_conn(|conn| {
            let Some(raw) = conn
                .cmd(&[b"HGET", key.as_bytes(), request_id.as_bytes()])?
                .into_text()?
            else {
                return Ok(());
            };
            let mut rec: QueuedPromptRecord = serde_json::from_str(&raw)?;
            rec.status = PromptStatus::Running;
            rec.slot = Some(slot.to_string());
            rec.node = Some(node.to_string());
            rec.updated_at_ms = now_ms();
            let payload = serde_json::to_vec(&rec)?;
            conn.cmd(&[
                b"HSET",
                key.as_bytes(),
                request_id.as_bytes(),
                payload.as_slice(),
            ])?
            .into_int()?;
            Ok(())
        })
    }

    fn remove(&self, request_id: &str) -> Result<bool, QueueStoreError> {
        let key = self.items_key();
        self.with_conn(|conn| {
            let n = conn
                .cmd(&[b"HDEL", key.as_bytes(), request_id.as_bytes()])?
                .into_int()?;
            Ok(n > 0)
        })
    }

    fn list_upcoming(&self) -> Result<Vec<QueuedPromptRecord>, QueueStoreError> {
        self.with_conn(|conn| {
            let mut out: Vec<QueuedPromptRecord> = self
                .load_all_and_prune(conn)?
                .into_iter()
                .filter(|r| r.status == PromptStatus::Queued)
                .collect();
            out.sort_by(|a, b| {
                a.enqueued_at_ms
                    .cmp(&b.enqueued_at_ms)
                    .then_with(|| a.request_id.cmp(&b.request_id))
            });
            Ok(out)
        })
    }

    fn list_interrupted(&self) -> Result<Vec<QueuedPromptRecord>, QueueStoreError> {
        self.with_conn(|conn| {
            let mut out: Vec<QueuedPromptRecord> = self
                .load_all_and_prune(conn)?
                .into_iter()
                .filter(|r| r.status == PromptStatus::Interrupted)
                .collect();
            out.sort_by(|a, b| {
                b.updated_at_ms
                    .cmp(&a.updated_at_ms)
                    .then_with(|| a.request_id.cmp(&b.request_id))
            });
            Ok(out)
        })
    }

    fn recover_interrupted(&self) -> Result<usize, QueueStoreError> {
        let key = self.items_key();
        self.with_conn(|conn| {
            let all = self.load_all_and_prune(conn)?;
            let now = now_ms();
            let mut changed = 0usize;
            for mut rec in all {
                if matches!(rec.status, PromptStatus::Queued | PromptStatus::Running) {
                    rec.status = PromptStatus::Interrupted;
                    rec.updated_at_ms = now;
                    let payload = serde_json::to_vec(&rec)?;
                    conn.cmd(&[
                        b"HSET",
                        key.as_bytes(),
                        rec.request_id.as_bytes(),
                        payload.as_slice(),
                    ])?
                    .into_int()?;
                    changed += 1;
                }
            }
            self.enforce_bounds(conn)?;
            Ok(changed)
        })
    }

    fn dismiss_interrupted(&self, request_id: &str) -> Result<bool, QueueStoreError> {
        let key = self.items_key();
        self.with_conn(|conn| {
            let Some(raw) = conn
                .cmd(&[b"HGET", key.as_bytes(), request_id.as_bytes()])?
                .into_text()?
            else {
                return Ok(false);
            };
            let rec: QueuedPromptRecord = serde_json::from_str(&raw)?;
            if rec.status != PromptStatus::Interrupted {
                return Ok(false);
            }
            let n = conn
                .cmd(&[b"HDEL", key.as_bytes(), request_id.as_bytes()])?
                .into_int()?;
            Ok(n > 0)
        })
    }

    fn backend_name(&self) -> &'static str {
        "valkey"
    }

    fn reset_all(&self) -> Result<usize, QueueStoreError> {
        let mut removed = 0usize;
        for rec in self.list_upcoming()? {
            if self.remove(&rec.request_id)? {
                removed += 1;
            }
        }
        for rec in self.list_interrupted()? {
            if self.remove(&rec.request_id)? {
                removed += 1;
            }
        }
        Ok(removed)
    }
}
