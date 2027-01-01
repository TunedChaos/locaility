#!/usr/bin/env bash
# scripts/install.sh
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Deterministic installer for LocAIlity on Linux and macOS.
#
# Downloads a release archive and SHA256SUMS, verifies the digest (fail-closed),
# installs locaility-gateway into a bin directory, and creates the six relative
# multi-call symlinks (locaility, locaility-node, llm-use, llm-ask, llm-find,
# locaility-mcp).
#
# Usage:
#   scripts/install.sh [options]
#
# Options:
#   --version X.Y.Z   Install a specific release (leading v is optional).
#                     Defaults to "latest", or $LOCAILITY_RELEASE_VERSION.
#   --bin-dir DIR     Install directory. Default: $HOME/.local/bin
#   --from-source     Build from a local checkout, or clone and build via
#                     cargo build --release --locked.
#   --repo OWNER/REPO GitHub repository. Default: TunedChaos/locaility
#   --dry-run         Print the plan and exit without changing anything.
#   --yes, -y         Skip the confirmation prompt.
#   --no-verify       Skip SHA256 verification (never the default).
#   -h, --help        Show this help text.
#
# Environment:
#   LOCAILITY_RELEASE_VERSION  Version used when --version is not passed.
#   LOCAILITY_RELEASE_BASE_URL Base URL for release assets (for mirrors or CI).
#   LOCAILITY_ARCHIVE_DIR      Local directory containing the release archive
#                              and SHA256SUMS (offline install and CI testing).

set -eu
if (set -o pipefail 2>/dev/null); then
  set -o pipefail
fi

PROGRAM="locaility-gateway"
ARCHIVE_BINARY="locaility-gateway"
DEFAULT_REPO="TunedChaos/locaility"
DEFAULT_VERSION="latest"
CHECKSUMS_FILE="SHA256SUMS"
MULTI_CALL_LINKS="locaility locaility-node llm-use llm-ask llm-find locaility-mcp"

REPO="$DEFAULT_REPO"
VERSION="${LOCAILITY_RELEASE_VERSION:-$DEFAULT_VERSION}"
BIN_DIR="${HOME%/}/.local/bin"
FROM_SOURCE=0
DRY_RUN=0
ASSUME_YES=0
NO_VERIFY=0
TMP_DIR=""
TARGET_TRIPLE=""
ARCHIVE_NAME=""
SOURCE_BINARY=""
SOURCE_LABEL=""

