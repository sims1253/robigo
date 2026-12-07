"""The old runtime's benchmark suites and how one program is measured
(scripts/perf.py run, the `perf` job): the suites, their programs, the
command and the callgrind run of one program, which GNU R's records in the
job's cache depend on (scripts/perf-gnur.py). perf.py re-exports every
name, so `perf.<name>` stays the API; robigo-rt's rows and starts are
perf.py's own."""

import hashlib
import json
import os
import re
import subprocess
import tempfile
import time
import tomllib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CACHE = os.environ.get("ROBIGO_BENCH_CACHE", os.path.expanduser("~/.cache/robigo-bench"))

BASE_ENV = {"LANGUAGE": "en", "LC_ALL": "C.UTF-8", "TZ": "UTC", "R_ENVIRON_USER": "", "R_PROFILE_USER": ""}

DRIVER = """setwd({dir!r})
source({file!r})
.n <- {param}
.r <- if (length(formals(execute)) > 0) execute(.n) else {{ for (.i in seq_len(.n)) .v <- execute(); .v }}
if (exists("verifyResult", mode = "function")) cat("verified:", isTRUE(verifyResult(.r, .n)), "\\n")
"""


def conf():
    with open(os.path.join(ROOT, "benchmarks", "benchmarks.toml"), "rb") as f:
        return tomllib.load(f)


def suite_src(name, s):
    if "dir" in s:
        return os.path.join(ROOT, s["dir"])
    return os.path.join(CACHE, name, s["commit"])


def suite_files(sname, s):
    """A directory suite's programs: the paths of its *.R files, sorted
    (what `programs` runs, and what GNU R's records depend on)."""
    src = suite_src(sname, s)
    return [os.path.join(src, fn) for fn in sorted(os.listdir(src)) if fn.endswith(".R")]


def programs(c, suite=None, rx=None):
    """[(name, suite, script_text, default_packages)]"""
    out = []
    for sname, s in c["suites"].items():
        if suite and sname != suite:
            continue
        src = suite_src(sname, s)
        pk = s.get("default_packages", "utils,stats")
        if "dir" in s:
            for path in suite_files(sname, s):
                with open(path) as f:
                    out.append((f"{sname}/{os.path.basename(path)[:-2]}", sname, f.read(), pk))
        else:
            for b in s["benchmarks"]:
                d = os.path.join(src, b["dir"])
                workdir = os.path.join(src, b.get("workdir", b["dir"]))
                out.append((f"{sname}/{b['name']}", sname,
                            DRIVER.format(dir=workdir, file=os.path.join(d, b["file"]), param=b["param"]), pk))
    if rx:
        out = [p for p in out if re.search(rx, p[0])]
    return out


def gnur_inputs(c=None):
    """The files GNU R's records in the `perf` job depend on, relative to the
    checkout, sorted: the suites' list (an external suite's pinned commit and
    parameters are in it), every directory suite's programs (`suite_files`,
    the listing `programs` runs), the known failures, and the code that
    measures and keeps them (CODE_FILES). The job's exact cache key is
    these files' hash and the measuring code's digest (perf.py's
    gnur_code_digest: cmd_run's source, the measuring environment, the R
    and the valgrind that measure); so a change to robigo-rt's rows, or to
    perf.py outside cmd_run, does not drop it. Each record also carries its
    program's and the code's digest (program_digests, code_digest), so a
    record restored from another key is reused only if both match."""
    c = c or conf()
    out = [os.path.join(ROOT, "benchmarks", "benchmarks.toml")] + [os.path.join(ROOT, f) for f in CODE_FILES]
    # (optional: perf-gnur.py reads none as no known failure)
    known = os.path.join(ROOT, "benchmarks", "gnur-known-failures.txt")
    if os.path.exists(known):
        out.append(known)
    for sname, s in c["suites"].items():
        if "dir" in s:
            out += suite_files(sname, s)
    return sorted(os.path.relpath(p, ROOT) for p in out)


