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
pub const EMBEDDED_FACETS_JSON: &str = include_str!("../../rules/facets.json");
pub const EMBEDDED_MCP_BRIDGES_JSON: &str = include_str!("../../rules/mcp_bridges.json");
pub const EMBEDDED_HARNESSES_JSON: &str = include_str!("../../rules/harnesses.json");
pub const EMBEDDED_BENCH_SUITES_JSON: &str = include_str!("../../rules/bench_suites.json");
pub const EMBEDDED_MODEL_PROFILES_JSON: &str = include_str!("../../rules/model_profiles.json");
pub const EMBEDDED_NOTICE: &str = include_str!("../../NOTICE");
pub const EMBEDDED_ATTRIBUTIONS_MD: &str = include_str!("../../ATTRIBUTIONS.md");
pub const EMBEDDED_DISCLAIMER_MD: &str = include_str!("../../DISCLAIMER.md");
pub const EMBEDDED_THIRD_PARTY_NOTICES_MD: &str = include_str!("../../THIRD_PARTY_NOTICES.md");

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

/// Write private secret `content` (`0600` on Unix from creation, never world-readable)
/// to a sibling temp file and atomically rename over `path`.
pub fn atomic_write_private(path: &Path, content: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".locaility-priv-{}-{seq}", std::process::id()));
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("cannot create {}: {e}", tmp.display()))?;
        if let Err(e) = f.write_all(content) {
            drop(f);
            let _ = fs::remove_file(&tmp);
            return Err(format!("cannot write {}: {e}", tmp.display()));
        }
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    if let Err(e) = fs::write(&tmp, content) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("cannot write {}: {e}", tmp.display()));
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
        return Err(format!(
            "cannot rename {} -> {}: {e}",
            tmp.display(),
            path.display()
        ));
    }
    Ok(())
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

pub fn random_hex(byte_len: usize) -> String {
    let mut raw = vec![0u8; byte_len];
    #[cfg(unix)]
    let filled = {
        use std::io::Read;
        fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut raw))
            .is_ok()
    };
    #[cfg(not(unix))]
    let filled = false;
    if !filled {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let pid = std::process::id() as u128;
        let addr = (&raw as *const _ as usize) as u128;
        let mut pos = 0;
        while pos < byte_len {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed) as u128;
            let seed = format!("{nanos:x}:{pid:x}:{seq:x}:{addr:x}");
            let digest = crate::node_transport::sha256(seed.as_bytes());
            let take = (byte_len - pos).min(digest.len());
            raw[pos..pos + take].copy_from_slice(&digest[..take]);
            pos += take;
        }
    }
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

pub struct SecureTempDir {
    pub path: PathBuf,
}

impl SecureTempDir {
    pub fn new(prefix: &str) -> Result<Self, String> {
        let base = std::env::temp_dir();
        for _ in 0..32 {
            let cand = base.join(format!("{prefix}-{}-{}", std::process::id(), random_hex(8)));
            #[cfg(unix)]
            let builder = {
                use std::os::unix::fs::DirBuilderExt;
                let mut b = fs::DirBuilder::new();
                b.mode(0o700);
                b
            };
            #[cfg(not(unix))]
            let builder = fs::DirBuilder::new();
            match builder.create(&cand) {
                Ok(()) => return Ok(Self { path: cand }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(format!(
                        "cannot create exclusive temp dir {}: {e}",
                        cand.display()
                    ));
                }
            }
        }
        Err(format!(
            "exhausted 32 attempts creating exclusive temp dir under {}",
            base.display()
        ))
    }
}

impl Drop for SecureTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Default number of backups retained per target file in `<state_dir>/backups/rules/`.
pub const RULE_BACKUP_KEEP: usize = 5;

