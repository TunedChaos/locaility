#!/usr/bin/env bash
# scripts/check-no-python.sh
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Fail if any tracked file in the repository is a Python file (*.py) or starts
# with a Python shebang (#!...python).
#
#   scripts/check-no-python.sh
#
# Exits 0 when clean, 1 when violations are found, 2 on usage or repo errors.
# Pure bash and git. Portable across GNU coreutils, BSD userland (macOS), and
# Git Bash on Windows.

set -u

if [ $# -gt 0 ]; then
  case "$1" in
    -h|--help)
      printf 'usage: scripts/check-no-python.sh\n'
      exit 0
      ;;
    *)
      printf 'check-no-python: unexpected argument: %s\n' "$1" >&2
      exit 2
      ;;
  esac
fi

if [ -n "${LOCAILITY_ROOT:-}" ]; then
  ROOT=$LOCAILITY_ROOT
else
  ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
fi

if ! git -C "$ROOT" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  printf 'check-no-python: %s is not a git work tree\n' "$ROOT" >&2
  exit 2
fi

violations=0

# 1. Tracked *.py files anywhere in the repo.
while IFS= read -r path; do
  [ -n "$path" ] || continue
  printf 'FAIL: tracked Python file: %s\n' "$path" >&2
  violations=$((violations + 1))
done < <(git -C "$ROOT" ls-files -- '*.py')

# 2. Tracked files whose first line is a Python shebang.
while IFS= read -r path; do
  [ -n "$path" ] || continue
  full="$ROOT/$path"
  [ -f "$full" ] || continue
  [ ! -L "$full" ] || continue
  first_line=$(LC_ALL=C head -n 1 "$full" 2>/dev/null | tr -d '\0\r')
  case "$first_line" in
    '#!'*python*|'#!'*PYTHON*)
      printf 'FAIL: tracked file with Python shebang: %s (%s)\n' "$path" "$first_line" >&2
      violations=$((violations + 1))
      ;;
  esac
done < <(git -C "$ROOT" ls-files)

if [ "$violations" -gt 0 ]; then
  printf 'check-no-python: found %d violation(s); LocAIlity is Rust-only since 0.7.2\n' "$violations" >&2
  exit 1
fi

printf 'check-no-python: ok (0 tracked Python files or Python shebangs)\n'
exit 0