info() { printf '%s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
die() {
  printf 'error: %s\n' "$*" >&2
  cleanup
  exit 1
}

cleanup() {
  if [ -n "$TMP_DIR" ] && [ -d "$TMP_DIR" ]; then
    rm -rf "$TMP_DIR"
    TMP_DIR=""
  fi
}

trap cleanup EXIT HUP INT TERM

usage() {
  sed -n '2,/^$/p' "$0" | sed 's/^# \{0,1\}//'
}

parse_args() {
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --version)
        [ "$#" -ge 2 ] || die "--version needs a value, for example --version 0.7.2"
        VERSION="$2"
        shift 2
        ;;
      --version=*)
        VERSION="${1#--version=}"
        shift
        ;;
      --bin-dir)
        [ "$#" -ge 2 ] || die "--bin-dir needs a value"
        BIN_DIR="$2"
        shift 2
        ;;
      --bin-dir=*)
        BIN_DIR="${1#--bin-dir=}"
        shift
        ;;
      --repo)
        [ "$#" -ge 2 ] || die "--repo needs a value, for example --repo owner/repo"
        REPO="$2"
        shift 2
        ;;
      --repo=*)
        REPO="${1#--repo=}"
        shift
        ;;
      --from-source) FROM_SOURCE=1; shift ;;
      --dry-run)     DRY_RUN=1; shift ;;
      --yes|-y)      ASSUME_YES=1; shift ;;
      --no-verify)   NO_VERIFY=1; shift ;;
      -h|--help)     usage; exit 0 ;;
      *)             die "unknown option: $1 (try --help)" ;;
    esac
  done

  case "$REPO" in
    */*) ;;
    *) die "--repo must look like OWNER/REPO, got: $REPO" ;;
  esac

  case "$BIN_DIR" in
    "~"|"~/"*) BIN_DIR="${HOME%/}/${BIN_DIR#\~}" ;;
  esac
  case "$BIN_DIR" in
    /*) ;;
    *) BIN_DIR="$PWD/$BIN_DIR" ;;
  esac

  if [ "$NO_VERIFY" -eq 1 ]; then
    warn "--no-verify disables SHA256 verification of downloaded assets."
  fi
}

strip_v() { printf '%s' "${1#v}"; }

resolve_latest_version() {
  local api="https://api.github.com/repos/${REPO}/releases/latest"
  local tag=""
  if command -v curl >/dev/null 2>&1; then
    tag="$(curl -fsSL --proto '=https' --tlsv1.2 \
      -H 'Accept: application/vnd.github+json' \
      -H 'User-Agent: locaility-installer' \
      "$api" 2>/dev/null \
      | tr ',' '\n' \
      | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
      | head -n 1)"
  elif command -v wget >/dev/null 2>&1; then
    tag="$(wget -qO- --header='Accept: application/vnd.github+json' "$api" 2>/dev/null \
      | tr ',' '\n' \
      | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
      | head -n 1)"
  else
    return 1
  fi
  [ -n "$tag" ] || return 1
  strip_v "$tag"
}

detect_target() {
  local os arch
  os="$(uname -s 2>/dev/null || printf 'unknown')"
  arch="$(uname -m 2>/dev/null || printf 'unknown')"

  case "$arch" in
    x86_64|amd64)  arch="x86_64" ;;
    aarch64|arm64) arch="aarch64" ;;
    *)
      cat >&2 <<EOF
error: unsupported CPU architecture: $arch

LocAIlity ships prebuilt binaries for x86_64 and aarch64 only.
Build from source instead:

  $0 --from-source
EOF
      exit 1
      ;;
  esac

  case "$os" in
    Linux)
      TARGET_TRIPLE="${arch}-unknown-linux-gnu"
      ;;
    Darwin)
      if [ "$arch" != "aarch64" ]; then
        cat >&2 <<EOF
error: unsupported platform: macOS on ${arch}

LocAIlity ships prebuilt macOS binaries for Apple Silicon (arm64) only.
Build from source instead:

  $0 --from-source
EOF
        exit 1
      fi
      TARGET_TRIPLE="${arch}-apple-darwin"
      ;;
    *)
      cat >&2 <<EOF
error: unsupported operating system: $os

This installer supports Linux and macOS.
On Windows use scripts/install.ps1 instead.
EOF
      exit 1
      ;;
  esac

  ARCHIVE_NAME="locaility-v${VERSION}-${TARGET_TRIPLE}.tar.gz"
}

is_locaility_checkout() {
  [ -f "$1/VERSION" ] && [ -f "$1/rules/local-first.md" ] && {
    [ -f "$1/Cargo.toml" ] || [ -f "$1/gateway/Cargo.toml" ]
  }
}

find_local_checkout() {
  local dir=""
  dir="$(CDPATH='' cd -- "$(dirname -- "$0")/.." 2>/dev/null && pwd)" || dir=""
  if [ -n "$dir" ] && is_locaility_checkout "$dir"; then
    printf '%s' "$dir"
    return 0
  fi
  if is_locaility_checkout "$PWD"; then
    printf '%s' "$PWD"
    return 0
  fi
  return 1
}

build_from_source() {
  command -v cargo >/dev/null 2>&1 || die "cargo not found in PATH. Install Rust from https://rustup.rs and retry."

  local checkout=""
  checkout="$(find_local_checkout || true)"

  if [ -z "$checkout" ]; then
    command -v git >/dev/null 2>&1 || die "no local checkout found and git is not available"
    info "No local checkout found; cloning ${REPO} ..."
    TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/locaility-src.XXXXXX")"
    checkout="$TMP_DIR/locaility"
    if [ "$DRY_RUN" -eq 1 ]; then
      printf '[dry-run] git clone --depth 1 https://github.com/%s.git %s\n' "$REPO" "$checkout"
    else
      git clone --depth 1 "https://github.com/${REPO}.git" "$checkout" || die "git clone failed"
      if [ "$VERSION" != "$DEFAULT_VERSION" ]; then
        local clean_ver
        clean_ver="$(strip_v "$VERSION")"
        git -C "$checkout" fetch --depth 1 origin "refs/tags/v${clean_ver}:refs/tags/v${clean_ver}" || \
          warn "could not fetch tag v${clean_ver}; building default branch"
        git -C "$checkout" checkout "v${clean_ver}" 2>/dev/null || \
          warn "could not check out v${clean_ver}; building default branch"
      fi
    fi
  else
    info "Building from local checkout at $checkout"
  fi

  local crate_dir="$checkout"
  if [ ! -f "$crate_dir/Cargo.toml" ]; then
    crate_dir="$checkout/gateway"
  fi
  local jobs=2
  if command -v nproc >/dev/null 2>&1; then
    jobs="$(nproc | awk '{ n = int($1 / 2); if (n < 1) n = 1; if (n > 8) n = 8; print n }')"
  elif command -v sysctl >/dev/null 2>&1; then
    jobs="$(sysctl -n hw.ncpu 2>/dev/null | awk '{ n = int($1 / 2); if (n < 1) n = 1; if (n > 8) n = 8; print n }')"
  fi

  info "Running: cargo build --release --locked -j $jobs (in $crate_dir)"
  if [ "$DRY_RUN" -eq 1 ]; then
    printf '[dry-run] (cd %s && cargo build --release --locked -j %s)\n' "$crate_dir" "$jobs"
    SOURCE_BINARY="$crate_dir/target/release/$PROGRAM"
    SOURCE_LABEL="source build of ${REPO}"
    return 0
  fi

  [ -f "$crate_dir/Cargo.toml" ] || die "no Cargo.toml in $crate_dir"
  if command -v nice >/dev/null 2>&1; then
    (cd "$crate_dir" && nice -n 19 cargo build --release --locked -j "$jobs") || die "cargo build failed"
  else
    (cd "$crate_dir" && cargo build --release --locked -j "$jobs") || die "cargo build failed"
  fi

  SOURCE_BINARY="$crate_dir/target/release/$PROGRAM"
  [ -f "$SOURCE_BINARY" ] || die "cargo build finished but $SOURCE_BINARY is missing"
  SOURCE_LABEL="source build of ${REPO}"
}

fetch_asset() {
  # $1 = filename, $2 = local destination path
  local name="$1" dest="$2"
  if [ -n "${LOCAILITY_ARCHIVE_DIR:-}" ]; then
    local local_src="${LOCAILITY_ARCHIVE_DIR%/}/$name"
    [ -f "$local_src" ] || die "local archive file missing: $local_src"
    cp "$local_src" "$dest"
    return 0
  fi

  local base_url url
  if [ -n "${LOCAILITY_RELEASE_BASE_URL:-}" ]; then
    base_url="${LOCAILITY_RELEASE_BASE_URL%/}"
  else
    base_url="https://github.com/${REPO}/releases/download/v${VERSION}"
  fi
  url="${base_url}/${name}"

  case "$url" in
    file://*)
      local path="${url#file://}"
      [ -f "$path" ] || die "local asset missing: $path"
      cp "$path" "$dest"
      return 0
      ;;
  esac

  if command -v curl >/dev/null 2>&1; then
    case "$url" in
      https://*)
        curl -fSL --retry 3 --proto '=https' --tlsv1.2 -o "$dest" "$url" || \
          die "could not download $url"
        ;;
      *)
        curl -fSL --retry 3 -o "$dest" "$url" || \
          die "could not download $url"
        ;;
    esac
  elif command -v wget >/dev/null 2>&1; then
    wget -q -O "$dest" "$url" || die "could not download $url"
  else
    die "neither curl nor wget is available; cannot download $url"
  fi
}

sha256_of() {
  local file="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file" | awk '{print tolower($1); exit}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$file" | awk '{print tolower($1); exit}'
  else
    return 1
  fi
}

verify_checksum() {
  local archive="$1" checksums="$2"
  command -v sha256sum >/dev/null 2>&1 || command -v shasum >/dev/null 2>&1 || \
    die "no sha256sum or shasum found; refusing to install unverified binaries (install coreutils or pass --no-verify)"

  local name expected actual
  name="$(basename "$archive")"
  expected="$(awk -v f="$name" '
    {
      sub(/\r$/, "")
      n = $2
      sub(/^\*/, "", n)
      sub(/^\.\//, "", n)
      if (n == f) { print tolower($1); exit }
    }' "$checksums")"

  [ -n "$expected" ] || die "no $CHECKSUMS_FILE entry for $name; refusing to install unverified binaries"
  actual="$(sha256_of "$archive")" || die "could not compute SHA256 digest for $name"

  if [ "$expected" != "$actual" ]; then
    die "SHA256 mismatch for $name
  expected: $expected
  actual:   $actual
