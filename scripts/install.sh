#!/bin/sh
# scripts/install.sh
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Deterministic POSIX /bin/sh bootstrap installer for LocAIlity on Linux and macOS.
#
# Downloads a release archive and SHA256SUMS, verifies the digest fail-closed
# before execution, and delegates binary installation, multi-call symlinks, and
# license notice staging to `locaility-gateway kit install --bin-only`.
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

PROGRAM="locaility-gateway"
ARCHIVE_BINARY="locaility-gateway"
DEFAULT_REPO="TunedChaos/locaility"
DEFAULT_VERSION="latest"
CHECKSUMS_FILE="SHA256SUMS"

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
STAGE_LIC_DIR=""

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
  rl_api="https://api.github.com/repos/${REPO}/releases/latest"
  rl_tag=""
  if command -v curl >/dev/null 2>&1; then
    rl_tag="$(curl -fsSL --proto '=https' --tlsv1.2 \
      -H 'Accept: application/vnd.github+json' \
      -H 'User-Agent: locaility-installer' \
      "$rl_api" 2>/dev/null \
      | tr ',' '\n' \
      | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
      | head -n 1)"
  elif command -v wget >/dev/null 2>&1; then
    rl_tag="$(wget -qO- --header='Accept: application/vnd.github+json' "$rl_api" 2>/dev/null \
      | tr ',' '\n' \
      | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
      | head -n 1)"
  else
    return 1
  fi
  [ -n "$rl_tag" ] || return 1
  strip_v "$rl_tag"
}

detect_target() {
  dt_os="$(uname -s 2>/dev/null || printf 'unknown')"
  dt_arch="$(uname -m 2>/dev/null || printf 'unknown')"

  case "$dt_arch" in
    x86_64|amd64)  dt_arch="x86_64" ;;
    aarch64|arm64) dt_arch="aarch64" ;;
    *)
      cat >&2 <<EOF
error: unsupported CPU architecture: $dt_arch

LocAIlity ships prebuilt binaries for x86_64 and aarch64 only.
Build from source instead:

  $0 --from-source
EOF
      exit 1
      ;;
  esac

  case "$dt_os" in
    Linux)
      TARGET_TRIPLE="${dt_arch}-unknown-linux-gnu"
      ;;
    Darwin)
      if [ "$dt_arch" != "aarch64" ]; then
        cat >&2 <<EOF
error: unsupported platform: macOS on ${dt_arch}

LocAIlity ships prebuilt macOS binaries for Apple Silicon (arm64) only.
Build from source instead:

  $0 --from-source
EOF
        exit 1
      fi
      TARGET_TRIPLE="${dt_arch}-apple-darwin"
      ;;
    *)
      cat >&2 <<EOF
