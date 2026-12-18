// gateway/src/kit.rs
//! Checkout resolution, embedded assets, atomic writes, and backup helpers.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The one compiled-in kit version, read from the root VERSION file at build time.
pub const VERSION: &str = include_str!("../../VERSION").trim_ascii();
/// Kept as an alias so existing callers use the same single constant.
pub const EMBEDDED_VERSION: &str = VERSION;

const _: () = {
    // Cargo.toml is synced from VERSION by scripts/bump-version; fail the build if they drift.
    let cargo = env!("CARGO_PKG_VERSION").as_bytes();
    let ours = VERSION.as_bytes();
    assert!(
        cargo.len() == ours.len(),
        "Cargo.toml version differs from VERSION"
    );
    let mut i = 0;
    while i < cargo.len() {
        assert!(
            cargo[i] == ours[i],
            "Cargo.toml version differs from VERSION"
        );
        i += 1;
    }
};

#[cfg(test)]
mod version_const_tests {
    #[test]
    fn embedded_version_matches_cargo_and_file() {
        assert_eq!(super::VERSION, env!("CARGO_PKG_VERSION"));
        let file =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../VERSION")).unwrap();
        assert_eq!(super::VERSION, file.trim());
        assert_eq!(crate::admin::VERSION, super::VERSION);
    }
}
pub const EMBEDDED_RULES_MD: &str = include_str!("../../rules/local-first.md");
pub const EMBEDDED_PLATFORMS_JSON: &str = include_str!("../../rules/platforms.json");
pub const EMBEDDED_CAPABILITIES_JSON: &str = include_str!("../../rules/capabilities.json");
pub const EMBEDDED_HARNESSES_JSON: &str = include_str!("../../rules/harnesses.json");
pub const EMBEDDED_BENCH_SUITES_JSON: &str = include_str!("../../rules/bench_suites.json");

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn looks_like_kit(dir: &Path) -> bool {
    dir.join("VERSION").is_file() && dir.join("rules").join("local-first.md").is_file()
}

fn check_ancestors(start: &Path) -> Option<PathBuf> {
    let mut cur = Some(start);
    for _ in 0..5 {
        let dir = cur?;
        if looks_like_kit(dir) {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

/// Locate the LocAIlity checkout root using `LOCAILITY_KIT`, `<state>/kit-root`,
/// ancestors of `current_exe`, or ancestors of `current_dir`.
pub fn find_kit_root(state_dir: &Path) -> Option<PathBuf> {
    if let Ok(env) = std::env::var("LOCAILITY_KIT") {
        let p = PathBuf::from(env.trim());
        if !env.trim().is_empty() && looks_like_kit(&p) {
            return Some(p);
        }
    }
    if let Ok(saved) = fs::read_to_string(state_dir.join("kit-root")) {
        let p = PathBuf::from(saved.trim());
        if !saved.trim().is_empty() && looks_like_kit(&p) {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let real = fs::canonicalize(&exe).unwrap_or(exe);
        if let Some(dir) = real.parent().and_then(check_ancestors) {
            return Some(dir);
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if let Some(dir) = check_ancestors(&cwd) {
            return Some(dir);
        }
    }
    None
}

pub fn save_kit_root(state_dir: &Path, root: &Path) -> Result<(), String> {
    let abs = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    atomic_write(
        &state_dir.join("kit-root"),
        format!("{}\n", abs.display()).as_bytes(),
        None,
    )
}

/// Read `<kit>/<rel>` when a checkout is found; otherwise return `fallback`.
pub fn read_kit_text(state_dir: &Path, rel: &str, fallback: &str) -> String {
    if let Some(root) = find_kit_root(state_dir) {
        let mut p = root;
        for part in rel.split('/') {
            p.push(part);
        }
        if let Ok(txt) = fs::read_to_string(&p) {
            return txt;
        }
    }
    fallback.to_string()
}

/// Write `content` to a sibling temp file and atomically rename over `path`.
pub fn atomic_write(
    path: &Path,
    content: &[u8],
    copy_mode_from: Option<&Path>,
) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".locaility-tmp-{}-{seq}", std::process::id()));
    if let Err(e) = fs::write(&tmp, content) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("cannot write {}: {e}", tmp.display()));
    }
    if let Some(src) = copy_mode_from {
        if let Ok(meta) = fs::metadata(src) {
            let _ = fs::set_permissions(&tmp, meta.permissions());
        }
    }
    if let Err(e) = fs::rename(&tmp, path) {
        #[cfg(windows)]
        if path.exists() {
            let _ = fs::remove_file(path);
            if fs::rename(&tmp, path).is_ok() {
                return Ok(());
            }
        }
        let _ = fs::remove_file(&tmp);
        return Err(format!("cannot replace {}: {e}", path.display()));
    }
    Ok(())
}

