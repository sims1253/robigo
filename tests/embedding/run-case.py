#!/usr/bin/env python3
"""Run one embedding case and write its output (record.sh).

    run-case.py OUT DIR NAME=VALUE ... -- PROGRAM ARG ...

runs PROGRAM in DIR with a terminal as stdin, stdout and stderr as pipes,
and only this environment: PATH, the locale and time zone below, and the
NAME=VALUEs. OUT gets

    --- stdout
    <stdout>--- stderr
    <stderr>--- status <exit status, or -signal>

crates/robigo-cli/tests/embedding.rs (fn run_case) runs a case the same way.
"""
import os
import pty
import subprocess
import sys

out, cwd, rest = sys.argv[1], sys.argv[2], sys.argv[3:]
sep = rest.index("--")
env = {
    "PATH": "/usr/local/bin:/usr/bin:/bin",
    "LANG": "C.UTF-8",
    "LC_ALL": "C.UTF-8",
    "LANGUAGE": "en",
    "TZ": "UTC",
}
env.update(kv.split("=", 1) for kv in rest[:sep])
primary, secondary = pty.openpty()
p = subprocess.run(rest[sep + 1:], cwd=cwd, env=env, stdin=secondary,
                   stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=600)
os.close(secondary)
os.close(primary)
with open(out, "wb") as f:
    f.write(b"--- stdout\n" + p.stdout + b"--- stderr\n" + p.stderr
            + b"--- status %d\n" % p.returncode)
