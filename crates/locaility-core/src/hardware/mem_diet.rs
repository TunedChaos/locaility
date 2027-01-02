// crates/locaility-core/src/hardware/mem_diet.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Process memory diet helpers: bound Linux `glibc` per-thread malloc arenas
//! so rotating `spawn_blocking` threads do not retain hundreds of megabytes of
//! dirty `64 MiB` arenas, and reclaim free heap tails after maintenance passes.

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod imp {
    const M_ARENA_MAX: i32 = -8;
    const MAX_GLIBC_ARENAS: i32 = 2;

    extern "C" {
        fn mallopt(param: i32, value: i32) -> i32;
        fn malloc_trim(pad: usize) -> i32;
    }

    pub fn init_allocator_bounds() -> bool {
        // SAFETY: `mallopt` is a thread-safe glibc tuning call taking plain integer parameters.
        unsafe { mallopt(M_ARENA_MAX, MAX_GLIBC_ARENAS) == 1 }
    }

    pub fn trim_allocator_heap() -> bool {
        // SAFETY: `malloc_trim(0)` safely releases unused free chunks at arena tops back to the OS.
        unsafe { malloc_trim(0) == 1 }
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
mod imp {
    pub fn init_allocator_bounds() -> bool {
        false
    }

    pub fn trim_allocator_heap() -> bool {
        false
    }
}

/// Apply startup allocator bounds (`M_ARENA_MAX = 2` on Linux `gnu`) and raise
/// the Unix soft `RLIMIT_NOFILE` ceiling before opening sockets or SQLite WALs.
pub fn init_allocator_bounds() -> bool {
    let _ = raise_nofile_soft_limit(DEFAULT_NOFILE_SOFT_LIMIT);
    imp::init_allocator_bounds()
}

/// Default soft file-descriptor ceiling requested at daemon startup on Unix.
pub const DEFAULT_NOFILE_SOFT_LIMIT: u64 = 65_536;

/// Raise the Unix soft `RLIMIT_NOFILE` ceiling up to `min(target, rlim_max)` so
/// concurrent HTTP/WS/SSE/SQLite WAL+SHM descriptors cannot trip `1024`-FD
/// `EMFILE` (`SQLITE_IOERR` / `readonly pragma failed: disk I/O error`).
#[cfg(unix)]
pub fn raise_nofile_soft_limit(target: u64) -> Option<(u64, u64)> {
    let mut rlim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `getrlimit` initializes stack-allocated `rlim`.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rlim) } != 0 {
        return None;
    }
    #[allow(clippy::useless_conversion)]
    let hard = u64::from(rlim.rlim_max);
    #[allow(clippy::useless_conversion)]
    let cur = u64::from(rlim.rlim_cur);
    for candidate in [target, 32_768, 10_240, 4_096] {
        let desired = candidate.min(hard);
        if desired <= cur {
            break;
        }
        let updated = libc::rlimit {
            rlim_cur: desired as libc::rlim_t,
            rlim_max: rlim.rlim_max,
        };
        // SAFETY: `setrlimit` only raises soft `rlim_cur` within `rlim_max`.
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &updated) } == 0 {
            return Some((desired, hard));
        }
    }
    Some((cur, hard))
}

#[cfg(not(unix))]
pub fn raise_nofile_soft_limit(_target: u64) -> Option<(u64, u64)> {
    None
}

/// Ask the platform allocator to return free trailing heap pages to the OS.
pub fn trim_allocator_heap() -> bool {
    imp::trim_allocator_heap()
}

#[cfg(test)]
mod tests {
    use super::{
        init_allocator_bounds, raise_nofile_soft_limit, trim_allocator_heap,
        DEFAULT_NOFILE_SOFT_LIMIT,
    };

    #[test]
    fn allocator_bounds_and_trim_execute_safely() {
        let applied = init_allocator_bounds();
        let buf = vec![0x5Au8; 4 * 1024 * 1024];
        assert_eq!(buf[0], 0x5A);
        drop(buf);
        let _trimmed = trim_allocator_heap();
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        assert!(
            applied,
            "expected glibc mallopt(M_ARENA_MAX, 2) to succeed on linux-gnu"
        );
        #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
        let _ = applied;
    }

    #[test]
    fn raise_nofile_soft_limit_lifts_unix_fd_ceiling() {
        #[cfg(unix)]
        {
            let (soft, hard) = raise_nofile_soft_limit(DEFAULT_NOFILE_SOFT_LIMIT)
                .expect("expected Unix RLIMIT_NOFILE inspection/update to return (soft, hard)");
            #[cfg(target_os = "linux")]
            let expected_min = DEFAULT_NOFILE_SOFT_LIMIT.min(hard);
            #[cfg(not(target_os = "linux"))]
            let expected_min = 4_096_u64.min(hard);
            assert!(
                soft >= expected_min,
                "expected soft RLIMIT_NOFILE ({soft}) >= expected ceiling ({expected_min}, hard={hard})"
            );
        }
        #[cfg(not(unix))]
        {
            assert_eq!(raise_nofile_soft_limit(DEFAULT_NOFILE_SOFT_LIMIT), None);
        }
    }
}
