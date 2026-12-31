// gateway/src/harness/pty_session.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Managed interactive PTY installer session engine with blind `secret_ref`
//! injection, multi-chunk prefix-holdback transcript redaction, live `!ECHO`
//! fail-closed agent guard, and auto-wiring on exit 0.

#[cfg(test)]
#[path = "pty_session_tests.rs"]
mod tests;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cli_kit::load_config_json;
use crate::secrets_store::resolve_secret_value;

use super::intel_sync::load_verified_harness_intel;
use super::pty_prompts::{classify_installer_prompt, InputSource, InstallerPromptState};
use super::pty_spawn::{build_combined_install_script, spawn_interactive_process};
#[cfg(unix)]
use super::pty_spawn::{is_fd_canonical_disabled, is_fd_echo_disabled};
use super::{find_graveyard_match, load_catalog, wire, HarnessEntry};

static NEXT_SESSION_SEQ: AtomicU64 = AtomicU64::new(1);
const MAX_ACTIVE_SESSIONS: usize = 4;
const MAX_RETAINED_SESSIONS: usize = 16;
const MAX_AUTO_ANSWERS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Running,
    AwaitingInput,
    Succeeded,
    Failed,
    Cancelled,
}

impl SessionStatus {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::AwaitingInput)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputChunk {
    pub seq: u64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub session_id: String,
    pub harness_id: String,
    pub stage: String,
    pub status: SessionStatus,
    pub prompt_state: InstallerPromptState,
    pub chunks: Vec<OutputChunk>,
    pub next_seq: u64,
    pub exit_code: Option<i32>,
    pub wire_action: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StartSessionOpts {
    pub harness_id: String,
    pub install_prereqs: bool,
    pub auto_answer_routine: bool,
    pub accept_license: bool,
}

#[derive(Debug, Clone)]
pub struct SendInputReq {
    pub source: InputSource,
    pub text: Option<String>,
    pub secret_ref: Option<String>,
    pub ephemeral_secret: bool,
}

struct SessionInner {
    session_id: String,
    harness_id: String,
    stage: String,
    status: SessionStatus,
    prompt_state: InstallerPromptState,
    chunks: Vec<OutputChunk>,
    next_seq: u64,
    rolling_tail: String,
    pending_raw: String,
    redacted_secrets: Vec<String>,
    writer: Option<Box<dyn Write + Send>>,
    #[cfg(unix)]
    inspect_fd: Option<std::os::fd::OwnedFd>,
    child_pid: Option<u32>,
    auto_answers: usize,
    last_auto_prompt: Option<String>,
    exit_code: Option<i32>,
    wire_action: Option<String>,
    error: Option<String>,
    last_activity: Instant,
    timed_out: bool,
    cancelled: bool,
}

impl SessionInner {
    fn snapshot(&self, since_seq: u64) -> SessionSnapshot {
        let chunks = self
            .chunks
            .iter()
            .filter(|c| c.seq > since_seq)
            .cloned()
            .collect();
        SessionSnapshot {
            session_id: self.session_id.clone(),
            harness_id: self.harness_id.clone(),
            stage: self.stage.clone(),
            status: self.status,
            prompt_state: self.prompt_state.clone(),
            chunks,
            next_seq: self.next_seq,
            exit_code: self.exit_code,
            wire_action: self.wire_action.clone(),
            error: self.error.clone(),
        }
    }

