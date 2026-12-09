#!/bin/bash
# syscalls with the recorder off: base vs branch, same script
set -x
cd /root/w 2>/dev/null || { mkdir -p /root/w; cd /root/w; }
for n in base new; do
  if [ $n = base ]; then B=/root/rr-base/.robigo/bin/robigo; else B=/root/rr/.robigo/bin/robigo; fi
  for r in 1 2; do
    env -i PATH=/usr/bin:/bin HOME=/root/h LANG=C.UTF-8 strace -f -c -o /root/s1-$n-$r.txt $B --vanilla -f /root/s1.R
    env -i PATH=/usr/bin:/bin HOME=/root/h LANG=C.UTF-8 strace -f -c -o /root/s0-$n-$r.txt $B --vanilla -e 1
  done
done
for f in /root/s1-*.txt /root/s0-*.txt; do echo "== $f"; tail -1 $f; done
echo "exit 0"
