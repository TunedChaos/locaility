#!/usr/bin/env bash
# scripts/sync-wiki.sh
# SPDX-License-Identifier: AGPL-3.0-or-later
# Validate docs/wiki/ and optionally sync it to the GitHub Wiki repository.
# Pure bash plus git/grep/sed/find: no Python, no extra tooling.
set -euo pipefail

MODE="dry-run"
REPO="${GITHUB_REPOSITORY:-flyingmongoose/locaility}"
SOURCE="docs/wiki"
REMOTE_URL=""
ERRORS=0

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

die() { printf 'sync-wiki: %s\n' "$*" >&2; exit 1; }
err() { printf 'sync-wiki: ERROR: %s\n' "$*" >&2; ERRORS=$((ERRORS + 1)); }
info() { printf 'sync-wiki: %s\n' "$*"; }

usage() {
  cat <<'USAGE'
Usage: scripts/sync-wiki.sh [options]

  --dry-run          Validate only (default); never clones or pushes.
  --push             Validate, clone the wiki repo, sync *.md, commit and push.
  --repo OWNER/REPO  Repo used to build the wiki URL (default: $GITHUB_REPOSITORY
                     or flyingmongoose/locaility).
  --source DIR       Wiki source directory (default: docs/wiki).
  --remote-url URL   Explicit wiki git URL; overrides tokens and --repo.
  -h, --help         Show this help.
USAGE
}

need_value() {
  if [ "$#" -lt 2 ] || [ -z "${2:-}" ]; then
    printf 'sync-wiki: missing value for %s\n' "$1" >&2
    exit 2
  fi
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --dry-run) MODE="dry-run" ;;
    --push) MODE="push" ;;
    --repo) need_value "$@"; REPO="$2"; shift ;;
    --source) need_value "$@"; SOURCE="$2"; shift ;;
    --remote-url) need_value "$@"; REMOTE_URL="$2"; shift ;;
    -h|--help) usage; exit 0 ;;
    *)
      printf 'sync-wiki: unknown argument: %s\n' "$1" >&2
      usage >&2
      exit 2
      ;;
  esac
  shift
done

case "$REPO" in
  */*) : ;;
  *) die "--repo must look like OWNER/REPO, got: $REPO" ;;
esac

case "$SOURCE" in
  /*) SRC_DIR="$SOURCE" ;;
  *) SRC_DIR="$REPO_ROOT/$SOURCE" ;;
esac

re_escape() {
  local s="$1" out="" i c
  for ((i = 0; i < ${#s}; i++)); do
    c="${s:i:1}"
    case "$c" in
      '.'|'['|']'|'*'|'+'|'?'|'^'|'$'|'('|')'|'{'|'}'|'|'|'\') out="$out\\$c" ;;
      *) out="$out$c" ;;
    esac
  done
  printf '%s' "$out"
}

# ---------- validation ----------

validate_source() {
  [ -d "$SRC_DIR" ] || { err "source directory not found: $SRC_DIR"; return 1; }
  local missing=""
  for f in Home.md _Sidebar.md _Footer.md; do
    [ -f "$SRC_DIR/$f" ] || missing="$missing $f"
  done
  [ -z "$missing" ] && return 0
  err "missing required wiki page(s):$missing"
  return 1
}

validate_sidebar() {
  local sidebar="$SRC_DIR/_Sidebar.md"
  [ -f "$sidebar" ] || return 0
  local f page re
  for f in "$SRC_DIR"/*.md; do
    [ -f "$f" ] || continue
    page="${f##*/}"
    case "$page" in _*|_Sidebar.md) continue ;; esac
    page="${page%.md}"
    re="$(re_escape "$page")"
    if ! grep -qE "\[\[[^]]*\|$re\]\]|\[\[$re\]\]|\($re(\.md)?\)" "$sidebar"; then
      err "page $page.md is not referenced in _Sidebar.md"
    fi
  done
}

