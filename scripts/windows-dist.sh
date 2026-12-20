#!/usr/bin/env bash
# Windows x86_64 distribution builder (MinGW-w64 / x86_64-pc-windows-gnu, #1269):
# links R.dll + import library libR.dll.a from robigo-libr's static archive
# using the exact generated PE/COFF allowlist (crates/robigo-libr/libr-exports.def),
# builds tiny CLI launchers (robigo.exe, R.exe, Rscript.exe) linked against R.dll
# so every native package .dll shares ONE runtime instance with the CLI, and
# verifies R.dll's export table with scripts/check-exports.py.
#
#   scripts/windows-dist.sh [--profile PROFILE] [--out DIR]
#       cargo build -p robigo-libr --target x86_64-pc-windows-gnu, then stage
#       DIR/{bin/{R.dll,robigo.exe,R.exe,Rscript.exe},lib/libR.dll.a}
#   scripts/windows-dist.sh --link ARCHIVE OUT_DIR
#       link only: ARCHIVE (librobigo_libr.a) into OUT_DIR
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)

link_dist() {
  local archive=$1 out=$2
  [ -f "$archive" ] || { echo "windows-dist.sh: no archive $archive" >&2; exit 2; }
  mkdir -p "$out/bin" "$out/lib"
  local tmp
  tmp=$(mktemp -d)
  # shellcheck disable=SC2064
  trap "rm -rf '$tmp'" EXIT

  cp "$archive" "$tmp/libr.a"
  local m
  "${AR:-ar}" t "$tmp/libr.a" | { grep -- '-test_routines\.o$' || true; } > "$tmp/drop"
  while IFS= read -r m; do
    [ -n "$m" ] && "${AR:-ar}" d "$tmp/libr.a" "$m"
  done < "$tmp/drop"

  local def="$root/crates/robigo-libr/libr-exports.def"
  [ -f "$def" ] || { echo "windows-dist.sh: missing $def" >&2; exit 2; }

  # Link R.dll with the exact generated .def allowlist and emit MinGW import
  # library libR.dll.a so compiled R packages (`-L.../lib -lR`) resolve all
  # GNU R C API symbols against R.dll.
  "${CC:-gcc}" -shared -o "$out/bin/R.dll" \
    -Wl,--out-implib,"$out/lib/libR.dll.a" \
    -Wl,--whole-archive "$tmp/libr.a" -Wl,--no-whole-archive \
    "$def" \
    -Wl,--gc-sections -Wl,-O1 \
    -lws2_32 -luserenv -lbcrypt -lcrypt32 -lsecur32 -ldbghelp -lsynchronization \
    -lntdll -ladvapi32 -lkernel32 -luser32 -lshell32 -lole32 -lm -lgcc_eh -l:libpthread.a

  # Verify R.dll exports match libr-exports.def with zero Rust/internal leaks.
  python3 "$root/scripts/check-exports.py" --binary "$out/bin/R.dll" --target libr --stats

  # Build tiny CLI launchers linked against R.dll so robigo.exe, R.exe, and
  # Rscript.exe run inside the same R.dll runtime that package .dlls import.
  cat > "$tmp/launcher.c" <<'EOF'
extern void robigo_cli_main(void);
int main(void) {
    robigo_cli_main();
    return 0;
}
EOF
  "${CC:-gcc}" -O2 -s "$tmp/launcher.c" -L"$out/lib" -lR -o "$out/bin/robigo.exe"
  cp -f "$out/bin/robigo.exe" "$out/bin/R.exe"
  cp -f "$out/bin/robigo.exe" "$out/bin/Rscript.exe"

  echo "windows-dist.sh: staged $out/bin/R.dll, $out/lib/libR.dll.a, and bin/{robigo,R,Rscript}.exe"
}

if [ "${1:-}" = --link ]; then
  [ $# -eq 3 ] || { echo "usage: scripts/windows-dist.sh --link ARCHIVE OUT_DIR" >&2; exit 2; }
  link_dist "$2" "$3"
  exit 0
fi

profile=release
out=$root/.robigo/win-dist
while [ $# -gt 0 ]; do
  case "$1" in
    --profile | --out)
      [ $# -ge 2 ] || { echo "windows-dist.sh: $1 needs a value" >&2; exit 2; }
      if [ "$1" = --profile ]; then profile=$2; else out=$2; fi
      shift 2 ;;
    *) echo "usage: scripts/windows-dist.sh [--profile PROFILE] [--out DIR] | --link ARCHIVE OUT_DIR" >&2; exit 2 ;;
  esac
done

cd "$root"
target=$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
cargo build --locked --profile "$profile" --target x86_64-pc-windows-gnu -p robigo-libr
case "$profile" in
  dev | test) dir=debug ;;
  bench) dir=release ;;
  *) dir=$profile ;;
esac
link_dist "$target/x86_64-pc-windows-gnu/$dir/librobigo_libr.a" "$out"
