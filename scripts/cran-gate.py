#!/usr/bin/env python3
"""CRAN packages with compiled code, installed from source into robigo.

    scripts/cran-gate.py run [PKG...]      # install + test, compare with GNU R
    scripts/cran-gate.py try PKG[@VER]     # explore: fetch, install, test, report
    scripts/cran-gate.py install PKG...    # robigo CMD INSTALL into the cache library
    scripts/cran-gate.py test PKG...       # run the test files with robigo
    scripts/cran-gate.py record PKG...     # GNU R in the oracle image, write expected
    scripts/cran-gate.py list              # the manifest

The metric is `tests/cran/packages.tsv`: one package per line (name,
version, the directory of its test files inside the tarball, then
optional `key=value` fields: `runner=`, `needs=`, `env=`). `run` installs
each one with `robigo CMD INSTALL` from source (robigo's own `R_HOME`,
its headers, the C API its executable exports), runs its tests and
compares the outcome with GNU R 4.6.2's, recorded in
`tests/cran/expected.json` by `record` inside the `robigo-oracle:4.6.2`
docker image (GNU R built from source; `$ROBIGO_ORACLE_IMAGE` overrides;
`$ROBIGO_CRAN_NATIVE_ORACLE=1` runs the `R` on the PATH instead, for a
machine that is the oracle's environment, such as a Colab worker). A
package that installs and matches is a pass; the ratchet is the manifest,
so it never shrinks by accident: `record` is the only writer of
expected.json and it runs GNU R, never robigo.

A package that does not match GNU R yet can still be gated at what passes:
`tests/cran/known.tsv` lists, per package, the differences `run` reports
for it (`PKG<TAB>LINE`, LINE as `run` prints it; a line listed twice is a
difference that occurs twice), each under a comment that names its cause
and owner. The package passes when its differences are
exactly those: a new one fails, and so does a listed one that went away
(remove its line in the same change).

Runners (`runner=`):
  shim      (default) `tests/cran/shim.R`, a minimal tinytest/testthat that
            counts expectations in the test files of the unpacked tarball.
  tinytest  `tests/cran/tinytest.R`: the real tinytest on the installed
            tests, compared per file and per failing expectation.
  datatable `tests/cran/datatable.R`: data.table's own test.data.table()
            on each script its tests/*.R run, compared per script and per
            failing test number.
`needs=PKG@VER,...` are installed first into the same library (from source
too, on both sides); `env=NAME=VALUE` (repeatable) is set for the test run.
The test run gets `R_LIBS` pointing at the library, so R processes the
tests start themselves find the packages; user and site libraries are
switched off on both sides (`R_LIBS_USER`, `R_LIBS_SITE`), so what else
is installed on the machine cannot change which tests run.

Package sources are downloaded into `$ROBIGO_CRAN_CACHE` (default
`~/.cache/robigo-cran`, never committed): `src/` the tarballs, `build/`
the unpacked trees, `lib-rt/` robigo's installs, `lib-oracle/IMAGE/PKG-VER-KEY/` GNU R's.

A C API bug can show up as a hang, not a failure, so each robigo step has a
time limit (`$ROBIGO_CRAN_INSTALL_TIMEOUT`, `$ROBIGO_CRAN_TEST_TIMEOUT`, in
seconds). A step over its limit has its whole process group killed and the
package's outcome is `timeout`.
"""
import argparse
import collections
import concurrent.futures
import fcntl
import hashlib
import http.client
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tarfile
import threading
import time
import urllib.request
from typing import NamedTuple

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
MANIFEST = os.path.join(ROOT, "tests", "cran", "packages.tsv")
EXPECTED = os.path.join(ROOT, "tests", "cran", "expected.json")
KNOWN = os.path.join(ROOT, "tests", "cran", "known.tsv")
# Installs and test runs see only the library they are given (R_LIBS):
# user and site libraries name a path that does not exist, and so do the
# user's and the site's startup files (an Renviron could set R_LIBS_USER
# back; R CMD INSTALL reads them), so a package installed elsewhere cannot
# switch on optional tests, or satisfy a dependency, on one side only.
NO_LIBRARY = "/nonexistent/robigo-cran-no-library"
# (R_TESTS too: base's Rprofile sources the file it names even under
# --vanilla)
ISOLATED = (("R_LIBS_USER", NO_LIBRARY), ("R_LIBS_SITE", NO_LIBRARY),
            ("R_ENVIRON_USER", NO_LIBRARY), ("R_PROFILE_USER", NO_LIBRARY),
            ("R_ENVIRON", NO_LIBRARY), ("R_PROFILE", NO_LIBRARY), ("R_TESTS", ""))