error: unsupported operating system: $dt_os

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
  flc_dir="$(CDPATH='' cd -- "$(dirname -- "$0")/.." 2>/dev/null && pwd)" || flc_dir=""
  if [ -n "$flc_dir" ] && is_locaility_checkout "$flc_dir"; then
    printf '%s' "$flc_dir"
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

  bfs_checkout="$(find_local_checkout || true)"

  if [ -z "$bfs_checkout" ]; then
    command -v git >/dev/null 2>&1 || die "no local checkout found and git is not available"
    info "No local checkout found; cloning ${REPO} ..."
    TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/locaility-src.XXXXXX")"
    bfs_checkout="$TMP_DIR/locaility"
    if [ "$DRY_RUN" -eq 1 ]; then
      printf '[dry-run] git clone --depth 1 https://github.com/%s.git %s\n' "$REPO" "$bfs_checkout"
    else
      git clone --depth 1 "https://github.com/${REPO}.git" "$bfs_checkout" || die "git clone failed"
      if [ "$VERSION" != "$DEFAULT_VERSION" ]; then
        bfs_ver="$(strip_v "$VERSION")"
        git -C "$bfs_checkout" fetch --depth 1 origin "refs/tags/v${bfs_ver}:refs/tags/v${bfs_ver}" || \
          warn "could not fetch tag v${bfs_ver}; building default branch"
        git -C "$bfs_checkout" checkout "v${bfs_ver}" 2>/dev/null || \
          warn "could not check out v${bfs_ver}; building default branch"
      fi
    fi
  else
    info "Building from local checkout at $bfs_checkout"
  fi

  bfs_crate_dir="$bfs_checkout"
  if [ ! -f "$bfs_crate_dir/Cargo.toml" ] && [ -f "$bfs_checkout/gateway/Cargo.toml" ]; then
    bfs_crate_dir="$bfs_checkout/gateway"
  fi
  bfs_jobs=2
  if command -v nproc >/dev/null 2>&1; then
    bfs_jobs="$(nproc | awk '{ n = int($1 / 2); if (n < 1) n = 1; if (n > 8) n = 8; print n }')"
  elif command -v sysctl >/dev/null 2>&1; then
    bfs_jobs="$(sysctl -n hw.ncpu 2>/dev/null | awk '{ n = int($1 / 2); if (n < 1) n = 1; if (n > 8) n = 8; print n }')"
  fi

  STAGE_LIC_DIR="$bfs_checkout"
  info "Running: cargo build --release --locked -j $bfs_jobs (in $bfs_crate_dir)"
  if [ "$DRY_RUN" -eq 1 ]; then
    printf '[dry-run] (cd %s && cargo build --release --locked -j %s)\n' "$bfs_crate_dir" "$bfs_jobs"
    SOURCE_BINARY="$bfs_crate_dir/target/release/$PROGRAM"
    SOURCE_LABEL="source build of ${REPO}"
    return 0
  fi

  [ -f "$bfs_crate_dir/Cargo.toml" ] || die "no Cargo.toml in $bfs_crate_dir"
  if command -v nice >/dev/null 2>&1; then
    (cd "$bfs_crate_dir" && nice -n 19 cargo build --release --locked -j "$bfs_jobs") || die "cargo build failed"
  else
    (cd "$bfs_crate_dir" && cargo build --release --locked -j "$bfs_jobs") || die "cargo build failed"
  fi

  SOURCE_BINARY="$bfs_crate_dir/target/release/$PROGRAM"
  [ -f "$SOURCE_BINARY" ] || die "cargo build finished but $SOURCE_BINARY is missing"
  SOURCE_LABEL="source build of ${REPO}"
}

fetch_asset() {
  fa_name="$1"
  fa_dest="$2"
  if [ -n "${LOCAILITY_ARCHIVE_DIR:-}" ]; then
    fa_src="${LOCAILITY_ARCHIVE_DIR%/}/$fa_name"
    [ -f "$fa_src" ] || die "local archive file missing: $fa_src"
    cp "$fa_src" "$fa_dest"
    return 0
  fi

  if [ -n "${LOCAILITY_RELEASE_BASE_URL:-}" ]; then
    fa_base="${LOCAILITY_RELEASE_BASE_URL%/}"
  else
    fa_base="https://github.com/${REPO}/releases/download/v${VERSION}"
  fi
  fa_url="${fa_base}/${fa_name}"

  case "$fa_url" in
    file://*)
      fa_path="${fa_url#file://}"
      [ -f "$fa_path" ] || die "local asset missing: $fa_path"
      cp "$fa_path" "$fa_dest"
      return 0
      ;;
  esac

  if command -v curl >/dev/null 2>&1; then
    case "$fa_url" in
      https://*)
        curl -fSL --retry 3 --proto '=https' --tlsv1.2 -o "$fa_dest" "$fa_url" || \
          die "could not download $fa_url"
        ;;
      *)
        curl -fSL --retry 3 -o "$fa_dest" "$fa_url" || \
          die "could not download $fa_url"
        ;;
    esac
  elif command -v wget >/dev/null 2>&1; then
    wget -q -O "$fa_dest" "$fa_url" || die "could not download $fa_url"
  else
    die "neither curl nor wget is available; cannot download $fa_url"
  fi
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print tolower($1); exit}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print tolower($1); exit}'
  else
    return 1
  fi
}

