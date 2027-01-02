// crates/locaility-server/src/lan/pairing/audit.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 M4: secret-free structured pairing & trust audit log
//! (`0600` `<state_dir>/pairing/audit.jsonl`), terminal/log control-character
//! sanitization, and gateway `EventBus` emission.

use std::path::Path;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::events::{EventBus, EventFields};

const MAX_AUDIT_LINES: usize = 2_000;

static AUDIT_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn audit_lock() -> &'static Mutex<()> {
    AUDIT_LOCK.get_or_init(|| Mutex::new(()))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PairingAuditEntry {
    pub ts: String,
    pub event: String,
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

pub struct AuditRecordInput<'a> {
    pub event: &'a str,
    pub actor: &'a str,
    pub peer_id: Option<&'a str>,
    pub peer_name: Option<&'a str>,
    pub fingerprint: Option<&'a str>,
    pub source_ip: Option<&'a str>,
    pub reason: Option<&'a str>,
}

fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}'
    )
}

/// Strip ANSI CSI/OSC escape sequences, C0/C1 control bytes, newlines, and
/// Unicode bidi overrides from untrusted mDNS/DNS/HTTP peer labels before
/// terminal display, dashboard JSON, or JSONL audit persistence.
#[must_use]
pub fn sanitize_untrusted_label(raw: &str, max_chars: usize) -> String {
    if max_chars == 0 || raw.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(raw.len().min(max_chars));
    let mut chars = raw.chars().peekable();
    let mut pending_space = false;

    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    let _ = chars.next();
                    while let Some(&nc) = chars.peek() {
                        let _ = chars.next();
                        if ('@'..='~').contains(&nc) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    let _ = chars.next();
                    while let Some(nc) = chars.next() {
                        if nc == '\x07' {
                            break;
                        }
                        if nc == '\x1b' && chars.peek() == Some(&'\\') {
                            let _ = chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    let _ = chars.next();
                }
                None => {}
            }
            continue;
        }
        if matches!(c, '\r' | '\n' | '\t' | ' ') {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if c.is_control() || is_bidi_control(c) {
            continue;
        }
        if pending_space {
            if out.chars().count() >= max_chars {
                break;
            }
            out.push(' ');
            pending_space = false;
        }
        if out.chars().count() >= max_chars {
            break;
        }
        out.push(c);
    }
    out
}

fn clean_opt(raw: Option<&str>, max_chars: usize) -> Option<String> {
    raw.map(|s| sanitize_untrusted_label(s, max_chars))
        .filter(|s| !s.is_empty())
}

/// Append one secret-free JSONL record to `0600` `<state_dir>/pairing/audit.jsonl`
/// (bounded to the most recent `MAX_AUDIT_LINES` records) and optionally emit on
/// the live gateway `EventBus`.
pub fn append_audit_event(
    state_dir: &Path,
    bus: Option<&EventBus>,
    input: AuditRecordInput<'_>,
) -> Result<PairingAuditEntry, String> {
    let event = sanitize_untrusted_label(input.event, 64);
    if event.is_empty() {
        return Err("audit event type must not be empty".to_string());
    }
    let actor_clean = sanitize_untrusted_label(input.actor, 64);
    let actor = if actor_clean.is_empty() {
        "system".to_string()
    } else {
        actor_clean
    };
    let entry = PairingAuditEntry {
        ts: crate::clock::utc_now_iso(),
        event,
        actor,
        peer_id: clean_opt(input.peer_id, 128),
        peer_name: clean_opt(input.peer_name, 128),
        fingerprint: clean_opt(input.fingerprint, 96),
        source_ip: clean_opt(input.source_ip, 64),
        reason: clean_opt(input.reason, 256),
    };
    let line = serde_json::to_string(&entry).map_err(|e| format!("encode audit jsonl: {e}"))?;

    {
        let _guard = audit_lock().lock().unwrap_or_else(|e| e.into_inner());
        let pdir = state_dir.join("pairing");
        std::fs::create_dir_all(&pdir).map_err(|e| format!("create pairing dir: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&pdir, std::fs::Permissions::from_mode(0o700));
        }
        let audit_path = pdir.join("audit.jsonl");
        let existing = std::fs::read_to_string(&audit_path).unwrap_or_default();
        let mut lines: Vec<&str> = existing.lines().filter(|l| !l.trim().is_empty()).collect();
        let keep_prev = MAX_AUDIT_LINES.saturating_sub(1);
        if lines.len() > keep_prev {
            let drop_n = lines.len() - keep_prev;
            lines.drain(0..drop_n);
        }
        let mut buf = String::with_capacity(existing.len() + line.len() + 2);
        for prev in lines {
            buf.push_str(prev);
            buf.push('\n');
        }
        buf.push_str(&line);
        buf.push('\n');
        crate::kit::atomic_write_private(&audit_path, buf.as_bytes())
            .map_err(|e| format!("write audit.jsonl: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&audit_path, std::fs::Permissions::from_mode(0o600));
        }
    }

    if let Some(b) = bus {
        b.emit_fields(
            &entry.event,
            EventFields::new().node(entry.peer_name.clone()),
            json!({
                "actor": entry.actor,
                "peer_id": entry.peer_id,
                "peer_name": entry.peer_name,
                "fingerprint": entry.fingerprint,
                "source_ip": entry.source_ip,
                "reason": entry.reason,
            }),
        );
    }

    Ok(entry)
}

#[must_use]
pub fn read_audit_entries(state_dir: &Path, limit: usize) -> Vec<PairingAuditEntry> {
    if limit == 0 {
        return Vec::new();
    }
    let _guard = audit_lock().lock().unwrap_or_else(|e| e.into_inner());
    let audit_path = state_dir.join("pairing").join("audit.jsonl");
    let Ok(raw) = std::fs::read_to_string(audit_path) else {
        return Vec::new();
    };
    let all: Vec<PairingAuditEntry> = raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<PairingAuditEntry>(l).ok())
        .collect();
    if all.len() <= limit {
        all
    } else {
        all[all.len() - limit..].to_vec()
    }
}
