#!/bin/bash
# R2-1 and TMPDIR: the branch before (48d446c4d) and after the fix release binaries, the same VM, as root
# (access(2) on a read-only mount fails for root too)
exec > /root/e1.log 2>&1
for n in prev new; do
  if [ $n = prev ]; then B=/root/rr-prev/.robigo/bin/robigo; else B=/root/rr/.robigo/bin/robigo; fi
  echo "######## $n"
  m=/mnt/e1; mkdir -p $m; umount $m 2>/dev/null; mount -t tmpfs tmpfs $m
  mkdir -p $m/h $m/w $m/tmp; echo x > $m/F
  run() { (cd $m/w && env -i PATH=/usr/bin:/bin HOME=$m/h LANG=C.UTF-8 "$@" $B --no-echo --restore -e 1 2>&1 | grep "start inputs\|robigo:   "); }
  echo "== file.access(F, 2), then the file system remounted read-only"
  echo "cat('file.access:', file.access('$m/F', 2), '\n', file = stderr())" > $m/h/.Rprofile
  (cd $m/w && env -i PATH=/usr/bin:/bin HOME=$m/h LANG=C.UTF-8 ROBIGO_START_INPUTS=$m/rec $B --no-echo --restore -e 1 2>&1)
  grep -n "$m/F" $m/rec | grep -v "^.*boundary" | sort -u -t: -k2 | head
  echo "-- compare, unchanged:"; run env ROBIGO_START_INPUTS_COMPARE=$m/rec
  mount -o remount,ro $m
  (cd $m/w && env -i PATH=/usr/bin:/bin HOME=$m/h LANG=C.UTF-8 $B --no-echo --restore -e 1 2>&1)
  echo "-- compare, read-only:"; run env ROBIGO_START_INPUTS_COMPARE=$m/rec
  mount -o remount,rw $m
  rm -f $m/h/.Rprofile
  echo "== TMPDIR=$m/tmp, a start against its own record"
  run env TMPDIR=$m/tmp ROBIGO_START_INPUTS=$m/rec2 > /dev/null
  grep "$m/tmp" $m/rec2 | sort -u
  echo "-- compare:"; run env TMPDIR=$m/tmp ROBIGO_START_INPUTS_COMPARE=$m/rec2
  umount $m
done
echo "exit 0"