# The code a GNU R record's numbers come from: this module (the programs,
# the command, the callgrind run) and perf-gnur.py (which records it keeps).
# Not perf.py: its robigo-rt side changes often and measures none of these.
CODE_FILES = ["scripts/perf_suite.py", "scripts/perf-gnur.py"]


# The environment GNU R's numbers depend on, which run_one passes on from
# its caller (R_ENABLE_JIT alone moves a loop's count threefold): the
# variables of these prefixes, after BASE_ENV, are part of the measuring
# code's digest
MEASURE_ENV = ("R_", "LANG", "LC_", "TZ", "OMP_", "OPENBLAS_", "MKL_", "MALLOC_", "GLIBC_TUNABLES", "LD_",
               "VALGRIND")


def measure_env(environ=None):
    """The measurement-relevant part of the environment run_one gives GNU R
    (BASE_ENV over `environ`), sorted."""
    env = dict(os.environ if environ is None else environ, **BASE_ENV)
    return sorted((k, v) for k, v in env.items() if k.startswith(MEASURE_ENV))


def tools_fingerprint():
    """The R and the valgrind a record is measured with: R's home, R's and
    valgrind's version lines (run_one starts R from r_home(), and callgrind
    is the other half of what counts). A tool that cannot be asked is named
    so, which differs from any version."""
    def first_line(cmd):
        try:
            p = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
        except (OSError, subprocess.SubprocessError) as e:
            return f"unavailable: {e}"
        return (p.stdout or p.stderr).splitlines()[0] if (p.stdout or p.stderr) else f"exit {p.returncode}"
    try:
        home = r_home()
    except (OSError, subprocess.SubprocessError) as e:
        home = f"unavailable: {e}"
    return "\n".join([home, first_line([os.path.join(home, "bin", "R"), "--version"]),
                      first_line([valgrind_path(), "--version"])])


def code_digest(extra=(), environ=None, tools=None):
    """The digest of what measures a record: CODE_FILES, `extra` (the
    caller's orchestration, perf.py's cmd_run), the measurement's
    environment (measure_env), and the R and valgrind that measure
    (tools_fingerprint): a record measured otherwise is not reused."""
    tools = tools_fingerprint() if tools is None else tools
    h = hashlib.sha256()
    for f in CODE_FILES:
        with open(os.path.join(ROOT, f), "rb") as fh:
            h.update(f.encode() + b"\0" + hashlib.sha256(fh.read()).digest())
    for x in extra:
        h.update(b"\0extra\0" + x.encode())
    h.update(b"\0env\0" + json.dumps(measure_env(environ)).encode())
    h.update(b"\0tools\0" + tools.encode())
    return h.hexdigest()[:16]


def program_digests(c=None):
    """{name: digest} of every program, from what decides its run: its name,
    its package set and its script as run. A directory suite's program is
    its file's text; an external suite's is the pinned commit (which fixes
    its files), its entry (directory, file, work directory, parameter) and
    DRIVER, the text that sources it."""
    c = c or conf()
    out = {}
    for sname, s in c["suites"].items():
        pk = s.get("default_packages", "utils,stats")
        if "dir" in s:
            for path in suite_files(sname, s):
                with open(path, "rb") as f:
                    body = f.read()
                out[f"{sname}/{os.path.basename(path)[:-2]}"] = _digest(["dir", pk, body])
        else:
            for b in s["benchmarks"]:
                entry = json.dumps(b, sort_keys=True).encode()
                out[f"{sname}/{b['name']}"] = _digest(["repo", pk, s["repo"].encode(), s["commit"].encode(), entry,
                                                       DRIVER.encode()])
    return out


def _digest(parts):
    h = hashlib.sha256()
    for x in parts:
        x = x.encode() if isinstance(x, str) else x
        h.update(len(x).to_bytes(8, "little") + x)
    return h.hexdigest()[:16]


