#!/bin/bash
# the cold gate: base vs branch release binaries, same VM; then the cost on
exec > /root/m1.log 2>&1
set -x
source ~/.cargo/env
cd /root && [ -d rr-base ] || git clone -q base.bundle rr-base
cd /root/rr-base && CARGO_TARGET_DIR=/root/tgt-base scripts/build.sh || { echo "exit base-build"; exit 1; }
# (a copy of the script with one more start: the recorder on)
sed 's|    "rdb-nocache": {"ROBIGO_RT_BOOT": "rdb", "ROBIGO_TRANSLATION_CACHE": "0"},|&\n    "rdb-inputs": {"ROBIGO_RT_BOOT": "rdb", "ROBIGO_START_INPUTS": "/tmp/si-measure.rec"},|' /root/rr/scripts/rt-startup.py > /root/rr/scripts/rt-startup-on.py
grep -n rdb-inputs /root/rr/scripts/rt-startup-on.py
cd /root/rr-base && python3 scripts/rt-startup.py --robigo-rt /root/rr-base/.robigo/bin/robigo --trees --starts rdb-jit,rdb-nojit --runs 5 --json /root/m-base.json
cd /root/rr && python3 scripts/rt-startup-on.py --robigo-rt /root/rr/.robigo/bin/robigo --trees --starts rdb-jit,rdb-nojit,rdb-inputs --runs 5 --json /root/m-new.json
# wall time of the three canonical starts, recorder off and on
BIN=/root/rr/.robigo/bin/robigo
cd /root/w
for p in NULL utils,stats default; do
  if [ $p = default ]; then E="env -u R_DEFAULT_PACKAGES"; else E="env R_DEFAULT_PACKAGES=$p"; fi
  hyperfine -N --warmup 3 --runs 30 --export-json /root/wall-$p.json \
    -n off "$E $BIN --vanilla -e 1" \
    -n on "$E ROBIGO_START_INPUTS=/tmp/si-wall.rec $BIN --vanilla -e 1" \
    -n compare "$E ROBIGO_START_INPUTS_COMPARE=/root/recs/$( [ $p = NULL ] && echo none || ([ $p = default ] && echo default || echo us)).rec $BIN --vanilla -e 1"
done
echo "exit 0"
