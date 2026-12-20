#!/usr/bin/env python3
# scripts/release-notes.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Print GitHub-style release notes for a tag.

Renders Markdown notes grouped by conventional-commit type, a headline
release title, and an Associated Issues section with clickable links and
optionally fetched issue titles. Python 3.9 standard library only; output
is deterministic with a single trailing newline.
"""

import argparse
import json
import os
import re
import subprocess
import sys
import urllib.error
import urllib.request
from typing import Dict, List, Optional, Tuple

ISSUE_RE = re.compile(r"(?<![\w&])#(\d+)")
ISSUE_URL_RE = re.compile(r"https?://github\.com/([^/\s]+/[^/\s]+)/issues/(\d+)")
TYPE_RE = re.compile(r"^(\w+)(\([^)]*\))?!?:")
VERSION_SUFFIX_RE = re.compile(r"\s*\(\d+\.\d+\.\d+\)$")
ISSUE_SUFFIX_RE = re.compile(r"\s*\((?:#\d+)(?:\s*,\s*#\d+)*\)$")
SKIP_SUBJECTS = ("chore(git): sync dev with main",)
SECTION_TITLES = (("feat", "### Features"), ("fix", "### Fixes"))
OTHER_TITLE = "### Other Changes"
ASSOCIATED_TITLE = "### Associated Issues"
MAX_COMMITS = 20
MAX_ISSUE_FETCHES = 50
GITHUB_API = "https://api.github.com"


def run_git(root: str, args: List[str]) -> str:
    """Run a git command and return stdout, or raise RuntimeError."""
    cmd = ["git", "-C", root] + args
    try:
        proc = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False)
    except OSError as exc:
        raise RuntimeError("failed to run git: " + str(exc))
    if proc.returncode != 0:
        err = proc.stderr.decode("utf-8", "replace").strip()
        raise RuntimeError("git " + " ".join(args) + " failed: " + err)
    return proc.stdout.decode("utf-8", "replace")


def detect_prev_tag(root: str, head: str) -> Optional[str]:
    """Return the most recent v*.*.* tag reachable from <head>^, or None."""
    try:
        out = run_git(root, ["describe", "--tags", "--match", "v[0-9]*.[0-9]*.[0-9]*", "--abbrev=0", head + "^"])
    except RuntimeError:
        return None
    tag = out.strip()
    return tag if tag else None


def range_args(prev: Optional[str], head: str) -> List[str]:
    """Range arguments for git log; capped at MAX_COMMITS without a prev tag."""
    if prev is not None:
        return [prev + ".." + head]
    return ["-n", str(MAX_COMMITS), head]


def collect_commits(root: str, head: str, prev: Optional[str]) -> List[Dict[str, str]]:
    """Return commits in git log order (newest first), filtered and deduped."""
    args = ["log", "--no-merges", "--format=%H%x1f%s%x1f%b%x1e"] + range_args(prev, head)
    raw = run_git(root, args)

    commits: List[Dict[str, str]] = []
    seen = set()
    for record in raw.split("\x1e"):
        record = record.strip("\n")
        if not record.strip():
            continue
        fields = record.split("\x1f")
        if len(fields) < 2:
            continue
        sha = fields[0].strip()
        subject = fields[1].strip()
        body = fields[2] if len(fields) > 2 else ""
        if not sha or not subject or subject.startswith(SKIP_SUBJECTS) or subject in seen:
            continue
        seen.add(subject)
        commits.append({"sha": sha, "subject": subject, "body": body})
    return commits


def extract_issues(subject: str, body: str, repo: Optional[str] = None) -> List[int]:
    """Return sorted unique issue numbers from #refs and full issue URLs.

    When repo is provided (OWNER/REPO), full issue URLs are only accepted
    when they point at that repository so upstream references are ignored.
    """
    want_repo = repo.lower() if repo else None
    found = set()
    for text in (subject, body):
        for match in ISSUE_RE.finditer(text):
            found.add(int(match.group(1)))
        for match in ISSUE_URL_RE.finditer(text):
            if want_repo is not None and match.group(1).lower() != want_repo:
                continue
            found.add(int(match.group(2)))
    return sorted(found)


def clean_headline(subject: str) -> str:
    """Strip redundant trailing version tags (" (0.6.35)") and issue refs
    (" (#37)", " (#35, #36)") from a subject, and replace em/en dashes with
    ASCII hyphens. Normal parenthetical text is left untouched.
    """
    headline = subject.replace("\u2014", "-").replace("\u2013", "-").strip()
    changed = True
    while changed:
        changed = False
        match = VERSION_SUFFIX_RE.search(headline)
        if match is not None:
            headline = headline[: match.start()].rstrip()
            changed = True
            continue
        match = ISSUE_SUFFIX_RE.search(headline)
        if match is not None:
            headline = headline[: match.start()].rstrip()
            changed = True
    return headline


def collect_merge_issues(
    root: str, head: str, prev: Optional[str], repo: Optional[str] = None
) -> List[int]:
    """Return sorted unique issue numbers referenced by merge commits.

    Merge commits (for example "Merge pull request #N") are excluded from
    collect_commits, so this inspects the same range to keep their
    references instead of dropping them.
    """
    args = ["log", "--merges", "--format=%s%x1f%b%x1e"] + range_args(prev, head)
    raw = run_git(root, args)
    found = set()
    for record in raw.split("\x1e"):
        record = record.strip("\n")
        if not record.strip():
            continue
        fields = record.split("\x1f")
        if not fields or not fields[0].strip():
            continue
        subject = fields[0].strip()
        body = fields[1] if len(fields) > 1 else ""
        found.update(extract_issues(subject, body, repo))
    return sorted(found)


def commit_type(subject: str) -> str:
    """Map a conventional-commit subject prefix to a section title."""
    match = TYPE_RE.match(subject)
    if match is None:
        return OTHER_TITLE
    for prefix, title in SECTION_TITLES:
        if match.group(1) == prefix:
            return title
    return OTHER_TITLE


def format_line(commit: Dict[str, str], repo: str, issue_titles: Optional[Dict[int, str]] = None) -> str:
    """Render one bullet: bold cleaned headline, linked SHA, inline issue links.

    issue_titles is accepted for compatibility but inline links stay concise
    because full titles appear in the Associated Issues section.
    """
    del issue_titles
    sha = commit["sha"]
    short = sha[:7]
    headline = clean_headline(commit["subject"])
    url = "https://github.com/" + repo + "/commit/" + sha
    line = "- **" + headline + "** ([" + short + "](" + url + "))"
    issues = extract_issues(commit["subject"], commit["body"], repo)
    if not issues:
        return line
    links = ["[#%d](https://github.com/%s/issues/%d)" % (n, repo, n) for n in issues]
    return line + " - " + ", ".join(links)


def group_sections(commits: List[Dict[str, str]]) -> List[Tuple[str, List[str]]]:
    """Group rendered lines by section title, in canonical order."""
    sections: Dict[str, List[str]] = {}
    for commit in commits:
        title = commit_type(commit["subject"])
        sections.setdefault(title, []).append(format_line(commit, commit["repo"]))
    ordered: List[Tuple[str, List[str]]] = []
    for prefix, title in SECTION_TITLES:
        del prefix
        if title in sections:
            ordered.append((title, sections.pop(title)))
    if OTHER_TITLE in sections:
        ordered.append((OTHER_TITLE, sections.pop(OTHER_TITLE)))
    for title in sorted(sections):
        ordered.append((title, sections.pop(title)))
    return ordered


def fetch_issue_titles(
    repo: str, issue_numbers: List[int], token: Optional[str] = None, timeout: float = 5.0
) -> Dict[int, str]:
    """Best-effort fetch of GitHub issue titles for the given numbers.

    Uses only the standard library. Reads a token from the argument or the
    GH_TOKEN/GITHUB_TOKEN environment variables, caps the fetch at 50 unique
    issues, and silently ignores any network, HTTP, or JSON error so the
    release notes never fail because of this step.
    """
    if token is None:
        token = os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN") or ""
    token = token.strip()
    headers = {
        "Accept": "application/vnd.github+json",
        "User-Agent": "locaility-release-notes",
    }
    if token:
        headers["Authorization"] = "Bearer " + token
    titles: Dict[int, str] = {}
    seen = set()
    for number in issue_numbers:
        number = int(number)
        if number in seen:
            continue
        seen.add(number)
        if len(seen) > MAX_ISSUE_FETCHES:
            break
        url = GITHUB_API + "/repos/" + repo + "/issues/" + str(number)
        request = urllib.request.Request(url, headers=headers)
        try:
            with urllib.request.urlopen(request, timeout=timeout) as response:
                payload = json.loads(response.read().decode("utf-8", "replace"))
        except (urllib.error.URLError, OSError, ValueError):
            continue
        if not isinstance(payload, dict):
            continue
        title = payload.get("title")
        if not isinstance(title, str):
            continue
        title = re.sub(r"\s+", " ", title).strip()
        title = title.replace("\u2014", "-").replace("\u2013", "-")
        if title:
            titles[number] = title
    return titles


def format_title(tag: str, commits: List[Dict[str, str]], max_len: int = 120) -> str:
    """Build a concise release title from the tag and a primary headline.

    Prefers the first Features headline, then Fixes, then the first commit.
    Truncates cleanly with "..." within max_len, preserving "(+N more)".
    """
    if not commits:
        return tag
    headline: Optional[str] = None
    for wanted in ("### Features", "### Fixes"):
        for commit in commits:
            if commit_type(commit["subject"]) == wanted:
                headline = clean_headline(commit["subject"])
                break
        if headline is not None:
            break
    if headline is None:
        headline = clean_headline(commits[0]["subject"])
    headline = headline.replace("\u2014", "-").replace("\u2013", "-").strip()
    suffix = ""
    if len(commits) > 1:
        suffix = " (+" + str(len(commits) - 1) + " more)"
    prefix = tag + ": "
    available = max_len - len(prefix) - len(suffix)
    if available < 1:
        available = 1
    if len(headline) > available:
        if available >= 4:
            headline = headline[: available - 3].rstrip() + "..."
        else:
            headline = headline[:available]
    return prefix + headline + suffix


def render(
    commits: List[Dict[str, str]], repo: str, tag: str, prev: Optional[str],
    extra_issues: Optional[List[int]] = None, issue_titles: Optional[Dict[int, str]] = None,
) -> str:
    """Build the full Markdown release notes."""
    lines = ["## What's Changed", ""]
    if not commits:
        lines.append("- No user-facing changes.")
        lines.append("")
    else:
        sections = group_sections(commits)
        chunks: List[str] = []
        for title, bullets in sections:
            block = [title, ""] + bullets + [""]
            chunks.append("\n".join(block))
        lines.append("\n".join(chunks).rstrip("\n"))
        lines.append("")
    all_issues = set()
    for commit in commits:
        all_issues.update(extract_issues(commit["subject"], commit["body"], repo))
    if extra_issues:
        all_issues.update(int(number) for number in extra_issues)
    if all_issues:
        titles = issue_titles if issue_titles else {}
        lines.append(ASSOCIATED_TITLE)
        lines.append("")
        for number in sorted(all_issues):
            link = "- [#%d](https://github.com/%s/issues/%d)" % (number, repo, number)
            title = titles.get(number)
            lines.append(link + (": " + title if title else ""))
        lines.append("")
    if prev is not None:
        lines.append("**Full Changelog**: https://github.com/" + repo + "/compare/" + prev + "..." + tag)
    else:
        lines.append("**Full Changelog**: https://github.com/" + repo + "/commits/" + tag)
    return "\n".join(lines) + "\n"


def parse_args(argv: Optional[List[str]]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Print GitHub release notes for a tag.")
    parser.add_argument("--repo", required=True, help="Repository in OWNER/REPO form.")
    parser.add_argument("--tag", required=True, help="Release tag being documented.")
    parser.add_argument("--head", default=None, help="Head revision (defaults to the tag).")
    parser.add_argument("--prev-tag", default=None, help="Previous tag; auto-detected if omitted.")
    parser.add_argument("--out", default=None, help="Write output to this file instead of stdout.")
    parser.add_argument("--title-out", default=None, help="Write the release title to this file.")
    parser.add_argument("--fetch-issues", action="store_true", help="Fetch GitHub issue titles for the Associated Issues section.")
    parser.add_argument("--root", default=None, help="Repository root (defaults to the scripts parent).")
    return parser.parse_args(argv)


def default_root() -> str:
    scripts_dir = os.path.dirname(os.path.abspath(__file__))
    return os.path.dirname(scripts_dir)


def main(argv: Optional[List[str]] = None) -> int:
    args = parse_args(argv)
    repo = args.repo.strip()
    if not repo:
        print("error: --repo must not be empty", file=sys.stderr)
        return 1
    tag = args.tag.strip()
    if not tag:
        print("error: --tag must not be empty", file=sys.stderr)
        return 1
    head = args.head.strip() if args.head else tag
    root = args.root if args.root else default_root()

    try:
        prev = args.prev_tag.strip() if args.prev_tag else detect_prev_tag(root, head)
        commits = collect_commits(root, head, prev or None)
    except RuntimeError as exc:
        print("error: " + str(exc), file=sys.stderr)
        return 1

    try:
        extra_issues = collect_merge_issues(root, head, prev or None, repo)
    except RuntimeError:
        extra_issues = []

    for commit in commits:
        commit["repo"] = repo

    issue_titles: Optional[Dict[int, str]] = None
    if args.fetch_issues:
        numbers = set(extra_issues)
        for commit in commits:
            numbers.update(extract_issues(commit["subject"], commit["body"], repo))
        issue_titles = fetch_issue_titles(repo, sorted(numbers))

    text = render(commits, repo, tag, prev or None, extra_issues=extra_issues, issue_titles=issue_titles)

    title = format_title(tag, commits)
    if args.title_out:
        try:
            with open(args.title_out, "w", encoding="utf-8", newline="\n") as handle:
                handle.write(title + "\n")
        except OSError as exc:
            print("error: could not write title: " + str(exc), file=sys.stderr)
            return 1

    if not args.out:
        sys.stdout.write(text)
        return 0
    try:
        with open(args.out, "w", encoding="utf-8", newline="\n") as handle:
            handle.write(text)
    except OSError as exc:
        print("error: could not write output: " + str(exc), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