/// Backup `path` using `.locaility-bak-<stamp>` (or into `backup_dir`), avoiding collisions.
pub fn backup_file(path: &Path, backup_dir: Option<&Path>, stamp: &str) -> Result<PathBuf, String> {
    let base = match backup_dir {
        Some(dir) => {
            let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            let sanitized: String = abs
                .to_string_lossy()
                .chars()
                .map(|c| if c == '/' || c == '\\' { '_' } else { c })
                .filter(|&c| c != ':')
                .collect();
            let trimmed = sanitized.trim_start_matches('_');
            dir.join(format!("{trimmed}.{stamp}"))
        }
        None => PathBuf::from(format!("{}.locaility-bak-{stamp}", path.display())),
    };
    let mut dst = base.clone();
    let mut n = 1usize;
    while dst.exists() {
        dst = PathBuf::from(format!("{}-{n}", base.display()));
        n += 1;
    }
    if let Some(parent) = dst.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    fs::copy(path, &dst)
        .map_err(|e| format!("cannot backup {} to {}: {e}", path.display(), dst.display()))?;
    Ok(dst)
}

#[cfg(test)]
pub(crate) mod test_env {
    //! Shared helpers for tests that mutate process-wide env vars or need
    //! collision-free temp dirs. Env vars are process-global, so every test
    //! that touches them holds `lock_env()` for its whole duration and mutates
    //! through `EnvGuard`, which restores the previous value on drop.

    use std::ffi::{OsStr, OsString};
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;
    use std::sync::{Mutex, MutexGuard};

    /// Serializes every test that mutates process env vars.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// Lock the env mutex, recovering from a poisoned lock so one panicking
    /// test does not cascade failures into every other env-touching test.
    pub(crate) fn lock_env() -> MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Restores one env var to its previous value (or removes it entirely) on
    /// drop. Always create while holding `lock_env()`.
    pub(crate) struct EnvGuard {
        key: &'static str,
        prev: Option<OsString>,
    }

    impl EnvGuard {
        /// Set `key` to `value` for the duration of the guard.
        pub(crate) fn set(key: &'static str, value: impl AsRef<OsStr>) -> Self {
            let prev = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, prev }
        }

        /// Remove `key` for the duration of the guard.
        pub(crate) fn remove(key: &'static str) -> Self {
            let prev = std::env::var_os(key);
            std::env::remove_var(key);
            Self { key, prev }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }

    /// Create and return a unique temp dir `<prefix>-<pid>-<seq>` so parallel
    /// tests never collide on or truncate each other's files. The caller owns
    /// cleanup (`remove_dir_all`) when done.
    pub(crate) fn unique_temp_dir(prefix: &str) -> PathBuf {
        let seq = super::TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
        dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_and_backup_roundtrip() {
        let dir = std::env::temp_dir().join("locaility-kit-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("config.json");
        atomic_write(&target, b"v1", None).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "v1");
        let bak = backup_file(&target, None, "20261216-120000").unwrap();
        assert_eq!(fs::read_to_string(&bak).unwrap(), "v1");
        let _ = fs::remove_dir_all(&dir);
    }
}
