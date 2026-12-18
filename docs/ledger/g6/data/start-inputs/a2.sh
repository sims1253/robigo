#!/bin/bash
# file.info's atime across mount options: a second identical start
B=/root/rr/.robigo/bin/robigo
for opt in strictatime relatime noatime; do
  m=/mnt/at-$opt; mkdir -p $m; umount $m 2>/dev/null; mount -t tmpfs -o $opt tmpfs $m
  mkdir -p $m/h $m/w; echo x > $m/F
  run() { (cd $m/w && env -i PATH=/usr/bin:/bin HOME=$m/h LANG=C.UTF-8 "$@" $B --no-echo --restore -e 1 2>&1 | grep "start inputs start:"); }
  for prof in "invisible(file.info('$m/F'))" "invisible(file.info('$m/F')); invisible(readLines('$m/F'))" "invisible(readLines('$m/F')); invisible(file.info('$m/F'))"; do
    echo "== $opt :: $prof"
    echo "$prof" > $m/h/.Rprofile
    touch -d '2 days ago' $m/F   # atime and mtime old: relatime will update on the next read
    run env ROBIGO_START_INPUTS=$m/rec > /dev/null
    for k in 1 2 3; do
      echo -n "compare $k: "; run env ROBIGO_START_INPUTS_COMPARE=$m/rec ROBIGO_START_INPUTS=$m/rec2
      cp $m/rec2 $m/rec
    done
  done
  umount $m
done
echo "exit 0"
