#!/usr/bin/env bash
# scripts/locale-path.sh [DIR]: make a glibc LOCPATH directory whose
# en_US.UTF-8, de_DE.UTF-8 and other languages' locales (names, below) are
# the C library's C.UTF-8 (/usr/lib/locale/C.utf8), and print its path. DIR defaults to the
# checkout's .robigo/locpath; the script is idempotent and safe to run
# concurrently (each link is renamed into place).
#
# Conformance cases tagged `glibc-locpath` (a `.locale` sidecar naming
# one of them, docs/verification.md) run with LOCPATH set
# to this directory, on both engines, so a machine without those locales
# still gives the session that name. What is real and what is not:
#
# - Real: the locale names (Sys.getlocale), the codeset (UTF-8), R's
#   UTF-8 switch (l10n_info()$`UTF-8`), and ICU's choice of collator by
#   the LC_COLLATE name.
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
names="en_US de_DE cs_CZ da_DK es_ES fr_CA hi_IN ja_JP lt_LT mr_IN nb_NO pl_PL ru_RU sr_RS sv_SE th_TH tr_TR vi_VN zh_CN zh_TW"
for name in $names; do
  name=$name.UTF-8
  tmp="$dir/.$name.$$"
  ln -sfn "$src" "$tmp"
  mv -Tf "$tmp" "$dir/$name"
done
cd "$dir"
pwd