    fn is_live_echo_disabled(&self) -> bool {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            self.inspect_fd
                .as_ref()
                .is_some_and(|fd| is_fd_echo_disabled(fd.as_raw_fd()))
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    fn is_live_canonical_disabled(&self) -> bool {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            self.inspect_fd
                .as_ref()
                .is_some_and(|fd| is_fd_canonical_disabled(fd.as_raw_fd()))
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    fn compute_secret_prefix_holdback(&self, s: &str) -> usize {
        if self.redacted_secrets.is_empty() || s.is_empty() {
            return 0;
        }
        let max_hold = self
            .redacted_secrets
            .iter()
            .map(|sec| sec.len().saturating_sub(1))
            .max()
            .unwrap_or(0)
            .min(s.len());
        if max_hold == 0 {
            return 0;
        }
        let min_idx = s.len() - max_hold;
        for (idx, _) in s.char_indices() {
            if idx < min_idx {
                continue;
            }
            let suffix = &s[idx..];
            if self
                .redacted_secrets
                .iter()
                .any(|sec| suffix.len() < sec.len() && sec.starts_with(suffix))
            {
                return s.len() - idx;
            }
        }
        0
    }

    fn push_output_chunk(&mut self, raw: &str, flush_all: bool) {
        if !raw.is_empty() {
            self.pending_raw.push_str(raw);
        }
        if self.pending_raw.is_empty() {
            return;
        }
        for sec in &self.redacted_secrets {
            if !sec.is_empty() && self.pending_raw.contains(sec) {
                self.pending_raw = self.pending_raw.replace(sec, "[REDACTED:SECRET]");
            }
        }
        let hold = if flush_all {
            0
        } else {
            self.compute_secret_prefix_holdback(&self.pending_raw)
        };
        let emit_len = self.pending_raw.len().saturating_sub(hold);
        if emit_len == 0 {
            return;
        }
        let ready: String = self.pending_raw.drain(..emit_len).collect();
        let mut val = Value::String(ready);
        let _ = crate::secrets::scan_and_apply(&mut val, "redact");
        let scrubbed = match val {
            Value::String(s) => s,
            _ => String::new(),
        };
        if scrubbed.is_empty() {
            return;
        }
        self.next_seq += 1;
        self.chunks.push(OutputChunk {
            seq: self.next_seq,
            text: scrubbed.clone(),
        });
        self.rolling_tail.push_str(&scrubbed);
        if self.rolling_tail.len() > 1024 {
            let keep_from = self.rolling_tail.len() - 1024;
            let boundary = self
                .rolling_tail
                .char_indices()
                .map(|(i, _)| i)
                .find(|&i| i >= keep_from)
                .unwrap_or(0);
            self.rolling_tail.drain(..boundary);
        }
    }
}

#[derive(Default)]
pub struct InstallSessionManager {
    sessions: Mutex<BTreeMap<String, Arc<Mutex<SessionInner>>>>,
}

fn drive_reader_loop(
    session: Arc<Mutex<SessionInner>>,
    mut child: Child,
    mut reader: Box<dyn Read + Send>,
    entry: HarnessEntry,
    state_dir: PathBuf,
    auto_answer_routine: bool,
) {
    let mut buf = [0u8; 2048];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                let mut guard = session.lock().unwrap_or_else(|e| e.into_inner());
                guard.last_activity = Instant::now();
                guard.push_output_chunk(&text, false);
                let echo_disabled = guard.is_live_echo_disabled();
                let classified = classify_installer_prompt(&guard.rolling_tail, echo_disabled);
                if let InstallerPromptState::RoutineSafe {
                    ref prompt_line,
                    ref suggested_reply,
                    ..
                } = classified
                {
                    if auto_answer_routine
                        && guard.auto_answers < MAX_AUTO_ANSWERS
                        && guard.last_auto_prompt.as_deref() != Some(prompt_line.as_str())
                    {
                        let raw_key_menu = prompt_line.starts_with("Choose an action:");
                        if raw_key_menu {
                            drop(guard);
                            std::thread::sleep(Duration::from_millis(20));
                            guard = session.lock().unwrap_or_else(|e| e.into_inner());
                        }
                        let line_to_send = if raw_key_menu || guard.is_live_canonical_disabled() {
                            if suggested_reply.is_empty() {
                                "\r".to_string()
                            } else {
                                suggested_reply.clone()
                            }
                        } else {
                            format!("{suggested_reply}\n")
                        };
                        let wrote_ok = guard
                            .writer
                            .as_mut()
                            .is_some_and(|w| w.write_all(line_to_send.as_bytes()).is_ok());
                        if wrote_ok {
                            if let Some(w) = guard.writer.as_mut() {
                                let _ = w.flush();
                            }
                            guard.auto_answers += 1;
                            guard.last_auto_prompt = Some(prompt_line.clone());
                            guard.rolling_tail.clear();
                            guard.prompt_state = InstallerPromptState::None;
                            guard.status = SessionStatus::Running;
                            guard.push_output_chunk(
                                "\n[locaility-pty: auto-answered routine prompt]\n",
                                false,
                            );
                            continue;
                        }
                    }
                }
                if classified != InstallerPromptState::None {
                    guard.status = SessionStatus::AwaitingInput;
                } else if guard.status == SessionStatus::AwaitingInput {
                    guard.status = SessionStatus::Running;
                }
                guard.prompt_state = classified;
            }
            Err(e) => {
                if e.raw_os_error() != Some(5) {
                    let mut guard = session.lock().unwrap_or_else(|x| x.into_inner());
                    guard.error = Some(format!("PTY read error: {e}"));
                }
                break;
            }
        }
    }