Nothing was installed."
  fi
  info "SHA256 verified: $name"
}

install_binary() {
  local src="$1"
  if [ "$DRY_RUN" -eq 1 ]; then
    printf '[dry-run] mkdir -p %s\n' "$BIN_DIR"
    printf '[dry-run] install -m 0755 %s %s/%s\n' "$src" "$BIN_DIR" "$PROGRAM"
    return 0
  fi
  mkdir -p "$BIN_DIR"
  local staging="$BIN_DIR/.${PROGRAM}.new.$$"
  if install -m 0755 "$src" "$staging" 2>/dev/null; then
    :
  else
    cp "$src" "$staging"
    chmod 0755 "$staging"
  fi
  mv -f "$staging" "$BIN_DIR/$PROGRAM"
}

create_links() {
  local name target tmp
  for name in $MULTI_CALL_LINKS; do
    target="$BIN_DIR/$name"
    if [ "$DRY_RUN" -eq 1 ]; then
      printf '[dry-run] ln -s %s %s\n' "$PROGRAM" "$target"
      continue
    fi
    tmp="$target.new.$$"
    rm -f "$tmp"
    ln -s "$PROGRAM" "$tmp"
    mv -f "$tmp" "$target"
    info "linked $name -> $PROGRAM"
  done
}

