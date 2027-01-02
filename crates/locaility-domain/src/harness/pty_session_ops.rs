// crates/locaility-domain/src/harness/pty_session_ops.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Session status queries, blind `secret_ref` / sudo-guarded stdin delivery,
//! cancellation, and singleton accessor for `InstallSessionManager`.

use std::io::Write;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Instant;

use serde_json::Value;

#[cfg(test)]
use super::SessionInner;
use super::{
    InputSource, InstallSessionManager, InstallerPromptState, SendInputReq, SessionSnapshot,
    SessionStatus,
};
use crate::secrets_store::resolve_secret_value;

impl InstallSessionManager {
    pub fn status(&self, session_id: &str, since_seq: u64) -> Result<SessionSnapshot, String> {
        let map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let sess = map
            .get(session_id)
            .ok_or_else(|| format!("unknown PTY install session '{session_id}'"))?;
        let guard = sess.lock().unwrap_or_else(|e| e.into_inner());
        Ok(guard.snapshot(since_seq))
    }

    pub fn list_active(&self) -> Vec<SessionSnapshot> {
        let map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        map.values()
            .filter_map(|s| {
                let g = s.lock().unwrap_or_else(|e| e.into_inner());
                g.status.is_active().then(|| g.snapshot(g.next_seq))
            })
            .collect()
    }

    pub fn send_input(
        &self,
        state_dir: &Path,
        session_id: &str,
        req: SendInputReq,
    ) -> Result<SessionSnapshot, String> {
        let sess = {
            let map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            map.get(session_id)
                .cloned()
                .ok_or_else(|| format!("unknown PTY install session '{session_id}'"))?
        };
        let mut guard = sess.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.status.is_active() {
            return Err(format!(
                "PTY session '{session_id}' is no longer active ({:?})",
                guard.status
            ));
        }

        let live_echo_disabled = guard.is_live_echo_disabled();
        if req.source == InputSource::Agent {
            let allowed_blind_token =
                matches!(guard.prompt_state, InstallerPromptState::SecretToken { .. })
                    && req.secret_ref.is_some();

            if matches!(
                guard.prompt_state,
                InstallerPromptState::EphemeralSudo { .. }
            ) || req.ephemeral_secret
                || (live_echo_disabled && !allowed_blind_token)
            {
                return Err(
                    "OS sudo/hidden password prompts cannot be answered by AI agents; enter your one-time password directly in the LocAIlity UI or terminal"
                        .to_string(),
                );
            }
            if req.secret_ref.is_none() {
                if matches!(guard.prompt_state, InstallerPromptState::SecretToken { .. }) {
                    return Err(
                        "SecretToken prompts reject raw agent text; store the credential with 'locaility secret set <NAME>' and pass secret_ref"
                            .to_string(),
                    );
                }
                if let Some(ref raw_txt) = req.text {
                    let mut probe = Value::String(raw_txt.clone());
                    if crate::secrets::scan_and_apply(&mut probe, "block").is_err() {
                        return Err(
                            "Agent PTY input contains a raw credential pattern; pass secret_ref instead"
                                .to_string(),
                        );
                    }
                }
            }
        }

        let payload = if let Some(ref sref) = req.secret_ref {
            let secret = resolve_secret_value(state_dir, sref)?;
            if secret.len() >= 4 && !guard.redacted_secrets.contains(&secret) {
                guard.redacted_secrets.push(secret.clone());
            }
            secret
        } else {
            let txt = req.text.unwrap_or_default();
            let clean = txt.trim_end_matches(&['\r', '\n'][..]).to_string();
            if (req.ephemeral_secret || live_echo_disabled)
                && clean.len() >= 4
                && !guard.redacted_secrets.contains(&clean)
            {
                guard.redacted_secrets.push(clean.clone());
            }
            clean
        };

        let line = format!("{payload}\n");
        let writer = guard
            .writer
            .as_mut()
            .ok_or_else(|| "PTY stdin is already closed".to_string())?;
        writer
            .write_all(line.as_bytes())
            .and_then(|_| writer.flush())
            .map_err(|e| format!("failed writing to PTY session: {e}"))?;

        guard.last_activity = Instant::now();
        guard.rolling_tail.clear();
        guard.prompt_state = InstallerPromptState::None;
        guard.status = SessionStatus::Running;
        Ok(guard.snapshot(guard.next_seq))
    }

    pub fn cancel(&self, session_id: &str) -> Result<SessionSnapshot, String> {
        let sess = {
            let map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            map.get(session_id)
                .cloned()
                .ok_or_else(|| format!("unknown PTY install session '{session_id}'"))?
        };
        let mut guard = sess.lock().unwrap_or_else(|e| e.into_inner());
        guard.cancelled = true;
        guard.status = SessionStatus::Cancelled;
        guard.prompt_state = InstallerPromptState::None;
        guard.writer = None;
        #[cfg(unix)]
        {
            guard.inspect_fd = None;
        }
        guard.pending_raw.clear();
        guard.redacted_secrets.clear();
        if let Some(pid) = guard.child_pid {
            crate::harness::install_timeout::kill_process_tree(pid);
        }
        Ok(guard.snapshot(0))
    }

    pub fn cancel_all_active(&self) {
        let ids: Vec<String> = {
            let map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            map.iter()
                .filter(|(_, s)| {
                    s.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .status
                        .is_active()
                })
                .map(|(id, _)| id.clone())
                .collect()
        };
        for id in ids {
            let _ = self.cancel(&id);
        }
    }
}

pub fn global_session_manager() -> &'static InstallSessionManager {
    static MGR: OnceLock<InstallSessionManager> = OnceLock::new();
    MGR.get_or_init(InstallSessionManager::new)
}

#[cfg(test)]
pub fn scrub_chunk_stream_for_test(secrets: &[String], chunks: &[&str]) -> (String, String) {
    let mut inner = SessionInner {
        session_id: "test".to_string(),
        harness_id: "test".to_string(),
        stage: "install".to_string(),
        status: SessionStatus::Running,
        prompt_state: InstallerPromptState::None,
        chunks: Vec::new(),
        next_seq: 0,
        rolling_tail: String::new(),
        pending_raw: String::new(),
        redacted_secrets: secrets.to_vec(),
        writer: None,
        #[cfg(unix)]
        inspect_fd: None,
        child_pid: None,
        auto_answers: 0,
        last_auto_prompt: None,
        exit_code: None,
        wire_action: None,
        error: None,
        last_activity: Instant::now(),
        timed_out: false,
        cancelled: false,
    };
    let mut after_first = String::new();
    for (idx, c) in chunks.iter().enumerate() {
        inner.push_output_chunk(c, false);
        if idx == 0 {
            after_first = inner.chunks.iter().map(|x| x.text.as_str()).collect();
        }
    }
    inner.push_output_chunk("", true);
    let all = inner.chunks.iter().map(|x| x.text.as_str()).collect();
    (after_first, all)
}
