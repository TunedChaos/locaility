// gateway/src/release_notes.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Print GitHub-style release notes for a tag.
//!
//! Renders Markdown notes grouped by conventional-commit type, a headline
//! release title, and an Associated Issues section with clickable links and
//! optionally fetched issue titles. Standard library and serde_json only;
//! output is deterministic with a single trailing newline.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

const SKIP_SUBJECTS: [&str; 1] = ["chore(git): sync dev with main"];
const SECTION_TITLES: [(&str, &str); 2] = [("feat", "### Features"), ("fix", "### Fixes")];
pub const OTHER_TITLE: &str = "### Other Changes";
pub const ASSOCIATED_TITLE: &str = "### Associated Issues";
pub const MAX_COMMITS: usize = 20;
pub const MAX_ISSUE_FETCHES: usize = 50;
pub const DEFAULT_MAX_TITLE_LEN: usize = 120;
const GITHUB_API: &str = "https://api.github.com";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Commit {
    pub sha: String,
    pub subject: String,
    pub body: String,
    pub repo: String,
}

#[cfg(test)]
impl Commit {
    pub fn new(sha: &str, subject: &str, body: &str, repo: &str) -> Self {
        Self {
            sha: sha.to_string(),
            subject: subject.to_string(),
            body: body.to_string(),
            repo: repo.to_string(),
        }
    }
}

