// crates/locaility-cli/src/tui/term.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unix RAII raw-mode terminal guard (`ISIG` + panic-hook restoration) and key
//! polling helpers for `locaility tui`.

use std::io::{self, Read, Write};
use std::sync::{Mutex, OnceLock};

use super::KeyInput;

fn saved_termios_slot() -> &'static Mutex<Option<(i32, libc::termios)>> {
    static SAVED: OnceLock<Mutex<Option<(i32, libc::termios)>>> = OnceLock::new();
    static HOOK_INIT: OnceLock<()> = OnceLock::new();
    let slot = SAVED.get_or_init(|| Mutex::new(None));
    HOOK_INIT.get_or_init(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if let Ok(mut guard) = slot.lock() {
                if let Some((fd, orig)) = guard.take() {
                    let _ = io::stdout().write_all(b"\x1b[?25h\x1b[?1049l");
                    let _ = io::stdout().flush();
                    // SAFETY: restores saved terminal attributes before panic abort.
                    unsafe {
                        let _ = libc::tcsetattr(fd, libc::TCSANOW, &orig);
                    }
                }
            }
            prev(info);
        }));
    });
    slot
}

pub(super) struct TerminalGuard {
    fd: i32,
    orig: libc::termios,
    active: bool,
}

impl TerminalGuard {
    pub(super) fn enter() -> Option<Self> {
        let fd = libc::STDIN_FILENO;
        // SAFETY: zeroed termios populated by tcgetattr on STDIN_FILENO.
        let mut orig: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: reads terminal settings for STDIN_FILENO.
        if unsafe { libc::tcgetattr(fd, &mut orig) } != 0 {
            return None;
        }
        let mut raw = orig;
        // Clear ICANON, ECHO, and ISIG so Ctrl-C arrives as byte 0x03 and exits via Drop.
        raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG);
        raw.c_cc[libc::VMIN] = 0;
        raw.c_cc[libc::VTIME] = 1;
        // SAFETY: applies non-canonical no-echo terminal mode with 100ms VTIME timeout.
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
            return None;
        }
        if let Ok(mut slot) = saved_termios_slot().lock() {
            *slot = Some((fd, orig));
        }
        print!("\x1b[?1049h\x1b[?25l");
        let _ = io::stdout().flush();
        Some(Self {
            fd,
            orig,
            active: true,
        })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.active {
            if let Ok(mut slot) = saved_termios_slot().lock() {
                *slot = None;
            }
            print!("\x1b[?25h\x1b[?1049l");
            let _ = io::stdout().flush();
            // SAFETY: restores saved termios attributes on exit or panic.
            unsafe {
                let _ = libc::tcsetattr(self.fd, libc::TCSANOW, &self.orig);
            }
        }
    }
}

pub(super) fn terminal_cols() -> usize {
    // SAFETY: zeroed winsize populated by TIOCGWINSZ ioctl on STDOUT_FILENO.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: queries terminal dimensions without mutating terminal state.
    if unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0
    {
        ws.ws_col as usize
    } else {
        80
    }
}

pub(super) fn poll_key_input() -> Option<KeyInput> {
    let mut buf = [0u8; 4];
    let n = io::stdin().read(&mut buf).ok()?;
    if n == 0 {
        return None;
    }
    match buf[0] {
        0x03 => Some(KeyInput::Char('q')),
        b'\t' => Some(KeyInput::Tab),
        b'\r' | b'\n' => Some(KeyInput::Enter),
        0x1b => {
            if n >= 3 && buf[1] == b'[' {
                match buf[2] {
                    b'A' => Some(KeyInput::Up),
                    b'B' => Some(KeyInput::Down),
                    _ => None,
                }
            } else {
                Some(KeyInput::Esc)
            }
        }
        b if b.is_ascii() => Some(KeyInput::Char(b as char)),
        _ => None,
    }
}
