// crates/xtask/src/wiki.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure-Rust GitHub Wiki validator and publisher (`docs/wiki/`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn usage() -> &'static str {
    "Usage: cargo xtask sync-wiki [--dry-run|--push] [--repo OWNER/REPO] [--source DIR] [--remote-url URL]"
}

fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(ALPHABET[(b0 >> 2) as usize] as char);
        out.push(ALPHABET[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn list_wiki_md_files(src_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(src_dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("md"))
        .collect();
    files.sort();
    files
}

fn strip_inline_code(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_code = false;
    for ch in line.chars() {
        if ch == '`' {
            in_code = !in_code;
            if in_code {
                out.push_str("CODE");
            }
        } else if !in_code {
            out.push(ch);
        }
    }
    out
}

fn count_table_cols(line: &str) -> usize {
    let mut t = line.trim();
    if let Some(s) = t.strip_prefix('|') {
        t = s;
    }
    if let Some(s) = t.strip_suffix('|') {
        t = s;
    }
    let mut cols = 1usize;
    let mut esc = false;
    for ch in t.chars() {
        if esc {
            esc = false;
            continue;
        }
        if ch == '\\' {
            esc = true;
            continue;
        }
        if ch == '|' {
            cols += 1;
        }
    }
    cols
}

fn is_table_delim_row(line: &str) -> bool {
    let mut t = line.trim();
    if let Some(s) = t.strip_prefix('|') {
        t = s;
    }
    if let Some(s) = t.strip_suffix('|') {
        t = s;
    }
    let cells: Vec<&str> = t.split('|').map(str::trim).collect();
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let inner = cell.trim_start_matches(':').trim_end_matches(':');
            !inner.is_empty() && inner.bytes().all(|b| b == b'-')
        })
}

fn extract_double_bracket_links(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(s) = rest.find("[[") {
        let after = &rest[s + 2..];
        if let Some(e) = after.find("]]") {
            let body = &after[..e];
            if !body.contains(']') {
                out.push(body.to_string());
            }
            rest = &after[e + 2..];
        } else {
            break;
        }
    }
    out
}

fn report_piped_in_table(line: &str, lineno: usize, repo: &str, rel: &str, errs: &mut Vec<String>) {
    for body in extract_double_bracket_links(line) {
        let bytes = body.as_bytes();
        let mut pipe_idx = None;
        for (idx, &b) in bytes.iter().enumerate() {
            if b == b'|' && (idx == 0 || bytes[idx - 1] != b'\\') {
                pipe_idx = Some(idx);
            }
        }
        if let Some(p) = pipe_idx {
            let lab = body[..p].trim();
            let mut slug = body[p + 1..].trim();
            slug = slug.split('#').next().unwrap_or(slug);
            slug = slug.split('?').next().unwrap_or(slug);
            slug = slug.strip_suffix(".md").unwrap_or(slug);
            let label = if lab.is_empty() { slug } else { lab };
            errs.push(format!(
                "{rel}: line {lineno}: piped wiki link [[{body}]] inside a Markdown table breaks GFM rendering; use [{label}](https://github.com/{repo}/wiki/{slug}) instead"
            ));
        }
    }
}