    let exit_code = child.wait().ok().and_then(|s| s.code());
    let mut guard = session.lock().unwrap_or_else(|e| e.into_inner());
    guard.push_output_chunk("", true);
    guard.writer = None;
    #[cfg(unix)]
    {
        guard.inspect_fd = None;
    }
    guard.exit_code = exit_code;
    guard.prompt_state = InstallerPromptState::None;
    guard.redacted_secrets.clear();

    if guard.timed_out {
        return;
    }

    if guard.cancelled {
        guard.status = SessionStatus::Cancelled;
        guard.stage = "cancelled".to_string();
        return;
    }

    if exit_code == Some(0) {
        guard.stage = "wiring".to_string();
        let cfg = load_config_json(&state_dir);
        match wire::sync_harness_config(&entry, &cfg, false) {
            Ok(res) => {
                guard.wire_action = Some(res.action);
                guard.stage = "done".to_string();
                guard.status = SessionStatus::Succeeded;
            }
            Err(e) => {
                guard.error = Some(format!("install succeeded, auto-wiring failed: {e}"));
                guard.stage = "done".to_string();
                guard.status = SessionStatus::Succeeded;
            }
        }
    } else {
        guard.stage = "failed".to_string();
        guard.status = SessionStatus::Failed;
        if guard.error.is_none() {
            guard.error = Some(format!(
                "installer exited with code {}",
                exit_code.unwrap_or(-1)
            ));
        }
    }
}