path_hint() {
  case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *)
      warn "$BIN_DIR is not in your PATH."
      printf 'Add this to your shell profile:\n  export PATH="%s:$PATH"\n' "$BIN_DIR"
      ;;
  esac
}

main() {
  parse_args "$@"

  if [ "$FROM_SOURCE" -eq 0 ]; then
    if [ "$VERSION" = "$DEFAULT_VERSION" ]; then
      if [ -n "${LOCAILITY_ARCHIVE_DIR:-}" ]; then
        die "pass --version X.Y.Z when installing from LOCAILITY_ARCHIVE_DIR"
      fi
      info "Resolving latest release of ${REPO} ..."
      local resolved=""
      resolved="$(resolve_latest_version || true)"
      if [ -n "$resolved" ]; then
        VERSION="$resolved"
        info "Latest release: v$VERSION"
      elif [ "$DRY_RUN" -eq 1 ]; then
        warn "could not resolve latest release; using literal 'latest' for dry-run"
      else
        die "could not resolve latest release from https://api.github.com/repos/${REPO}/releases/latest
Pass --version X.Y.Z, set LOCAILITY_RELEASE_VERSION, or use --from-source."
      fi
    fi
    VERSION="$(strip_v "$VERSION")"
    [ -n "$VERSION" ] || die "empty version"
    detect_target
  fi

  local upgrade=0
  if [ -x "$BIN_DIR/$PROGRAM" ]; then
    upgrade=1
  fi

  if [ "$ASSUME_YES" -eq 0 ] && [ "$DRY_RUN" -eq 0 ] && [ -t 0 ]; then
    printf 'Install LocAIlity v%s into %s? [y/N] ' "$VERSION" "$BIN_DIR"
    local answer=""
    read -r answer || answer=""
    case "$answer" in
      y|Y|yes|YES) ;;
      *) info "Aborted."; exit 0 ;;
    esac
  fi

  info "LocAIlity installer"
  info "  repository: $REPO"
  info "  version:    v$VERSION"
  if [ "$FROM_SOURCE" -eq 1 ]; then
    build_from_source
    info "  mode:       $SOURCE_LABEL"
  else
    info "  target:     $TARGET_TRIPLE"
    info "  archive:    $ARCHIVE_NAME"
  fi
  info "  bin dir:    $BIN_DIR"
  if [ "$upgrade" -eq 1 ]; then
    info "  action:     upgrade over existing install"
  else
    info "  action:     fresh install"
  fi

  if [ "$FROM_SOURCE" -eq 0 ]; then
    if [ "$DRY_RUN" -eq 1 ]; then
      printf '[dry-run] fetch %s\n' "$ARCHIVE_NAME"
      printf '[dry-run] fetch %s\n' "$CHECKSUMS_FILE"
      if [ "$NO_VERIFY" -eq 0 ]; then
        printf '[dry-run] verify SHA256 of %s against %s\n' "$ARCHIVE_NAME" "$CHECKSUMS_FILE"
      fi
      printf '[dry-run] extract %s\n' "$ARCHIVE_BINARY"
      SOURCE_BINARY="<extracted>/$ARCHIVE_BINARY"
    else
      TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/locaility-install.XXXXXX")"
      local archive_path="$TMP_DIR/$ARCHIVE_NAME"
      local checksums_path="$TMP_DIR/$CHECKSUMS_FILE"

      info "Fetching $ARCHIVE_NAME ..."
      fetch_asset "$ARCHIVE_NAME" "$archive_path"
      if [ "$NO_VERIFY" -eq 0 ]; then
        info "Fetching $CHECKSUMS_FILE ..."
        fetch_asset "$CHECKSUMS_FILE" "$checksums_path"
        verify_checksum "$archive_path" "$checksums_path"
      else
        warn "skipping SHA256 verification because --no-verify was passed"
      fi

      info "Extracting $ARCHIVE_BINARY ..."
      tar -xzf "$archive_path" -C "$TMP_DIR" || \
        die "could not extract $ARCHIVE_NAME"
      [ -f "$TMP_DIR/$ARCHIVE_BINARY" ] || die "$ARCHIVE_BINARY not found at archive root"
      chmod 0755 "$TMP_DIR/$ARCHIVE_BINARY"
      SOURCE_BINARY="$TMP_DIR/$ARCHIVE_BINARY"
      if [ "$DRY_RUN" -eq 0 ] && [ -n "${HOME:-}" ]; then
        local lic_dir="${LOCAILITY_STATE:-${XDG_STATE_HOME:-$HOME/.local/state}/locaility}/licenses"
        for doc in LICENSE LICENSE-APACHE NOTICE ATTRIBUTIONS.md DISCLAIMER.md THIRD_PARTY_NOTICES.md; do
          if [ -f "$TMP_DIR/$doc" ]; then
            mkdir -p "$lic_dir"
            cp "$TMP_DIR/$doc" "$lic_dir/$doc"
            chmod 0644 "$lic_dir/$doc" 2>/dev/null || true
          fi
        done
      fi
    fi
  fi

  install_binary "$SOURCE_BINARY"
  create_links
  path_hint

  if [ "$DRY_RUN" -eq 0 ] && [ -x "$BIN_DIR/$PROGRAM" ]; then
    local installed_version
    installed_version="$("$BIN_DIR/$PROGRAM" --version 2>/dev/null || printf 'unknown')"
    info "Installed: $installed_version"
  fi

  if [ "$upgrade" -eq 1 ]; then
    info "Next step: run 'locaility update' to refresh config and rules."
  else
    info "Next step: run 'locaility install' (primary device) or 'locaility install --role worker' (dedicated worker node)."
  fi
}

main "$@"