fn validate_all(
    repo_root: &Path,
    src_dir: &Path,
    repo: &str,
    mode: &str,
) -> Result<(), (i32, String)> {
    println!("sync-wiki: validating {} (mode: {mode})", src_dir.display());
    let mut errs = Vec::new();

    if !src_dir.is_dir() {
        errs.push(format!("source directory not found: {}", src_dir.display()));
    } else {
        let missing: Vec<&str> = ["Home.md", "_Sidebar.md", "_Footer.md"]
            .into_iter()
            .filter(|f| !src_dir.join(f).is_file())
            .collect();
        if !missing.is_empty() {
            errs.push(format!(
                "missing required wiki page(s): {}",
                missing.join(" ")
            ));
        }
    }

    let md_files = list_wiki_md_files(src_dir);
    if let Ok(sidebar) = fs::read_to_string(src_dir.join("_Sidebar.md")) {
        for f in &md_files {
            let fname = f.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if fname.starts_with('_') {
                continue;
            }
            let page = fname.strip_suffix(".md").unwrap_or(fname);
            let referenced = sidebar.contains(&format!("|{page}]]"))
                || sidebar.contains(&format!("[[{page}]]"))
                || sidebar.contains(&format!("({page})"))
                || sidebar.contains(&format!("({page}.md)"))
                || (page == "Home"
                    && (sidebar.contains(&format!("https://github.com/{repo}/wiki/Home"))
                        || sidebar.contains(&format!("https://github.com/{repo}/wiki)"))
                        || sidebar.contains(&format!("https://github.com/{repo}/wiki "))))
                || sidebar.contains(&format!("https://github.com/{repo}/wiki/{page}"));
            if !referenced {
                errs.push(format!("page {page}.md is not referenced in _Sidebar.md"));
            }
        }
    }

    let wiki_prefix = format!("https://github.com/{repo}/wiki");
    let blob_prefix = format!("https://github.com/{repo}/blob/main/");
    let tree_prefix = format!("https://github.com/{repo}/tree/main/");

    for f in &md_files {
        let rel = f.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let page = rel.strip_suffix(".md").unwrap_or(rel);
        let Ok(raw) = fs::read_to_string(f) else {
            continue;
        };

        if page != "Home" && !page.starts_with('_') {
            if let Some(first_non_empty) = raw
                .lines()
                .map(|l| l.trim_end_matches('\r'))
                .find(|l| !l.trim().is_empty())
            {
                if first_non_empty.starts_with("# ") {
                    errs.push(format!(
                        "{rel}: redundant leading H1 heading (GitHub Wiki renders the page title above the body): {first_non_empty}"
                    ));
                }
            }
        }

        let mut in_fence = false;
        let mut tbl_state = 0u8;
        let mut cand_line = String::new();
        let mut cand_nr = 0usize;
        let mut hdr_cols = 0usize;

        for (idx, raw_line) in raw.lines().enumerate() {
            let lineno = idx + 1;
            let line = raw_line.trim_end_matches('\r');
            if line.contains('\u{2014}') || line.contains('\u{2013}') {
                errs.push(format!("em or en dash in {rel}:{lineno}:{line}"));
            }
            if line.trim_start().starts_with("```") {
                in_fence = !in_fence;
                tbl_state = 0;
                continue;
            }
            if in_fence {
                continue;
            }

            // Table grammar check.
            if line.trim_start().starts_with('|') {
                if tbl_state == 0 {
                    cand_line = line.to_string();
                    cand_nr = lineno;
                    tbl_state = 1;
                } else if tbl_state == 1 {
                    if is_table_delim_row(line) {
                        hdr_cols = count_table_cols(&cand_line);
                        tbl_state = 2;
                        report_piped_in_table(&cand_line, cand_nr, repo, rel, &mut errs);
                        let dcols = count_table_cols(line);
                        if dcols != hdr_cols {
                            errs.push(format!(
                                "{rel}: line {lineno}: table delimiter row has {dcols} columns but the header row has {hdr_cols}"
                            ));
                        }
                    } else {
                        cand_line = line.to_string();
                        cand_nr = lineno;
                    }
                } else {
                    report_piped_in_table(line, lineno, repo, rel, &mut errs);
                    let rcols = count_table_cols(line);
                    if rcols != hdr_cols {
                        errs.push(format!(
                            "{rel}: line {lineno}: table row has {rcols} columns but the header row has {hdr_cols}"
                        ));
                    }
                }
            } else {
                tbl_state = 0;
            }

            // [[...]] wiki links.
            for body in extract_double_bracket_links(line) {
                let slug = body.rsplit('|').next().unwrap_or(&body);
                let slug = slug.split('#').next().unwrap_or(slug).trim();
                if slug.is_empty() {
                    errs.push(format!("empty wiki link in {rel}"));
                } else if !src_dir.join(format!("{slug}.md")).is_file() {
                    errs.push(format!(
                        "{rel}: broken wiki link [[{body}]] (expected {slug}.md)"
                    ));
                }
            }

            // Markdown [label](target) links outside inline code.
            let stripped = strip_inline_code(line);
            let mut rest = stripped.as_str();
            while let Some(pos) = rest.find("](") {
                let after = &rest[pos + 2..];
                let Some(close) = after.find(')') else {
                    break;
                };
                let target = after[..close]
                    .trim()
                    .trim_start_matches('<')
                    .trim_end_matches('>');
                if !target.is_empty()
                    && !target.starts_with("http://")
                    && !target.starts_with("https://")
                    && !target.starts_with("mailto:")
                    && !target.starts_with('#')
                    && !target.starts_with('/')
                {
                    errs.push(format!(
                        "{rel}: relative Markdown link '{target}' breaks on /wiki without a trailing slash; use a full https://github.com/{repo}/wiki/<Slug> URL or [[Label|Slug]] outside tables"
                    ));
                }
                rest = &after[close + 1..];
            }

            // Full wiki URLs outside inline code.
            let mut urest = stripped.as_str();
            while let Some(pos) = urest.find(&wiki_prefix) {
                let start = &urest[pos..];
                let end = start
                    .find([')', '`', '"', '\'', ' ', '>'])
                    .unwrap_or(start.len());
                let url = start[..end].trim_end_matches(['.', ',', ';', ':', ')']);
                if url.contains("/_new") {
                    errs.push(format!(
                        "{rel}: wiki URL points at the new-page form: {url}"
                    ));
                } else {
                    let slug = url
                        .strip_prefix(&wiki_prefix)
                        .unwrap_or("")
                        .split('#')
                        .next()
                        .unwrap_or("")
                        .split('?')
                        .next()
                        .unwrap_or("")
                        .trim_matches('/');
                    if slug.starts_with('_') || slug.contains("/_") {
                        errs.push(format!(
                            "{rel}: wiki URL points at an internal wiki route: {url}"
                        ));
                    } else {
                        let page_name = if slug.is_empty() { "Home" } else { slug };
                        if !src_dir.join(format!("{page_name}.md")).is_file() {
                            errs.push(format!(
                                "{rel}: broken wiki URL {url} (expected {page_name}.md)"
                            ));
                        }
                    }
                }
                urest = &start[end..];
            }

            // Repo blob/main and tree/main links.
            for (prefix, want_dir) in [(&blob_prefix, false), (&tree_prefix, true)] {
                let mut rrest = line;
                while let Some(pos) = rrest.find(prefix.as_str()) {
                    let start = &rrest[pos..];
                    let end = start
                        .find([')', '>', '`', '"', '\'', ' '])
                        .unwrap_or(start.len());
                    let link = &start[..end];
                    let sub = link[prefix.len()..]
                        .split('#')
                        .next()
                        .unwrap_or("")
                        .split('?')
                        .next()
                        .unwrap_or("")
                        .trim_end_matches(['.', ',', ';', ':']);
                    if sub.is_empty() {
                        errs.push(format!("{rel}: repo link without a path: {link}"));
                    } else {
                        let target = repo_root.join(sub);
                        if !target.exists() {
                            errs.push(format!("{rel}: broken repo link to {sub}"));
                        } else if want_dir && target.is_file() {
                            errs.push(format!(
                                "{rel}: repo link uses tree/main for file {sub}; use blob/main/{sub}"
                            ));
                        } else if !want_dir && target.is_dir() {
                            errs.push(format!(
                                "{rel}: repo link uses blob/main for directory {sub}; use tree/main/{sub}"
                            ));
                        }
                    }
                    rrest = &start[end..];
                }
            }
        }
    }

    if !errs.is_empty() {
        for e in &errs {
            eprintln!("sync-wiki: ERROR: {e}");
        }
        return Err((
            1,
            format!(
                "sync-wiki: validation failed with {} error(s); nothing was pushed",
                errs.len()
            ),
        ));
    }
    println!("sync-wiki: validation passed");
    Ok(())
}

