// crates/locaility-core/src/queue_store/valkey_conn.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! RESP2 wire protocol, URL validation, and TCP/TLS connection handling for `ValkeyQueueStore`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use super::super::{validate_url, QueueBackendKind, QueueStoreConfig, QueueStoreError};

const DEFAULT_PORT: u16 = 6379;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const IO_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub(super) struct ParsedValkeyUrl {
    pub tls: bool,
    pub host: String,
    pub port: u16,
    pub db: u16,
}

pub(super) fn parse_valkey_url(url: &str) -> Result<ParsedValkeyUrl, QueueStoreError> {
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
pub(super) enum RespReply {
    Simple(String),
    Int(i64),
    Bulk(Option<String>),
    Array(Option<Vec<RespReply>>),
}

impl RespReply {
    pub fn into_text(self) -> Result<Option<String>, QueueStoreError> {
        match self {
            Self::Simple(s) => Ok(Some(s)),
            Self::Bulk(opt) => Ok(opt),
            Self::Int(n) => Ok(Some(n.to_string())),
            other => Err(QueueStoreError::Backend(format!(
                "unexpected RESP2 text reply: {other:?}"
            ))),
        }
    }

    pub fn into_int(self) -> Result<i64, QueueStoreError> {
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

    pub fn into_array(self) -> Result<Vec<RespReply>, QueueStoreError> {
        match self {
            Self::Array(Some(items)) => Ok(items),
            Self::Array(None) => Ok(Vec::new()),
            other => Err(QueueStoreError::Backend(format!(
                "unexpected RESP2 array reply: {other:?}"
            ))),
        }
    }
}

pub(super) struct ValkeyConn {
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
    pub fn cmd(&mut self, args: &[&[u8]]) -> Result<RespReply, QueueStoreError> {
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

pub(super) fn connect(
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