fn sanitize_backup_prefix_str(raw: &str) -> String {
    let stripped = raw
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| raw.strip_prefix(r"\\?\"))
        .unwrap_or(raw);
    let sanitized: String = stripped
        .chars()
        .filter(|&c| c != ':')
        .map(|c| {
            if matches!(c, '/' | '\\' | '?' | '*' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    sanitized.trim_start_matches('_').to_string()
}

/// Canonicalize `path` (or its parent when `path` does not exist yet) and turn
/// it into a filesystem-safe prefix shared by `backup_file` and `prune_backup_dir`.
pub fn sanitize_backup_prefix(path: &Path) -> String {
    let abs = fs::canonicalize(path).unwrap_or_else(|_| {
        match (
            path.parent().and_then(|p| fs::canonicalize(p).ok()),
            path.file_name(),
        ) {
            (Some(parent), Some(name)) => parent.join(name),
            _ => path.to_path_buf(),
        }
    });
    sanitize_backup_prefix_str(&abs.to_string_lossy())
}

/// Backup `path` using `.locaility-bak-<stamp>` (or into `backup_dir`), avoiding collisions.
pub fn backup_file(path: &Path, backup_dir: Option<&Path>, stamp: &str) -> Result<PathBuf, String> {
    let base = match backup_dir {
        Some(dir) => dir.join(format!("{}.{stamp}", sanitize_backup_prefix(path))),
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

fn backup_sort_key(suffix: &str) -> (String, u64, String) {
    // Timestamp stamps look like `YYYYMMDD-HHMMSS`; collision suffixes append `-<n>`.
    let mut parts = suffix.rsplitn(2, '-');
    let maybe_last = parts.next().unwrap_or_default();
    let maybe_head = parts.next();
    if let Some(head) = maybe_head {
        if head.contains('-') {
            if let Ok(seq) = maybe_last.parse::<u64>() {
                return (head.to_string(), seq, suffix.to_string());
            }
        }
    }
    (suffix.to_string(), 0, suffix.to_string())
}

/// Prune backups of `target_path` inside `backup_dir`, keeping the newest `keep`
/// files and deleting older entries without touching unrelated backups.
pub fn prune_backup_dir(
    backup_dir: &Path,
    target_path: &Path,
    keep: usize,
) -> Result<usize, String> {
    if !backup_dir.is_dir() {
        return Ok(0);
    }
    let prefix = format!("{}.", sanitize_backup_prefix(target_path));
    let mut matches: Vec<((String, u64, String), PathBuf)> = Vec::new();
    let rd = fs::read_dir(backup_dir)
        .map_err(|e| format!("cannot read {}: {e}", backup_dir.display()))?;
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(suffix) = name.strip_prefix(&prefix) else {
            continue;
        };
        matches.push((backup_sort_key(suffix), path));
    }
    if matches.len() <= keep {
        return Ok(0);
    }
    matches.sort_by(|a, b| a.0.cmp(&b.0));
    let drop_count = matches.len() - keep;
    let mut removed = 0usize;
    for (_, path) in matches.into_iter().take(drop_count) {
        fs::remove_file(&path)
            .map_err(|e| format!("cannot remove old backup {}: {e}", path.display()))?;
        removed += 1;
    }
    Ok(removed)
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

    #[test]
    fn prune_backup_dir_keeps_newest_and_preserves_other_targets() {
        let dir = test_env::unique_temp_dir("locaility-prune-bak");
        let backup_dir = dir.join("backups").join("rules");
        let target_a = dir.join("CLAUDE.md");
        let target_b = dir.join("AGENTS.md");
        fs::write(&target_a, "a").unwrap();
        fs::write(&target_b, "b").unwrap();

        let stamps = [
            "20261201-010000",
            "20261202-010000",
            "20261203-010000",
            "20261204-010000",
            "20261205-010000",
            "20261206-010000",
            "20261207-010000",
            "20261207-010000", // collision -> -1
        ];
        let mut created_a = Vec::new();
        for s in stamps {
            created_a.push(backup_file(&target_a, Some(&backup_dir), s).unwrap());
        }
        let created_b = backup_file(&target_b, Some(&backup_dir), "20261201-010000").unwrap();

        let removed = prune_backup_dir(&backup_dir, &target_a, 5).unwrap();
        assert_eq!(removed, 3);
        // Three oldest backups for target_a removed; five newest (including collision -1) kept.
        for old in &created_a[..3] {
            assert!(
                !old.exists(),
                "expected old backup removed: {}",
                old.display()
            );
        }
        for kept in &created_a[3..] {
            assert!(
                kept.is_file(),
                "expected recent backup kept: {}",
                kept.display()
            );
        }
        assert!(created_b.is_file(), "unrelated target backup must remain");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitize_backup_prefix_strips_windows_verbatim_and_invalid_chars() {
        assert_eq!(
            sanitize_backup_prefix_str(r"\\?\C:\Users\alice\.claude\CLAUDE.md"),
            "C_Users_alice_.claude_CLAUDE.md"
        );
        assert_eq!(
            sanitize_backup_prefix_str(r"\\?\UNC\server\share\AGENTS.md"),
            "server_share_AGENTS.md"
        );
        assert_eq!(
            sanitize_backup_prefix_str("/opt/workspace/.claude/CLAUDE.md"),
            "opt_workspace_.claude_CLAUDE.md"
        );
    }

    #[test]
    fn secure_temp_dir_creates_exclusive_0700_unique_directories() {
        let h1 = random_hex(6);
        let h2 = random_hex(6);
        assert_eq!(h1.len(), 12);
        assert!(h1.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(h1, h2);

        let d1 = SecureTempDir::new("locaility-sec-tmp").expect("create d1");
        let d2 = SecureTempDir::new("locaility-sec-tmp").expect("create d2");
        assert!(d1.path.is_dir());
        assert!(d2.path.is_dir());
        assert_ne!(d1.path, d2.path);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&d1.path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "expected 0700 temp dir, got {mode:o}");
        }
        let p1 = d1.path.clone();
        drop(d1);
        assert!(!p1.exists(), "SecureTempDir must remove dir on drop");
    }
}

/// Build a `git -C <repo>` command stripped of inherited repository-override
/// environment variables (`GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, etc.)
/// so tests and subprocesses invoked inside a parent `pre-push` or `pre-commit`
/// hook never mutate or query the outer repository by mistake.
pub(crate) fn isolated_git_cmd(repo: &Path) -> std::process::Command {
    let mut cmd = std::process::Command::new("git");
    for k in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_COMMON_DIR",
        "GIT_PREFIX",
        "GIT_QUARANTINE_PATH",
    ] {
        cmd.env_remove(k);
    }
    cmd.arg("-C").arg(repo);
    cmd
}
