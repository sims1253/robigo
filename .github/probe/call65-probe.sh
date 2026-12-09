#!/usr/bin/env bash
# Temporary probe for the arm run (not for merging): why
# a_foreign_exception_stops_at_the_c_shim reads a stack-address-like word
# where x86_64 reads _URC_END_OF_STACK. Prints the unwinder's view of the
# frames and the shim's unwind tables.
set -uo pipefail
apt-get install -y -qq --no-install-recommends gdb binutils > /dev/null
cargo test --locked --profile quick -p robigo-heap --test heap --no-run 2>&1 | tail -3
bin=$(ls -t target/quick/deps/heap-* 2>/dev/null | grep -v '\.d$' | head -1)
[ -n "$bin" ] || bin=$(find / -path '*/quick/deps/heap-*' -type f -perm -u+x 2>/dev/null | head -1)
echo "binary: $bin"
cc --version | head -1
echo "== the shim object's sections"
for o in $(find "$(dirname "$(dirname "$bin")")/build" -path '*robigo-heap*' -name '*shim*.o' 2>/dev/null); do
  echo "$o"; readelf -S "$o" | grep -E 'eh_frame|debug_frame' || echo "(no eh_frame/debug_frame)"
done
echo "== FDEs covering robigo_heap_try_call65 and the test's throw"
for s in robigo_heap_try_call65 robigo_heap_clear_stack; do
  a=$(nm "$bin" | awk -v s="$s" '$3==s{print $1}')
  echo "$s at 0x$a"
  readelf --debug-dump=frames "$bin" 2>/dev/null | awk -v a="$((16#${a:-0}))" '
    /FDE/ { if (match($0, /pc=([0-9a-f]+)\.\.([0-9a-f]+)/, m)) { lo=strtonum("0x" m[1]); hi=strtonum("0x" m[2]); if (a>=lo && a<hi) print "  covered by: " $0 } }'
done
echo "== gdb"
gdb -q -batch \
  -ex 'set pagination off' \
  -ex 'break _Unwind_RaiseException' \
  -ex 'run' \
  -ex 'bt 12' \
  -ex 'info frame' \
  -ex 'up' -ex 'info locals' -ex 'p result' -ex 'p *result' \
  -ex 'watch -l *result' \
  -ex 'down' \
  -ex 'finish' \
  -ex 'p $x0' \
  -ex 'bt 12' \
  -ex 'continue' \
  -ex 'bt 12' \
  -ex 'continue' \
  --args "$bin" a_foreign_exception_stops_at_the_c_shim --exact --test-threads=1 --nocapture 2>&1 | head -200
