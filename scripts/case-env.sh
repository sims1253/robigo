#!/usr/bin/env bash
# A conformance case's .env sidecar (tests/rt cases only), checked: its
# NAME=VALUE lines on stdout, or an error naming the file and line on
# stderr (exit 1); with --fingerprint, a script's recording fingerprint.
# The grammar, the allowlist, the messages and the fingerprint are
# robigo-conformance's case_env and recording_fingerprint
# (crates/robigo-conformance/src/lib.rs), which the runner uses;
# scripts/test-rt-ci.py checks the two agree.
#
#   scripts/case-env.sh tests/rt/jit/x.env
#   scripts/case-env.sh --fingerprint tests/rt/jit/x.R
#
# Every byte is printable ASCII (0x20-0x7e) or a newline, checked on the
# raw bytes before anything reads them as text. A line is empty, a
# comment (`#` in its first column), or NAME=VALUE with no space at either
# end, NAME of capitals, digits and underscores not starting with a digit
# and one of ALLOWED, VALUE of digits, each NAME once. ALLOWED holds the
# start-up settings a case may set for itself: a sidecar must not change
# what a step runs (the compiler, the crosscheck, the default packages,
# the locale).
#
# The fingerprint (a recording's .Rsha): a script without a sidecar, its
# SHA-256; with one, the SHA-256 of `robigo-rsha-v2\n`, the script's byte
# length in decimal and `\n`, the script, the sidecar's byte length and
# `\n`, and the sidecar.
set -euo pipefail
ALLOWED=(R_JIT_STRATEGY)
[ $# -ge 1 ] || { sed -n '2,/^set /{/^#/p}' "$0" >&2; exit 2; }
if [ "$1" = "--fingerprint" ]; then
  [ $# -eq 2 ] || exit 2
  s=$2
  env="${s%.R}.env"
  if [ -f "$env" ]; then
    { printf 'robigo-rsha-v2\n%d\n' "$(wc -c < "$s")"; cat "$s"; printf '%d\n' "$(wc -c < "$env")"; cat "$env"; } |
      sha256sum | cut -d' ' -f1
  else
    sha256sum < "$s" | cut -d' ' -f1
  fi
  exit 0
fi
[ $# -eq 1 ] || exit 2
f=$1
# the raw bytes first: the first line with a byte that is not printable
# ASCII (a NUL, a tab, a carriage return, invalid UTF-8, any non-ASCII)
bad=$(LC_ALL=C grep -anv '^[ -~]*$' "$f" | head -n 1 | LC_ALL=C cut -d: -f1 || true)
if [ -n "$bad" ]; then
  echo "$f:$bad: a byte that is not printable ASCII" >&2
  exit 1
fi
n=0
seen=" "
out=()
while IFS= read -r line || [ -n "$line" ]; do
  n=$((n + 1))
  where="$f:$n"
  [ -z "$line" ] && continue
  case "$line" in '#'*) continue ;; esac
  case "$line" in
    ' '*|*' ') echo "$where: leading or trailing whitespace" >&2; exit 1 ;;
  esac
  case "$line" in
    *=*) ;;
    *) echo "$where: not NAME=VALUE" >&2; exit 1 ;;
  esac
  name=${line%%=*}
  value=${line#*=}
  [[ "$name" =~ ^[A-Z_][A-Z0-9_]*$ ]] || { echo "$where: '$name' is not a variable name" >&2; exit 1; }
  [ -n "$value" ] || { echo "$where: $name has an empty value" >&2; exit 1; }
  ok=
  for a in "${ALLOWED[@]}"; do [ "$a" = "$name" ] && ok=1; done
  [ -n "$ok" ] || { echo "$where: $name is not a variable a case may set (allowed: ${ALLOWED[*]})" >&2; exit 1; }
  [[ "$value" =~ ^[0-9]+$ ]] || { echo "$where: $name's value is not digits" >&2; exit 1; }
  case "$seen" in *" $name "*) echo "$where: $name is set twice" >&2; exit 1 ;; esac
  seen="$seen$name "
  out+=("$line")
done < "$f"
# (nothing printed unless the whole file is valid)
[ ${#out[@]} -eq 0 ] || printf '%s\n' "${out[@]}"
