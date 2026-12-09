#!/bin/bash
# release build, tree, the three records and their cross-check
cd /root/rr && source ~/.cargo/env
export CARGO_TARGET_DIR=/root/tgt-rel
exec > /root/r1.log 2>&1
set -x
scripts/build.sh || { echo "exit build"; exit 1; }
scripts/rt-home-db.sh --robigo-rt .robigo/bin/robigo || { echo "exit tree"; exit 1; }
gcc -shared -fPIC -O2 -o /root/vm/getenvlog.so /root/vm/getenvlog.c -ldl
BIN=/root/rr/.robigo/bin/robigo
rm -rf /root/recs; mkdir -p /root/recs /root/h /root/w
for s in none:NULL us:utils,stats default:; do
  n=${s%%:*}; p=${s#*:}
  E=(env -i PATH=/usr/local/bin:/usr/bin:/bin HOME=/root/h LANG=C.UTF-8)
  [ -n "$p" ] && E+=(R_DEFAULT_PACKAGES=$p)
  (cd /root/w && "${E[@]}" ROBIGO_START_INPUTS=/root/recs/$n.rec $BIN --vanilla -e 1)
  (cd /root/w && "${E[@]}" ROBIGO_START_INPUTS=/root/recs/$n.2.rec ROBIGO_START_INPUTS_COMPARE=/root/recs/$n.rec $BIN --vanilla -e 1) 2> /root/recs/$n.compare
  cmp /root/recs/$n.rec /root/recs/$n.2.rec && echo "$n: second record identical"
  cat /root/recs/$n.compare
  rm -f /root/recs/$n.env
  (cd /root/w && "${E[@]}" ROBIGO_START_INPUTS=/root/recs/$n.s.rec GETENVLOG_FILE=/root/recs/$n.env LD_PRELOAD=/root/vm/getenvlog.so \
     strace -f -qq -o /root/recs/$n.strace -e trace=%file,%process,%clock,getpid,getppid,getuid,geteuid,getgid,getegid,getrandom,uname,sysinfo,prlimit64,getrlimit $BIN --vanilla -e 1)
  python3 /root/vm/xcheck.py /root/recs/$n.s.rec /root/recs/$n.strace /root/recs/$n.env > /root/recs/$n.xcheck
  wc -l /root/recs/$n.xcheck
done
echo "exit 0"
