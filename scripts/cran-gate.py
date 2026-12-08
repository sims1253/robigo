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

Runners (`runner=`):
  shim      (default) `tests/cran/shim.R`, a minimal tinytest/testthat that
            counts expectations in the test files of the unpacked tarball.
  tinytest  `tests/cran/tinytest.R`: the real tinytest on the installed
            tests, compared per file and per failing expectation.
`needs=PKG@VER,...` are installed first into the same library (from source
too, on both sides); `env=NAME=VALUE` (repeatable) is set for the test run.
The test run gets `R_LIBS` pointing at the library, so R processes the
tests start themselves find the packages.

Package sources are downloaded into `$ROBIGO_CRAN_CACHE` (default
`~/.cache/robigo-cran`, never committed): `src/` the tarballs, `build/`
the unpacked trees, `lib-rt/` robigo's installs, `lib-oracle/IMAGE/` GNU R's.

A C API bug can show up as a hang, not a failure, so each robigo step has a
time limit (`$ROBIGO_CRAN_INSTALL_TIMEOUT`, `$ROBIGO_CRAN_TEST_TIMEOUT`, in
seconds). A step over its limit has its whole process group killed and the
package's outcome is `timeout`.
"""
import argparse
import fcntl
import hashlib
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tarfile
import time
import urllib.request
from typing import NamedTuple

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
MANIFEST = os.path.join(ROOT, "tests", "cran", "packages.tsv")
EXPECTED = os.path.join(ROOT, "tests", "cran", "expected.json")
SHIM = os.path.join(ROOT, "tests", "cran", "shim.R")
TINYTEST = os.path.join(ROOT, "tests", "cran", "tinytest.R")
RUNNERS = ("shim", "tinytest")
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


def fetch(name, version):
    src = os.path.join(CACHE, "src", f"{name}_{version}.tar.gz")
    build = os.path.join(CACHE, "build", f"{name}-{version}")
    os.makedirs(os.path.dirname(src), exist_ok=True)
    os.makedirs(os.path.dirname(build), exist_ok=True)
    with open(build + ".lock", "w") as lf:
        fcntl.flock(lf, fcntl.LOCK_EX)
        if not os.path.exists(src):
            url = f"{REPO}/{name}_{version}.tar.gz"
            print(f"fetching {url}", flush=True)
            tmp_src = f"{src}.tmp.{os.getpid()}"
            # CRAN now and then drops a connection; retry a few times before giving up.
            for attempt in range(1, 4):
                try:
                    with urllib.request.urlopen(url, timeout=120) as r, open(tmp_src, "wb") as f:
                        shutil.copyfileobj(r, f)
                    os.replace(tmp_src, src)
                    break
                except OSError:
                    if os.path.exists(tmp_src):
                        os.remove(tmp_src)
                    if attempt == 3:
                        raise
                    time.sleep(5 * attempt)
        stamp = os.path.join(build, ".version")
        have = open(stamp).read().strip() if os.path.exists(stamp) else None
        if have != version:
            shutil.rmtree(build, ignore_errors=True)
            os.makedirs(build, exist_ok=True)
            with tarfile.open(src) as t:
                t.extractall(build)
            open(stamp, "w").write(version)
    return src, os.path.join(build, name)


def robigo_install(src, lib):
    os.makedirs(lib, exist_ok=True)
    bin_path = robigo_bin()
    env = dict(ENV, MAKEFLAGS=os.environ.get("MAKEFLAGS", "-j2"))
    env["ROBIGO"] = os.path.abspath(bin_path)
    env["ROBIGO_RT_BIN"] = os.path.abspath(bin_path)
    env["R_LIBS"] = lib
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


def oracle_lib(oracle):
    """GNU R's library: one per image (natively, per R version), so a
    package built by another GNU R is never reused."""
    tag = f"native-{oracle}" if NATIVE_ORACLE else ORACLE_IMAGE
    return os.path.join(CACHE, "lib-oracle", re.sub(r"[^A-Za-z0-9._-]", "_", tag))


def oracle_install(src, lib):
    """Install with GNU R (the same sources)."""
    os.makedirs(lib, exist_ok=True)
    p = oracle_run(["R", "CMD", "INSTALL", f"--library={oracle_path(lib)}", oracle_path(src)],
                   env=(("R_LIBS", oracle_path(lib)), ("MAKEFLAGS", os.environ.get("MAKEFLAGS", "-j2"))))
    if p.returncode != 0:
        tail = "\n".join((p.stdout + p.stderr).strip().splitlines()[-25:])
        die(f"GNU R could not install {os.path.basename(src)}:\n{tail}")


def oracle_version():
    """The GNU R that records, as `R.version.string` (stored with each result)."""
    p = oracle_run(["Rscript", "-e", "cat(R.version.string)"])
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


def report(out, status=0):
    """The runner's verdict as an Outcome; a run that did not exit 0 has
    none, whatever it printed (a crash at shutdown after the summary)."""
    if status != 0:
        tail = "\n".join(out.strip().splitlines()[-25:])
        die(f"the test run exited with status {status}:\n{tail}")
    m = None
    fails, files = [], []
    for line in out.splitlines():
        m2 = re.match(r"^(\S+) (\S+): (\d+) expectations passed, (\d+) failed$", line)
        if m2:
            m = (m2.group(2), int(m2.group(3)), int(m2.group(4)))
        elif line.startswith(" - "):
            fails.append(line[3:])
        elif line.startswith("= "):
            files.append(line[2:])
    if m is None:
        die(f"no verdict from the test runner:\n{out}")
    return Outcome(*m, fails, files)


_HOME = {}


def robigo_home():
    """R.home() of the binary under test ("" if it fails to start). A
    start that hangs is the outcome `timeout`, as any other step's."""
    b = robigo_bin()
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
    env = dict(ENV, R_LIBS=lib, **dict(pkg.env))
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
    return e


