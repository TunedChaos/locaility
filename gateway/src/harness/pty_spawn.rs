// gateway/src/harness/pty_spawn.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! OS pseudo-terminal (`openpty`) and Windows merged-pipe installer spawning
//! plus prerequisite command chaining for managed PTY install sessions.

use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};

use super::prereqs::{augmented_user_path, check_prereqs, current_home_dir};
use super::HarnessEntry;

#[cfg(unix)]
pub(super) fn is_fd_echo_disabled(fd: i32) -> bool {
    // SAFETY: zeroed termios populated by tcgetattr on open PTY master fd.
    let mut term: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: tcgetattr queries terminal attributes on PTY master fd.
    if unsafe { libc::tcgetattr(fd, &mut term) } == 0 {
        (term.c_lflag & libc::ECHO) == 0
    } else {
        false
    }
}

#[cfg(unix)]
pub(super) fn is_fd_canonical_disabled(fd: i32) -> bool {
    // SAFETY: zeroed termios populated by tcgetattr on open PTY master fd.
    let mut term: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: tcgetattr queries terminal attributes on PTY master fd.
    if unsafe { libc::tcgetattr(fd, &mut term) } == 0 {
        (term.c_lflag & libc::ICANON) == 0
    } else {
        false
    }
}

pub(super) struct SpawnedPty {
    pub child: Child,
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
    #[cfg(unix)]
    pub inspect_fd: Option<std::os::fd::OwnedFd>,
}

#[cfg(unix)]
pub(super) fn spawn_interactive_process(script: &str) -> Result<SpawnedPty, String> {
    use std::fs::File;
    use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;

    let mut master_raw: libc::c_int = -1;
    let mut slave_raw: libc::c_int = -1;
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    let mut ws = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    let ws_ptr: *mut libc::winsize = &raw mut ws;

    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )))]
    let ws = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )))]
    let ws_ptr: *const libc::winsize = &raw const ws;

    // SAFETY: openpty allocates a fresh master/slave pseudo-terminal pair.
    if unsafe {
        libc::openpty(
            &mut master_raw,
            &mut slave_raw,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            ws_ptr,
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
    let inspect_fd = master_fd
        .try_clone()
        .map_err(|e| format!("dup master inspect: {e}"))?;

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
        inspect_fd: Some(inspect_fd),
    })
}

#[cfg(not(unix))]
pub(super) fn spawn_interactive_process(script: &str) -> Result<SpawnedPty, String> {
    let merged = format!("({script}) 2>&1");
    let mut cmd = Command::new("cmd.exe");
    cmd.args(["/C", &merged])
        .env("PATH", augmented_user_path(current_home_dir().as_deref()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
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
    })
}

pub(super) fn build_combined_install_script(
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
