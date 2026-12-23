// gateway/src/release_notes_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

const EM_DASH: &str = "\u{2014}";
const EN_DASH: &str = "\u{2013}";

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "locaility-relnotes-{label}-{}-{n}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn make_commit(sha: &str, subject: &str, body: &str) -> Commit {
    Commit::new(sha, subject, body, "o/r")
}

fn git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_repo(root: &Path) {
    git(root, &["init"]);
    git(root, &["config", "user.name", "Test"]);
    git(root, &["config", "user.email", "test@example.invalid"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

#[test]
fn extract_issues_subject_body_dedupe_and_lookalikes() {
    assert_eq!(extract_issues("feat: x (#25)", "", None), vec![25]);
    assert_eq!(
        extract_issues(
            "chore: nothing here",
            "Closes #5\nFixes #2\nPart of #1",
            None
        ),
        vec![1, 2, 5]
    );
    assert_eq!(
        extract_issues("feat: x (#5)", "Closes #5\nFixes #5", None),
        vec![5]
    );
    assert_eq!(extract_issues("#1 #1 #1", "", None), vec![1]);
    assert_eq!(
        extract_issues("C#5 and &#39; markup", "", None),
        Vec::<u64>::new()
    );
    assert_eq!(extract_issues("", "", None), Vec::<u64>::new());
}

#[test]
fn extract_issues_urls_and_repo_filter() {
    let body = "See https://github.com/o/r/issues/42 and https://github.com/o/r/issues/7";
    assert_eq!(extract_issues("chore: x", body, None), vec![7, 42]);
    let subj = "feat: thing (#3) fixes https://github.com/o/r/issues/9";
    assert_eq!(extract_issues(subj, "", None), vec![3, 9]);
    assert_eq!(extract_issues("feat: x (#5)", "", Some("o/r")), vec![5]);
    let mixed =
        "Upstream https://github.com/other/project/issues/99 and https://github.com/o/r/issues/12";
    assert_eq!(extract_issues("chore: x", mixed, Some("o/r")), vec![12]);
}

#[test]
fn commit_type_maps_known_and_unknown() {
    assert_eq!(commit_type("feat(node): a"), "### Features");
    assert_eq!(commit_type("fix: b"), "### Fixes");
    assert_eq!(commit_type("docs(readme): c"), OTHER_TITLE);
    assert_eq!(commit_type("feat!: breaking"), "### Features");
    assert_eq!(commit_type("Add thing"), OTHER_TITLE);
}

#[test]
fn format_line_links_and_cleans_headline() {
    let sha = "e".repeat(40);
    let line = format_line(&make_commit(&sha, "feat: thing", "Closes #3"), "o/r");
    assert!(line.starts_with("- **feat: thing** (["));
    assert!(line.contains(&format!("https://github.com/o/r/commit/{sha}")));
    assert!(line.contains("[#3](https://github.com/o/r/issues/3)"));

    let sha2 = "a".repeat(40);
    let line2 = format_line(
        &make_commit(&sha2, "feat: add widget (0.6.35) (#37)", "Closes #37"),
        "o/r",
    );
    assert!(line2.starts_with("- **feat: add widget** (["));
    assert!(!line2.contains("(0.6.35)"));
    assert_eq!(line2.matches("#37").count(), 1);
    assert!(line2.contains("[#37](https://github.com/o/r/issues/37)"));
}

#[test]
fn clean_headline_cases() {
    assert_eq!(clean_headline("feat: x (0.6.35)"), "feat: x");
    assert_eq!(clean_headline("fix: y (#37)"), "fix: y");
    assert_eq!(clean_headline("fix: z (#35, #36)"), "fix: z");
    assert_eq!(
        clean_headline("feat(scope): keep (note) here"),
        "feat(scope): keep (note) here"
    );
    assert_eq!(
        clean_headline(&format!("feat: a {EM_DASH} b {EN_DASH} c")),
        "feat: a - b - c"
    );
    assert_eq!(clean_headline("chore: plain"), "chore: plain");
}

#[test]
fn render_sections_changelog_and_associated_issues() {
    let commits = vec![
        make_commit(&"a".repeat(40), "feat(core): add widget", "Closes #5"),
        make_commit(&"b".repeat(40), "fix: repair crash", ""),
        make_commit(&"c".repeat(40), "chore: bump deps", ""),
    ];
    let text = render(&commits, "o/r", "v1.1.0", Some("v1.0.0"), None, None);
    let i_head = text.find("## What's Changed").unwrap();
    let i_feat = text.find("### Features").unwrap();
    let i_fix = text.find("### Fixes").unwrap();
    let i_other = text.find(OTHER_TITLE).unwrap();
    assert!(i_head < i_feat && i_feat < i_fix && i_fix < i_other);
    assert!(text.contains(&format!("https://github.com/o/r/commit/{}", "a".repeat(40))));
    assert!(text.contains("[#5](https://github.com/o/r/issues/5)"));
    assert!(text.contains("https://github.com/o/r/compare/v1.0.0...v1.1.0"));
    assert!(!text.contains(EM_DASH) && !text.contains(EN_DASH));

    let no_prev = render(
        &[make_commit(&"d".repeat(40), "fix: a", "")],
        "o/r",
        "v1.1.0",
        None,
        None,
        None,
    );
    assert!(no_prev.contains("https://github.com/o/r/commits/v1.1.0"));
    assert!(!no_prev.contains("compare/"));
    assert!(!no_prev.contains("### Features"));

    let empty = render(&[], "o/r", "v1.1.0", Some("v1.0.0"), None, None);
    assert!(empty.contains("- No user-facing changes."));

    let mut titles = BTreeMap::new();
    titles.insert(5, "Event-driven gateway announcements".to_string());
    let with_titles = render(
        &[make_commit(
            &"a".repeat(40),
            "feat(core): add widget",
            "Closes #5",
        )],
        "o/r",
        "v1.1.0",
        Some("v1.0.0"),
        Some(&[12]),
        Some(&titles),
    );
    assert!(with_titles
        .contains("- [#5](https://github.com/o/r/issues/5): Event-driven gateway announcements"));
    assert!(with_titles.contains("- [#12](https://github.com/o/r/issues/12)\n"));
    assert!(
        with_titles.find("### Features").unwrap() < with_titles.find(ASSOCIATED_TITLE).unwrap()
    );
    assert!(
        with_titles.find(ASSOCIATED_TITLE).unwrap()
            < with_titles.find("**Full Changelog**").unwrap()
    );
}

#[test]
fn format_title_variants() {
    assert_eq!(format_title("v1.1.0", &[], DEFAULT_MAX_TITLE_LEN), "v1.1.0");
    assert_eq!(
        format_title(
            "v1.1.0",
            &[make_commit(
                &"a".repeat(40),
                "feat(core): add widget (#5)",
                ""
            )],
            DEFAULT_MAX_TITLE_LEN
        ),
        "v1.1.0: feat(core): add widget"
    );
    let two = vec![
        make_commit(&"a".repeat(40), "fix: repair crash", ""),
        make_commit(&"b".repeat(40), "feat: add widget", ""),
    ];
    assert_eq!(
        format_title("v1.1.0", &two, DEFAULT_MAX_TITLE_LEN),
        "v1.1.0: feat: add widget (+1 more)"
    );
    assert_eq!(
        format_title(
            "v1.1.0",
            &[make_commit(&"a".repeat(40), "docs: update readme", "")],
            DEFAULT_MAX_TITLE_LEN
        ),
        "v1.1.0: docs: update readme"
    );
    let long = format!("feat: {}", "word ".repeat(60).trim());
    let title = format_title(
        "v1.1.0",
        &[
            make_commit(&"a".repeat(40), &long, ""),
            make_commit(&"b".repeat(40), "fix: other", ""),
        ],
        60,
    );
    assert!(title.chars().count() <= 60);
    assert!(title.ends_with("(+1 more)"));
    assert!(title.contains("..."));
    let dashed = format_title(
        "v1.1.0",
        &[make_commit(
            &"a".repeat(40),
            &format!("feat: add {EM_DASH} widget {EN_DASH} now"),
            "",
        )],
        DEFAULT_MAX_TITLE_LEN,
    );
    assert!(!dashed.contains(EM_DASH) && !dashed.contains(EN_DASH));
    assert!(dashed.contains('-'));
}

#[test]
fn cli_git_notes_title_and_merge_issues() {
    let root = temp_dir("git-main");
    init_repo(&root);
    git(&root, &["commit", "--allow-empty", "-m", "chore: init"]);
    git(&root, &["tag", "v1.0.0"]);
    git(
        &root,
        &[
            "commit",
            "--allow-empty",
            "-m",
            "feat(x): add y",
            "-m",
            "Closes #7",
        ],
    );
    git(&root, &["commit", "--allow-empty", "-m", "fix: repair z"]);
    git(
        &root,
        &[
            "commit",
            "--allow-empty",
            "-m",
            "chore(git): sync dev with main (0.0.1)",
        ],
    );
    git(&root, &["checkout", "-b", "feature"]);
    git(&root, &["commit", "--allow-empty", "-m", "docs: note"]);
    git(&root, &["checkout", "-"]);
    git(
        &root,
        &[
            "merge",
            "--no-ff",
            "-m",
            "Merge pull request #21 from feature",
            "feature",
        ],
    );
    git(&root, &["tag", "v1.1.0"]);

    assert_eq!(detect_prev_tag(&root, "v1.1.0").as_deref(), Some("v1.0.0"));
    let out_path = root.join("RELEASE_NOTES.md");
    let title_path = root.join("TITLE");
    let argv: Vec<String> = [
        "--repo",
        "o/r",
        "--tag",
        "v1.1.0",
        "--root",
        root.to_str().unwrap(),
        "--out",
        out_path.to_str().unwrap(),
        "--title-out",
        title_path.to_str().unwrap(),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(cmd_release_notes(&argv), 0);

    let text = fs::read_to_string(&out_path).unwrap();
    assert!(text.contains("## What's Changed"));
    assert!(text.contains("feat(x): add y"));
    assert!(text.contains("[#7](https://github.com/o/r/issues/7)"));
    assert!(text.contains("[#21](https://github.com/o/r/issues/21)"));
    assert!(text.contains("fix: repair z"));
    assert!(text.contains("compare/v1.0.0...v1.1.0"));
    assert!(!text.contains("sync dev with main"));
    assert!(!text.contains("chore: init"));
    assert!(!text.contains(EM_DASH) && !text.contains(EN_DASH));

    let title = fs::read_to_string(&title_path).unwrap();
    assert_eq!(title, "v1.1.0: feat(x): add y (+2 more)\n");

    let bad_argv: Vec<String> = ["--repo", " ", "--tag", "v1.1.0"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(cmd_release_notes(&bad_argv), 1);
    let _ = fs::remove_dir_all(&root);
}