impl InstallSessionManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn start_session(
        &self,
        state_dir: &Path,
        opts: StartSessionOpts,
    ) -> Result<SessionSnapshot, String> {
        self.start_session_with_timeout(
            state_dir,
            opts,
            super::install_timeout::effective_install_timeout(),
        )
    }

    pub fn start_session_with_timeout(
        &self,
        state_dir: &Path,
        opts: StartSessionOpts,
        timeout: Duration,
    ) -> Result<SessionSnapshot, String> {
        let catalog = load_catalog(state_dir)?;
        let mut all_g = catalog.graveyard;
        if let Some(hi) = load_verified_harness_intel(state_dir) {
            all_g.extend(hi.graveyard_updates);
        }
        if let Some(g) = find_graveyard_match(&all_g, &opts.harness_id) {
            return Err(format!(
                "'{}' is blocked by the harness graveyard ({}): {} (replacement: {})",
                g.id,
                g.status,
                g.reason,
                g.replacement_id.as_deref().unwrap_or("opencode")
            ));
        }
        let entry = catalog
            .harnesses
            .into_iter()
            .find(|e| e.id == opts.harness_id)
            .ok_or_else(|| format!("unknown harness '{}'", opts.harness_id))?;

        crate::licensing::ensure_harness_consent(
            state_dir,
            &entry,
            opts.accept_license,
            crate::licensing::ConsentMethod::ApiConfirmation,
            false,
        )
        .map_err(|e| format!("{}: {}", e.code, e.message))?;

        let (initial_stage, script) = build_combined_install_script(&entry, opts.install_prereqs)?;

        let mut map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let active_count = map
            .values()
            .filter(|s| {
                s.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .status
                    .is_active()
            })
            .count();
        if active_count >= MAX_ACTIVE_SESSIONS {
            return Err(format!(
                "at most {MAX_ACTIVE_SESSIONS} concurrent PTY install sessions allowed; wait or cancel an active session"
            ));
        }
        while map.len() >= MAX_RETAINED_SESSIONS {
            let finished_key = map
                .iter()
                .find(|(_, s)| {
                    !s.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .status
                        .is_active()
                })
                .map(|(k, _)| k.clone());
            if let Some(k) = finished_key {
                map.remove(&k);
            } else {
                break;
            }
        }

        let spawned = spawn_interactive_process(&script)?;
        let pid = spawned.child.id();
        let seq_id = NEXT_SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
        let session_id = format!("pty-{}-{seq_id}", std::process::id());

        let inner = Arc::new(Mutex::new(SessionInner {
            session_id: session_id.clone(),
            harness_id: entry.id.clone(),
            stage: initial_stage,
            status: SessionStatus::Running,
            prompt_state: InstallerPromptState::None,
            chunks: Vec::new(),
            next_seq: 0,
            rolling_tail: String::new(),
            pending_raw: String::new(),
            redacted_secrets: Vec::new(),
            writer: Some(spawned.writer),
            #[cfg(unix)]
            inspect_fd: spawned.inspect_fd,
            child_pid: Some(pid),
            auto_answers: 0,
            last_auto_prompt: None,
            exit_code: None,
            wire_action: None,
            error: None,
            last_activity: Instant::now(),
            timed_out: false,
            cancelled: false,
        }));
        let snap = inner.lock().unwrap_or_else(|e| e.into_inner()).snapshot(0);
        map.insert(session_id.clone(), inner.clone());
        drop(map);

        let watch_poll = inner.clone();
        let watch_fire = inner.clone();
        super::install_timeout::spawn_session_watchdog(
            format!("locaility-{session_id}-wd"),
            timeout,
            move || {
                let g = watch_poll.lock().unwrap_or_else(|e| e.into_inner());
                g.status.is_active().then_some(g.last_activity)
            },
            move || {
                let mut g = watch_fire.lock().unwrap_or_else(|e| e.into_inner());
                if !g.status.is_active() {
                    return None;
                }
                g.timed_out = true;
                g.status = SessionStatus::Failed;
                g.stage = "failed".to_string();
                g.prompt_state = InstallerPromptState::None;
                g.writer = None;
                #[cfg(unix)]
                {
                    g.inspect_fd = None;
                }
                g.pending_raw.clear();
                g.redacted_secrets.clear();
                g.error = Some(format!(
                    "installer timed out after {} without completing",
                    super::install_timeout::format_timeout_duration(timeout)
                ));
                g.child_pid
            },
        );

        let sd = state_dir.to_path_buf();
        let auto_ans = opts.auto_answer_routine;
        let child = spawned.child;
        let reader = spawned.reader;
        let _ = std::thread::Builder::new()
            .name(format!("locaility-{session_id}"))
            .spawn(move || {
                drive_reader_loop(inner, child, reader, entry, sd, auto_ans);
            });

        Ok(snap)
    }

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
            super::install_timeout::kill_process_tree(pid);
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
pub(crate) fn scrub_chunk_stream_for_test(secrets: &[String], chunks: &[&str]) -> (String, String) {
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
