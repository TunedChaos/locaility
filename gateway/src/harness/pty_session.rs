// gateway/src/harness/pty_session.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Managed interactive PTY installer session engine with blind `secret_ref`
//! injection, rolling transcript secret redaction, and auto-wiring on exit 0.

#[cfg(test)]
#[path = "pty_session_tests.rs"]
mod tests;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cli_kit::load_config_json;
use crate::secrets_store::resolve_secret_value;

use super::intel_sync::load_verified_harness_intel;
use super::prereqs::{augmented_user_path, check_prereqs, current_home_dir};
use super::pty_prompts::{classify_installer_prompt, InputSource, InstallerPromptState};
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
    redacted_secrets: Vec<String>,
    writer: Option<Box<dyn Write + Send>>,
    child_pid: Option<u32>,
    auto_answers: usize,
    last_auto_prompt: Option<String>,
    exit_code: Option<i32>,
    wire_action: Option<String>,
    error: Option<String>,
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

    fn scrub_str(&self, raw: &str) -> String {
        let mut out = raw.to_string();
        for sec in &self.redacted_secrets {
            if !sec.is_empty() && out.contains(sec) {
                out = out.replace(sec, "[REDACTED:SECRET]");
            }
        }
        let mut val = Value::String(out);
        let _ = crate::secrets::scan_and_apply(&mut val, "redact");
        match val {
            Value::String(s) => s,
            _ => String::new(),
        }
    }

    fn push_output(&mut self, raw: &str) {
        if raw.is_empty() {
            return;
        }
        let scrubbed = self.scrub_str(raw);
        // Also guard against a secret echoed across the boundary with the previous chunk.
        let boundary_rescrub = self.chunks.last().and_then(|prev| {
            let combined = format!("{}{}", prev.text, scrubbed);
            let rescrubbed = self.scrub_str(&combined);
            (rescrubbed != combined).then_some(rescrubbed)
        });
        if let Some(rescrubbed) = boundary_rescrub {
            if let Some(prev) = self.chunks.last_mut() {
                prev.text = rescrubbed;
            }
            self.rolling_tail.push_str("[REDACTED:SECRET]");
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

#[cfg(unix)]
fn is_fd_echo_disabled(fd: i32) -> bool {
    // SAFETY: zeroed termios populated by tcgetattr on open PTY master fd.
    let mut term: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: tcgetattr queries terminal attributes on PTY master fd.
    if unsafe { libc::tcgetattr(fd, &mut term) } == 0 {
        (term.c_lflag & libc::ECHO) == 0
    } else {
        false
    }
}

struct SpawnedPty {
    child: Child,
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
    inspect_fd: Option<i32>,
}

#[cfg(unix)]
fn spawn_interactive_process(script: &str) -> Result<SpawnedPty, String> {
    use std::fs::File;
    use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;

    let mut master_raw: libc::c_int = -1;
    let mut slave_raw: libc::c_int = -1;
    let ws = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: openpty allocates a fresh master/slave pseudo-terminal pair.
    if unsafe {
        libc::openpty(
            &mut master_raw,
            &mut slave_raw,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &ws,
        )
    } != 0
    {
        return Err(format!(
            "openpty failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: openpty succeeded so master_raw and slave_raw are valid owned fds.
    let master_fd = unsafe { OwnedFd::from_raw_fd(master_raw) };
    // SAFETY: slave_raw is a valid owned fd from openpty.
    let slave_fd = unsafe { OwnedFd::from_raw_fd(slave_raw) };

    let slave_in = slave_fd
        .try_clone()
        .map_err(|e| format!("dup slave in: {e}"))?;
    let slave_out = slave_fd
        .try_clone()
        .map_err(|e| format!("dup slave out: {e}"))?;
    let slave_err = slave_fd;

    let master_writer_fd = master_fd
        .try_clone()
        .map_err(|e| format!("dup master writer: {e}"))?;
    let raw_inspect_fd = master_raw;

    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(script)
        .env("PATH", augmented_user_path(current_home_dir().as_deref()))
        .env("TERM", "xterm-256color")
        .stdin(Stdio::from(slave_in))
        .stdout(Stdio::from(slave_out))
        .stderr(Stdio::from(slave_err));
    // SAFETY: setsid creates a new session in the forked child before exec (async-signal-safe).
    unsafe {
        cmd.pre_exec(|| {
            let _ = libc::setsid();
            Ok(())
        });
    }
    let child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn PTY installer: {e}"))?;

    // SAFETY: OwnedFd transfers exclusive ownership to std::fs::File.
    let reader_file = unsafe { File::from_raw_fd(master_fd.into_raw_fd()) };
    // SAFETY: OwnedFd transfers exclusive ownership to std::fs::File.
    let writer_file = unsafe { File::from_raw_fd(master_writer_fd.into_raw_fd()) };
    Ok(SpawnedPty {
        child,
        reader: Box::new(reader_file),
        writer: Box::new(writer_file),
        inspect_fd: Some(raw_inspect_fd),
    })
}

#[cfg(not(unix))]
fn spawn_interactive_process(script: &str) -> Result<SpawnedPty, String> {
    let mut cmd = Command::new("cmd.exe");
    cmd.args(["/C", script])
        .env("PATH", augmented_user_path(current_home_dir().as_deref()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn installer: {e}"))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "missing piped stdin".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "missing piped stdout".to_string())?;
    Ok(SpawnedPty {
        child,
        reader: Box::new(stdout),
        writer: Box::new(stdin),
        inspect_fd: None,
    })
}

fn build_combined_install_script(
    entry: &HarnessEntry,
    install_prereqs: bool,
) -> Result<(String, String), String> {
    let prereq_rep = check_prereqs(Some(&entry.id), &entry.prereqs);
    if !prereq_rep.missing.is_empty() && !install_prereqs {
        return Err(format!(
            "missing prerequisite(s) [{}] for '{}'; confirm stage 1 with install_prereqs: true first",
            prereq_rep.missing.join(", "),
            entry.id
        ));
    }
    let install_cmd = entry
        .effective_install_cmd()
        .ok_or_else(|| format!("'{}' has no automated install command", entry.id))?;
    if !prereq_rep.steps.is_empty() && install_prereqs {
        let mut parts: Vec<String> = prereq_rep.steps.into_iter().map(|s| s.cmd).collect();
        parts.push(install_cmd.to_string());
        Ok(("prereqs".to_string(), parts.join(" && ")))
    } else {
        Ok(("install".to_string(), install_cmd.to_string()))
    }
}

#[allow(clippy::too_many_arguments)]
fn drive_reader_loop(
    session: Arc<Mutex<SessionInner>>,
    mut child: Child,
    mut reader: Box<dyn Read + Send>,
    inspect_fd: Option<i32>,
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
                #[cfg(unix)]
                let echo_disabled = inspect_fd.is_some_and(is_fd_echo_disabled);
                #[cfg(not(unix))]
                let echo_disabled = {
                    let _ = inspect_fd;
                    false
                };
                let mut guard = session.lock().unwrap_or_else(|e| e.into_inner());
                guard.push_output(&text);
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
                        let line_to_send = format!("{suggested_reply}\n");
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
                            guard.push_output("\n[locaility-pty: auto-answered routine prompt]\n");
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
                // On Linux PTYs, EIO (raw_os_error == 5) signals normal slave EOF on child exit.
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
    guard.writer = None;
    guard.exit_code = exit_code;
    guard.prompt_state = InstallerPromptState::None;
    guard.redacted_secrets.clear();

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

        let (initial_stage, script) =
            build_combined_install_script(&entry, opts.install_prereqs)?;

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

        let SpawnedPty {
            child,
            reader,
            writer,
            inspect_fd,
        } = spawn_interactive_process(&script)?;
        let pid = child.id();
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
            redacted_secrets: Vec::new(),
            writer: Some(writer),
            child_pid: Some(pid),
            auto_answers: 0,
            last_auto_prompt: None,
            exit_code: None,
            wire_action: None,
            error: None,
            cancelled: false,
        }));
        let snap = inner.lock().unwrap_or_else(|e| e.into_inner()).snapshot(0);
        map.insert(session_id.clone(), inner.clone());
        drop(map);

        let sd = state_dir.to_path_buf();
        let auto_ans = opts.auto_answer_routine;
        let _ = std::thread::Builder::new()
            .name(format!("locaility-{session_id}"))
            .spawn(move || {
                drive_reader_loop(inner, child, reader, inspect_fd, entry, sd, auto_ans);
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

        if req.source == InputSource::Agent {
            if matches!(
                guard.prompt_state,
                InstallerPromptState::EphemeralSudo { .. }
            ) || req.ephemeral_secret
            {
                return Err(
                    "OS sudo/root password prompts cannot be answered by AI agents; enter your one-time password directly in the LocAIlity UI or terminal"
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
            if req.ephemeral_secret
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
        guard.redacted_secrets.clear();
        #[cfg(unix)]
        if let Some(pid) = guard.child_pid {
            // SAFETY: sends SIGTERM to the child's process group created by setsid().
            unsafe {
                let _ = libc::kill(-(pid as i32), libc::SIGTERM);
            }
        }
        Ok(guard.snapshot(0))
    }
}

pub fn global_session_manager() -> &'static InstallSessionManager {
    static MGR: OnceLock<InstallSessionManager> = OnceLock::new();
    MGR.get_or_init(InstallSessionManager::new)
}
