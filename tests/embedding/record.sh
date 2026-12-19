#!/usr/bin/env bash
# Record GNU R 4.6.2's output of the embedding cases (tests/embedding/cases)
# into tests/embedding/expected/NAME.out, in the oracle image
# (scripts/build-oracle.sh --pull 4.6.2 or --image 4.6.2), whose GNU R is
# built with --enable-R-shlib:
#
#   tests/embedding/record.sh
#
# Each program is compiled against GNU R's headers and linked with its
# libR.so (`R CMD config --cppflags` / `--ldflags`), the test package
# embedpkg is installed with `R CMD INSTALL`, and each case runs in a
# fresh directory holding error.R and foo.R, with a terminal as stdin (the
# programs that ignore their arguments start R without --no-save, which
# GNU R refuses unless it is interactive: unix/system.c), stdout and
# stderr as pipes, and only the environment run-case.py gives it. The .out
# format is run-case.py's; crates/robigo-cli/tests/embedding.rs writes the
# same for robigo's libR.so.
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
here=$root/tests/embedding

if [ "${1:-}" = --in-image ]; then
  work=$2
  home=$(R RHOME)
  # shellcheck disable=SC2207
  cppflags=($(R CMD config --cppflags))
  # shellcheck disable=SC2207
  ldflags=($(R CMD config --ldflags))
  mkdir -p "$work/bin" "$work/lib" "$work/home"
  for p in Rtest RNamedCall RParseEval Rpackage Rerror Rplot Rpostscript; do
    cc -O1 "${cppflags[@]}" -o "$work/bin/$p" "$work/src/$p.c" "$work/src/embeddedRCall.c" "${ldflags[@]}"
  done
  cc -O1 "${cppflags[@]}" -o "$work/bin/tryEval" "$work/src/tryEval.c" "${ldflags[@]}"
  cc -O1 "${cppflags[@]}" -o "$work/bin/evalargs" "$here/evalargs.c" "${ldflags[@]}"
  cc -O1 "${cppflags[@]}" -o "$work/bin/callbacks" "$here/callbacks.c" "${ldflags[@]}"
  cc -O1 "${cppflags[@]}" -o "$work/bin/repl" "$here/repl.c" "${ldflags[@]}"
  cc -O1 "${cppflags[@]}" -o "$work/bin/repl_dll" "$here/repl_dll.c" "${ldflags[@]}"
  cc -O1 "${cppflags[@]}" -o "$work/bin/setparams" "$here/setparams.c" "${ldflags[@]}"
  cc -O1 "${cppflags[@]}" -o "$work/bin/exports" "$here/exports.c" "${ldflags[@]}"
  cc -O1 -o "$work/bin/dlopen" "$here/dlopen.c" -ldl
  # (from a copy: INSTALL builds in the source directory)
  cp -r "$here/embedpkg" "$work/embedpkg"
  HOME=$work/home R CMD INSTALL -l "$work/lib" "$work/embedpkg" > "$work/install.log" 2>&1 ||
    { cat "$work/install.log" >&2; exit 1; }
  grep -v '^#' "$here/cases" | while IFS=$'\t' read -r -a f; do
    # (a blank line is skipped, as embedding.rs's cases() skips it; a line
    # without a program is an error, not an unbound ${f[1]} under set -u)
    [[ ${#f[@]} -eq 0 ]] && continue
    [[ ${#f[@]} -ge 2 ]] || { echo "record.sh: no program in the case line '${f[*]}'" >&2; exit 1; }
    name=${f[0]}
    run=$work/run/$name
    mkdir -p "$run"
    cp "$work/src/error.R" "$work/src/foo.R" "$run/"
    python3 "$here/run-case.py" "$here/expected/$name.out" "$run" \
      "HOME=$work/home" "R_HOME=$home" "LD_LIBRARY_PATH=$home/lib" "R_LIBS=$work/lib" \
      "EMBED_LIBR_SO=$home/lib/libR.so" -- "$work/bin/${f[1]}" "${f[@]:2}"
    echo "recorded $name"
  done
  exit 0
fi

src=$("$root/scripts/r-src.sh")
work=$root/.robigo/embedding-record
rm -rf "$work"
mkdir -p "$work/src"
cp "$src/tests/Embedding/"*.c "$src/tests/Embedding/"*.h "$src/tests/Embedding/"*.R "$work/src/"
mkdir -p "$here/expected"
"$root/scripts/oracle-run.sh" 4.6.2 bash "$here/record.sh" --in-image "$work"
rm -rf "$work"