fn norm_dashes(text: &str) -> String {
    text.replace(['\u{2014}', '\u{2013}'], "-")
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn run_git(root: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|e| format!("failed to run git: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("git {} failed: {err}", args.join(" ")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn detect_prev_tag(root: &Path, head: &str) -> Option<String> {
    let target = format!("{head}^");
    let out = run_git(
        root,
        &[
            "describe",
            "--tags",
            "--match",
            "v[0-9]*.[0-9]*.[0-9]*",
            "--abbrev=0",
            &target,
        ],
    )
    .ok()?;
    let tag = out.trim();
    if tag.is_empty() {
        None
    } else {
        Some(tag.to_string())
    }
}

fn range_args(prev: Option<&str>, head: &str) -> Vec<String> {
    match prev {
        Some(p) => vec![format!("{p}..{head}")],
        None => vec!["-n".to_string(), MAX_COMMITS.to_string(), head.to_string()],
    }
}

pub fn collect_commits(root: &Path, head: &str, prev: Option<&str>) -> Result<Vec<Commit>, String> {
    let mut owned_args = vec![
        "log".to_string(),
        "--no-merges".to_string(),
        "--format=%H%x1f%s%x1f%b%x1e".to_string(),
    ];
    owned_args.extend(range_args(prev, head));
    let refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
    let raw = run_git(root, &refs)?;

    let mut commits = Vec::new();
    let mut seen = HashSet::new();
    for record in raw.split('\x1e') {
        let record = record.trim_matches('\n');
        if record.trim().is_empty() {
            continue;
        }
        let mut fields = record.splitn(3, '\x1f');
        let sha = fields.next().unwrap_or("").trim();
        let subject = fields.next().unwrap_or("").trim();
        let body = fields.next().unwrap_or("");
        if sha.is_empty()
            || subject.is_empty()
            || SKIP_SUBJECTS.iter().any(|p| subject.starts_with(p))
            || !seen.insert(subject.to_string())
        {
            continue;
        }
        commits.push(Commit {
            sha: sha.to_string(),
            subject: subject.to_string(),
            body: body.to_string(),
            repo: String::new(),
        });
    }
    Ok(commits)
}

fn parse_hash_issues(text: &str, out: &mut BTreeSet<u64>) {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '#' {
            i += 1;
            continue;
        }
        if i > 0 && (is_word_char(chars[i - 1]) || chars[i - 1] == '&') {
            i += 1;
            continue;
        }
        let start = i + 1;
        let mut end = start;
        while end < chars.len() && chars[end].is_ascii_digit() {
            end += 1;
        }
        if end > start {
            let digits: String = chars[start..end].iter().collect();
            if let Ok(num) = digits.parse::<u64>() {
                out.insert(num);
            }
            i = end;
        } else {
            i += 1;
        }
    }
}

fn parse_url_issues(text: &str, want_repo: Option<&str>, out: &mut BTreeSet<u64>) {
    let mut rest = text;
    while let Some(pos) = rest.find("http") {
        rest = &rest[pos..];
        let after_scheme = if let Some(s) = rest.strip_prefix("https://") {
            s
        } else if let Some(s) = rest.strip_prefix("http://") {
            s
        } else {
            rest = &rest[4..];
            continue;
        };
        let Some(after_host) = after_scheme.strip_prefix("github.com/") else {
            rest = after_scheme;
            continue;
        };
        let Some((owner, after_owner)) = after_host.split_once('/') else {
            rest = after_host;
            continue;
        };
        if owner.is_empty() || owner.chars().any(char::is_whitespace) {
            rest = after_host;
            continue;
        }
        let Some((name, after_name)) = after_owner.split_once('/') else {
            rest = after_owner;
            continue;
        };
        if name.is_empty() || name.chars().any(char::is_whitespace) {
            rest = after_owner;
            continue;
        }
        let Some(after_issues) = after_name.strip_prefix("issues/") else {
            rest = after_name;
            continue;
        };
        let digit_len = after_issues
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digit_len > 0 {
            let repo_slug = format!("{owner}/{name}").to_ascii_lowercase();
            let repo_ok = want_repo.is_none_or(|w| w == repo_slug);
            if repo_ok {
                if let Ok(num) = after_issues[..digit_len].parse::<u64>() {
                    out.insert(num);
                }
            }
            rest = &after_issues[digit_len..];
        } else {
            rest = after_issues;
        }
    }
}

pub fn extract_issues(subject: &str, body: &str, repo: Option<&str>) -> Vec<u64> {
    let want_repo = repo.map(str::to_ascii_lowercase);
    let mut found = BTreeSet::new();
    for text in [subject, body] {
        parse_hash_issues(text, &mut found);
        parse_url_issues(text, want_repo.as_deref(), &mut found);
    }
    found.into_iter().collect()
}

fn is_version_tag(inner: &str) -> bool {
    let mut parts = inner.split('.');
    let Some(a) = parts.next() else { return false };
    let Some(b) = parts.next() else { return false };
    let Some(c) = parts.next() else { return false };
    if parts.next().is_some() {
        return false;
    }
    [a, b, c]
        .iter()
        .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

fn is_issue_list_tag(inner: &str) -> bool {
    let mut count = 0usize;
    for part in inner.split(',') {
        let p = part.trim();
        let Some(digits) = p.strip_prefix('#') else {
            return false;
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        count += 1;
    }
    count > 0
}

pub fn clean_headline(subject: &str) -> String {
    let mut headline = norm_dashes(subject).trim().to_string();
    while let Some(without_close) = headline.strip_suffix(')') {
        let Some(open_idx) = without_close.rfind('(') else {
            break;
        };
        let inner = &without_close[open_idx + 1..];
        if is_version_tag(inner) || is_issue_list_tag(inner) {
            headline = without_close[..open_idx].trim_end().to_string();
        } else {
            break;
        }
    }
    headline
}

pub fn collect_merge_issues(
    root: &Path,
    head: &str,
    prev: Option<&str>,
    repo: Option<&str>,
) -> Result<Vec<u64>, String> {
    let mut owned_args = vec![
        "log".to_string(),
        "--merges".to_string(),
        "--format=%s%x1f%b%x1e".to_string(),
    ];
    owned_args.extend(range_args(prev, head));
    let refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
    let raw = run_git(root, &refs)?;
    let mut found = BTreeSet::new();
    for record in raw.split('\x1e') {
        let record = record.trim_matches('\n');
        if record.trim().is_empty() {
            continue;
        }
        let mut fields = record.splitn(2, '\x1f');
        let subject = fields.next().unwrap_or("").trim();
        if subject.is_empty() {
            continue;
        }
        let body = fields.next().unwrap_or("");
        for num in extract_issues(subject, body, repo) {
            found.insert(num);
        }
    }
    Ok(found.into_iter().collect())
}

pub fn commit_type(subject: &str) -> &'static str {
    let word_len = subject
        .char_indices()
        .take_while(|&(_, c)| is_word_char(c))
        .last()
        .map(|(idx, c)| idx + c.len_utf8())
        .unwrap_or(0);
    if word_len == 0 {
        return OTHER_TITLE;
    }
    let kind = &subject[..word_len];
    let mut rest = &subject[word_len..];
    if let Some(after_open) = rest.strip_prefix('(') {
        let Some((_, after_close)) = after_open.split_once(')') else {
            return OTHER_TITLE;
        };
        rest = after_close;
    }
    if let Some(after_bang) = rest.strip_prefix('!') {
        rest = after_bang;
    }
    if !rest.starts_with(':') {
        return OTHER_TITLE;
    }
    for (prefix, title) in SECTION_TITLES {
        if kind == prefix {
            return title;
        }
    }
    OTHER_TITLE
}

pub fn format_line(commit: &Commit, repo: &str) -> String {
    let short: String = commit.sha.chars().take(7).collect();
    let headline = clean_headline(&commit.subject);
    let url = format!("https://github.com/{repo}/commit/{}", commit.sha);
    let mut line = format!("- **{headline}** ([{short}]({url}))");
    let issues = extract_issues(&commit.subject, &commit.body, Some(repo));
    if !issues.is_empty() {
        let links: Vec<String> = issues
            .iter()
            .map(|n| format!("[#{n}](https://github.com/{repo}/issues/{n})"))
            .collect();
        line.push_str(" - ");
        line.push_str(&links.join(", "));
    }
    line
}

pub fn group_sections(commits: &[Commit]) -> Vec<(&'static str, Vec<String>)> {
    let mut sections: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
    for commit in commits {
        let title = commit_type(&commit.subject);
        sections
            .entry(title)
            .or_default()
            .push(format_line(commit, &commit.repo));
    }
    let mut ordered = Vec::new();
    for title in ["### Features", "### Fixes", OTHER_TITLE] {
        if let Some(bullets) = sections.remove(title) {
            ordered.push((title, bullets));
        }
    }
    ordered
}

pub fn fetch_issue_titles(
    repo: &str,
    issue_numbers: &[u64],
    token: Option<&str>,
) -> BTreeMap<u64, String> {
    let env_token = std::env::var("GH_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("GITHUB_TOKEN")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_default();
    let effective_token = token.map(str::trim).unwrap_or(env_token.trim());

    let mut titles = BTreeMap::new();
    let mut seen = HashSet::new();
    for &number in issue_numbers {
        if !seen.insert(number) {
            continue;
        }
        if seen.len() > MAX_ISSUE_FETCHES {
            break;
        }
        let url = format!("{GITHUB_API}/repos/{repo}/issues/{number}");
        let mut cmd = Command::new("curl");
        cmd.args([
            "-fsSL",
            "--max-time",
            "5",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "User-Agent: locaility-release-notes",
        ]);
        if !effective_token.is_empty() {
            cmd.arg("-H")
                .arg(format!("Authorization: Bearer {effective_token}"));
        }
        cmd.arg(&url);
        let Ok(out) = cmd.output() else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&out.stdout) else {
            continue;
        };
        let Some(raw_title) = map.get("title").and_then(Value::as_str) else {
            continue;
        };
        let collapsed = raw_title.split_whitespace().collect::<Vec<_>>().join(" ");
        let cleaned = norm_dashes(&collapsed);
        if !cleaned.is_empty() {
            titles.insert(number, cleaned);
        }
    }
    titles
}

pub fn format_title(tag: &str, commits: &[Commit], max_len: usize) -> String {
    if commits.is_empty() {
        return tag.to_string();
    }
    let mut headline: Option<String> = None;
    for wanted in ["### Features", "### Fixes"] {
        if let Some(c) = commits.iter().find(|c| commit_type(&c.subject) == wanted) {
            headline = Some(clean_headline(&c.subject));
            break;
        }
    }
    let mut headline =
        norm_dashes(&headline.unwrap_or_else(|| clean_headline(&commits[0].subject)))
            .trim()
            .to_string();
    let suffix = if commits.len() > 1 {
        format!(" (+{} more)", commits.len() - 1)
    } else {
        String::new()
    };
    let prefix = format!("{tag}: ");
    let avail =
        (max_len as isize - prefix.chars().count() as isize - suffix.chars().count() as isize)
            .max(1) as usize;
    if headline.chars().count() > avail {
        let chars: Vec<char> = headline.chars().collect();
        if avail >= 4 {
            let head: String = chars[..avail - 3].iter().collect();
            headline = format!("{}...", head.trim_end());
        } else {
            headline = chars[..avail].iter().collect();
        }
    }
    format!("{prefix}{headline}{suffix}")
}

pub fn render(
    commits: &[Commit],
    repo: &str,
    tag: &str,
    prev: Option<&str>,
    extra_issues: Option<&[u64]>,
    issue_titles: Option<&BTreeMap<u64, String>>,
) -> String {
    let mut lines = vec!["## What's Changed".to_string(), String::new()];
    if commits.is_empty() {
        lines.push("- No user-facing changes.".to_string());
        lines.push(String::new());
    } else {
        let mut chunks = Vec::new();
        for (title, bullets) in group_sections(commits) {
            let mut block = vec![title.to_string(), String::new()];
            block.extend(bullets);
            block.push(String::new());
            chunks.push(block.join("\n"));
        }
        lines.push(chunks.join("\n").trim_end_matches('\n').to_string());
        lines.push(String::new());
    }
    let mut all_issues = BTreeSet::new();
    for commit in commits {
        for n in extract_issues(&commit.subject, &commit.body, Some(repo)) {
            all_issues.insert(n);
        }
    }
    if let Some(extra) = extra_issues {
        for &n in extra {
            all_issues.insert(n);
        }
    }
    if !all_issues.is_empty() {
        lines.push(ASSOCIATED_TITLE.to_string());
        lines.push(String::new());
        for number in all_issues {
            let link = format!("- [#{number}](https://github.com/{repo}/issues/{number})");
            match issue_titles.and_then(|t| t.get(&number)) {
                Some(title) => lines.push(format!("{link}: {title}")),
                None => lines.push(link),
            }
        }
        lines.push(String::new());
    }
    match prev {
        Some(p) => lines.push(format!(
            "**Full Changelog**: https://github.com/{repo}/compare/{p}...{tag}"
        )),
        None => lines.push(format!(
            "**Full Changelog**: https://github.com/{repo}/commits/{tag}"
        )),
    }
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

pub fn cmd_release_notes(argv: &[String]) -> i32 {
    let mut repo = String::new();
    let mut tag = String::new();
    let mut head: Option<String> = None;
    let mut prev_tag: Option<String> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut title_out: Option<PathBuf> = None;
    let mut fetch_issues = false;
    let mut root: Option<PathBuf> = None;

    let mut i = 0;
    while i < argv.len() {
        let (flag, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        let next_val =
            |i: &mut usize, inline: Option<&str>, name: &str| -> Result<String, String> {
                if let Some(v) = inline {
                    return Ok(v.to_string());
                }
                *i += 1;
                argv.get(*i)
                    .cloned()
                    .ok_or_else(|| format!("{name} requires a value"))
            };
        match flag {
            "-h" | "--help" => {
                println!(
                    "Usage: locaility release-notes --repo OWNER/REPO --tag TAG [--head REV] [--prev-tag PREV] [--out PATH] [--title-out PATH] [--fetch-issues] [--root DIR]"
                );
                return 0;
            }
            "--repo" => match next_val(&mut i, inline, flag) {
                Ok(v) => repo = v,
                Err(e) => {
                    eprintln!("error: {e}");
                    return 2;
                }
            },
            "--tag" => match next_val(&mut i, inline, flag) {
                Ok(v) => tag = v,
                Err(e) => {
                    eprintln!("error: {e}");
                    return 2;
                }
            },
            "--head" => match next_val(&mut i, inline, flag) {
                Ok(v) => head = Some(v),
                Err(e) => {
                    eprintln!("error: {e}");
                    return 2;
                }
            },
            "--prev-tag" => match next_val(&mut i, inline, flag) {
                Ok(v) => prev_tag = Some(v),
                Err(e) => {
                    eprintln!("error: {e}");
                    return 2;
                }
            },
            "--out" => match next_val(&mut i, inline, flag) {
                Ok(v) => out_path = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("error: {e}");
                    return 2;
                }
            },
            "--title-out" => match next_val(&mut i, inline, flag) {
                Ok(v) => title_out = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("error: {e}");
                    return 2;
                }
            },
            "--fetch-issues" => fetch_issues = true,
            "--root" => match next_val(&mut i, inline, flag) {
                Ok(v) => root = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("error: {e}");
                    return 2;
                }
            },
            other => {
                eprintln!("error: unknown option '{other}'");
                return 2;
            }
        }
        i += 1;
    }

    let repo = repo.trim();
    if repo.is_empty() {
        eprintln!("error: --repo must not be empty");
        return 1;
    }
    let tag = tag.trim();
    if tag.is_empty() {
        eprintln!("error: --tag must not be empty");
        return 1;
    }
    let head_ref = head
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(tag);
    let root_dir =
        root.unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    let prev = match prev_tag.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => Some(p.to_string()),
        None => detect_prev_tag(&root_dir, head_ref),
    };
    let mut commits = match collect_commits(&root_dir, head_ref, prev.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let extra_issues =
        collect_merge_issues(&root_dir, head_ref, prev.as_deref(), Some(repo)).unwrap_or_default();
    for c in &mut commits {
        c.repo = repo.to_string();
    }

    let issue_titles = if fetch_issues {
        let mut nums: BTreeSet<u64> = extra_issues.iter().copied().collect();
        for c in &commits {
            for n in extract_issues(&c.subject, &c.body, Some(repo)) {
                nums.insert(n);
            }
        }
        let vec: Vec<u64> = nums.into_iter().collect();
        Some(fetch_issue_titles(repo, &vec, None))
    } else {
        None
    };

    let text = render(
        &commits,
        repo,
        tag,
        prev.as_deref(),
        Some(&extra_issues),
        issue_titles.as_ref(),
    );
    let title = format_title(tag, &commits, DEFAULT_MAX_TITLE_LEN);
    if let Some(tp) = title_out {
        if let Err(e) = fs::write(&tp, format!("{title}\n")) {
            eprintln!("error: could not write title: {e}");
            return 1;
        }
    }
    match out_path {
        Some(op) => {
            if let Err(e) = fs::write(&op, text) {
                eprintln!("error: could not write output: {e}");
                return 1;
            }
        }
        None => print!("{text}"),
    }
    0
}

#[cfg(test)]
#[path = "release_notes_tests.rs"]
mod tests;
