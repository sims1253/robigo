#!/usr/bin/env bash
# A conformance case's .env sidecar, checked: its NAME=VALUE lines on
# stdout, one per line, or an error naming the file and line on stderr
# (exit 1). The grammar and the allowlist are robigo-conformance's
# case_env (crates/robigo-conformance/src/lib.rs), which the runner uses;
# scripts/test-rt-ci.py checks the two agree.
#
#   scripts/case-env.sh tests/rt/jit/x.env
#
# A line is empty, a comment (`#` in its first column), or NAME=VALUE with
# no space, tab or carriage return at either end, NAME of capitals, digits
# and underscores not starting with a digit, VALUE not empty, each NAME
# once. NAME must be one of ALLOWED: the start-up settings a case may set
# for itself (a sidecar must not change what a step runs: the compiler,
# the crosscheck, the default packages, the locale).
set -euo pipefail
ALLOWED=(R_JIT_STRATEGY)
[ $# -eq 1 ] || { sed -n '2,/^set /{/^#/p}' "$0" >&2; exit 2; }
f=$1
n=0
seen=" "
out=()
while IFS= read -r line || [ -n "$line" ]; do
  n=$((n + 1))
  where="$f:$n"
  [ -z "$line" ] && continue
  case "$line" in '#'*) continue ;; esac
  case "$line" in
    [[:space:]]*|*[[:space:]]) echo "$where: leading or trailing whitespace" >&2; exit 1 ;;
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
  case "$seen" in *" $name "*) echo "$where: $name is set twice" >&2; exit 1 ;; esac
  seen="$seen$name "
  out+=("$line")
done < "$f"
# (nothing printed unless the whole file is valid)
[ ${#out[@]} -eq 0 ] || printf '%s\n' "${out[@]}"