fn run_git_with_auth(remote_url_override: bool, args: &[&str]) -> Result<bool, String> {
    let token = std::env::var("GH_TOKEN")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("GITHUB_TOKEN").ok().filter(|s| !s.is_empty()));
    let mut cmd = Command::new("git");
    if !remote_url_override {
        if let Some(tok) = token {
            let b64 = base64_encode(format!("x-access-token:{tok}").as_bytes());
            let idx = std::env::var("GIT_CONFIG_COUNT")
                .ok()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            cmd.env("GIT_CONFIG_COUNT", (idx + 1).to_string())
                .env(
                    format!("GIT_CONFIG_KEY_{idx}"),
                    "http.https://github.com/.extraheader",
                )
                .env(
                    format!("GIT_CONFIG_VALUE_{idx}"),
                    format!("AUTHORIZATION: basic {b64}"),
                );
        }
    }
    let out = cmd.args(args).output().map_err(|e| e.to_string())?;
    Ok(out.status.success())
}

fn push_wiki(
    repo_root: &Path,
    src_dir: &Path,
    repo: &str,
    remote_url: &str,
) -> Result<(), (i32, String)> {
    let work = std::env::temp_dir().join(format!("locaility-wiki-sync-{}", std::process::id()));
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).map_err(|e| (1, e.to_string()))?;
    let wiki_dir = work.join("wiki");
    let url = if remote_url.is_empty() {
        format!("https://github.com/{repo}.wiki.git")
    } else {
        remote_url.to_string()
    };

    let res = (|| -> Result<(), (i32, String)> {
        let cloned = run_git_with_auth(
            !remote_url.is_empty(),
            &[
                "clone",
                "--quiet",
                "--depth",
                "1",
                &url,
                wiki_dir.to_str().unwrap(),
            ],
        )
        .unwrap_or(false);
        if !cloned {
            return Err((
                1,
                format!(
                    "sync-wiki: clone failed for {repo}; save the initial wiki page once at https://github.com/{repo}/wiki first"
                ),
            ));
        }

        for old in list_wiki_md_files(&wiki_dir) {
            let _ = fs::remove_file(old);
        }
        for f in list_wiki_md_files(src_dir) {
            if let Some(name) = f.file_name() {
                fs::copy(&f, wiki_dir.join(name)).map_err(|e| (1, e.to_string()))?;
            }
        }

        let _ = Command::new("git")
            .args([
                "-C",
                wiki_dir.to_str().unwrap(),
                "config",
                "user.name",
                "github-actions[bot]",
            ])
            .output();
        let _ = Command::new("git")
            .args([
                "-C",
                wiki_dir.to_str().unwrap(),
                "config",
                "user.email",
                "41898282+github-actions[bot]@users.noreply.github.com",
            ])
            .output();

        let st = Command::new("git")
            .args(["-C", wiki_dir.to_str().unwrap(), "status", "--porcelain"])
            .output()
            .map_err(|e| (1, e.to_string()))?;
        if String::from_utf8_lossy(&st.stdout).trim().is_empty() {
            println!("sync-wiki: wiki-sync: up to date (no changes)");
            return Ok(());
        }

        let short = crate::git::git_stdout(repo_root, &["rev-parse", "--short", "HEAD"])
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "unknown".to_string());
        let add_out = Command::new("git")
            .args(["-C", wiki_dir.to_str().unwrap(), "add", "-A"])
            .output()
            .map_err(|e| (1, format!("sync-wiki: failed to run git add: {e}")))?;
        if !add_out.status.success() {
            return Err((1, "sync-wiki: git add failed".into()));
        }
        let commit_out = Command::new("git")
            .args([
                "-C",
                wiki_dir.to_str().unwrap(),
                "commit",
                "-q",
                "-m",
                &format!("docs(wiki): sync from {short}"),
            ])
            .output()
            .map_err(|e| (1, format!("sync-wiki: failed to run git commit: {e}")))?;
        if !commit_out.status.success() {
            return Err((1, "sync-wiki: git commit failed".into()));
        }
        let pushed = run_git_with_auth(
            !remote_url.is_empty(),
            &[
                "-C",
                wiki_dir.to_str().unwrap(),
                "push",
                "--quiet",
                "origin",
                "HEAD",
            ],
        )
        .unwrap_or(false);
        if !pushed {
            return Err((
                1,
                "sync-wiki: push failed (remote rejected or missing credentials)".into(),
            ));
        }
        println!("sync-wiki: wiki-sync: pushed docs to the {repo} wiki");
        Ok(())
    })();

    let _ = fs::remove_dir_all(&work);
    res
}