SHIM = os.path.join(ROOT, "tests", "cran", "shim.R")
TINYTEST = os.path.join(ROOT, "tests", "cran", "tinytest.R")
DATATABLE = os.path.join(ROOT, "tests", "cran", "datatable.R")
DATATABLE_TESTS = "inst/tests"
RUNNERS = ("shim", "tinytest", "datatable")
CACHE = os.environ.get("ROBIGO_CRAN_CACHE", os.path.expanduser("~/.cache/robigo-cran"))
REPO = os.environ.get("ROBIGO_CRAN_REPO", "https://cran.r-project.org/src/contrib")
ORACLE_IMAGE = os.environ.get("ROBIGO_ORACLE_IMAGE", "robigo-oracle:4.6.2")
# `docker run` options every oracle container gets: the memory cap, the
# caller's uid (so the shared cache never holds root-owned files) and, on a
# shared machine, `$ROBIGO_ORACLE_CPUSET` (e.g. "18-23").
DOCKER_RUN = ["docker", "run", "--rm", "--memory", "3g", "--memory-swap", "3g",
              "--user", f"{os.getuid()}:{os.getgid()}", "-e", "HOME=/tmp"]
if os.environ.get("ROBIGO_ORACLE_CPUSET"):
    DOCKER_RUN += ["--cpuset-cpus", os.environ["ROBIGO_ORACLE_CPUSET"]]
# Inside the oracle's environment already (no docker): run its `R` directly.
NATIVE_ORACLE = bool(os.environ.get("ROBIGO_CRAN_NATIVE_ORACLE"))
ROBIGO = os.environ.get("ROBIGO", os.path.join(ROOT, ".robigo", "bin", "robigo"))
USE_RT = False
_RT_BIN = None


def robigo_bin():
    global _RT_BIN
    if not USE_RT:
        return ROBIGO
    if _RT_BIN is None:
        sys.path.insert(0, os.path.join(ROOT, "scripts"))
        import corpus
        _RT_BIN = corpus.robigo_rt_path(None)
    return _RT_BIN


def cache_lib():
    return os.path.join(CACHE, "lib-rt")
# The oracle's environment, as scripts/regen-expected.sh uses it.
ENV = dict(os.environ, LANGUAGE="en", LC_ALL="C.UTF-8", TZ="UTC")
ENV.pop("R_HOME", None)
ENV.pop("R_PROFILE_USER", None)
# a package's own settings from the caller's shell (R_DATATABLE_NUM_THREADS:
# data.table's tests clear and re-read it, so an inherited value changes
# which of them pass; TEST_DATA_TABLE_MEMTEST runs gc() after every test);
# docker's oracle starts without them too
for _k in [k for k in ENV if k.startswith(("R_DATATABLE_", "TEST_DATA_TABLE_", "OMP_"))]:
    del ENV[_k]
# On CI the whole gate, compiling included, takes about a minute for two
# packages: at least ten times that for one step, more for installs because
# the popular set has bigger C++ than fastmap and digest.
INSTALL_TIMEOUT = int(os.environ.get("ROBIGO_CRAN_INSTALL_TIMEOUT", 900))
TEST_TIMEOUT = int(os.environ.get("ROBIGO_CRAN_TEST_TIMEOUT", 600))
# robigo's start alone (asking it for R.home()).
START_TIMEOUT = 60
# How long a timed-out step gets to stop on SIGTERM before SIGKILL.
KILL_GRACE = 5


def die(msg):
    sys.exit(f"cran-gate: {msg}")


def memory_cap(cmd):
    """Run under the shared machine's memory cap (docs/ledger/core.md)."""
    cap = os.environ.get("ROBIGO_NO_MEMORY_CAP")
    if cap:
        return cmd
    run = shutil.which("systemd-run")
    if not run:
        return cmd
    return [run, "--user", "--scope", "-q", "-p", "MemoryMax=3G",
            "-p", "MemorySwapMax=0"] + cmd


class StepTimeout(Exception):
    """A step went over its time limit: the outcome `timeout`."""

    def __init__(self, step, limit, output):
        super().__init__(f"{step} timed out after {limit}s")
        self.step, self.limit, self.output = step, limit, output


