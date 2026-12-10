#!/usr/bin/env bash
# scripts/locale-path.sh [DIR]: make a glibc LOCPATH directory whose
# en_US.UTF-8 locale is the C library's C.UTF-8 (/usr/lib/locale/C.utf8),
# and print its path. DIR defaults to the checkout's .robigo/locpath; the
# script is idempotent and safe to run concurrently (the link is renamed
# into place).
#
# Conformance cases tagged `glibc-locpath` (a `.locale` sidecar naming
# en_US.UTF-8, docs/verification.md) run with LOCPATH set to this
# directory, on both engines, so a machine without an en_US.UTF-8 locale
# still gives the session that name. What is real and what is not:
#
# - Real: the locale names (Sys.getlocale), the codeset (UTF-8), R's
#   UTF-8 switch (l10n_info()$`UTF-8`), and ICU's choice of collator by
#   the LC_COLLATE name (English: root).
# - Not real: every category's data is C.UTF-8's: LC_TIME, LC_MONETARY and
#   LC_NUMERIC formats, and strcoll. Cases must not record those.
#
# It fails, never falls back, when the C library has no C.UTF-8 locale
# directory.
set -euo pipefail
src=/usr/lib/locale/C.utf8
if [ ! -d "$src" ]; then
  echo "locale-path.sh: $src is missing: this C library has no C.UTF-8 locale directory" >&2
  exit 1
fi
dir=${1:-$(cd "$(dirname "$0")/.." && pwd)/.robigo/locpath}
mkdir -p "$dir"
tmp="$dir/.en_US.UTF-8.$$"
ln -sfn "$src" "$tmp"
mv -Tf "$tmp" "$dir/en_US.UTF-8"
cd "$dir"
pwd
