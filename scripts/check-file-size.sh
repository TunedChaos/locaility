#!/usr/bin/env bash
# scripts/check-file-size.sh
# SPDX-License-Identifier: AGPL-3.0-or-later
set -u

usage() {
  cat <<'EOF'
Usage: scripts/check-file-size.sh [options]

Check that code files stay within a line limit, with an optional
ratchet baseline for files that are allowed to exceed the limit.

Options:
  --limit N            Max lines per file (default: 750)
  --baseline PATH      Baseline file (default: .file-size-baseline in repo
                       root, used only if it exists)
  --strict-baseline    Fail on baseline cleanup notes and stale entries
  -h, --help           Show this help

Baseline format: one entry per line, "<max_lines> <rel_path>".
Blank lines and lines starting with '#' are ignored.
EOF
}

LIMIT=750
BASELINE=""
STRICT=0

while [ $# -gt 0 ]; do
  case "$1" in
    --limit)
      if [ $# -lt 2 ]; then
        echo "check-file-size: error: --limit requires a value" >&2
        exit 1
      fi
      LIMIT="$2"
      shift 2
      ;;
    --limit=*)
      LIMIT="${1#--limit=}"
      shift
      ;;
    --baseline)
      if [ $# -lt 2 ]; then
        echo "check-file-size: error: --baseline requires a value" >&2
        exit 1
      fi
      BASELINE="$2"
      shift 2
      ;;
    --baseline=*)
      BASELINE="${1#--baseline=}"
      shift
      ;;
    --strict-baseline)
      STRICT=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "check-file-size: error: unknown argument: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

case "$LIMIT" in
  ''|*[!0-9]*)
    echo "check-file-size: error: --limit must be a non-negative integer" >&2
    exit 1
    ;;
esac

if [ -n "${LOCAILITY_ROOT:-}" ]; then
  ROOT="$LOCAILITY_ROOT"
else
  SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
  ROOT=$(cd "$SCRIPT_DIR/.." && pwd)
fi

if [ -n "$BASELINE" ]; then
  if [ ! -f "$BASELINE" ]; then
    echo "check-file-size: error: baseline file not found: $BASELINE" >&2
    exit 1
  fi
elif [ -f "$ROOT/.file-size-baseline" ]; then
  BASELINE="$ROOT/.file-size-baseline"
else
  BASELINE=""
fi

bl_max=()
bl_path=()
if [ -n "$BASELINE" ]; then
  while IFS= read -r line || [ -n "$line" ]; do
    line=$(printf '%s' "$line" | tr -d '\r')
    line="${line#"${line%%[![:space:]]*}"}"
    case "$line" in
      ''|'#'*) continue ;;
    esac
    max="${line%%[[:space:]]*}"
    rest="${line#"$max"}"
    rest="${rest#"${rest%%[![:space:]]*}"}"
    case "$max" in
      ''|*[!0-9]*)
        echo "check-file-size: warning: skipping malformed baseline line: $line" >&2
        continue
        ;;
    esac
    if [ -z "$rest" ]; then
      echo "check-file-size: warning: skipping malformed baseline line: $line" >&2
      continue
    fi
    bl_max+=("$max")
    bl_path+=("$rest")
  done < "$BASELINE"
fi

FAIL=0
COUNT=0
checked=()

while IFS= read -r f; do
  f=$(printf '%s' "$f" | tr -d '\r')
  [ -n "$f" ] || continue
  case "$f" in
    *.rs|*.sh|*.ps1|*.js|*.mjs|*.ts|*.css|*.html|*.rb|*.svelte)
      ;;
    bin/*|scripts/*)
      base=${f##*/}
      case "$base" in
        *.*) continue ;;
      esac
      ;;
    *)
      continue
      ;;
  esac

  full="$ROOT/$f"
  [ -f "$full" ] || continue

  if [ -s "$full" ] && ! grep -Iq '' "$full" 2>/dev/null; then
    continue
  fi

  lines=$(wc -l < "$full")
  lines=$((lines + 0))

  COUNT=$((COUNT + 1))
  checked+=("$f")

  bmax=""
  i=0
  while [ "$i" -lt "${#bl_path[@]}" ]; do
    if [ "${bl_path[$i]}" = "$f" ]; then
      bmax="${bl_max[$i]}"
      break
    fi
    i=$((i + 1))
  done

  if [ -n "$bmax" ]; then
    if [ "$lines" -gt "$bmax" ]; then
      echo "file-size: FAIL $f: $lines lines exceeds baseline max $bmax"
      FAIL=1
    elif [ "$lines" -le "$LIMIT" ]; then
      echo "file-size: note: $f has $lines lines (limit $LIMIT); remove from baseline"
      if [ "$STRICT" -eq 1 ]; then
        FAIL=1
      fi
    fi
  else
    if [ "$lines" -gt "$LIMIT" ]; then
      echo "file-size: FAIL $f: $lines lines exceeds limit $LIMIT"
      FAIL=1
    fi
  fi
done <<EOF
$(git -C "$ROOT" ls-files)
EOF

if [ "${#bl_path[@]}" -gt 0 ]; then
  i=0
  while [ "$i" -lt "${#bl_path[@]}" ]; do
    bp="${bl_path[$i]}"
    found=0
    j=0
    while [ "$j" -lt "${#checked[@]}" ]; do
      if [ "${checked[$j]}" = "$bp" ]; then
        found=1
        break
      fi
      j=$((j + 1))
    done
    if [ "$found" -eq 0 ]; then
      echo "file-size: note: baseline entry has no matching tracked file: $bp"
      if [ "$STRICT" -eq 1 ]; then
        FAIL=1
      fi
    fi
    i=$((i + 1))
  done
fi

if [ "$FAIL" -ne 0 ]; then
  exit 1
fi

echo "file-size: ok ($COUNT files checked, limit $LIMIT)"
exit 0