pub fn run_sync_wiki(root: &Path, args: &[String]) -> Result<(), (i32, String)> {
    let mut mode = "dry-run";
    let mut repo = std::env::var("GITHUB_REPOSITORY")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "TunedChaos/locaility".to_string());
    let mut source = "docs/wiki".to_string();
    let mut remote_url = String::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dry-run" => {
                mode = "dry-run";
                i += 1;
            }
            "--push" => {
                mode = "push";
                i += 1;
            }
            "--repo" => {
                let Some(v) = args.get(i + 1).filter(|s| !s.is_empty()) else {
                    return Err((2, "sync-wiki: missing value for --repo".into()));
                };
                repo = v.clone();
                i += 2;
            }
            "--source" => {
                let Some(v) = args.get(i + 1).filter(|s| !s.is_empty()) else {
                    return Err((2, "sync-wiki: missing value for --source".into()));
                };
                source = v.clone();
                i += 2;
            }
            "--remote-url" => {
                let Some(v) = args.get(i + 1).filter(|s| !s.is_empty()) else {
                    return Err((2, "sync-wiki: missing value for --remote-url".into()));
                };
                remote_url = v.clone();
                i += 2;
            }
            "-h" | "--help" => {
                println!("{}", usage());
                return Ok(());
            }
            other => {
                return Err((
                    2,
                    format!("sync-wiki: unknown argument: {other}\n{}", usage()),
                ));
            }
        }
    }

    if !repo.contains('/') {
        return Err((
            1,
            format!("sync-wiki: --repo must look like OWNER/REPO, got: {repo}"),
        ));
    }
    let src_dir = if Path::new(&source).is_absolute() {
        PathBuf::from(&source)
    } else {
        root.join(&source)
    };

    validate_all(root, &src_dir, &repo, mode)?;
    if mode == "push" {
        push_wiki(root, &src_dir, &repo, &remote_url)?;
    } else {
        println!("sync-wiki: dry run: no clone, commit or push performed");
    }
    Ok(())
}