verify_checksum() {
  vc_archive="$1"
  vc_checksums="$2"
  command -v sha256sum >/dev/null 2>&1 || command -v shasum >/dev/null 2>&1 || \
    die "no sha256sum or shasum found; refusing to install unverified binaries (install coreutils or pass --no-verify)"

  vc_name="$(basename "$vc_archive")"
  vc_expected="$(awk -v f="$vc_name" '
    {
      sub(/\r$/, "")
      n = $2
      sub(/^\*/, "", n)
      sub(/^\.\//, "", n)
      if (n == f) { print tolower($1); exit }
    }' "$vc_checksums")"

  [ -n "$vc_expected" ] || die "no $CHECKSUMS_FILE entry for $vc_name; refusing to install unverified binaries"
  vc_actual="$(sha256_of "$vc_archive")" || die "could not compute SHA256 digest for $vc_name"

  if [ "$vc_expected" != "$vc_actual" ]; then
    die "SHA256 mismatch for $vc_name
  expected: $vc_expected
  actual:   $vc_actual
Nothing was installed."
  fi
  info "SHA256 verified: $vc_name"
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
      m_resolved="$(resolve_latest_version || true)"
      if [ -n "$m_resolved" ]; then
        VERSION="$m_resolved"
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

  m_upgrade=0
  if [ -x "$BIN_DIR/$PROGRAM" ]; then
    m_upgrade=1
  fi

  if [ "$ASSUME_YES" -eq 0 ] && [ "$DRY_RUN" -eq 0 ] && [ -t 0 ]; then
    printf 'Install LocAIlity v%s into %s? [y/N] ' "$VERSION" "$BIN_DIR"
    m_answer=""
    read -r m_answer || m_answer=""
    case "$m_answer" in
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
  if [ "$m_upgrade" -eq 1 ]; then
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
      m_archive_path="$TMP_DIR/$ARCHIVE_NAME"
      m_checksums_path="$TMP_DIR/$CHECKSUMS_FILE"

      info "Fetching $ARCHIVE_NAME ..."
      fetch_asset "$ARCHIVE_NAME" "$m_archive_path"
      if [ "$NO_VERIFY" -eq 0 ]; then
        info "Fetching $CHECKSUMS_FILE ..."
        fetch_asset "$CHECKSUMS_FILE" "$m_checksums_path"
        verify_checksum "$m_archive_path" "$m_checksums_path"
      else
        warn "skipping SHA256 verification because --no-verify was passed"
      fi

      info "Extracting $ARCHIVE_BINARY ..."
      tar -xzf "$m_archive_path" -C "$TMP_DIR" || \
        die "could not extract $ARCHIVE_NAME"
      [ -f "$TMP_DIR/$ARCHIVE_BINARY" ] || die "$ARCHIVE_BINARY not found at archive root"
      chmod 0755 "$TMP_DIR/$ARCHIVE_BINARY"
      SOURCE_BINARY="$TMP_DIR/$ARCHIVE_BINARY"
      STAGE_LIC_DIR="$TMP_DIR"
    fi
  fi

  if [ "$DRY_RUN" -eq 1 ]; then
    printf '[dry-run] %s kit install --bin-only --bin-dir %s\n' "$SOURCE_BINARY" "$BIN_DIR"
  elif [ -n "$STAGE_LIC_DIR" ] && [ -d "$STAGE_LIC_DIR" ]; then
    "$SOURCE_BINARY" kit install --bin-only --bin-dir "$BIN_DIR" --stage-licenses-from "$STAGE_LIC_DIR" || \
      die "locaility install --bin-only failed"
  else
    "$SOURCE_BINARY" kit install --bin-only --bin-dir "$BIN_DIR" || \
      die "locaility install --bin-only failed"
  fi
  path_hint

  if [ "$DRY_RUN" -eq 0 ] && [ -x "$BIN_DIR/$PROGRAM" ]; then
    m_installed_ver="$("$BIN_DIR/$PROGRAM" --version 2>/dev/null || printf 'unknown')"
    info "Installed: $m_installed_ver"
  fi

  if [ "$m_upgrade" -eq 1 ]; then
    info "Next step: run 'locaility update' to refresh config and rules."
  else
    info "Next step: run 'locaility install' (primary device) or 'locaility install --role worker' (dedicated worker node)."
  fi
}

main "$@"