def run_step(step, cmd, limit, env=ENV):
    """Run `cmd` in its own process group, killed whole after `limit` seconds.

    R CMD INSTALL spawns compilers and test processes, so killing only the
    direct child would leave them running. `systemd-run --scope` execs the
    command, so it is the group's leader under the memory cap too.
    """
    p = subprocess.Popen(memory_cap(cmd), env=env, start_new_session=True, text=True,
                         stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try:
        out, err = p.communicate(timeout=limit)
    except subprocess.TimeoutExpired:
        os.killpg(p.pid, signal.SIGTERM)
        try:
            p.wait(KILL_GRACE)
        except subprocess.TimeoutExpired:
            pass
        # The leader exiting says nothing about the rest of its group.
        try:
            os.killpg(p.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        try:
            out, err = p.communicate(timeout=KILL_GRACE)
        except subprocess.TimeoutExpired:
            # A process that left the group still holds the pipes.
            out, err = "", ""
        raise StepTimeout(step, limit, out + err) from None
    return subprocess.CompletedProcess(cmd, p.returncode, out, err)


class Pkg(NamedTuple):
    """One line of the manifest (or a package named on the command line)."""
    name: str
    version: str
    tests: str
    runner: str = "shim"
    needs: tuple = ()   # ((name, version), ...), installed first
    env: tuple = ()     # (("NAME", "VALUE"), ...), set for the test run


def parse_line(line):
    fields = line.split()
    if len(fields) < 3:
        die(f"bad manifest line: {line!r}")
    name, version, tests = fields[:3]
    runner, needs, env = "shim", [], []
    for opt in fields[3:]:
        key, eq, val = opt.partition("=")
        if not eq or not val:
            die(f"{name}: bad field {opt!r} (want key=value)")
        if key == "runner":
            if val not in RUNNERS:
                die(f"{name}: unknown runner {val!r} (one of {', '.join(RUNNERS)})")
            runner = val
        elif key == "needs":
            for spec in val.split(","):
                n, _, v = spec.partition("@")
                if not v:
                    die(f"{name}: needs {spec!r} without @VERSION")
                needs.append((n, v))
        elif key == "env":
            k, eq2, v = val.partition("=")
            if not eq2:
                die(f"{name}: env {val!r} without =VALUE")
            env.append((k, v))
        else:
            die(f"{name}: unknown field {key!r}")
    return Pkg(name, version, tests, runner, tuple(needs), tuple(env))


def manifest():
    """[Pkg], in file order."""
    if not os.path.exists(MANIFEST):
        return []
    with open(MANIFEST) as f:
        lines = [ln.split("#", 1)[0].strip() for ln in f]
    return [parse_line(ln) for ln in lines if ln]


def entry(name):
    for e in manifest():
        if e.name == name:
            return e
    return None


_FETCH_LOCKS = {}
_FETCH_LOCKS_GUARD = threading.Lock()


def _fetch_lock(key):
    with _FETCH_LOCKS_GUARD:
        lock = _FETCH_LOCKS.get(key)
        if lock is None:
            lock = threading.Lock()
            _FETCH_LOCKS[key] = lock
        return lock


def fetch(name, version):
    src = os.path.join(CACHE, "src", f"{name}_{version}.tar.gz")
    build = os.path.join(CACHE, "build", f"{name}-{version}")
    os.makedirs(os.path.dirname(src), exist_ok=True)
    os.makedirs(os.path.dirname(build), exist_ok=True)
    with _fetch_lock((name, version)), open(build + ".lock", "w") as lf:
        fcntl.flock(lf, fcntl.LOCK_EX)
        if not os.path.exists(src):
            url = f"{REPO}/{name}_{version}.tar.gz"
            print(f"fetching {url}", flush=True)
            tmp_src = f"{src}.tmp.{os.getpid()}.{threading.get_ident()}"
            # CRAN now and then drops a connection; retry a few times before giving up.
            for attempt in range(1, 4):
                try:
                    with urllib.request.urlopen(url, timeout=120) as r, open(tmp_src, "wb") as f:
                        shutil.copyfileobj(r, f)
                    # Validate the full tarball before publishing into the cached src/ dir.
                    with tarfile.open(tmp_src) as t:
                        t.getmembers()
                    os.replace(tmp_src, src)
                    break
                except (OSError, http.client.HTTPException, tarfile.TarError):
                    if os.path.exists(tmp_src):
                        os.remove(tmp_src)
                    if attempt == 3:
                        raise
                    time.sleep(5 * attempt)
                except BaseException:
                    if os.path.exists(tmp_src):
                        os.remove(tmp_src)
                    raise
        stamp = os.path.join(build, ".version")
        have = open(stamp).read().strip() if os.path.exists(stamp) else None
        if have != version:
            shutil.rmtree(build, ignore_errors=True)
            os.makedirs(build, exist_ok=True)
            try:
                with tarfile.open(src) as t:
                    t.extractall(build)
            except (tarfile.TarError, EOFError):
                if os.path.exists(src):
                    os.remove(src)
                raise
            open(stamp, "w").write(version)
    return src, os.path.join(build, name)


def robigo_install(src, lib):
    os.makedirs(lib, exist_ok=True)
    bin_path = robigo_bin()
    env = dict(ENV, MAKEFLAGS=os.environ.get("MAKEFLAGS", "-j2"))
    env["ROBIGO"] = os.path.abspath(bin_path)
    env["ROBIGO_RT_BIN"] = os.path.abspath(bin_path)
    env["R_LIBS"] = lib
    env.update(ISOLATED)
    cmd = [bin_path, "CMD", "INSTALL", f"--library={lib}", src]
    p = run_step("install", cmd, INSTALL_TIMEOUT, env=env)
    if p.returncode != 0:
        tail = "\n".join((p.stdout + p.stderr).strip().splitlines()[-25:])
        die(f"{os.path.basename(bin_path)} CMD INSTALL {os.path.basename(src)} failed:\n{tail}")
    return p.stdout + p.stderr


def oracle_path(path):
    """`path` as GNU R sees it: the same path natively, under /cache or
    /repo in the container."""
    if NATIVE_ORACLE:
        return path
    for host, mnt in ((CACHE, "/cache"), (ROOT, "/repo")):
        rel = os.path.relpath(path, host)
        if not rel.startswith(".."):
            return mnt if rel == "." else f"{mnt}/{rel}"
    die(f"{path} is neither in {CACHE} nor in {ROOT}")


def oracle_run(argv, env=()):
    """Run `argv` (paths already through oracle_path) with GNU R: in the
    oracle image, or natively with $ROBIGO_CRAN_NATIVE_ORACLE."""
    if NATIVE_ORACLE:
        return subprocess.run(argv, capture_output=True, text=True,
                              env=dict(ENV, HOME=os.environ.get("HOME", "/tmp"), **dict(env)))
    cmd = list(DOCKER_RUN)
    for k, v in (("LANGUAGE", "en"), ("LC_ALL", "C.UTF-8"), ("TZ", "UTC")) + tuple(env):
        cmd += ["-e", f"{k}={v}"]
    cmd += ["-v", f"{CACHE}:/cache", "-v", f"{ROOT}:/repo:ro", "-w", "/tmp", ORACLE_IMAGE]
    return subprocess.run(cmd + argv, capture_output=True, text=True)


def oracle_lib(oracle, pkg):
    """GNU R's library for `pkg`: one per image (natively, per R version), so
    a package built by another GNU R is never reused, and one per package
    and its needs, as robigo's (rt_lib_dir), so what an earlier recording
    installed cannot switch on optional tests."""
    tag = f"native-{oracle}" if NATIVE_ORACLE else ORACLE_IMAGE
    key = hashlib.sha256(f"{pkg.version}\t{pkg.needs}".encode()).hexdigest()[:12]
    return os.path.join(CACHE, "lib-oracle", re.sub(r"[^A-Za-z0-9._-]", "_", tag), f"{pkg.name}-{pkg.version}-{key}")


def oracle_install(src, lib):
    """Install with GNU R (the same sources)."""
    os.makedirs(lib, exist_ok=True)
    p = oracle_run(["R", "CMD", "INSTALL", f"--library={oracle_path(lib)}", oracle_path(src)],
                   env=(("R_LIBS", oracle_path(lib)), ("MAKEFLAGS", os.environ.get("MAKEFLAGS", "-j2"))) + ISOLATED)
    if p.returncode != 0:
        tail = "\n".join((p.stdout + p.stderr).strip().splitlines()[-25:])
        die(f"GNU R could not install {os.path.basename(src)}:\n{tail}")


def oracle_version():
    """The GNU R that records, as `R.version.string` (stored with each result)."""
    p = oracle_run(["Rscript", "-e", "cat(R.version.string)"], env=ISOLATED)
    if p.returncode != 0 or not p.stdout.startswith("R version "):
        where = "on the PATH" if NATIVE_ORACLE else f"in {ORACLE_IMAGE}"
        die(f"cannot run GNU R {where}: {p.stdout}{p.stderr}")
    return p.stdout.strip()


def installed_version(lib, name):
    """The Version of `name` installed in `lib`, None if it is not."""
    if not os.path.isfile(os.path.join(lib, name, "Meta", "package.rds")):
        return None
    with open(os.path.join(lib, name, "DESCRIPTION"), encoding="utf-8", errors="replace") as f:
        for line in f:
            if line.startswith("Version:"):
                return line.split(":", 1)[1].strip()
    return None


def canonical_version(v):
    """`v` as packageVersion() prints it: 7.3-65 is 7.3.65, 01.002 is 1.2."""
    return ".".join(str(int(x)) if x.isdigit() else x for x in re.split(r"[-.]", v))


def install_into(pkg, lib, install):
    """Install `pkg`'s needs, then `pkg`, into `lib` with `install(src, lib)`,
    each one unless that version is there already."""
    for name, version in pkg.needs + ((pkg.name, pkg.version),):
        if installed_version(lib, name) != version:
            src, _ = fetch(name, version)
            install(src, lib)


def test_argv(r_bin, pkg, tree, lib, path=lambda p: p):
    """The test run's command line for runner `pkg.runner`, by `r_bin`."""
    if pkg.runner == "datatable":
        return [r_bin, "--vanilla", "--quiet", "-f", path(DATATABLE), "--args", pkg.name]
    if pkg.runner == "tinytest":
        # the installed copy: the tarball's inst/X is installed as X (none
        # given: the runner's default, tinytest)
        installed = pkg.tests.removeprefix("inst/")
        return [r_bin, "--vanilla", "--quiet", "-f", path(TINYTEST), "--args", pkg.name] + [installed] * bool(installed)
    tdir = os.path.join(tree, pkg.tests)
    if not os.path.isdir(tdir):
        die(f"{pkg.name}: no tests directory {pkg.tests} in {tree}")
    return [r_bin, "--vanilla", "--quiet", "-f", path(SHIM), "--args",
            pkg.name, path(tdir), path(lib)]


class Outcome(NamedTuple):
    version: str
    passed: int
    failed: int
    fails: list   # one line per failed expectation
    files: list   # tinytest runner: one `FILE: ...` line per test file
    notes: tuple = ()  # `# ...` lines: shown with a difference, not compared


VERDICT = r"^(\S+) (\S+): (\d+) expectations passed, (\d+) failed$"


def report(out, status=0):
    """The runner's verdict as an Outcome; a run that did not exit 0 has
    none, whatever it printed (a crash at shutdown after the summary)."""
    if status != 0:
        tail = "\n".join(out.strip().splitlines()[-25:])
        die(f"the test run exited with status {status}:\n{tail}")
    m = None
    fails, files, notes = [], [], []
    for line in out.splitlines():
        m2 = re.match(VERDICT, line)
        if m2:
            m = (m2.group(2), int(m2.group(3)), int(m2.group(4)))
        elif line.startswith(" - "):
            fails.append(line[3:])
        elif line.startswith("= "):
            files.append(line[2:])
        elif line.startswith("# "):
            notes.append(line[2:])
    # why a script stopped: what the harness printed while it ran (stdout
    # and stderr, each cut into scripts by the runner's `@@ start SCRIPT`
    # lines; without them, the whole run), its last 20 lines
    segs, cur, marked = {}, None, False
    for x in out.splitlines():
        if x.startswith("@@ start"):
            cur, marked = x[len("@@ start"):].strip(), True
        # (not the runner's own lines, nor R echoing the runner's code)
        elif x.strip() and not x.startswith(("= ", " - ", "# ", "> ", "+ ")) and not re.match(VERDICT, x):
            segs.setdefault(cur, []).append(x)
    for f in files:
        if f.endswith(": stopped outside test()"):
            name = f[:-len(": stopped outside test()")]
            # (a run without markers: all of it)
            rest = segs.get(name, []) if marked else segs.get(None, [])
            notes += [f"output: {name}: {x}" for x in rest[-20:]] or [f"output: {name}: (none)"]
    if m is None:
        die(f"no verdict from the test runner:\n{out}")
    return Outcome(*m, fails, files, tuple(notes))


_HOME = {}
_HOME_LOCK = threading.Lock()


def robigo_home():
    """R.home() of the binary under test ("" if it fails to start). A
    start that hangs is the outcome `timeout`, as any other step's."""
    b = robigo_bin()
    with _HOME_LOCK:
        if b not in _HOME:
            p = run_step("start", [b, "--vanilla", "--slave", "-e", "cat(R.home())"], START_TIMEOUT)
            _HOME[b] = p.stdout.strip() if p.returncode == 0 else ""
        return _HOME[b]


def rt_lib_dir(pkg):
    """Per-(package, needs, runtime-build) library directory so concurrent
    runs and runtime rebuilds never collide or reuse a stale install."""
    bin_path = os.path.realpath(robigo_bin())
    try:
        st = os.stat(bin_path)
        sig = f"{pkg.version}\t{pkg.needs}\t{bin_path}\t{st.st_size}:{st.st_mtime_ns}"
    except OSError:
        sig = f"{pkg.version}\t{pkg.needs}\t{bin_path}\tmissing"
    # the R_HOME tree the binary boots from (its headers, Makeconf), by its stamp
    tree_stamp = os.path.join(robigo_home(), ".rt-home-db")
    if os.path.isfile(tree_stamp):
        with open(tree_stamp) as f:
            sig += "\t" + f.read().strip()
    key = hashlib.sha256(sig.encode()).hexdigest()[:12]
    return os.path.join(CACHE, "lib-rt", f"{pkg.name}-{pkg.version}-{key}")


def robigo_test(pkg):
    """Install `pkg` (and its needs) with robigo and run its tests: an Outcome."""
    _, tree = fetch(pkg.name, pkg.version)
    lib = rt_lib_dir(pkg)
    os.makedirs(os.path.dirname(lib), exist_ok=True)
    with open(lib + ".lock", "w") as lf:
        fcntl.flock(lf, fcntl.LOCK_EX)
        install_into(pkg, lib, robigo_install)
    env = dict(ENV, R_LIBS=lib, **dict(ISOLATED + pkg.env))
    p = run_step("test", test_argv(robigo_bin(), pkg, tree, lib), TEST_TIMEOUT, env=env)
    return report(p.stdout + p.stderr, p.returncode)


def cmd_list(_):
    for e in manifest():
        extra = " ".join([f"runner={e.runner}"] * (e.runner != "shim")
                         + [f"needs={n}@{v}" for n, v in e.needs]
                         + [f"env={k}={v}" for k, v in e.env])
        print(f"{e.name:16} {e.version:12} {e.tests:16} {extra}".rstrip())


def cmd_install(a):
    lib = cache_lib()
    for spec in a.pkgs:
        e = resolve(spec)
        src, _ = fetch(e.name, e.version)
        print(robigo_install(src, lib).strip())


def resolve(spec, tests=None, runner=None):
    """PKG or PKG@VER as a Pkg: the manifest's line (its version replaced by
    VER when given), else a package with default fields."""
    name, _, version = spec.partition("@")
    e = entry(name)
    if e is None:
        if not version:
            die(f"{name}: no version given and not in {os.path.relpath(MANIFEST, ROOT)}")
        e = Pkg(name, version, tests or "")
    e = e._replace(version=version or e.version)
    if tests:
        e = e._replace(tests=tests)
    if runner:
        e = e._replace(runner=runner)
    if e.runner == "datatable" and e.tests != DATATABLE_TESTS:
        # (test.data.table() runs the installed copy of inst/tests)
        die(f"{name}: the datatable runner runs {DATATABLE_TESTS}, not {e.tests!r}")
    return e


def show(name, got, note=""):
    print(f"{name} {got.version}: {got.passed} passed, {got.failed} failed{note}")


def cmd_test(a):
    for spec in a.pkgs:
        e = resolve(spec, a.tests)
        got = robigo_test(e if e.tests else e._replace(tests="tests/testthat"))
        show(e.name, got)
        for f in got.fails:
            print(f" - {f}")


def cmd_try(a):
    """Explore: fetch, install, test one package and report where it stops."""
    e = resolve(a.pkg, a.tests, a.runner)
    _, tree = fetch(e.name, e.version)
    if not e.tests and e.runner == "shim":
        for cand in ("tests/testthat", "inst/tinytest", "tests", "inst/tests"):
            if os.path.isdir(os.path.join(tree, cand)):
                e = e._replace(tests=cand)
                break
        else:
            print(f"{e.name} {e.version}: no test directory found")
            return
    try:
        got = robigo_test(e)
    except SystemExit as ex:
        print(f"{e.name} {e.version}: FAILED")
        print(ex)
        return
    show(e.name, got, f"  ({e.runner}: {e.tests})")
    for f in got.files:
        print(f" = {f}")
    for f in got.fails[: a.show]:
        print(f" - {f}")
    if got.failed > a.show:
        print(f" - ... {got.failed - a.show} more")
    for n in got.notes:
        print(f" note: {n}")


def cmd_record(a):
    """GNU R (the oracle image, or natively): what the packages' tests do there."""
    exp = json.load(open(EXPECTED)) if os.path.exists(EXPECTED) else {}
    specs = a.pkgs or [f"{e.name}@{e.version}" for e in manifest()]
    oracle = oracle_version()
    for spec in specs:
        e = resolve(spec, a.tests)
        if not e.tests:
            die(f"{e.name}: pass --tests")
        lib = oracle_lib(oracle, e)
        _, tree = fetch(e.name, e.version)
        install_into(e, lib, oracle_install)
        argv = test_argv("R", e, tree, lib, path=oracle_path)
        p = oracle_run(argv, env=(("R_LIBS", oracle_path(lib)),) + ISOLATED + e.env)
        got = report((p.stdout or "") + (p.stderr or ""), p.returncode)
        if canonical_version(got.version) != canonical_version(e.version):
            die(f"{e.name}: GNU R ran version {got.version}, not {e.version}")
        why = unrecordable(got)
        if why:
            die(f"{e.name}: not recorded: {why}" + "".join(f"\n  note: {n}" for n in got.notes))
        rec = {"version": got.version, "tests": e.tests, "oracle": oracle,
               "passed": got.passed, "failed": got.failed, "failures": got.fails}
        if e.runner != "shim":
            rec["runner"] = e.runner
            rec["files"] = got.files
        exp[e.name] = rec
        show(e.name, got, "  (GNU R)")
        for f in got.files:
            print(f" = {f}")
        for f in got.fails:
            print(f" - {f}")
    os.makedirs(os.path.dirname(EXPECTED), exist_ok=True)
    with open(EXPECTED, "w") as f:
        json.dump(dict(sorted(exp.items())), f, indent=1)
        f.write("\n")
    print(f"recorded {len(specs)} package(s) in {os.path.relpath(EXPECTED, ROOT)}")


def known_differences(path=KNOWN):
    """tests/cran/known.tsv: {package: [difference line, ...]} (`#` comments
    and blank lines skipped)."""
    out = {}
    if not os.path.exists(path):
        return out
    with open(path) as f:
        for n, line in enumerate(f, 1):
            line = line.rstrip("\n")
            if not line.strip() or line.startswith("#"):
                continue
            name, tab, diff = line.partition("\t")
            # (as `run --diff` prints it, indented, or not; the end as it is)
            diff = diff.lstrip()
            if not tab or not name or not diff.strip():
                die(f"{os.path.relpath(path, ROOT)}:{n}: not PKG<TAB>DIFFERENCE")
            # (a line listed twice is a difference that occurs twice)
            out.setdefault(name, []).append(diff)
    return out


def unrecordable(got):
    """Why GNU R's outcome cannot be the baseline ("" if it can): no tests
    ran, or a test file or script stopped before its tests (a recording
    must be of the tests, not of the machine it ran on). A failing test,
    an error inside one included, is a result like any other: recorded,
    and robigo must fail it the same way."""
    if got.passed + got.failed == 0:
        return "no tests ran"
    # (the tinytest runner's file that errored, `FILE: error MSG`; the
    # datatable runner's script that stopped, `SCRIPT: stopped outside
    # test()`; the shim's file that errored outside an expectation, its
    # note `aborted FILE`)
    stopped = [f for f in got.files if f.endswith(": stopped outside test()") or re.match(r".+\.[RrSsQq]: error ", f)]
    stopped += [n for n in got.notes if n.startswith("aborted ")]
    if stopped:
        return f"stopped: {'; '.join(stopped)}"
    # data.table's runner asks for two threads; fewer skips tests (a CPU
    # set of one, an OpenMP limit)
    threads = [f for f in got.files if re.fullmatch(r"getDTthreads\(\): \d+", f) and f != "getDTthreads(): 2"]
    return f"{threads[0]}, not 2 (some tests need two)" if threads else ""


def differences(got, want):
    """What differs from GNU R's recording, as `robigo only:` / `GNU R only:`
    lines: the version and totals, the per-file lines, then the failing
    expectations."""
    out = []
    if got.version != want["version"]:
        out += [f"robigo only: version {got.version}", f"GNU R only:  version {want['version']}"]
    if (got.passed, got.failed) != (want["passed"], want["failed"]):
        out += [f"robigo only: total {got.passed} passed, {got.failed} failed",
                f"GNU R only:  total {want['passed']} passed, {want['failed']} failed"]
    for kind, mine, theirs in (("file", got.files, want.get("files", [])),
                               ("expectation", got.fails, want.get("failures", []))):
        out += [f"robigo only: {kind} {x}" for x in only(mine, theirs)]
        out += [f"GNU R only:  {kind} {x}" for x in only(theirs, mine)]
    return out


def only(a, b):
    """The lines of `a` that `b` lacks, counted as a multiset (a line twice
    in `a` and once in `b` is once in the result), in `a`'s order."""
    left = collections.Counter(b)
    out = []
    for x in a:
        if left[x]:
            left[x] -= 1
        else:
            out.append(x)
    return out


def judge(got, want, known):
    """(matches, what to print): the outcome matches when its differences
    from GNU R's are exactly the known ones."""
    diff = differences(got, want)
    new = [f"  {d}" for d in only(diff, known)]
    gone = [f"  no longer differs (remove from {os.path.relpath(KNOWN, ROOT)}): {k}" for k in only(known, diff)]
    return not new and not gone, new + gone


def _eval_pkg(e):
    try:
        return ("ok", robigo_test(e))
    except StepTimeout as ex:
        return ("timeout", ex)
    except SystemExit as ex:
        return ("exit", ex)
    except Exception as ex:
        # A fetch that exhausted retries (e.g. dropped CRAN connection) or a
        # corrupt tarball: attribute to this package and still report the rest.
        # Include the class name so infra errors stay distinct from die() text.
        return ("exit", Exception(f"{type(ex).__name__}: {ex}"))


def cmd_run(a):
    exp = json.load(open(EXPECTED)) if os.path.exists(EXPECTED) else {}
    known = known_differences()
    specs = a.pkgs or [f"{e.name}@{e.version}" for e in manifest()]
    resolved = []
    for spec in specs:
        e = resolve(spec, a.tests)
        if not e.tests:
            # an unlisted package: the tarball's root is no tests directory
            die(f"{e.name}: pass --tests")
        resolved.append(e)
    ok, bad = [], []

    def report_one(e, result):
        kind, payload = result
        name, version = e.name, e.version
        want = exp.get(name)
        if kind == "timeout":
            ex = payload
            outcome = f"{ex.step} after {ex.limit}s"
            bad.append((name, f"timeout ({outcome})"))
            print(f"{name} {version}: TIMEOUT ({outcome})")
            if a.diff:
                print(ex.output)
            return
        if kind == "exit":
            ex = payload
            # an install that failed, a test run that exited nonzero, or a fetch error
            # the headline alone, without the colon that led to its tail
            why = str(ex).removeprefix("cran-gate: ").split("\n", 1)[0].rstrip(":")
            bad.append((name, why))
            print(f"{name} {version}: FAIL ({why})")
            if a.diff:
                print(ex)
            return
        got = payload
        if want is None:
            show(name, got, "  (not recorded)")
            bad.append((name, "not recorded"))
            return
        # the same version, counts per file and in total, and the same
        # expectations fail, but for the known differences
        mine = known.get(name, [])
        same, diff = judge(got, want, mine)
        if same:
            ok.append(name)
            show(name, got, f"  (GNU R: same but {len(mine)} known)" if mine else "  (GNU R: same)")
            if a.diff:
                for line in mine:
                    print(f"  known: {line}")
        else:
            bad.append((name, f"{got.passed}/{got.failed} vs GNU R {want['passed']}/{want['failed']}"
                        + (f", {len(mine)} known difference(s)" if mine else "")))
            show(name, got, f" (GNU R {want['version']}: {want['passed']}/{want['failed']})")
            for line in diff if a.diff else diff[:10]:
                print(line)
            for note in got.notes:
                print(f"  note: {note}")
            if not a.diff and len(diff) > 10:
                print(f"  ... {len(diff) - 10} more (--diff)")

    jobs = max(1, int(getattr(a, "jobs", 1) or 1))
    if jobs > 1 and len(resolved) > 1:
        pool = concurrent.futures.ThreadPoolExecutor(max_workers=min(jobs, len(resolved)))
        try:
            results = list(pool.map(_eval_pkg, resolved))
        except BaseException:
            pool.shutdown(wait=True, cancel_futures=True)
            raise
        pool.shutdown(wait=True)
        for e, result in zip(resolved, results):
            report_one(e, result)
    else:
        for e in resolved:
            report_one(e, _eval_pkg(e))
    print(f"\n{len(ok)}/{len(ok) + len(bad)} package(s) match GNU R"
          + (f"; failing: {', '.join(n for n, _ in bad)}" if bad else ""))
    if bad:
        for name, why in bad:
            print(f" - {name}: {why}")
        sys.exit(1)


def main():
    global USE_RT
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("--rt", action="store_true", help="use robigo-rt (via scripts/corpus.py)")
    sub = p.add_subparsers(dest="cmd", required=True)
    sub.add_parser("list").set_defaults(fn=cmd_list)
    q = sub.add_parser("install"); q.add_argument("pkgs", nargs="+")
    q.add_argument("--rt", action="store_true", dest="sub_rt"); q.set_defaults(fn=cmd_install)
    q = sub.add_parser("test"); q.add_argument("pkgs", nargs="+")
    q.add_argument("--tests")
    q.add_argument("--rt", action="store_true", dest="sub_rt"); q.set_defaults(fn=cmd_test)
    q = sub.add_parser("try"); q.add_argument("pkg")
    q.add_argument("--tests"); q.add_argument("--show", type=int, default=20)
    q.add_argument("--runner", choices=RUNNERS)
    q.add_argument("--rt", action="store_true", dest="sub_rt"); q.set_defaults(fn=cmd_try)
    q = sub.add_parser("record"); q.add_argument("pkgs", nargs="*")
    q.add_argument("--tests"); q.set_defaults(fn=cmd_record)
    q = sub.add_parser("run"); q.add_argument("pkgs", nargs="*")
    q.add_argument("--tests"); q.add_argument("--diff", action="store_true")
    q.add_argument("--jobs", type=int, default=1, help="packages to install and test in parallel")
    q.add_argument("--rt", action="store_true", dest="sub_rt"); q.set_defaults(fn=cmd_run)
    a = p.parse_args()
    USE_RT = bool(a.rt or getattr(a, "sub_rt", False))
    try:
        a.fn(a)
    except StepTimeout as ex:
        die(str(ex))


if __name__ == "__main__":
    main()
