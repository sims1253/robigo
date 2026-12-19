#!/bin/bash
# the crate's and the integration tests, as root, then as an unprivileged user
exec > /root/t1.log 2>&1
set -x
source ~/.cargo/env
cd /root/rr
export CARGO_TARGET_DIR=/root/tgt LANG=C.UTF-8
cargo test --profile quick -p robigo-inputs 2>&1 | grep -E "^test |test result|panicked|FAILED"
cargo test --profile quick -p robigo-rtapi --test start_inputs 2>&1 | grep -E "^test |test result|panicked|FAILED"
# unprivileged: access(2) honours the mode bits
id tester || useradd -m tester
# (these grants are not undone: this ran on a disposable test VM, not on a
# machine anyone else uses; do not run it elsewhere as it stands)
chmod 755 /root; chmod -R a+rwX /root/rr /root/tgt/quick /root/.cache/robigo-research
I=$(find /root/tgt/quick -name 'robigo_inputs-*' -type f -executable -printf '%T@ %p\n' | sort -n | tail -1 | cut -d' ' -f2)
T=$(find /root/tgt/quick -name 'start_inputs-*' -type f -executable -printf '%T@ %p\n' | sort -n | tail -1 | cut -d' ' -f2)
runuser -u tester -- env HOME=/home/tester LANG=C.UTF-8 ROBIGO_RESEARCH_CACHE=/root/.cache/robigo-research bash -c "cd /root/rr/crates/robigo-inputs && $I 2>&1 | grep -E '^test |test result|panicked'"
runuser -u tester -- env HOME=/home/tester LANG=C.UTF-8 ROBIGO_RESEARCH_CACHE=/root/.cache/robigo-research bash -c "cd /root/rr/crates/robigo-rtapi && $T 2>&1 | grep -E '^test |test result|panicked|left|right'"
echo "exit 0"
