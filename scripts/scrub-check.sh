#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-or-later
# Fail if the repository contains personal or machine-specific strings, private IPs, key-like
# tokens, or em dashes. Extra patterns can be listed one per line in scripts/scrub-extra.txt
# (that file is ignored by git, so private names never land in the repo).
cd "$(dirname "$0")/.." || exit 2
status=0
tmp=$(mktemp)
check() {
  if git grep --untracked -nIE "$1" -- . ':!scripts/scrub-check.sh' >"$tmp" 2>/dev/null; then
    echo "scrub: $2"; cat "$tmp"; status=1
  fi
}
check '/home/[a-z]|/Users/[a-zA-Z]' 'personal home path'
check '(^|[^0-9.])(10\.[0-9]+\.[0-9]+\.[0-9]+|192\.168\.[0-9]+\.[0-9]+|172\.(1[6-9]|2[0-9]|3[01])\.[0-9]+\.[0-9]+)' 'private IP address'
check '(sk-[A-Za-z0-9]{20,}|hf_[A-Za-z0-9]{20,}|ghp_[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16})' 'token-like string'
check "$(printf '\342\200\224')" 'em dash'
if [ -f scripts/scrub-extra.txt ]; then
  while IFS= read -r pat; do [ -n "$pat" ] && check "$pat" "extra pattern: $pat"; done < scripts/scrub-extra.txt
fi
rm -f "$tmp"
[ $status -eq 0 ] && echo "scrub: clean"
exit $status
