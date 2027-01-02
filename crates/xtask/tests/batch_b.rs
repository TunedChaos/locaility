// crates/xtask/tests/batch_b.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! TDD integration tests for xtask Batch B gates (interface-freeze, docs-sync,
//! notices, sync-wiki, playwright, and preflight).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "locaility-xtask-b-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .unwrap()
        .to_path_buf()
}

fn run_xtask(root: &Path, args: &[&str]) -> (i32, String, String) {
    let bin = env!("CARGO_BIN_EXE_xtask");
    let out = Command::new(bin)
        .args(args)
        .env("LOCAILITY_ROOT", root)
        .current_dir(root)
        .output()
        .expect("run xtask");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn check_interface_freeze_passes_on_workspace_and_catches_drift() {
    let root = workspace_root();
    let (code, out, err) = run_xtask(&root, &["check-interface-freeze"]);
    assert_eq!(code, 0, "interface-freeze failed on workspace: {out}{err}");
    assert!(out.contains("interface-freeze: ok"));
}

#[test]
fn check_docs_sync_passes_on_workspace_and_rejects_broken_links() {
    let root = workspace_root();
    let (code, out, err) = run_xtask(&root, &["check-docs-sync"]);
    assert_eq!(code, 0, "docs-sync failed on workspace: {out}{err}");
    assert!(out.contains("docs-sync: ok"));
}

#[test]
fn notices_check_passes_on_workspace_excluding_dev_xtask() {
    let root = workspace_root();
    let (code, out, err) = run_xtask(&root, &["notices", "--check"]);
    assert_eq!(code, 0, "notices --check failed: {out}{err}");
    assert!(out.contains("third-party-notices: ok"));
}

#[test]
fn sync_wiki_dry_run_passes_on_workspace_and_catches_piped_table_links() {
    let root = workspace_root();
    let (code, out, err) = run_xtask(&root, &["sync-wiki", "--dry-run"]);
    assert_eq!(code, 0, "sync-wiki --dry-run failed: {out}{err}");
    assert!(out.contains("validation passed"));

    let bad = TempDir::new("wiki-bad");
    fs::write(
        bad.path.join("Home.md"),
        "| Col |\n| --- |\n| [[Label|Page]] |\n",
    )
    .unwrap();
    fs::write(bad.path.join("_Sidebar.md"), "- [[Home]]\n- [[Page]]\n").unwrap();
    fs::write(bad.path.join("_Footer.md"), "footer\n").unwrap();
    fs::write(bad.path.join("Page.md"), "body\n").unwrap();
    let (code, out, err) = run_xtask(
        &root,
        &[
            "sync-wiki",
            "--dry-run",
            "--source",
            bad.path.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 1, "expected piped table link failure: {out}{err}");
    assert!(format!("{out}{err}").contains("piped wiki link"));
}

#[test]
fn playwright_and_preflight_cli_parse_help_and_reject_unknown_flags() {
    let root = workspace_root();
    let (c1, o1, _) = run_xtask(&root, &["playwright", "--help"]);
    assert_eq!(c1, 0);
    assert!(o1.contains("playwright"));

    let (c2, o2, _) = run_xtask(&root, &["preflight", "--help"]);
    assert_eq!(c2, 0);
    assert!(o2.contains("--base"));

    let (c3, _, _) = run_xtask(&root, &["preflight", "--bogus-flag"]);
    assert_eq!(c3, 2);

    // Value-taking flags without values must fail closed with exit 2.
    for args in [
        &["preflight", "--base"][..],
        &["check-interface-freeze", "--base"][..],
        &["playwright", "--bin"][..],
        &["render-homebrew-formula", "--version"][..],
    ] {
        let (code, out, err) = run_xtask(&root, args);
        assert_eq!(
            code, 2,
            "args {args:?} should exit 2, got {code}: {out}{err}"
        );
    }
}

#[cfg(unix)]
#[test]
fn sync_wiki_push_hides_token_from_argv_and_propagates_commit_failure() {
    use std::os::unix::fs::PermissionsExt;

    let root = workspace_root();
    let tmp = TempDir::new("wiki-push");
    let src = tmp.path.join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("Home.md"), "# Home\nUpdated wiki body.\n").unwrap();
    fs::write(src.join("_Sidebar.md"), "- [[Home]]\n").unwrap();
    fs::write(src.join("_Footer.md"), "Footer\n").unwrap();

    let bin_dir = tmp.path.join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let argv_log = tmp.path.join("argv.log");
    let env_log = tmp.path.join("env.log");
    let real_git = ["/usr/bin/git", "/bin/git", "/usr/local/bin/git"]
        .into_iter()
        .find(|p| Path::new(p).is_file())
        .expect("system git");
    let wrapper = bin_dir.join("git");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> \"{}\"\n\
             env | grep '^GIT_CONFIG_' >> \"{}\" 2>/dev/null || true\n\
             case \"$*\" in\n\
               *clone*https://github.com/example/repo.wiki.git*)\n\
                 exit 1 ;;\n\
               *\" commit \"*)\n\
                 if [ \"${{FAKE_GIT_FAIL_COMMIT:-0}}\" = \"1\" ]; then exit 1; fi ;;\n\
             esac\n\
             exec \"{real_git}\" \"$@\"\n",
            argv_log.display(),
            env_log.display()
        ),
    )
    .unwrap();
    let mut perms = fs::metadata(&wrapper).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&wrapper, perms).unwrap();

    let orig_path = std::env::var("PATH").unwrap_or_default();
    let wrapped_path = format!("{}:{orig_path}", bin_dir.display());
    let xtask_bin = env!("CARGO_BIN_EXE_xtask");

    // 1. Auth token must go through GIT_CONFIG_* env, never git `-c` argv.
    let _ = Command::new(xtask_bin)
        .args([
            "sync-wiki",
            "--push",
            "--repo",
            "example/repo",
            "--source",
            src.to_str().unwrap(),
        ])
        .env("LOCAILITY_ROOT", &root)
        .env("PATH", &wrapped_path)
        .env("GH_TOKEN", "unit-test-secret-token")
        .current_dir(&root)
        .output()
        .unwrap();

    let recorded_argv = fs::read_to_string(&argv_log).unwrap_or_default();
    let recorded_env = fs::read_to_string(&env_log).unwrap_or_default();
    assert!(
        !recorded_argv.contains("extraheader") && !recorded_argv.contains("AUTHORIZATION"),
        "git auth header leaked into argv: {recorded_argv}"
    );
    assert!(
        recorded_env.contains("GIT_CONFIG_KEY_0=http.https://github.com/.extraheader")
            && recorded_env.contains("GIT_CONFIG_VALUE_0=AUTHORIZATION: basic "),
        "expected GIT_CONFIG_* auth env, got: {recorded_env}"
    );

    // 2. Non-zero `git commit` must fail `sync-wiki --push` rather than pushing stale HEAD.
    let git_clean = |args: &[&str]| {
        let mut c = Command::new(real_git);
        for k in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_COMMON_DIR",
        ] {
            c.env_remove(k);
        }
        c.args(args).status().unwrap().success()
    };
    let bare = tmp.path.join("remote.git");
    let seed = tmp.path.join("seed");
    assert!(git_clean(&[
        "init",
        "--bare",
        "-b",
        "main",
        bare.to_str().unwrap()
    ]));
    assert!(git_clean(&[
        "clone",
        bare.to_str().unwrap(),
        seed.to_str().unwrap()
    ]));
    fs::write(seed.join("Home.md"), "# Home\nInitial.\n").unwrap();
    for args in [
        &["-C", seed.to_str().unwrap(), "config", "user.name", "Test"][..],
        &[
            "-C",
            seed.to_str().unwrap(),
            "config",
            "user.email",
            "t@example.invalid",
        ][..],
        &["-C", seed.to_str().unwrap(), "add", "-A"][..],
        &["-C", seed.to_str().unwrap(), "commit", "-m", "init"][..],
        &["-C", seed.to_str().unwrap(), "push", "origin", "HEAD"][..],
    ] {
        assert!(git_clean(args));
    }

    let out = Command::new(xtask_bin)
        .args([
            "sync-wiki",
            "--push",
            "--repo",
            "example/repo",
            "--source",
            src.to_str().unwrap(),
            "--remote-url",
            bare.to_str().unwrap(),
        ])
        .env("LOCAILITY_ROOT", &root)
        .env("PATH", &wrapped_path)
        .env("FAKE_GIT_FAIL_COMMIT", "1")
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "sync-wiki --push should fail when git commit fails, stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