def r_home():
    if os.environ.get("R_HOME_DIR"):
        return os.environ["R_HOME_DIR"]
    return subprocess.run(["R", "RHOME"], capture_output=True, text=True, check=True).stdout.strip()


def is_rt_binary(robigo):
    """True when `robigo` names a robigo-rt binary."""
    return bool(robigo) and os.path.basename(robigo).startswith("robigo-rt")


def rt_oracle_rscript():
    """Executable GNU R 4.6.2 Rscript oracle when installed locally, else None."""
    cand = os.environ.get("ROBIGO_RT_ORACLE_RSCRIPT") or os.path.expanduser("~/.cache/robigo-oracle/4.6.2/bin/Rscript")
    return cand if os.path.isfile(cand) and os.access(cand, os.X_OK) else None


def run_env(runtime, robigo, pk, rt=False, checkout=None):
    """Process environment for one benchmark run.

    Post-flip `robigo` (and `robigo-rt`) resolves its own `.robigo/rt-home-db`
    via `ROBIGO_RT_CHECKOUT` and warns on stdout if `R_HOME` points at GNU R's
    tree, so `R_HOME` is omitted for robigo runs.
    """
    if runtime == "robigo":
        env = dict(os.environ, **BASE_ENV, R_DEFAULT_PACKAGES=pk)
        env.pop("R_HOME", None)
        if checkout:
            env["ROBIGO_RT_CHECKOUT"] = checkout
        else:
            env.setdefault("ROBIGO_RT_CHECKOUT", ROOT)
        return env
    home = r_home()
    env = dict(os.environ, **BASE_ENV, R_DEFAULT_PACKAGES=pk, R_HOME=home)
    # A source-built --enable-R-shlib oracle (e.g. image_oracle_4_6_2) puts
    # libR.so under <R_HOME>/lib without an ldconfig entry; running
    # <R_HOME>/bin/exec/R directly under callgrind bypasses bin/R's wrapper.
    r_lib = os.path.join(home, "lib")
    if os.path.isfile(os.path.join(r_lib, "libR.so")):
        prev = env.get("LD_LIBRARY_PATH", "")
        env["LD_LIBRARY_PATH"] = f"{r_lib}:{prev}" if prev else r_lib
    return env


def command(runtime, robigo, file, instr):
    if runtime == "robigo":
        return [robigo, "--vanilla", file]
    if instr:
        r_bin = os.environ.get("RSCRIPT_BIN") or os.path.join(r_home(), "bin", "exec", "R")
        # Under valgrind run R's executable directly (Rscript would exec it).
        return [r_bin, "--vanilla", "--no-echo", "--no-restore", "-f", file]
    if os.environ.get("RSCRIPT_BIN"):
        return [os.environ["RSCRIPT_BIN"], "--vanilla", "--no-echo", "--no-restore", "-f", file]
    if os.environ.get("R_HOME_DIR"):
        return [os.path.join(os.environ["R_HOME_DIR"], "bin", "Rscript"), "--vanilla", file]
    return ["Rscript", "--vanilla", file]


def valgrind_path():
    """$VALGRIND, the private build if there is one, or the one on PATH."""
    private = os.path.expanduser("~/.cache/rr-tools/bin/valgrind")
    return os.environ.get("VALGRIND") or (private if os.path.exists(private) else "valgrind")


def cache_counters(cgfile):
    """The cache and branch counters of a callgrind run with cache and
    branch simulation on (diagnostic: `--metric cache`; the gate stays
    instruction counts). Estimated cycles are experiments/memory/bench.py's
    sensitivity model, Ir + 10*D1m + 100*LLm — a rough machine, not a
    measurement (docs/ledger/benchmarks.md's formula, docs/ledger/memory.md
    for what it explained)."""
    events, summary = None, None
    with open(cgfile, errors="replace") as f:
        for line in f:
            if line.startswith("events: "):
                events = line[8:].split()
            elif line.startswith("summary: "):
                try:
                    summary = [int(x) for x in line[9:].split()]
                except ValueError:
                    return None
    if not events or not summary or len(events) != len(summary):
        return None
    c = dict(zip(events, summary))
    est = c.get("Ir", 0) + 10 * (c.get("D1mr", 0) + c.get("D1mw", 0)) \
        + 100 * (c.get("DLmr", 0) + c.get("DLmw", 0))
    return {k.lower(): c.get(k, 0) for k in
            ("Ir", "I1mr", "ILmr", "Dr", "D1mr", "DLmr", "Dw", "D1mw", "DLmw",
             "Bc", "Bcm", "Bi", "Bim")} | {"est_cycles": est}


