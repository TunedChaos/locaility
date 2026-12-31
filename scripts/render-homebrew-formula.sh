#!/usr/bin/env bash
# scripts/render-homebrew-formula.sh
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Renders a ready-to-install Homebrew formula (locaility.rb) with exact release
# version and SHA-256 digests extracted from dist/SHA256SUMS. Fails closed if
# any target archive digest is missing, malformed, or duplicated.
#
# Usage:
#   scripts/render-homebrew-formula.sh --version X.Y.Z --checksums dist/SHA256SUMS --out dist/locaility.rb
#   scripts/render-homebrew-formula.sh --check

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
REPO="TunedChaos/locaility"

usage() {
  cat <<'EOF'
usage:
  scripts/render-homebrew-formula.sh --version X.Y.Z --checksums PATH --out PATH
  scripts/render-homebrew-formula.sh --check
EOF
}

extract_sha() {
  local checksums_file="$1"
  local archive="$2"
  local matches count digest
  matches="$(awk -v target="$archive" '
    {
      fname = $2
      sub(/^\*/, "", fname)
      if (fname == target && $1 ~ /^[0-9a-fA-F]{64}$/) {
        print tolower($1)
      }
    }
  ' "$checksums_file")"
  count="$(printf '%s\n' "$matches" | awk 'NF { c++ } END { print c + 0 }')"
  if [ "$count" -ne 1 ]; then
    echo "render-homebrew-formula: ERROR: expected exactly 1 valid SHA-256 entry for $archive in $checksums_file (found $count)" >&2
    return 1
  fi
  digest="$(printf '%s\n' "$matches" | head -n 1)"
  printf '%s' "$digest"
}