strip_code_fences() {
  awk '
    /^```/ { in_fence = !in_fence; next }
    !in_fence { print }
  ' "$1"
}

validate_links() {
  local f target link file rel
  for f in "$SRC_DIR"/*.md; do
    [ -f "$f" ] || continue
    rel="${f#"$SRC_DIR"/}"
    # Skip fenced code blocks (e.g. TOML [[webhooks]]) and scan one link per line.
    while IFS= read -r link; do
      [ -n "$link" ] || continue
      target="${link#\[\[}"
      target="${target%\]\]}"
      case "$target" in *'|'*) target="${target##*|}" ;; esac
      target="${target%%#*}"
      [ -n "$target" ] || { err "empty wiki link in $rel"; continue; }
      file="$SRC_DIR/$target.md"
      [ -f "$file" ] || err "$rel: broken wiki link $link (expected $target.md)"
    done < <(strip_code_fences "$f" | grep -oE '\[\[[^]]+\]\]' || true)
  done
}

validate_repo_links() {
  local repo_re link rel path f
  repo_re="$(re_escape "$REPO")"
  for f in "$SRC_DIR"/*.md; do
    [ -f "$f" ] || continue
    rel="${f#"$SRC_DIR"/}"
    while IFS= read -r link; do
      [ -n "$link" ] || continue
      path="${link#https://github.com/${REPO}/}"
      path="${path#blob/}"
      path="${path#tree/}"
      path="${path#main/}"
      path="${path%%\#*}"
      path="${path%%\?*}"
      path="${path%%[.,;:]}"
      [ -n "$path" ] || { err "$rel: repo link without a path: $link"; continue; }
      [ -e "$REPO_ROOT/$path" ] || err "$rel: broken repo link to $path"
    done < <(strip_code_fences "$f" | grep -oE "https://github\.com/${repo_re}/(blob|tree)/main/[^)>\`\"' ]+" || true)
  done
}

validate_dashes() {
  local em en f hits
  em="$(printf '\342\200\224')"
  en="$(printf '\342\200\223')"
  for f in "$SRC_DIR"/*.md; do
    [ -f "$f" ] || continue
    hits="$(LC_ALL=C grep -nF -e "$em" -e "$en" "$f" || true)"
    [ -z "$hits" ] || err "em or en dash in ${f#"$SRC_DIR"/}:
$hits"
  done
}

validate_all() {
  info "validating $SRC_DIR (mode: $MODE)"
  validate_source || true
  validate_sidebar
  validate_links
  validate_repo_links
  validate_dashes
  if [ "$ERRORS" -gt 0 ]; then
    die "validation failed with $ERRORS error(s); nothing was pushed"
  fi
  info "validation passed"
}

# ---------- push ----------

SYNC_WORK_DIR=""
cleanup_work_dir() {
  if [ -n "${SYNC_WORK_DIR:-}" ] && [ -d "$SYNC_WORK_DIR" ]; then
    rm -rf "$SYNC_WORK_DIR"
  fi
}

resolve_wiki_url() {
  if [ -n "$REMOTE_URL" ]; then
    printf '%s' "$REMOTE_URL"
    return 0
  fi
  printf 'https://github.com/%s.wiki.git' "$REPO"
}

git_with_auth() {
  local token="${GH_TOKEN:-${GITHUB_TOKEN:-}}"
  if [ -z "$REMOTE_URL" ] && [ -n "$token" ]; then
    local auth_b64
    auth_b64="$(printf 'x-access-token:%s' "$token" | base64 | tr -d '\r\n')"
    git -c "http.https://github.com/.extraheader=AUTHORIZATION: basic ${auth_b64}" "$@"
  else
    git "$@"
  fi
}

push_wiki() {
  local wiki_dir url short
  SYNC_WORK_DIR="$(mktemp -d)"
  trap cleanup_work_dir EXIT INT TERM
  wiki_dir="$SYNC_WORK_DIR/wiki"
  url="$(resolve_wiki_url)"

  if ! git_with_auth clone --quiet --depth 1 "$url" "$wiki_dir" 2>/dev/null; then
    die "clone failed for $REPO; GitHub creates the wiki git repository only after the first page is saved once at https://github.com/$REPO/wiki (create it, then re-run)"
  fi

  # drop stale top-level markdown only; .git is never matched
  find "$wiki_dir" -mindepth 1 -maxdepth 1 -type f -name '*.md' -delete

  local f
  for f in "$SRC_DIR"/*.md; do
    [ -f "$f" ] || continue
    cp "$f" "$wiki_dir/"
  done

  if ! git -C "$wiki_dir" config --get user.name >/dev/null 2>&1; then
    git -C "$wiki_dir" config user.name "github-actions[bot]"
  fi
  if ! git -C "$wiki_dir" config --get user.email >/dev/null 2>&1; then
    git -C "$wiki_dir" config user.email "41898282+github-actions[bot]@users.noreply.github.com"
  fi

  if [ -z "$(git -C "$wiki_dir" status --porcelain)" ]; then
    info "wiki-sync: up to date (no changes)"
    return 0
  fi

  short="$(git -C "$REPO_ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)"
  git -C "$wiki_dir" add -A
  git -C "$wiki_dir" commit -q -m "docs(wiki): sync from $short"
  git_with_auth -C "$wiki_dir" push --quiet origin HEAD \
    || die "push failed (remote rejected or missing credentials)"
  info "wiki-sync: pushed docs to the $REPO wiki"
}

# ---------- main ----------

validate_all

if [ "$MODE" = "push" ]; then
  push_wiki
else
  info "dry run: no clone, commit or push performed"
fi
