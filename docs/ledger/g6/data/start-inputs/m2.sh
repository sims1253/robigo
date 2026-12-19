#!/bin/bash
# cold cost: base vs branch, recorder off
set -x
source ~/.cargo/env
cd /root/rr-base && python3 scripts/rt-startup.py --robigo-rt /root/rr-base/.robigo/bin/robigo --trees --starts rdb-jit,rdb-nojit --runs 5 --json /root/m-base.json | tail -20
cd /root/rr && python3 scripts/rt-startup.py --robigo-rt /root/rr/.robigo/bin/robigo --trees --starts rdb-jit,rdb-nojit --runs 5 --json /root/m-new.json | tail -20
echo "exit 0"