render_formula() {
  local ver="$1"
  local checksums="$2"
  local out_path="$3"

  if ! [[ "$ver" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "render-homebrew-formula: ERROR: invalid semver version '$ver'" >&2
    return 1
  fi
  if [ ! -f "$checksums" ]; then
    echo "render-homebrew-formula: ERROR: checksums file not found: $checksums" >&2
    return 1
  fi

  local sha_macos_arm sha_linux_arm sha_linux_x64
  sha_macos_arm="$(extract_sha "$checksums" "locaility-v${ver}-aarch64-apple-darwin.tar.gz")" || return 1
  sha_linux_arm="$(extract_sha "$checksums" "locaility-v${ver}-aarch64-unknown-linux-gnu.tar.gz")" || return 1
  sha_linux_x64="$(extract_sha "$checksums" "locaility-v${ver}-x86_64-unknown-linux-gnu.tar.gz")" || return 1
  if [ -z "$sha_macos_arm" ] || [ -z "$sha_linux_arm" ] || [ -z "$sha_linux_x64" ]; then
    echo "render-homebrew-formula: ERROR: missing extracted SHA-256 digest" >&2
    return 1
  fi

  local out_dir tmp_out
  out_dir="$(dirname "$out_path")"
  mkdir -p "$out_dir"
  tmp_out="$(mktemp "${out_dir}/.locaility.rb.tmp.XXXXXX")"

  cat > "$tmp_out" <<EOF
# locaility.rb (generated for v${ver} by scripts/render-homebrew-formula.sh)
# SPDX-License-Identifier: AGPL-3.0-or-later

class Locaility < Formula
  desc "Local-first AI gateway, scheduler, and agent workflow toolkit"
  homepage "https://github.com/${REPO}"
  version "${ver}"
  license "AGPL-3.0-or-later"

  on_macos do
    on_arm do
      url "https://github.com/${REPO}/releases/download/v#{version}/locaility-v#{version}-aarch64-apple-darwin.tar.gz"
      sha256 "${sha_macos_arm}"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/${REPO}/releases/download/v#{version}/locaility-v#{version}-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "${sha_linux_arm}"
    end
    on_intel do
      url "https://github.com/${REPO}/releases/download/v#{version}/locaility-v#{version}-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "${sha_linux_x64}"
    end
  end

  def install
    bin.install "locaility-gateway"
    %w[LICENSE LICENSE-APACHE NOTICE ATTRIBUTIONS.md DISCLAIMER.md THIRD_PARTY_NOTICES.md].each do |doc|
      prefix.install doc if File.exist?(doc)
    end
    %w[
      locaility
      locaility-node
      llm-use
      llm-ask
      llm-find
      locaility-mcp
    ].each do |name|
      bin.install_symlink "locaility-gateway" => name
    end
  end

  test do
    assert_match "locaility", shell_output("#{bin}/locaility-gateway --version")
    assert_match "locaility", shell_output("#{bin}/locaility --version")
  end
end
EOF

  if command -v ruby >/dev/null 2>&1; then
    if ! ruby -c "$tmp_out" >/dev/null 2>&1; then
      echo "render-homebrew-formula: ERROR: generated Ruby syntax check failed" >&2
      rm -f "$tmp_out"
      return 1
    fi
  fi

  mv -f "$tmp_out" "$out_path"
}

SELF_CHECK_TMP=""
run_self_check() {
  SELF_CHECK_TMP="$(mktemp -d)"
  trap 'rm -rf "${SELF_CHECK_TMP:-}"' EXIT
  local tmp="$SELF_CHECK_TMP"

  local ver="0.9.99"
  local sha_mac="1111111111111111111111111111111111111111111111111111111111111111"
  local sha_larm="2222222222222222222222222222222222222222222222222222222222222222"
  local sha_lx64="3333333333333333333333333333333333333333333333333333333333333333"
  local sha_win="4444444444444444444444444444444444444444444444444444444444444444"

  cat > "$tmp/SHA256SUMS" <<EOF
${sha_mac}  locaility-v${ver}-aarch64-apple-darwin.tar.gz
${sha_larm}  locaility-v${ver}-aarch64-unknown-linux-gnu.tar.gz
${sha_lx64}  locaility-v${ver}-x86_64-unknown-linux-gnu.tar.gz
${sha_win}  locaility-v${ver}-x86_64-pc-windows-msvc.zip
EOF

  render_formula "$ver" "$tmp/SHA256SUMS" "$tmp/locaility.rb"

  grep -q "version \"${ver}\"" "$tmp/locaility.rb"
  grep -q "sha256 \"${sha_mac}\"" "$tmp/locaility.rb"
  grep -q "sha256 \"${sha_larm}\"" "$tmp/locaility.rb"
  grep -q "sha256 \"${sha_lx64}\"" "$tmp/locaility.rb"
  if grep -q "REPLACE_WITH_" "$tmp/locaility.rb"; then
    echo "render-homebrew-formula: ERROR: placeholder remained in rendered formula" >&2
    exit 1
  fi
  for link in locaility locaility-node llm-use llm-ask llm-find locaility-mcp; do
    grep -qw "$link" "$tmp/locaility.rb"
  done

  if command -v ruby >/dev/null 2>&1; then
    ruby -c "$tmp/locaility.rb" >/dev/null
    ruby -c "$ROOT/packaging/homebrew/locaility.rb" >/dev/null
  fi

  # Fail-closed check: missing archive digest must exit non-zero and write no output.
  grep -v "aarch64-apple-darwin" "$tmp/SHA256SUMS" > "$tmp/SHA256SUMS.missing"
  if render_formula "$ver" "$tmp/SHA256SUMS.missing" "$tmp/should-not-exist.rb" 2>/dev/null; then
    echo "render-homebrew-formula: ERROR: accepted SHA256SUMS missing a target digest" >&2
    exit 1
  fi
  if [ -e "$tmp/should-not-exist.rb" ]; then
    echo "render-homebrew-formula: ERROR: wrote output file despite missing digest" >&2
    exit 1
  fi

  echo "render-homebrew-formula: self-check ok"
}

MODE="render"
VERSION=""
CHECKSUMS=""
OUT=""

while [ $# -gt 0 ]; do
  case "$1" in
    --check)
      MODE="check"
      shift
      ;;
    --version)
      VERSION="${2:-}"
      shift 2
      ;;
    --checksums)
      CHECKSUMS="${2:-}"
      shift 2
      ;;
    --out)
      OUT="${2:-}"
      shift 2
      ;;
    --help|-h)
      usage
      exit 0
      ;;
    *)
      echo "render-homebrew-formula: unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [ "$MODE" = "check" ]; then
  run_self_check
  exit 0
fi

if [ -z "$VERSION" ] || [ -z "$CHECKSUMS" ] || [ -z "$OUT" ]; then
  usage >&2
  exit 2
fi

render_formula "$VERSION" "$CHECKSUMS" "$OUT"
echo "render-homebrew-formula: wrote $OUT (v${VERSION})"
