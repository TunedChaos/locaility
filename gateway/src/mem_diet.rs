// gateway/src/mem_diet.rs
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

    #[cfg_attr(not(test), allow(dead_code))]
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

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn trim_allocator_heap() -> bool {
        false
    }
}

/// Apply startup allocator bounds (`M_ARENA_MAX = 2` on Linux `gnu`).
pub fn init_allocator_bounds() -> bool {
    imp::init_allocator_bounds()
}

/// Ask the platform allocator to return free trailing heap pages to the OS.
#[cfg_attr(not(test), allow(dead_code))]
pub fn trim_allocator_heap() -> bool {
    imp::trim_allocator_heap()
}

#[cfg(test)]
mod tests {
    use super::{init_allocator_bounds, trim_allocator_heap};

    #[test]
    fn allocator_bounds_and_trim_execute_safely() {
        let applied = init_allocator_bounds();
        let buf = vec![0x5Au8; 4 * 1024 * 1024];
        assert_eq!(buf[0], 0x5A);
        drop(buf);
        let _trimmed = trim_allocator_heap();
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        assert!(applied, "expected glibc mallopt(M_ARENA_MAX, 2) to succeed on linux-gnu");
        #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
        let _ = applied;
    }
}