def show(name, got, note=""):
    print(f"{name} {got.version}: {got.passed} passed, {got.failed} failed{note}")


def cmd_test(a):
    for spec in a.pkgs:
        e = resolve(spec, a.tests)
        got = robigo_test(e if e.tests else e._replace(tests="tests/testthat"))
        show(spec, got)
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


def cmd_record(a):
    """GNU R (the oracle image, or natively): what the packages' tests do there."""
    exp = json.load(open(EXPECTED)) if os.path.exists(EXPECTED) else {}
    specs = a.pkgs or [f"{e.name}@{e.version}" for e in manifest()]
    oracle = oracle_version()
    lib = oracle_lib(oracle)
    for spec in specs:
        e = resolve(spec, a.tests)
        if not e.tests:
            die(f"{e.name}: pass --tests")
        _, tree = fetch(e.name, e.version)
        install_into(e, lib, oracle_install)
        argv = test_argv("R", e, tree, lib, path=oracle_path)
        p = oracle_run(argv, env=(("R_LIBS", oracle_path(lib)),) + e.env)
        got = report((p.stdout or "") + (p.stderr or ""), p.returncode)
        if canonical_version(got.version) != canonical_version(e.version):
            die(f"{e.name}: GNU R ran version {got.version}, not {e.version}")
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


def differences(got, want):
    """What differs from GNU R's recording, as `robigo only:` / `GNU R only:`
    lines: the per-file lines, then the failing expectations."""
    out = []
    for kind, mine, theirs in (("file", got.files, want.get("files", [])),
                               ("expectation", got.fails, want.get("failures", []))):
        out += [f"  robigo only: {kind} {x}" for x in mine if x not in theirs]
        out += [f"  GNU R only:  {kind} {x}" for x in theirs if x not in mine]
    return out


def cmd_run(a):
    exp = json.load(open(EXPECTED)) if os.path.exists(EXPECTED) else {}
    specs = a.pkgs or [f"{e.name}@{e.version}" for e in manifest()]
    ok, bad = [], []
    for spec in specs:
        e = resolve(spec, a.tests)
        if not e.tests:
            # an unlisted package: the tarball's root is no tests directory
            die(f"{e.name}: pass --tests")
        name, version = e.name, e.version
        want = exp.get(name)
        try:
            got = robigo_test(e)
        except StepTimeout as ex:
            outcome = f"{ex.step} after {ex.limit}s"
            bad.append((name, f"timeout ({outcome})"))
            print(f"{name} {version}: TIMEOUT ({outcome})")
            if a.diff:
                print(ex.output)
            continue
        except SystemExit as ex:
            # an install that failed, or a test run that exited nonzero
            why = str(ex).removeprefix("cran-gate: ").split("\n", 1)[0]
            bad.append((name, why))
            print(f"{name} {version}: FAIL ({why})")
            if a.diff:
                print(ex)
            continue
        if want is None:
            show(name, got, "  (not recorded)")
            bad.append((name, "not recorded"))
            continue
        # the same counts, per file and in total, and the same expectations fail
        same = ((got.version, got.passed, got.failed, got.files, got.fails)
                == (want["version"], want["passed"], want["failed"],
                    want.get("files", []), want.get("failures", [])))
        if same:
            ok.append(name)
            show(name, got, "  (GNU R: same)")
        else:
            bad.append((name, f"{got.passed}/{got.failed} vs GNU R {want['passed']}/{want['failed']}"))
            show(name, got, f" (GNU R {want['version']}: {want['passed']}/{want['failed']})")
            diff = differences(got, want)
            for line in diff if a.diff else diff[:10]:
                print(line)
            if not a.diff and len(diff) > 10:
                print(f"  ... {len(diff) - 10} more (--diff)")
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
    q.add_argument("--rt", action="store_true", dest="sub_rt"); q.set_defaults(fn=cmd_run)
    a = p.parse_args()
    USE_RT = bool(a.rt or getattr(a, "sub_rt", False))
    try:
        a.fn(a)
    except StepTimeout as ex:
        die(str(ex))


if __name__ == "__main__":
    main()
