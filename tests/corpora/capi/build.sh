#!/bin/sh
# The capi corpus's build step (corpora.toml key `build`): compile every
# C case source. The .so files land next to the sources in support/
# (gitignored) and are linked into each case's working directory by
# scripts/corpus.py. With a robigo binary ($ROBIGO, else
# .robigo/bin/robigo) the cases are built by `robigo CMD SHLIB` against
# robigo's headers and R_HOME (docs/core.md §8; the home is made by
# scripts/robigo-home.sh when missing), otherwise by GNU R's
# `R CMD SHLIB`. Either links against libR, so the undefined symbols of a
# built .so are exactly the libR API its case exercises;
# scripts/capi-census.py coverage measures them.
set -e
cd "$(dirname "$0")"
root=$(cd ../../.. && pwd)
stamp=support/.built-with

# R 4.5-only capi support sources that reference non-API entry points removed
# from GNU R 4.6.2 headers (ATTRIB, OBJECT, PRVALUE, SETLENGTH, Rf_findVarInFrame,
# Rf_allocSExp, LENGTH_EX, etc.). Skipped explicitly under R 4.6.2 / robigo-rt
# so any unexpected compiler error on 4.6-compatible sources fails visibly.
is_r45_only() {
  case "$(basename "$1")" in
    alloc.c|altrep_lazy_string.c|attr_sync.c|attributes.c|c_env_bindings.c|\
    closure.c|const_args.c|cpromise.c|cpromise_altrep.c|default_args.c|\
    dots.c|dots_write.c|encodings.c|envattr_eval.c|envir.c|identity_vm.c|\
    lookup_identity.c|lookup_loop.c|lookup_poke.c|lookup_static.c|\
    mask_cached_ptr.c|missing_marker.c|objects.c|pairlist.c|promise.c|\
    proxy_attr_write.c|proxy_statics.c|s4bit.c|statics.c|strings.c|\
    symbol_globals.c|twin_raw_writes.c|vectors.c|zerocopy.c)
      return 0 ;;
    *) return 1 ;;
  esac
}

if [ "${ROBIGO_RUNTIME:-}" = "rt" ]; then
  trap 'rm -f support/*.so.tmp.$$' EXIT
  rsrc=$("$root/scripts/r-src.sh")
  cc=${CC:-cc}
  # Prefer the generated headers from .robigo/rt-home-db/include or
  # .robigo/rt-home/include (which include generated Rmath.h) before falling
  # back to the unconfigured source tree.
  rt_inc=""
  for cand in "$root/.robigo/rt-home-db/include" "$root/.robigo/rt-home/include"; do
    if [ -f "$cand/Rmath.h" ]; then
      rt_inc="$cand"
      break
    fi
  done
  built_with="rt, $cc, $rsrc, $rt_inc"
  if [ "$(cat "$stamp" 2>/dev/null)" != "$built_with" ]; then
    rm -f support/*.o support/*.so
    echo "$built_with" > "$stamp"
  fi
  for c in support/*.c; do
    if is_r45_only "$c"; then
      rm -f "${c%.c}.so"
      continue
    fi
    so="${c%.c}.so"
    # Note: compares against the C source and robigo's own headers only;
    # pinned GNU R headers under $rsrc/$rt_inc change via $built_with above.
    if [ "$so" -nt "$c" ] && [ "$so" -nt "$root/crates/robigo-rtapi/include/Rinternals.h" ] &&
       [ "$so" -nt "$root/crates/robigo-rtcore/include/robigo_capi.h" ]; then
      continue
    fi
    if [ -n "$rt_inc" ]; then
      # Put $rsrc/src/include before $rt_inc so #include_next <Rinternals.h>
      # from crates/robigo-rtapi/include/Rinternals.h reaches GNU R's header
      # rather than the copy in $rt_inc (which shares ROBIGO_RINTERNALS_H_),
      # while generated headers absent from $rsrc/src/include (Rmath.h) still
      # resolve from $rt_inc.
      "$cc" -fPIC -shared -O2 -g \
        -I"$root/crates/robigo-rtapi/include" \
        -I"$root/crates/robigo-rtcore/include" \
        -I"$rsrc/src/include" \
        -I"$rt_inc" \
        -o "$so.tmp.$$" "$c"
    else
      if [ "$(basename "$c")" = "math.c" ] && [ ! -f "$rsrc/src/include/Rmath.h" ]; then
        rm -f "$so"
        continue
      fi
      "$cc" -fPIC -shared -O2 -g \
        -I"$root/crates/robigo-rtapi/include" \
        -I"$root/crates/robigo-rtcore/include" \
        -I"$rsrc/src/include" \
        -o "$so.tmp.$$" "$c"
    fi
    mv "$so.tmp.$$" "$so"
  done
  exit 0
fi

robigo=${ROBIGO:-$root/.robigo/bin/robigo}
if [ -x "$robigo" ]; then
  robigo=$(cd "$(dirname "$robigo")" && pwd)/$(basename "$robigo")
  home=$root/.robigo/home
  if [ ! -f "$home/etc/Makeconf" ] || [ "$(readlink "$home/bin/exec/R")" != "$robigo" ]; then
    sh "$root/scripts/robigo-home.sh" "${R_HOME:-$(R RHOME)}" "$robigo" "$home"
  fi
  shlib="$home/bin/R CMD SHLIB"
else
  shlib="R CMD SHLIB"
fi
# rebuild everything when the toolchain changes (GNU R's: its version too)
built_with=$shlib
case "$shlib" in R\ *) built_with="$shlib, $(R --version | head -1)" ;; esac
if [ "$(cat "$stamp" 2>/dev/null)" != "$built_with" ]; then
  rm -f support/*.o support/*.so
  echo "$built_with" > "$stamp"
fi
gated=$(sed -n 's/^gated=//p' "$root/scripts/oracle-versions")
for c in support/*.c; do
  if [ "${ROBIGO_R_VERSION:-$gated}" != "$gated" ] && is_r45_only "$c"; then
    rm -f "${c%.c}.o" "${c%.c}.so"
    continue
  fi
  echo "$shlib $c"
  $shlib "$c" > /dev/null
done
