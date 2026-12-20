#!/usr/bin/env python3
# scripts/release-notes.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Print GitHub-style release notes for a tag.

This script inspects the git history between a previous tag (or the last
20 commits when no previous tag can be detected) and a target revision,
then renders Markdown release notes grouped by conventional-commit type.

Only the Python 3.9 standard library is used. Output is deterministic and
ends with a single trailing newline.
"""

import argparse
import re
import subprocess
import sys
from typing import Dict, List, Optional, Tuple

ISSUE_RE = re.compile(r"(?<![\w&])#(\d+)")
TYPE_RE = re.compile(r"^(\w+)(\([^)]*\))?!?:")
SKIP_SUBJECTS = ("chore(git): sync dev with main",)
SECTION_TITLES = (("feat", "### Features"), ("fix", "### Fixes"))
OTHER_TITLE = "### Other Changes"
MAX_COMMITS = 20


def run_git(root: str, args: List[str]) -> str:
    """Run a git command and return stdout, or raise RuntimeError."""
    cmd = ["git", "-C", root] + args
    try:
        proc = subprocess.run(
            cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
    except OSError as exc:
        raise RuntimeError("failed to run git: " + str(exc))
    if proc.returncode != 0:
        err = proc.stderr.decode("utf-8", "replace").strip()
        raise RuntimeError("git " + " ".join(args) + " failed: " + err)
    return proc.stdout.decode("utf-8", "replace")


def detect_prev_tag(root: str, head: str) -> Optional[str]:
    """Return the most recent v*.*.* tag reachable from <head>^, or None."""
    try:
        out = run_git(
            root,
            ["describe", "--tags", "--match", "v[0-9]*.[0-9]*.[0-9]*", "--abbrev=0", head + "^"],
        )
    except RuntimeError:
        return None
    tag = out.strip()
    if not tag:
        return None
    return tag


def collect_commits(root: str, head: str, prev: Optional[str]) -> List[Dict[str, str]]:
    """Return commits in git log order (newest first), filtered and deduped."""
    fmt = "--format=%H%x1f%s%x1f%b%x1e"
    args = ["log", "--no-merges", fmt]
    if prev is not None:
        args.append(prev + ".." + head)
    else:
        args.extend(["-n", str(MAX_COMMITS), head])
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
        if not sha or not subject:
            continue
        if subject.startswith(SKIP_SUBJECTS):
            continue
        if subject in seen:
            continue
        seen.add(subject)
        commits.append({"sha": sha, "subject": subject, "body": body})
    return commits


def extract_issues(subject: str, body: str) -> List[int]:
    """Return sorted unique issue numbers found in subject and body."""
    found = set()
    for match in ISSUE_RE.finditer(subject):
        found.add(int(match.group(1)))
    for match in ISSUE_RE.finditer(body):
        found.add(int(match.group(1)))
    return sorted(found)


def commit_type(subject: str) -> str:
    """Map a conventional-commit subject prefix to a section title."""
    match = TYPE_RE.match(subject)
    if match is None:
        return OTHER_TITLE
    kind = match.group(1)
    for prefix, title in SECTION_TITLES:
        if kind == prefix:
            return title
    return OTHER_TITLE


def format_line(commit: Dict[str, str], repo: str) -> str:
    """Render a single bullet line for one commit."""
    sha = commit["sha"]
    short = sha[:7]
    subject = commit["subject"]
    url = "https://github.com/" + repo + "/commit/" + sha
    line = "- " + subject + " ([" + short + "](" + url + "))"
    issues = extract_issues(subject, commit["body"])
    if not issues:
        return line
    links = []
    for number in issues:
        links.append("[#" + str(number) + "](https://github.com/" + repo + "/issues/" + str(number) + ")")
    line = line + " - " + ", ".join(links)
    return line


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


def render(commits: List[Dict[str, str]], repo: str, tag: str, prev: Optional[str]) -> str:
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
    parser.add_argument("--root", default=None, help="Repository root (defaults to the scripts parent).")
    return parser.parse_args(argv)


def default_root() -> str:
    import os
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

    for commit in commits:
        commit["repo"] = repo
    text = render(commits, repo, tag, prev or None)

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