def run_rt_oracle(prog, timeout, rscript=None):
    """Run one program under GNU R 4.6.2 to obtain its oracle (out, status).

    Uses a temp directory under `$HOME/.cache/robigo-bench/tmp` so the local
    Docker oracle wrapper (`-v "$HOME:$HOME"`) can always read the script even
    if the checkout itself is outside `$HOME`.
    """
    rscript = rscript or rt_oracle_rscript()
    if not rscript:
        return None
    _, _, text, pk = prog
    env = dict(os.environ, **BASE_ENV, R_DEFAULT_PACKAGES=pk)
    env.pop("R_HOME", None)
    tmp_base = os.path.join(os.path.expanduser("~"), ".cache", "robigo-bench", "tmp")
    os.makedirs(tmp_base, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="robigo-oracle-", dir=tmp_base) as tmp:
        file = os.path.join(tmp, "bench.R")
        with open(file, "w") as f:
            f.write(text)
        try:
            p = subprocess.run([rscript, "--vanilla", file], cwd=tmp, env=env, capture_output=True, timeout=timeout)
        except (OSError, subprocess.TimeoutExpired):
            return None
    return p.stdout.decode("utf-8", "replace"), p.returncode


def run_one(prog, runtime, robigo, metric, runs, valgrind, timeout, profile=None, rt=False, checkout=None):
    name, _, text, pk = prog
    env = run_env(runtime, robigo, pk, rt=rt, checkout=checkout)
    res = {}
    with tempfile.TemporaryDirectory(prefix="robigo-bench-") as tmp:
        file = os.path.join(tmp, "bench.R")
        with open(file, "w") as f:
            f.write(text)
        out = None
        if metric in ("time", "both"):
            best = None
            for _ in range(runs):
                t = time.perf_counter()
                try:
                    p = subprocess.run(command(runtime, robigo, file, False), cwd=tmp, env=env, capture_output=True,
                                       timeout=timeout)
                except subprocess.TimeoutExpired:
                    return {"error": "timeout"}
                d = time.perf_counter() - t
                best = d if best is None else min(best, d)
                out = (p.stdout, p.returncode)
            res["secs"] = round(best, 4)
        if metric in ("instr", "both", "cache"):
            cg = profile or os.path.join(tmp, "cg.out")
            sim = ["--cache-sim=yes", "--branch-sim=yes"] if metric == "cache" else []
            try:
                p = subprocess.run([valgrind, "--tool=callgrind", *sim,
                                    f"--callgrind-out-file={cg}"] +
                                   command(runtime, robigo, file, True), cwd=tmp, env=env, capture_output=True,
                                   timeout=timeout * 60)
            except subprocess.TimeoutExpired:
                return {"error": "timeout"}
            m = re.search(rb"refs:\s+([\d,]+)", p.stderr)
            if not m:
                return {"error": "valgrind: " + p.stderr[-300:].decode("utf-8", "replace")}
            res["instr"] = int(m.group(1).replace(b",", b""))
            if metric == "cache":
                res["cache"] = cache_counters(cg)
                if res["cache"] is None:
                    return {"error": "callgrind wrote no summary line (cache counters)"}
            # valgrind's own messages are on stderr; stdout is the program's.
            out = (p.stdout, p.returncode)
        res["status"] = out[1]
        res["out"] = out[0].decode("utf-8", "replace")
    return res
