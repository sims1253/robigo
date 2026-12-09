#!/usr/bin/env python3
"""The most used CRAN packages' own test suites on robigo, scored against GNU R.

    scripts/package-suite.py select --snapshot DATE  # regenerate selection.tsv
    scripts/package-suite.py lock                    # rv.lock and sources.tsv
    scripts/package-suite.py sync [--engine gnur]    # the pinned library, built from source
    scripts/package-suite.py key [--engine gnur]     # that library's key (what its build depends on)
    scripts/package-suite.py store --key|--manifest|--prune DAYS  # the engine's package store (CI's cache)
    scripts/package-suite.py record [PKG...]         # GNU R, three times
    scripts/package-suite.py run [PKG...]            # robigo, compare, ratchet
    scripts/package-suite.py absorb RESULT...        # markers from a run's results (CI's)
    scripts/package-suite.py show PKG [--all]        # one package's differences
    scripts/package-suite.py install [PKG...]        # robigo's library: installs, loads, causes ranked
    scripts/package-suite.py smoke [CASE...]         # user scripts, transcript-checked
    scripts/package-suite.py smoke --record [CASE...]  # GNU R: smoke expected transcripts

docs/verification.md describes the metric and tests/packages/README.md the
files. In short: `tests/packages/selection.tsv` pins the packages, `rv.lock`
pins their whole dependency tree and `sources.tsv` its source tarballs. Two
libraries are built from those sources (scripts/pkglib.py): GNU R 4.6.2's
with `R CMD INSTALL`, robigo's with `robigo CMD INSTALL`. Every test file
runs under its real framework in a process of its own, supervised from here,
so a crash, a memory blow-up or a hang costs one file. GNU R's outcome of
each test block is recorded in `expected/`; a block counts when robigo gives
the same outcome.

Everything runs in the oracle's environment: the `robigo-packages:4.6.2`
image locally (tests/packages/suite.Dockerfile on `robigo-oracle:4.6.2`), the
CI image's `packages` target on CI, or a machine that is that environment
($ROBIGO_PKG_ORACLE set).
"""
import argparse
import concurrent.futures
import contextlib
import fnmatch
import gzip
import hashlib
import json
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib

import pkglib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DIR = os.path.join(ROOT, "tests", "packages")
SELECTION = os.path.join(DIR, "selection.tsv")
SOURCES = os.path.join(DIR, "sources.tsv")
# The load sweep's list (#201): the most depended-on CRAN packages at the
# suite's snapshot and what they need, each pinned by sha256
# (`lock-sweep`). Triage only: installed and loaded, never tested.
SWEEP = os.path.join(DIR, "sweep.tsv")
SWEEP_TOP = 250
OWN_SKIPS = os.path.join(DIR, "own-skips.tsv")
PROJECT = os.path.join(DIR, "rproject.toml")
LOCK = os.path.join(DIR, "rv.lock")
EXPECTED = os.path.join(DIR, "expected")
# The active ratchets against GNU R 4.6.2. `passing/`, `smoke/passing/` and
# `own-passing/` are the historical 4.5.0 ratchets: kept, never written.
PASSING = os.path.join(DIR, "passing-rt")
RUNNER = os.path.join(DIR, "runner.R")
SMOKE_DIR = os.path.join(DIR, "smoke")
SMOKE_CASES = os.path.join(SMOKE_DIR, "cases")
SMOKE_EXPECTED = os.path.join(SMOKE_DIR, "expected")
SMOKE_PASSING = os.path.join(SMOKE_DIR, "passing-rt")
SMOKE_DEFAULT_PACKAGES = "datasets,utils,grDevices,graphics,stats,methods"
SMOKE_LIMIT = 120

# The user's own R packages: a separate group, scored like the CRAN selection
# but never mixed into its numbers. Pinned by git commit, not a PPM snapshot.
OWN_SELECTION = os.path.join(DIR, "own-selection.tsv")
OWN_PROJECT = os.path.join(DIR, "own-rproject.toml")
OWN_LOCK = os.path.join(DIR, "own-rv.lock")
OWN_PINS = os.path.join(DIR, "own-pins.tsv")  # package, commit, date, version, tree
OWN_SOURCES = os.path.join(DIR, "own-sources.tsv")
OWN_EXPECTED = os.path.join(DIR, "own-expected")
OWN_PASSING = os.path.join(DIR, "own-passing-rt")
CANARY_SRC = os.path.join(DIR, "canary")
CACHE = os.environ.get("ROBIGO_PKG_CACHE", os.path.expanduser("~/.cache/robigo-packages"))
# The suite's image: the GNU R 4.6.2 oracle image with apt.txt's system
# libraries on top (suite.Dockerfile), built here on demand.
ORACLE_IMAGE = os.environ.get("ROBIGO_ORACLE_IMAGE", "robigo-oracle:4.6.2")
IMAGE = os.environ.get("ROBIGO_PKG_IMAGE", "robigo-packages:4.6.2")
SUITE_DOCKERFILE = os.path.join(DIR, "suite.Dockerfile")
ROBIGO = os.environ.get("ROBIGO", os.path.join(ROOT, ".robigo", "bin", "robigo"))
PPM = "https://packagemanager.posit.co/cran"
CRANLOGS = "https://cranlogs.r-pkg.org/top/last-month/100"
BASE_PACKAGES = set("base compiler datasets graphics grDevices grid methods parallel splines stats "
                    "stats4 tcltk tools utils".split())

# The thresholds of the selection. A package enters above ENTER and stays
# until it falls below LEAVE, so a package at the line does not flap between
# snapshots.
ENTER = {"downloads": 900_000, "used_by": 500}
LEAVE = {"downloads": 810_000, "used_by": 450}

# The environment of every worker, GNU R's and robigo's alike. NOT_CRAN=true
# runs the snapshot tests, the ones that compare output exactly, which a CRAN
# run skips: over a quarter of all blocks. The memory cap and time limits are
# part of the metric: changing them changes what gets scored.
ENV = {"LANGUAGE": "en", "LC_ALL": "C.UTF-8", "TZ": "UTC", "NOT_CRAN": "true", "CI": "true",
       "TESTTHAT_PARALLEL": "false", "TESTTHAT_CPUS": "1", "R_LIBS_USER": "NULL", "R_LIBS_SITE": "NULL"}
MEMORY_CAP = 3 << 30
MIN_FILE_LIMIT = 60
FILE_LIMIT_FACTOR = 20
RECORD_FILE_LIMIT = 900  # GNU R's, while there is no recorded time to scale
PACKAGE_BUDGET = int(os.environ.get("ROBIGO_PKG_BUDGET", 1800))
GNU_RUNS = 3
GREEN_FLOOR = 0.8

# Test servers a package's tests talk to, by the name in selection.tsv's
# `server` column: started on the loopback of the file's own network
# namespace before R, for GNU R and robigo alike, so the tests still never
# reach the internet. `hosts` resolve to 127.0.0.1 in the whole oracle (an
# /etc/hosts of the worker's own would need a mount, which the container's
# AppArmor profile refuses): `docker run --add-host` here, the containers'
# options of ci.yml's package-gate and packages.yml's measure
# (test-package-suite.py checks both). In a worker without the server
# nothing listens there, so those names still lead nowhere. `env` is what
# the tests read to find the server.
#
# httpbin is python3-httpbin, pinned in apt.txt. curl's helper reads
# HTTPBIN_TEST_SERVER, but it evaluates `Sys.getenv(, find_test_server())`,
# and Sys.getenv forces its default: the helper probes its fallback list
# whatever the variable says, and stops if none answers. The last of that
# list is http://httpbin.org, so the server is httpbin.org on port 80.
SERVERS = {
    "httpbin": {"port": 80, "cmd": ["python3", "-I", "-m", "httpbin.core", "--host", "127.0.0.1", "--port", "80"],
                "hosts": ["httpbin.org"], "env": {"HTTPBIN_TEST_SERVER": "http://httpbin.org"}},
}
SERVER_START_LIMIT = 60

# Outcomes of the canary's tests: (pass, fail, error, skip, warn).
CANARY = {
    "pass": (1, 0, 0, 0, 0),
    "fail": (0, 1, 0, 0, 0),
    "error": (0, 0, 1, 0, 0),
    "skip": (0, 0, 0, 1, 0),
    "warn": (1, 0, 0, 0, 1),
    "pass: an unexported function, through the cloned namespace": (1, 0, 0, 0, 0),
    "pass: the edition survives an earlier test": (1, 0, 0, 0, 0),
    "pass: snapshot match": (1, 0, 0, 0, 0),
    "fail: snapshot mismatch": (0, 1, 0, 0, 0),
    "fail: then the test goes on": (1, 1, 0, 0, 0),
    # (describe() reports as a block of its own, with nothing in it)
    "S4 in a test": (0, 0, 0, 0, 0),
    "S4 in a test / pass: setClass and new inside it()": (1, 0, 0, 0, 0),
}


def die(msg):
    sys.exit(f"package-suite: {msg}")


def sha(data, n=12):
    return hashlib.sha256(data.encode() if isinstance(data, str) else data).hexdigest()[:n]


def file_sha(path, n=64):
    with open(path, "rb") as f:
        return sha(f.read(), n)


def fetch(url, dest=None):
    """Bytes of `url`, or the path `dest` (pkglib.download: its retries)."""
    data = pkglib.download(url, "robigo-package-suite")
    if dest is None:
        return data
    os.makedirs(os.path.dirname(dest), exist_ok=True)
    with open(dest + ".tmp", "wb") as f:
        f.write(data)
    os.replace(dest + ".tmp", dest)
    return dest


# ---------------------------------------------------------------- the oracle

def suite_image():
    """IMAGE, built from suite.Dockerfile on ORACLE_IMAGE when its definition
    or the oracle image changed (the label holds both)."""
    base = subprocess.run(["docker", "image", "inspect", "-f", "{{.Id}}", ORACLE_IMAGE],
                          capture_output=True, text=True).stdout.strip()
    if not base:
        die(f"no {ORACLE_IMAGE} image: scripts/build-oracle.sh --pull 4.6.2 (or --image 4.6.2)")
    want = sha(open(SUITE_DOCKERFILE).read() + open(os.path.join(DIR, "apt.txt")).read() + base)
    have = subprocess.run(["docker", "image", "inspect", "-f", '{{index .Config.Labels "robigo.packages"}}', IMAGE],
                          capture_output=True, text=True).stdout.strip()
    if have != want:
        print(f"building {IMAGE} on {ORACLE_IMAGE}", flush=True)
        with tempfile.TemporaryDirectory(prefix="package-suite-image") as ctx:
            shutil.copy(SUITE_DOCKERFILE, os.path.join(ctx, "Dockerfile"))
            shutil.copy(os.path.join(DIR, "apt.txt"), ctx)
            subprocess.run(["docker", "build", "-q", "--build-arg", f"ORACLE={ORACLE_IMAGE}",
                            "--build-arg", f"SUITE_ID={want}", "-t", IMAGE, ctx], check=True)
    return IMAGE


def in_oracle():
    if os.environ.get("ROBIGO_PKG_ORACLE"):
        return
    if not shutil.which("docker"):
        die("needs docker, or $ROBIGO_PKG_ORACLE set inside an equivalent environment")
    image = suite_image()
    os.makedirs(CACHE, exist_ok=True)
    rv = shutil.which("rv")
    cmd = ["docker", "run", "--rm", "--memory", os.environ.get("ROBIGO_DOCKER_MEMORY", "3g"),
           "--memory-swap", os.environ.get("ROBIGO_DOCKER_MEMORY_SWAP", "3g"),
           "--security-opt", "seccomp=unconfined",
           "--cap-add", "SYS_ADMIN", "--cap-add", "NET_ADMIN", "-e", "ROBIGO_PKG_ORACLE=1",
           *[f"--add-host={h}:127.0.0.1" for s in SERVERS.values() for h in s["hosts"]],
           "-e", f"ROBIGO_PKG_CACHE={CACHE}", "-e", f"ROBIGO_PKG_CHOWN={os.getuid()}:{os.getgid()}",
           "-e", f"ROBIGO={os.path.abspath(ROBIGO)}", "-v", f"{ROOT}:{ROOT}", "-v", f"{CACHE}:{CACHE}", "-w", ROOT]
    if os.environ.get("ROBIGO_PKG_CPUS"):
        cmd += ["--cpuset-cpus", os.environ["ROBIGO_PKG_CPUS"]]
    if rv:
        cmd += ["-v", f"{os.path.realpath(rv)}:/usr/local/bin/rv:ro"]
    # a robigo built elsewhere: its binary, and the checkout whose
    # .robigo/rt-home-db is its R_HOME (ROBIGO_RT_CHECKOUT, or the binary's
    # own build checkout), at their own paths. It must run on the oracle's
    # glibc: build it in CI's rust image or on a trixie machine.
    bindir = os.path.dirname(os.path.abspath(ROBIGO))
    extra = {bindir}
    if os.environ.get("ROBIGO_RT_CHECKOUT"):
        extra.add(os.path.abspath(os.environ["ROBIGO_RT_CHECKOUT"]))
    elif os.path.basename(bindir) == "bin":
        # (a checkout's build: its R_HOME is that checkout's .robigo/rt-home-db,
        # the path built into it)
        extra.add(os.path.dirname(bindir))
    # where --out and --own-out write, so the results outlive the container
    for i, arg in enumerate(sys.argv):
        flag = next((f for f in ("--out", "--own-out") if arg == f or arg.startswith(f + "=")), None)
        out = None if flag is None else arg.split("=", 1)[1] if "=" in arg else \
            sys.argv[i + 1] if i + 1 < len(sys.argv) else None
        if out:
            d = os.path.dirname(os.path.abspath(out))
            os.makedirs(d, exist_ok=True)
            extra.add(d)
    if os.environ.get("ROBIGO_PKG_KEEP_LOGS"):
        os.makedirs(os.environ["ROBIGO_PKG_KEEP_LOGS"], exist_ok=True)
        extra.add(os.path.abspath(os.environ["ROBIGO_PKG_KEEP_LOGS"]))
    for d in sorted(extra):
        if os.path.isdir(d) and not (d + "/").startswith(ROOT + "/") and not (d + "/").startswith(CACHE + "/"):
            cmd += ["-v", f"{d}:{d}"]
    for k in ("ROBIGO_RT_CHECKOUT", "ROBIGO_PKG_BUDGET", "ROBIGO_PKG_JOBS", "ROBIGO_PKG_KEEP_LOGS",
              "ROBIGO_PKGLIB_INSTALL_TIMEOUT", "ROBIGO_PKGLIB_LOAD_TIMEOUT", "MAKEFLAGS"):
        if k in os.environ:
            cmd += ["-e", f"{k}={os.environ[k]}"]
    # the collector's diagnostic switches (docs/g3.md §15.1) and gctorture
    for k in sorted(os.environ):
        if k.startswith(("ROBIGO_GC", "ROBIGO_CALL65_", "ROBIGO_CAPI_", "R_GCTORTURE")):
            cmd += ["-e", f"{k}={os.environ[k]}"]
    os.execvp("docker", cmd + [image, "python3", os.path.abspath(__file__)] + sys.argv[1:])


def hand_back(*paths):
    """Files written in the image as root belong to whoever started it."""
    owner = os.environ.get("ROBIGO_PKG_CHOWN")
    if owner:
        subprocess.run(["chown", "-R", owner, *[p for p in paths if os.path.exists(p)]], check=False)


def locked(group="cran"):
    path = OWN_LOCK if group == "own" else LOCK
    with open(path, "rb") as f:
        return tomllib.load(f)


def own_selection(all_rows=False):
    """{name: row} of own-selection.tsv. Excluded packages (reason_excluded
    set) are omitted unless all_rows, so record/run/lock only see what can
    be scored; show/reporting can pass all_rows to list the reasons."""
    if not os.path.exists(OWN_SELECTION):
        return {}
    rows, cols = {}, None
    for line in open(OWN_SELECTION):
        if line.startswith("#") or not line.strip():
            continue
        fields = line.rstrip("\n").split("\t")
        if cols is None:
            cols = fields
        else:
            if len(fields) < len(cols):
                fields += [""] * (len(cols) - len(fields))
            row = dict(zip(cols, fields))
            if all_rows or not row.get("reason_excluded", "").strip():
                rows[row["package"]] = row
    return rows


def own_pins():
    """{name: {commit, date, version, tree}} of own-pins.tsv: what `lock
    --own` pinned, with the sha256 of each commit's source tree (as
    pkglib.Pin.local hashes it) and the commit's date."""
    out, cols = {}, None
    if not os.path.exists(OWN_PINS):
        return out
    for line in open(OWN_PINS):
        if line.startswith("#") or not line.strip():
            continue
        fields = line.rstrip("\n").split("\t")
        if cols is None:
            cols = fields
        else:
            row = dict(zip(cols, fields))
            out[row["package"]] = row
    return out


def write_own_pins(rows):
    os.makedirs(DIR, exist_ok=True)
    with open(OWN_PINS, "w") as f:
        f.write("# The own packages at their pinned commits: the commit's date (how old\n"
                "# the pin is), the version, and the sha256 of the commit's source tree,\n"
                "# checked whenever it is built. Written by `scripts/package-suite.py lock --own`.\n")
        f.write("package\tcommit\tdate\tversion\ttree\n")
        for name in sorted(rows):
            r = rows[name]
            f.write(f"{name}\t{r['commit']}\t{r['date']}\t{r['version']}\t{r['tree']}\n")


def lock_id(group="cran"):
    return file_sha({"own": OWN_LOCK, "sweep": SWEEP}.get(group, LOCK), 12)


def own_snapshot():
    """The CRAN snapshot the own group's dependencies are pinned at
    (own-rproject.toml's repository, which `lock --own` took from the
    CRAN group's)."""
    with open(OWN_PROJECT, "rb") as f:
        url = tomllib.load(f)["project"]["repositories"][0]["url"]
    return url.rstrip("/").rsplit("/", 1)[1]


def snapshot(group="cran"):
    if group == "own":
        pins = own_pins()
        commits = ",".join(f"{k}@{v['commit'][:12]}" for k, v in sorted(pins.items()))
        return f"own:{sha(commits) if commits else 'unlocked'}"
    if group == "sweep":
        return read_sweep()[1]
    with open(PROJECT, "rb") as f:
        url = tomllib.load(f)["project"]["repositories"][0]["url"]
    return url.rstrip("/").rsplit("/", 1)[1]


# What defines the image both engines install in (scripts/ci-image.sh's
# `packages`: the suite's Dockerfile and packages on the GNU R 4.6.2 oracle).
IMAGE_INPUTS = (SUITE_DOCKERFILE, os.path.join(DIR, "apt.txt"),
                os.path.join(ROOT, ".github/ci-image/oracle.Dockerfile"),
                os.path.join(ROOT, ".github/ci-image/oracle-apt.txt"), os.path.join(ROOT, "scripts/oracle-pins.sh"),
                os.path.join(ROOT, "scripts/oracle-versions"), os.path.join(ROOT, "scripts/r-tarballs.sha256"))


def engine(name):
    """GNU R (the oracle's `R`) or robigo ($ROBIGO), as pkglib builds with them."""
    if name == "gnur":
        return pkglib.gnur(IMAGE_INPUTS)
    return pkglib.robigo(ROBIGO, IMAGE_INPUTS)


def pins(group="cran"):
    """{name: pkglib.Pin} of a group's closure: rv.lock's versions, sources.tsv's
    checksums, the snapshot's source tarballs."""
    if group == "own":
        return own_group_pins()
    if group == "sweep":
        return read_sweep()[2]
    digests = sources()
    out = {}
    for p in locked()["packages"]:
        version, digest = digests.get(p["name"], (None, None))
        if version != p["version"]:
            die(f"sources.tsv has no checksum for {p['name']} {p['version']}: scripts/package-suite.py lock")
        out[p["name"]] = pkglib.Pin(p["name"], version, tarball_url(p["name"], version), digest)
    return out


def own_group_pins():
    """{name: pkglib.Pin} of the own group: each own package as the source
    tree of its pinned commit (its tree hash checked against own-pins.tsv),
    the rest of own-rv.lock as source tarballs of the CRAN snapshot
    (own-sources.tsv's checksums)."""
    if not os.path.exists(OWN_SOURCES) or not os.path.exists(OWN_LOCK):
        die("no own-sources.tsv or own-rv.lock: scripts/package-suite.py lock --own")
    sel, pinned, digests, snap = own_selection(), own_pins(), sources(OWN_SOURCES), own_snapshot()
    out = {}
    for p in locked("own")["packages"]:
        name = p["name"]
        if name in sel:
            row, pin = sel[name], pinned.get(name)
            if not pin or pin["commit"] != row["commit"]:
                die(f"own-pins.tsv does not pin {name} at {row['commit'][:12]}: scripts/package-suite.py lock --own")
            local = pkglib.Pin.local(own_source_dir(name, row))
            if local.sha256 != pin["tree"]:
                die(f"{name} at {row['commit'][:12]}: its source tree hashes {local.sha256[:12]}, own-pins.tsv "
                    f"says {pin['tree'][:12]}: the commit's content is not what was pinned")
            out[name] = local
            continue
        version, digest = digests.get(name, (None, None))
        if version != p["version"]:
            die(f"own-sources.tsv has no checksum for {name} {p['version']}: scripts/package-suite.py lock --own")
        out[name] = pkglib.Pin(name, version, tarball_url(name, version, snap), digest)
    return out


def read_sweep():
    """(lock id, snapshot, {name: pkglib.Pin}) of sweep.tsv, all from one read
    of it. The snapshot is lock-sweep's own: the suite's may move on."""
    try:
        with open(SWEEP, "rb") as f:
            data = f.read()
    except FileNotFoundError:
        die("no sweep list: scripts/package-suite.py lock-sweep")
    lines = data.decode("utf8").splitlines()
    snap = next((v for v in (ln.split(":", 1)[1].strip() for ln in lines if ln.startswith("# snapshot:")) if v), None)
    if not snap:
        die(f"{SWEEP} names no snapshot: scripts/package-suite.py lock-sweep")
    out = {}
    for line in lines:
        if line.strip() and not line.startswith("#"):
            name, version, digest = line.split()
            out[name] = pkglib.Pin(name, version, tarball_url(name, version, snap), digest)
    return sha(data, 12), snap, out


def read_lock(group="cran"):
    """(lock id, snapshot, pins) of a group, read together: what a report
    names is what was built."""
    if group == "sweep":
        return read_sweep()
    lock, snap = lock_id(group), snapshot(group)
    out = pins(group)
    if lock_id(group) != lock:
        die("the lock changed while it was read (a lock running?): run again")
    return lock, snap, out


def library(group="cran", engine_name="robigo", pinned=None):
    """The group's pinned library for an engine (pkglib.Library), not built
    yet; `pinned` the pins already read (`read_lock`)."""
    return pkglib.Library(engine(engine_name), pinned if pinned is not None else pins(group), CACHE)


def canary_library(engine_name="robigo", fresh=False):
    """The canary package's library for an engine, installed on first use
    with that engine's CMD INSTALL (robigo loads only what robigo built). It
    has no dependencies, so one install serves every group's run. `fresh`
    builds it again, replacing its store entry (the nightly's fresh build:
    the canary's entry is bounded to a night like every other)."""
    lib = pkglib.Library(engine(engine_name), {"pkgsuitecanary": pkglib.Pin.local(CANARY_SRC)}, CACHE)
    out = lib.build(progress=lambda msg: None, fresh=fresh)["pkgsuitecanary"]
    if out["state"] != "installed":
        print(f"canary: {engine_name} cannot install it: {out['state']}: {out['cause']}", flush=True)
    return lib.path


def result_path(group="cran"):
    """Where `run` writes by default: one file per group, so an own run
    leaves the CRAN result alone."""
    return os.path.join(CACHE, "results", "own-packages.json" if group == "own" else "packages.json")


# ----------------------------------------------------------------- selection

def selection():
    """{name: row of selection.tsv} in file order."""
    if not os.path.exists(SELECTION):
        return {}
    rows, cols = {}, None
    for line in open(SELECTION):
        if line.startswith("#"):
            continue
        fields = line.rstrip("\n").split("\t")
        if cols is None:
            cols = fields
        else:
            row = dict(zip(cols, fields))
            rows[row["package"]] = row
    return rows


def parse_packages(text):
    out = {}
    for block in text.split("\n\n"):
        f, key = {}, None
        for line in block.split("\n"):
            if line[:1] in (" ", "\t") and key:
                f[key] += " " + line.strip()
            elif ":" in line:
                key, v = line.split(":", 1)
                f[key] = v.strip()
        if "Package" in f:
            out[f["Package"]] = f
    return out


def depends(f, fields=("Depends", "Imports", "LinkingTo")):
    names = set()
    for field in fields:
        for item in f.get(field, "").split(","):
            m = re.match(r"\s*([A-Za-z][A-Za-z0-9.]*)", item)
            if m and m[1] != "R":
                names.add(m[1])
    return names


def cmd_select(a):
    """The packages over the thresholds on the snapshot's CRAN.

    "Used by" is the R Observatory's figure: distinct CRAN packages naming
    this one under Depends, Imports or LinkingTo. Downloads are cranlogs',
    the Posit mirror's count that the Observatory shows too.
    """
    index = gzip.decompress(fetch(f"{PPM}/{a.snapshot}/src/contrib/PACKAGES.gz")).decode("utf8", "replace")
    pk = parse_packages(index)
    used_by = {}
    for f in pk.values():
        for d in depends(f):
            used_by[d] = used_by.get(d, 0) + 1
    top = json.loads(fetch(CRANLOGS))
    downloads = {t["package"]: int(t["downloads"]) for t in top["downloads"]}
    if min(downloads.values()) >= LEAVE["downloads"]:
        die("the cranlogs list ends above the threshold: it may hide a package")
    old = selection()
    rows = []
    for name, dl in sorted(downloads.items(), key=lambda kv: -kv[1]):
        limit = LEAVE if name in old else ENTER
        if name in pk and dl > limit["downloads"] and used_by.get(name, 0) > limit["used_by"]:
            rows.append((name, pk[name]["Version"], dl, used_by[name]))
    window = f"{top['start'][:10]} to {top['end'][:10]}"
    with open(SELECTION, "w") as f:
        f.write(f"# CRAN packages with over {ENTER['downloads']:,} downloads in 30 days ({window}) and over "
                f"{ENTER['used_by']} packages using them,\n# at PPM snapshot {a.snapshot}. Written by "
                "`scripts/package-suite.py select`.\n")
        f.write("package\tversion\tdownloads\tused_by\tframework\tfilter\tenv\tserver\n")
        for name, version, dl, used in rows:
            prev = old.get(name, {})
            f.write(f"{name}\t{version}\t{dl}\t{used}\t{prev.get('framework', 'testthat')}\t"
                    f"{prev.get('filter', '')}\t{prev.get('env', '')}\t{prev.get('server', '')}\n")
    print(f"{len(rows)} packages, downloads {window}")


def own_description(name, row):
    """The DESCRIPTION fields of an own package at its pinned commit."""
    with open(os.path.join(own_source_dir(name, row), "DESCRIPTION")) as f:
        return next(iter(parse_packages(f.read()).values()))


# Suggests of the own packages left out of their closure: not on CRAN
# (cmdstanr; GNU R skips the tests that need it too), or development tooling
# that no test of theirs uses (grep tests/ of each checkout).
OWN_SUGGESTS_SKIP = {"cmdstanr", "covr", "devtools", "lintr", "pkgdown", "rcmdcheck", "roxygen2"}


def own_test_deps(sel, desc=None):
    """CRAN packages the own closure adds so the suites run: each package's
    test framework and its Suggests. rv's install_suggestions would also try
    the ones not on CRAN, and fail."""
    desc = desc or own_description
    want = set()
    for name, row in sel.items():
        want.add(row["framework"])
        want |= depends(desc(name, row), ("Suggests",))
    return sorted(want - OWN_SUGGESTS_SKIP - BASE_PACKAGES - set(sel))


def cmd_lock_own(a):
    """own-rv.lock for the own packages and their dependencies, pinned by
    commit, resolved for GNU R 4.6 at the CRAN group's snapshot (rv
    resolves; nothing it installs is used): own-sources.tsv's checksums of
    the CRAN part, own-pins.tsv's tree hashes and dates of the own part."""
    sel = own_selection()
    if not sel:
        die("no own packages to lock (all excluded?)")
    # own packages' CRAN deps resolve from the same PPM snapshot as the
    # CRAN selection, so one set of versions is in play
    if not os.path.exists(PROJECT):
        die("lock --own needs rproject.toml: own CRAN deps resolve from the CRAN selection's snapshot (run lock first)")
    cran_snap = snapshot("cran")
    url = f"{PPM}/__linux__/trixie/{cran_snap}"
    pinned = {}
    for name, row in sel.items():
        tree = own_source_dir(name, row)
        with open(tree + ".date") as f:
            date = f.read().strip()
        pinned[name] = {"commit": row["commit"], "date": date, "version": own_description(name, row)["Version"],
                        "tree": pkglib.Pin.local(tree).sha256}
    deps = [f'  {{ name = "{p}", git = "{sel[p].get("repo") or f"https://github.com/sims1253/{p}.git"}", commit = "{sel[p]["commit"]}" }}'
            for p in sel]
    # the test frameworks and the Suggests: without them the suites cannot
    # run (no testthat) or skip blocks GNU R would otherwise score
    for pkg in own_test_deps(sel):
        deps.append(f'  {{ name = "{pkg}" }}')
    deps_s = ",\n".join(deps)
    project = ('# Own R packages, pinned by git commit, and their dependencies.\n'
               '# Their test frameworks and Suggests are included so the suites run.\n'
               '# Written by `scripts/package-suite.py lock --own`. A separate group:\n'
               '# it does not change the CRAN selection or its numbers.\n'
               f'[project]\nname = "robigo-own-package-suite"\nr_version = "4.6"\n'
               f'repositories = [{{ alias = "ppm", url = "{url}" }}]\ndependencies = [\n{deps_s},\n]\n')
    with tempfile.TemporaryDirectory(prefix="own-package-suite-lock") as work:
        with open(os.path.join(work, "rproject.toml"), "w") as f:
            f.write(project)
        subprocess.run(["rv", "plan"], cwd=work, check=True, stdout=subprocess.DEVNULL)
        subprocess.run(["rv", "sync"], cwd=work, check=True, stdout=subprocess.DEVNULL,
                       env=dict(os.environ, RV_CACHE_DIR=os.path.join(CACHE, "rv")))
        write_sources(os.path.join(work, "rv.lock"), os.path.join(work, "own-sources.tsv"), cran_snap,
                      skip=set(sel), command="lock --own")
        # the pins change only once all of it succeeded
        for name, dest in (("rproject.toml", OWN_PROJECT), ("rv.lock", OWN_LOCK), ("own-sources.tsv", OWN_SOURCES)):
            shutil.copy(os.path.join(work, name), dest)
        write_own_pins(pinned)
    n = len(locked("own")["packages"])
    hand_back(CACHE, OWN_PROJECT, OWN_LOCK, OWN_PINS, OWN_SOURCES)
    print(f"{len(sel)} own packages ({n} packages in closure) locked at commits in own-selection.tsv")


def group_of(a):
    """The group a command works on: `--own`'s, else the CRAN selection."""
    return "own" if getattr(a, "own", False) else "cran"


def group_selection(group="cran"):
    """{name: row} of a group's selection (its packages whose tests run)."""
    return own_selection() if group == "own" else selection()


def setup(a, engine_name, names=None):
    """(group, selection rows, built library) of a command's group. Named
    packages (`names`, else the command's) build only what their tests need;
    no names build everything."""
    group = group_of(a)
    names = names or getattr(a, "packages", None) or ([a.package] if getattr(a, "package", None) else None)
    built = sync(engine_name, names=test_needs(names, group) if names else None, group=group)
    return group, group_selection(group), built


def test_needs(names, group="cran"):
    """What running `names`' tests needs installed: each package, its test
    framework (the canary's too) and its Suggests, as far as they are pinned
    (pkglib adds their hard dependencies)."""
    lib = library(group, "robigo")
    sel = group_selection(group)
    want = {"testthat"}
    for n in names:
        want |= {n, sel.get(n, {}).get("framework") or "testthat"}
        want |= pkglib.depends(lib.description(n), ("Suggests",))
    return sorted(w for w in want if w in lib.pins)


def cmd_lock(a):
    """rv.lock for the selection and its Suggests, and the sources' checksums."""
    if getattr(a, "own", False):
        return cmd_lock_own(a)
    if not a.snapshot:
        die("lock needs --snapshot (CRAN) or --own")
    sel = selection()
    url = f"{PPM}/__linux__/trixie/{a.snapshot}"
    deps = ",\n".join(f'  {{ name = "{p}", install_suggestions = true }}' for p in sel)
    project = ('# Written by `scripts/package-suite.py lock`: the selection and its Suggests,\n'
               '# so that tests run instead of skipping for lack of a package.\n'
               f'[project]\nname = "robigo-package-suite"\nr_version = "4.6"\n'
               f'repositories = [{{ alias = "ppm", url = "{url}" }}]\ndependencies = [\n{deps},\n]\n')
    # resolved and checksummed in a workspace of its own (rv resolves for the
    # R on PATH, the image's 4.6.2): the pins change only once all of it
    # succeeded
    with tempfile.TemporaryDirectory(prefix="package-suite-lock") as work:
        with open(os.path.join(work, "rproject.toml"), "w") as f:
            f.write(project)
        subprocess.run(["rv", "plan"], cwd=work, check=True, stdout=subprocess.DEVNULL)
        subprocess.run(["rv", "sync"], cwd=work, check=True, stdout=subprocess.DEVNULL,
                       env=dict(os.environ, RV_CACHE_DIR=os.path.join(CACHE, "rv")))
        write_sources(os.path.join(work, "rv.lock"), os.path.join(work, "sources.tsv"), a.snapshot)
        for name, dest in (("rproject.toml", PROJECT), ("rv.lock", LOCK), ("sources.tsv", SOURCES)):
            shutil.copy(os.path.join(work, name), dest)
    hand_back(CACHE, PROJECT, LOCK, SOURCES)
    print(f"{len(locked()['packages'])} packages locked at snapshot {a.snapshot}")


def write_sources(lock, out, snap, skip=(), command="lock"):
    """sources.tsv (`out`): every package of `lock`'s (but `skip`'s) source
    tarball at the snapshot `snap`, with its sha256. Both libraries are
    built from these (rv.lock carries no checksums), and the selection's
    tests are read from them."""
    with open(lock, "rb") as f:
        versions = {p["name"]: p["version"] for p in tomllib.load(f)["packages"] if p["name"] not in skip}
    with open(out, "w") as f:
        f.write("# Source tarballs of the locked packages at the snapshot, with their sha256:\n"
                "# what GNU R's and robigo's libraries are built from (rv.lock carries no\n"
                f"# checksums). Written by `scripts/package-suite.py {command}`.\n")
        for name in sorted(versions, key=str.lower):
            # (from this snapshot: a cached tarball of the same version may
            # be another snapshot's)
            tar = os.path.join(os.path.dirname(os.path.abspath(out)), f"{name}_{versions[name]}.tar.gz")
            fetch(f"{PPM}/{snap}/src/contrib/{name}_{versions[name]}.tar.gz", tar)
            f.write(f"{name}\t{versions[name]}\t{file_sha(tar)}\n")
            os.remove(tar)


def tarball_url(name, version, snap=None):
    return f"{PPM}/{snap or snapshot()}/src/contrib/{name}_{version}.tar.gz"


def sources(path=None):
    out = {}
    for line in open(path or SOURCES):
        if line.strip() and not line.startswith("#"):
            name, version, digest = line.split()
            out[name] = (version, digest)
    return out


def source_dir(name, row=None):
    """Source tree of a package: a PPM tarball (CRAN selection) or a git
    checkout at the pinned commit (own selection, identified by `commit`)."""
    if row and row.get("commit"):
        return own_source_dir(name, row)
    version, digest = sources()[name]
    # keyed by the digest: a tarball repinned at the same version is a new tree
    dest = os.path.join(CACHE, "tree", f"{name}_{version}-{digest[:16]}")
    if not os.path.isdir(dest):
        tar = pkglib.fetch(tarball_url(name, version), os.path.join(CACHE, "src", f"{name}_{version}.tar.gz"),
                           digest)
        tmp = tempfile.mkdtemp(dir=CACHE)
        try:
            with tarfile.open(tar) as t:
                t.extractall(tmp, filter="data")
            os.makedirs(os.path.dirname(dest), exist_ok=True)
            try:
                os.replace(os.path.join(tmp, name), dest)
            except OSError:
                # another process extracted it first: its tree is the same
                if not os.path.isdir(dest):
                    raise
        finally:
            shutil.rmtree(tmp)
    return dest


def own_source_dir(name, row):
    """Git checkout of an own package at its pinned commit."""
    commit = row["commit"]
    repo = row.get("repo") or f"https://github.com/sims1253/{name}.git"
    dest = os.path.join(CACHE, "own-src", f"{name}-{commit[:12]}")
    if not os.path.isdir(dest):
        os.makedirs(os.path.dirname(dest), exist_ok=True)
        tmp = tempfile.mkdtemp(dir=CACHE, prefix=f"own-{name}-")
        try:
            subprocess.run(["git", "init", "-q", tmp], check=True)
            subprocess.run(["git", "-C", tmp, "remote", "add", "origin", repo], check=True)
            got = subprocess.run(["git", "-C", tmp, "fetch", "-q", "--depth", "1", "origin", commit],
                                 check=False, capture_output=True, text=True)
            if got.returncode:
                die(f"cannot fetch {name} at {repo}@{commit}: {got.stderr.strip()}")
            subprocess.run(["git", "-C", tmp, "checkout", "-q", "FETCH_HEAD"], check=True)
            date = subprocess.run(["git", "-C", tmp, "log", "-1", "--format=%cs", "FETCH_HEAD"], check=True,
                                  capture_output=True, text=True).stdout.strip()
            # remove .git to keep the cache small and the tree clean; the
            # commit's date beside the tree, not in it (the tree is hashed)
            shutil.rmtree(os.path.join(tmp, ".git"), ignore_errors=True)
            with open(dest + ".date", "w") as f:
                f.write(date + "\n")
            os.replace(tmp, dest)
        except BaseException:
            shutil.rmtree(tmp, ignore_errors=True)
            raise
    return dest


# The cache entries of a store (.github/actions/package-cache): a night,
# the nightly's fresh store, and a main store, named by the night it was
# built on; each by the run that saved it.
NIGHT_KEY = re.compile(r"n-(\d+)-(\d+)")
MAIN_KEY = re.compile(r"m-(\d+)-(\d+)-(\d+)-(\d+)")


def pick_store(keys, key):
    """(night, chosen, ignored) among the cache entries `keys` of the store
    `key`: the newest night by the run that saved it (run id, then attempt,
    as numbers), the newest main store built on that night, else the night
    itself, and the entries whose names do not parse, never chosen. No night:
    (None, None, ignored). Ordered by run, not by when a save landed, so a
    late save of an older commit's run never wins over a newer one's."""
    prefix = f"package-store-{key}-"
    nights, mains, ignored = [], [], []
    for k in keys:
        if not k.startswith(prefix):
            continue
        rest = k[len(prefix):]
        if m := NIGHT_KEY.fullmatch(rest):
            nights.append(((int(m[1]), int(m[2])), k))
        elif m := MAIN_KEY.fullmatch(rest):
            mains.append(((int(m[1]), int(m[2])), (int(m[3]), int(m[4])), k))
        else:
            ignored.append(k)
    if not nights:
        return None, None, ignored
    night, night_key = max(nights)
    built = [(run, k) for base, run, k in mains if base == night]
    return f"{night[0]}-{night[1]}", max(built)[1] if built else night_key, ignored


def list_caches(repo, prefix, token, api=None):
    """The keys of main's Actions cache entries of `repo` whose names start
    with `prefix`, every page, oldest-created order not mattering (the
    listing is sorted by creation, so a read between pages moves nothing)."""
    import urllib.parse
    import urllib.request
    api = api or os.environ.get("GITHUB_API_URL", "https://api.github.com")
    keys = []
    # (ten pages, 1,000 entries under one store key, is past anything the
    # store's names allow: prune leaves one night and main's saves on it)
    for page in range(1, 11):
        q = urllib.parse.urlencode({"key": prefix, "ref": "refs/heads/main", "sort": "created_at",
                                    "direction": "desc", "per_page": 100, "page": page})
        req = urllib.request.Request(f"{api}/repos/{repo}/actions/caches?{q}",
                                     headers={"Accept": "application/vnd.github+json"})
        # (unredirected: urllib would resend the token to wherever a
        # redirect points; without it a redirected listing fails, a cold build)
        req.add_unredirected_header("Authorization", f"Bearer {token}")
        with urllib.request.urlopen(req, timeout=60) as r:
            listing = json.load(r)
        entries = listing.get("actions_caches") if isinstance(listing, dict) else None
        if not isinstance(entries, list) or not all(
                isinstance(c, dict) and isinstance(c.get("key"), str) for c in entries):
            raise ValueError("not a cache listing")
        batch = [c["key"] for c in entries]
        keys += batch
        if len(batch) < 100:
            return keys
    raise ValueError("not a cache listing: more than ten pages")


def cmd_store(a):
    if a.pick:
        if a.repo:
            try:
                keys = list_caches(a.repo, f"package-store-{a.pick}-",
                                   os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN", ""))
            except Exception as e:  # noqa: BLE001 - any failure is a cold build
                # (the status, or the kind of failure, never the message: an
                # invalid header's message carries the token)
                import urllib.error
                why = f"HTTP {e.code}" if isinstance(e, urllib.error.HTTPError) else type(e).__name__
                print(f"cannot list the cache: {why}", file=sys.stderr)
                keys = []
        else:
            keys = [k for k in sys.stdin.read().split("\n") if k.strip()]
        night, chosen, ignored = pick_store(keys, a.pick)
        for k in ignored:
            print(f"store: ignoring the cache entry {k}: not a night's or a main store's name", file=sys.stderr)
        if night is None:
            print("no night store in the cache: cold build, nothing saved", file=sys.stderr)
        print(f"base={night or 0}\nkey={chosen or ''}")
        return
    eng = engine(a.engine)
    store = pkglib.Store(os.path.join(CACHE, "store", eng.name))
    if a.key:
        print(f"{eng.name}-{eng.store_key()}")
    elif a.manifest:
        print(store.manifest())
    else:
        if a.prune < 1:
            die("store --prune needs at least one day")
        print(f"pruned {store.prune(a.prune)} entr(ies) no build used for {a.prune} days")


def cmd_sync(a):
    sync(a.engine, fresh=a.fresh, group=group_of(a))
    hand_back(CACHE)


def sync(engine_name="robigo", fresh=False, names=None, group="cran"):
    """A group's library for an engine, built from source (what is already
    built for the same key is kept), the canary, and every selected package's
    sources. Returns the library (pkglib.Library)."""
    lib = library(group, engine_name)
    lib.build(names, jobs=jobs(), fresh=fresh)
    canary_library(engine_name)
    for name, row in group_selection(group).items():
        source_dir(name, row)
    return lib


def install_state(lib, pkg):
    """None when `pkg` installed in `lib`, else "<state>: <cause>"."""
    o = lib.outcomes().get(pkg)
    if o is None:
        return "not built"
    if o["state"] == "installed":
        return None
    return f"{o['state']}: {o['cause']}"


def failure_log(lib, pkg):
    """Where to read why `pkg` did not install: its install log for the
    states that write one, for dependency-failed the log of the package
    that blocked it (pkglib never ran this one's install)."""
    o, via = lib.outcomes().get(pkg), None
    while o and o["state"] == "dependency-failed" and o.get("blocked_by"):
        via = o["blocked_by"][0]
        o = lib.outcomes().get(via)
    where = f"blocked by {via}, " if via else ""
    if o is None:
        return f"{where}not built: no log"
    if (o["cause"] or "").startswith("fetch:"):
        return f"{where}no log: the download failed"
    if o["state"] in ("install-failed", "timeout"):
        return f"{where}log: {lib.log(via or pkg)}"
    return f"{where}no log"


# ------------------------------------------------------------------- workers

# Tests run without a network, with a working loopback: the results must not
# depend on what the internet does that day. argv: the test server to start
# first as JSON (`server_of`, or null), then the worker's command. The server
# stays in the worker's process group, so the supervisor counts its memory
# and kills it with the file.
OFFLINE = """
import fcntl, json, os, socket, struct, subprocess, sys, time
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
try:
    fcntl.ioctl(s, 0x8914, struct.pack("16sh", b"lo", 0x1 | 0x8 | 0x40))  # SIOCSIFFLAGS: up, loopback, running
except PermissionError:
    # outside a namespace of its own (the unit tests): fine if lo is up
    if not struct.unpack("16sh", fcntl.ioctl(s, 0x8913, struct.pack("16sh", b"lo", 0)))[1] & 0x1:
        raise
server = json.loads(sys.argv[1])
if server:
    with open(server["log"], "wb") as out:
        p = subprocess.Popen(server["cmd"], stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.STDOUT)
    deadline = time.time() + server["limit"]
    while True:
        try:
            socket.create_connection(("127.0.0.1", server["port"]), timeout=1).close()
            break
        except OSError:
            if p.poll() is not None or time.time() > deadline:
                p.kill()
                tail = open(server["log"], errors="replace").read()[-300:]
                sys.exit(f"package-suite: the test server {server['cmd'][0]} did not start on port "
                         f"{server['port']}: {tail}")
            time.sleep(0.05)
os.execvp(sys.argv[2], sys.argv[2:])
"""


def engine_cmd(engine):
    r = "R" if engine == "gnur" else ROBIGO
    return [r, "--vanilla", "--quiet", "--no-echo", "-f", RUNNER]


_UNSHARE = []


def unshare():
    """How to make a network namespace with a loopback the worker can bring
    up: `unshare -n` where this process has CAP_NET_ADMIN (the oracle image,
    CI's container), else in a user namespace of its own, `unshare -rn` (a
    chroot without it, such as the Colab workers). Probed once."""
    if not _UNSHARE:
        up = ("import fcntl, socket, struct; s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); "
              "fcntl.ioctl(s, 0x8914, struct.pack('16sh', b'lo', 0x1 | 0x8 | 0x40))")
        for flags in ("-n", "-rn"):
            try:
                if subprocess.run(["unshare", flags, "python3", "-I", "-c", up], capture_output=True).returncode == 0:
                    _UNSHARE.append(["unshare", flags])
                    break
            except OSError:
                break
        if not _UNSHARE:
            die("cannot make a network namespace with a working loopback (unshare -n or -rn)")
    return _UNSHARE[0]


def offline(cmd, server=None):
    """`cmd` in a network namespace of its own, after `server` is listening on
    its loopback."""
    return unshare() + in_namespace(cmd, server)


def in_namespace(cmd, server=None):
    return ["python3", "-I", "-c", OFFLINE, json.dumps(server)] + cmd


def server_of(row, log):
    """The test server of a selection row: (argument of `offline`, its environment)."""
    name = row.get("server", "")
    if not name:
        return None, {}
    if name not in SERVERS:
        die(f"unknown test server {name!r} in selection.tsv")
    spec = SERVERS[name]
    return {"port": spec["port"], "cmd": spec["cmd"], "log": log, "limit": SERVER_START_LIMIT}, spec["env"]


def check_hosts(names):
    """The test servers' names must lead to the loopback, or their packages
    would score whatever the probes of their helpers find."""
    for server in sorted({row.get("server", "") for row in names.values()} - {""}):
        if server not in SERVERS:
            die(f"unknown test server {server!r} in selection.tsv")
        for host in SERVERS[server]["hosts"]:
            try:
                addr = socket.gethostbyname(host)
            except OSError:
                addr = None
            if addr != "127.0.0.1":
                die(f"{host} resolves to {addr}, not 127.0.0.1: the oracle needs `--add-host {host}:127.0.0.1` "
                    f"(the {server} test server)")


def group_rss(pgid):
    total = 0
    for pid in os.listdir("/proc"):
        if not pid.isdigit():
            continue
        try:
            with open(f"/proc/{pid}/stat") as f:
                fields = f.read().rsplit(")", 1)[1].split()
        except OSError:
            continue
        if int(fields[2]) == pgid:
            total += int(fields[21]) * 4096
    return total


def supervise(cmd, env, cwd, log, limit, errlog=None):
    """Run `cmd` as a process group; returns (status, returncode, seconds).
    With `errlog`, stderr goes there instead of into `log` (the smoke
    tier compares the two streams separately)."""
    start = time.time()
    with contextlib.ExitStack() as stack:
        out = stack.enter_context(open(log, "wb"))
        err = stack.enter_context(open(errlog, "wb")) if errlog else subprocess.STDOUT
        p = subprocess.Popen(cmd, env=env, cwd=cwd, stdout=out, stderr=err, start_new_session=True)
    status = None
    while p.poll() is None:
        time.sleep(0.25)
        if time.time() - start > limit:
            status = "timeout"
        elif group_rss(p.pid) > MEMORY_CAP:
            status = "oom"
        if status:
            break
    if status:
        try:
            os.killpg(p.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
    rc = p.wait()
    try:
        os.killpg(p.pid, signal.SIGKILL)  # whatever the file left behind
    except ProcessLookupError:
        pass
    return status, rc, time.time() - start


def parse_events(path):
    """Blocks of a worker's event stream, and how the stream ended."""
    # a stack: describe() and it() nest, and a parent's results after a
    # child are the parent's
    blocks, seen, stack, ended, abort = [], {}, [], None, None

    def block(test):
        n = seen[test] = seen.get(test, 0) + 1
        b = {"test": test, "n": n, "pass": 0, "fail": 0, "error": 0, "skip": 0, "warn": 0,
             "reasons": [], "msg": None, "open": True}
        blocks.append(b)
        return b

    if os.path.exists(path):
        for line in open(path, encoding="utf8", errors="replace"):
            try:
                ev = json.loads(line)
            except ValueError:
                continue  # the line being written when the process died
            e = ev["e"]
            if e == "start":
                stack.append(block(ev["test"]))
            elif e == "end":
                if stack:
                    stack.pop()["open"] = False
            elif e == "result":
                cur = stack[-1] if stack else None
                b = cur or block("(outside any test)")
                k = {"success": "pass", "failure": "fail", "error": "error", "skip": "skip",
                     "warning": "warn"}[ev["kind"]]
                b[k] += 1
                if k == "skip":
                    b["reasons"].append(normalize(ev.get("msg", "")))
                elif k in ("fail", "error") and b["msg"] is None:
                    b["msg"] = ev.get("msg", "")
                if cur is None:
                    b["open"] = False
            elif e == "drop":
                # tinytest's ignore(): the last expectation is withdrawn
                if blocks and not blocks[-1]["open"]:
                    seen[blocks[-1]["test"]] -= 1
                    blocks.pop()
            elif e == "abort":
                abort = ev.get("msg", "")
            elif e == "done":
                ended = True
    return blocks, bool(ended), abort


def normalize(msg):
    """A message without what differs from run to run."""
    m = re.sub(r"0x[0-9a-f]+", "0x", msg or "")
    m = re.sub(r"/[\w./+-]*/(Rtmp\w+|tmp\w*|file\w+)\S*", "<tmp>", m)
    return re.sub(r"\s+", " ", m).strip()[:300]


def run_file(engine, pkg, row, path, lib, limit):
    """One test file in one fresh process; (file status, seconds, blocks, abort message)."""
    with tempfile.TemporaryDirectory(prefix="pkgsuite-") as tmp:
        tests = os.path.join(tmp, "tests")
        shutil.copytree(os.path.dirname(path), tests, symlinks=True)
        home = os.path.join(tmp, "home")
        os.mkdir(home)
        events = os.path.join(tmp, "events.jsonl")
        env = dict(os.environ, **ENV, HOME=home, TMPDIR=tmp, R_LIBS=lib, PKG_SUITE_PKG=pkg,
                   PKG_SUITE_FILE=os.path.join(tests, os.path.basename(path)), PKG_SUITE_OUT=events,
                   PKG_SUITE_FRAMEWORK=row["framework"])
        env.pop("R_HOME", None)
        server, server_env = server_of(row, os.path.join(tmp, "server.log"))
        env.update(server_env)
        for kv in filter(None, row.get("env", "").split(",")):
            k, v = kv.split("=", 1)
            env[k] = v
        status, rc, secs = supervise(offline(engine_cmd(engine), server), env, tests, os.path.join(tmp, "log"), limit)
        keep = os.environ.get("ROBIGO_PKG_KEEP_LOGS")
        if keep:
            # the worker's own output (compiler errors, crashes) for a look later
            os.makedirs(keep, exist_ok=True)
            name = f"{engine}-{pkg}-{file_key(path)}"
            shutil.copy(os.path.join(tmp, "log"), os.path.join(keep, f"{name}.log"))
            if server:
                shutil.copy(os.path.join(tmp, "server.log"), os.path.join(keep, f"{name}.server.log"))
        blocks, done, abort = parse_events(events)
        if status is None:
            if rc == 0 and done:
                status = "done"
            elif abort is not None:
                status = "setup" if not blocks else "abort"
            elif rc < 0 or rc > 128:
                status = "crash"
            else:
                status = "abort"
                with open(os.path.join(tmp, "log"), errors="replace") as f:
                    abort = f.read()[-400:]
        return status, secs, blocks, abort


def test_files(pkg, row):
    tree = source_dir(pkg, row)
    d = os.path.join(tree, "tests", "testthat") if row["framework"] == "testthat" else \
        os.path.join(tree, "inst", "tinytest")
    if not os.path.isdir(d):
        return []
    pattern = re.compile(r"^test.*\.[rR]$")
    names = sorted(f for f in os.listdir(d) if pattern.match(f))
    if row.get("filter"):
        keep = re.compile(row["filter"])
        names = [f for f in names if keep.search(re.sub(r"^test-?|\.[rR]$", "", f))]
    return [os.path.join(d, f) for f in names]


def file_key(path):
    return re.sub(r"\.[rR]$", "", os.path.basename(path))


def block_id(file, b):
    return f"{file}/{sha(b['test'] + chr(0) + str(b['n']))}"


def outcome(b):
    return [b["pass"], b["fail"], b["error"], b["skip"], b["warn"], sorted(b["reasons"])]


def jobs():
    """Workers at once: one per core, or $ROBIGO_PKG_JOBS. Each may use up to
    MEMORY_CAP, so a machine with less than that per core wants fewer."""
    return max(1, int(os.environ.get("ROBIGO_PKG_JOBS") or os.cpu_count() or 1))


def run_package(engine, pkg, row, lib, limits=None, only=None):
    """Every file of a package: {file: (status, seconds, blocks, abort)}."""
    paths = test_files(pkg, row)
    if only is not None:
        paths = [p for p in paths if file_key(p) in only]
    limits = limits or {}
    deadline = time.time() + PACKAGE_BUDGET

    def one(path):
        key = file_key(path)
        if time.time() > deadline:
            return key, ("budget", 0.0, [], None)
        limit = max(MIN_FILE_LIMIT, FILE_LIMIT_FACTOR * limits[key]) if key in limits else RECORD_FILE_LIMIT
        return key, run_file(engine, pkg, row, path, lib, limit)

    with concurrent.futures.ThreadPoolExecutor(jobs()) as ex:
        return dict(ex.map(one, paths))


# --------------------------------------------------------------- GNU R's side

def expected_dir(group="cran"):
    return OWN_EXPECTED if group == "own" else EXPECTED


def passing_dir(group="cran"):
    return OWN_PASSING if group == "own" else PASSING


def expected_path(pkg, group="cran"):
    return os.path.join(expected_dir(group), f"{pkg}.jsonl.gz")




def cmd_record(a):
    in_oracle()
    group, sel, built = setup(a, "gnur")
    lib = built.path
    names = a.packages or list(sel)
    check_hosts({p: sel[p] for p in names})
    for pkg in names:
        broken = install_state(built, pkg)
        if broken:
            die(f"GNU R cannot install {pkg} ({broken}): fix the oracle's environment, then record")
        runs = []
        for i in range(a.runs):
            runs.append(run_package("gnur", pkg, sel[pkg], lib))
            blocks = sum(len(r[2]) for r in runs[-1].values())
            bad = {k: r[0] for k, r in runs[-1].items() if r[0] != "done"}
            print(f"{pkg}: GNU R run {i + 1}/{a.runs}: {blocks} blocks, "
                  f"{sum(r[1] for r in runs[-1].values()):.0f}s" + (f", not done: {bad}" if bad else ""), flush=True)
            if not blocks:
                die(f"GNU R ran no test of {pkg}: {bad}")
        write_expected(pkg, runs, group)
    hand_back(expected_dir(group), OWN_EXPECTED, CACHE)


def write_expected(pkg, runs, group="cran"):
    lines = []
    for file in sorted(runs[0]):
        first = runs[0][file]
        secs = max(r[file][1] for r in runs)
        status = [r[file][0] for r in runs]
        lines.append({"file": file, "seconds": round(secs, 1), "status": status[0],
                      "stable": len(set(status)) == 1})
        others = [{(b["test"], b["n"]): b for b in r[file][2]} for r in runs[1:]]
        for b in first[2]:
            same = all((b["test"], b["n"]) in o and outcome(o[(b["test"], b["n"])]) == outcome(b) for o in others)
            lines.append({"id": block_id(file, b), "file": file, "test": b["test"], "n": b["n"],
                          "outcome": outcome(b), "unstable": not same or b["open"]})
    os.makedirs(expected_dir(group), exist_ok=True)
    tmp = expected_path(pkg, group) + ".tmp"
    with open(tmp, "wb") as raw, gzip.GzipFile(filename="", fileobj=raw, mode="wb", mtime=0) as f:
        for line in lines:
            f.write((json.dumps(line, sort_keys=True, ensure_ascii=False) + "\n").encode())
    os.replace(tmp, expected_path(pkg, group))


def read_expected(pkg, group="cran"):
    """(blocks by id, {file: {seconds, status, stable}})."""
    if not os.path.exists(expected_path(pkg, group)):
        own = " --own" if group == "own" else ""
        die(f"no recording for {pkg}: scripts/package-suite.py record{own} {pkg}")
    blocks, files = {}, {}
    with gzip.open(expected_path(pkg, group), "rt", encoding="utf8") as f:
        for line in f:
            d = json.loads(line)
            if "id" in d:
                blocks[d["id"]] = d
            else:
                files[d["file"]] = d
    return blocks, files


# ------------------------------------------------------------------- scoring

def scored_block(e):
    """Is this GNU R block part of the score? It must run, and run clean."""
    p, f, err, s, _, _ = e["outcome"]
    return not e["unstable"] and f == 0 and err == 0 and not (p == 0 and s > 0)


def compare(exp, exp_files, got):
    """Compare a run with the recording; one dict per expected block."""
    rows = {}
    seen = {}
    for file, (status, _, blocks, abort) in got.items():
        for b in blocks:
            seen[block_id(file, b)] = b
    for bid, e in exp.items():
        file = e["file"]
        status, _, blocks, abort = got.get(file, ("notrun", 0, [], None))
        b = seen.get(bid)
        if b is None:
            state, why = "notrun", f"{status}: {normalize(abort)}" if abort else f"file: {status}"
        elif b["open"]:
            state, why = "interrupted", f"file: {status}"
        elif outcome(b) == e["outcome"]:
            state, why = "match", None
        else:
            state, why = "differ", normalize(b["msg"]) or describe(e["outcome"], outcome(b))
        rows[bid] = {"state": state, "why": why, "scored": scored_block(e), "expected": e}
    extra = [k for k in seen if k not in exp]
    return rows, extra


def describe(want, have):
    names = ("passed", "failed", "errored", "skipped", "warned")
    parts = [f"{n} {h} (GNU R {w})" for n, w, h in zip(names, want, have) if w != h]
    return ", ".join(parts) or f"skip reason: {have[5]} (GNU R {want[5]})"


def marker(pkg, bid, group="cran"):
    return os.path.join(passing_dir(group), pkg, bid + ".pass")


def markers(pkg, group="cran"):
    root = os.path.join(passing_dir(group), pkg)
    out = set()
    for d, _, files in os.walk(root):
        for f in files:
            if f.endswith(".pass"):
                out.add(os.path.relpath(os.path.join(d, f), root)[:-5].replace(os.sep, "/"))
    return out


def own_skips(pkg, version):
    """The skip reasons `pkg`'s own code always takes (own-skips.tsv)."""
    out = set()
    with open(OWN_SKIPS) as f:
        lines = [line.rstrip("\n").split("\t") for line in f if line.strip() and not line.startswith("#")]
    for p, v, reason in lines[1:]:
        if p == pkg and v == version:
            out.add(reason)
    return out


def own_skip(e, reasons):
    """Did GNU R skip this block, steadily, for a reason of the package's own?"""
    p, f, err, s, _, why = e["outcome"]
    return not e["unstable"] and p == f == err == 0 and s > 0 and bool(why) and set(why) <= reasons


def summarize(pkg, row, exp, exp_files, got):
    rows, extra = compare(exp, exp_files, got)
    # the floor guards against what this machine cannot run, not against
    # tests the package's authors switched off everywhere
    reasons = own_skips(pkg, row.get("version", ""))
    own = sum(1 for r in rows.values() if own_skip(r["expected"], reasons))
    scored = {k: r for k, r in rows.items() if r["scored"]}
    matching = {k for k, r in scored.items() if r["state"] == "match"}
    diverged = [k for k, r in rows.items() if not r["scored"] and not r["expected"]["unstable"]
                and r["state"] in ("differ", "interrupted") and r["expected"]["outcome"][0:3] == [0, 0, 0]]
    files = {}
    for status, *_ in got.values():
        files[status] = files.get(status, 0) + 1
    causes = {}
    for k, r in scored.items():
        if k not in matching:
            causes[r["why"]] = causes.get(r["why"], 0) + 1
    # a block GNU R does not have (an error outside any test, say) is a
    # difference too, though it has nothing to be scored against
    green = bool(scored) and len(matching) == len(scored) and not diverged and not extra and \
        set(files) <= {"done"} and len(scored) >= GREEN_FLOOR * (len(rows) - own)
    return {"v": row.get("version", row.get("commit", "?")[:12]), "m": len(matching), "n": len(scored), "blocks": len(rows), "own_skips": own,
            "unstable": sum(1 for r in rows.values() if r["expected"]["unstable"]),
            "skip_diverged": len(diverged), "extra": len(extra), "files": files,
            "s": round(sum(g[1] for g in got.values()), 1),
            "gnu_s": round(sum(f["seconds"] for f in exp_files.values()), 1), "green": green}, matching, causes, rows


# ------------------------------------------------------------- robigo's side

def check_canary(lib):
    """[matching, total] of the harness's own known outcomes, run against
    `lib` (the group's library, for its testthat)."""
    row = {"framework": "testthat", "filter": "", "env": ""}
    path = os.path.join(CANARY_SRC, "tests", "testthat", "test-canary.R")
    status, _, blocks, abort = run_file("robigo", "pkgsuitecanary", row, path, f"{canary_library('robigo')}:{lib}", 300)
    if abort:
        print(f"canary: {status}: {normalize(abort)}", flush=True)
    return canary_score(status, blocks)


def canary_score(status, blocks):
    """[matching, total]: a test counts when it ran to its end with the
    expected outcome, in a file that finished, with nothing else in it."""
    have = {b["test"]: tuple(outcome(b)[:5]) for b in blocks if not b["open"]}
    bad = {t: have.get(t) for t, want in CANARY.items() if have.get(t) != want}
    for t, h in bad.items():
        print(f"canary: {t!r}: expected {CANARY[t]}, got {h}", flush=True)
    extra = [b["test"] for b in blocks if b["test"] not in CANARY]
    if status != "done" or extra or len(blocks) != len(CANARY):
        print(f"canary: file {status}, unexpected blocks {extra}", flush=True)
        return [0, len(CANARY)]
    return [len(CANARY) - len(bad), len(CANARY)]


def check_loads(lib, names=None):
    """Every package of `lib`'s closure (of `names`' if given): installed and
    loaded in a fresh process, or why not ({package: {"state", "cause",
    ...}}, pkglib.triage)."""
    names = names or None
    keep = set(lib.closure(names, {}))
    installed = [n for n, o in lib.outcomes().items() if o["state"] == "installed" and n in keep]
    return lib.triage(lib.load(sorted(installed), jobs=jobs()), names)


def shard_of(packages, shard, group="cran"):
    """Greedy balance on GNU R's seconds: robigo's cost follows the suite's size."""
    i, n = (int(x) for x in shard.split("/"))
    bins = [[0.0, []] for _ in range(n)]
    weight = {p: sum(f["seconds"] for f in read_expected(p, group)[1].values()) for p in packages}
    for p in sorted(packages, key=lambda p: -weight[p]):
        b = min(bins, key=lambda x: x[0])
        b[0] += weight[p]
        b[1].append(p)
    return [p for p in packages if p in bins[i - 1][1]]


def ratchet_files(pkg, group="cran"):
    """Test file keys that have any passing marker for `pkg`."""
    return {m.split("/")[0] for m in markers(pkg, group)}


def cmd_run(a):
    in_oracle()
    group = group_of(a)
    names = a.packages or list(group_selection(group))
    ratchet_only = a.ratchet_only
    if ratchet_only:
        # an empty shard is not a failure: it has nothing that can regress
        names = [p for p in names if markers(p, group)]
    if a.shard:
        names = shard_of(names, a.shard, group)
    # a whole run builds everything (its library is the nightly's); a part
    # of one what its packages' tests need (the canary's testthat at least)
    whole = not (a.packages or ratchet_only or a.shard)
    _, sel, built = setup(a, "robigo", names=None if whole else (names or ["testthat"]))
    lib = built.path
    kind = "own-packages" if group == "own" else "packages"
    check_hosts({p: sel[p] for p in names})
    i, n = (int(x) for x in a.shard.split("/")) if a.shard else (1, 1)
    a.out = a.out or result_path(group)
    canary = check_canary(lib)
    valid = canary[0] == canary[1]
    print(f"canary {canary[0]}/{canary[1]}" + ("" if valid else ": this run cannot move the ratchet"), flush=True)
    result = {"kind": kind, "snapshot": snapshot(group), "lock": lock_id(group), "canary": canary, "valid": valid,
              "shard": [i, n], "selection": len(sel), "ratchet_only": ratchet_only, "library": built.key,
              "pkgs": {}, "causes": {}, "regressions": []}
    for pkg in names:
        exp, exp_files = read_expected(pkg, group)
        limits = {f: d["seconds"] for f, d in exp_files.items()}
        only = ratchet_files(pkg, group) if ratchet_only else None
        broken = install_state(built, pkg)
        if broken:
            # GNU R has it: every block robigo cannot run is a failure, with its cause
            got = {f: ("install", 0.0, [], broken) for f in exp_files if only is None or f in only}
        else:
            got = run_package("robigo", pkg, sel[pkg], lib, limits, only)
        if only is not None:
            # score only the files that ran, as cmd_show does: the rest would
            # count as notrun and understate every package in the summary
            exp = {k: v for k, v in exp.items() if v["file"] in only}
            exp_files = {f: d for f, d in exp_files.items() if f in only}
        s, matching, causes, rows = summarize(pkg, sel[pkg], exp, exp_files, got)
        # a marker whose block is not in this recording is from another
        # snapshot: it cannot regress here (README: moving to a new snapshot)
        stale = sorted(b for b in markers(pkg, group) - matching if b not in exp)
        if stale:
            print(f"{pkg}: {len(stale)} markers have no recorded block (another snapshot?)", flush=True)
        lost = sorted(b for b in markers(pkg, group) - matching if b in exp)
        if lost and not broken:
            # Twice before it counts: a difference that does not repeat is
            # flakiness, itself worth a look, not a regression.
            again = run_package("robigo", pkg, sel[pkg], lib, limits, {exp[b]["file"] for b in lost})
            s2, match2, *_ = summarize(pkg, sel[pkg], exp, exp_files, dict(got, **again))
            fixed = [b for b in lost if b in match2]
            s["flaky"] = len(fixed)
            lost = [b for b in lost if b not in match2]
        result["pkgs"][pkg] = s
        result.setdefault("matching", {})[pkg] = sorted(matching)
        result["regressions"] += [f"{pkg}/{b}" for b in lost]
        for k, v in causes.items():
            c = result["causes"].setdefault(k, [0, []])
            c[0] += v
            c[1].append(pkg)
        print(f"{pkg}: {s['m']}/{s['n']} blocks match GNU R, files {s['files']}, {s['s']:.0f}s "
              f"(GNU R {s['gnu_s']:.0f}s)" + (" GREEN" if s["green"] else "") +
              (f", {len(lost)} REGRESSED" if lost else ""), flush=True)
        if a.update and valid:
            add_markers(pkg, matching, group)
    os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
    result["causes"] = sorted(([k, v[0], sorted(v[1])] for k, v in result["causes"].items()), key=lambda c: -c[1])
    with open(a.out, "w") as f:
        json.dump(result, f, indent=1, sort_keys=True)
    hand_back(a.out, passing_dir(group), CACHE)
    total = [sum(p[k] for p in result["pkgs"].values()) for k in ("m", "n")]
    print(f"{total[0]:,} of {total[1]:,} blocks match GNU R; "
          f"{sum(p['green'] for p in result['pkgs'].values())} of {len(result['pkgs'])} packages green")
    for b in result["regressions"][:50]:
        print(f"REGRESSED {b}")
    sys.exit(1 if result["regressions"] or not valid else 0)


def add_markers(pkg, ids, group="cran"):
    exp, _ = read_expected(pkg, group)
    for b in sorted(ids):
        if b not in exp:
            die(f"{pkg}/{b} is not a recorded block (a result of another snapshot?)")
        os.makedirs(os.path.dirname(marker(pkg, b, group)), exist_ok=True)
        open(marker(pkg, b, group), "w").close()


def whole_run(paths, commit, library, group="cran"):
    """(the files of `paths` that are one whole nightly run of `commit` on the
    library the `library` job saved as `library`, why not or None): the run
    may move the ratchet only with no why. packages.yml's `measure` stamps
    each result with that (`nightly`: commit, library, full), so a harness
    of any age is stamped alike. Checked in full before a marker is
    written: every shard 1..n exactly once, each a full (not ratchet-only)
    result of `group` (`packages`, or `own-packages`: the own group is a
    whole run of its own) of the whole selection (not a spot check), of
    that commit and library, against this checkout's lock of the group,
    its canary held, and every matched block a recorded one. Shards of another commit or
    library (an earlier attempt of the same workflow run, which
    download-artifact keeps where this attempt's is missing) leave a gap."""
    docs = []
    for path in paths:
        try:
            with open(path) as f:
                d = json.load(f)
        except (OSError, ValueError) as e:
            return [], f"{path} is unreadable ({e})"
        kind = "own-packages" if group == "own" else "packages"
        if not isinstance(d, dict) or d.get("kind") != kind or d.get("ratchet_only") is not False:
            return [], f"{path} is not a full {kind} run's result"
        shard = d.get("shard")
        # (exact types: JSON true is a bool, which isinstance takes for an int)
        if not (isinstance(shard, list) and len(shard) == 2 and all(type(x) is int for x in shard)
                and 1 <= shard[0] <= shard[1]):
            return [], f"{path} names no shard"
        if d.get("nightly") != {"commit": commit, "library": library, "full": True}:
            continue
        docs.append((path, d))
    if not docs:
        return [], f"no full shard result of {commit[:12]} on {library}"
    n = docs[0][1]["shard"][1]
    seen = {}
    for path, d in docs:
        i, m = d["shard"]
        if m != n:
            return [], f"{path} is shard {i} of {m}, others of {n}"
        if i in seen:
            return [], f"shard {i} of {n} reported twice ({seen[i]}, {path})"
        seen[i] = path
    missing = [i for i in range(1, n + 1) if i not in seen]
    if missing:
        return [], f"shard(s) {', '.join(map(str, missing))} of {n} of {commit[:12]} on {library} did not report"
    for path, d in docs:
        canary = d.get("canary")
        if d.get("valid") is not True or not (isinstance(canary, list) and len(canary) == 2
                                              and all(type(x) is int for x in canary)
                                              and canary[0] == canary[1] and canary[1] > 0):
            return [], f"the canary failed in shard {d['shard'][0]} ({canary})"
        # (main's lock moved on since the measured commit: the next nightly
        # measures it)
        if d.get("lock") != lock_id(group):
            return [], f"{path} was measured against another {group} lock than this checkout's"
        for pkg, ids in (d.get("matching") or {}).items():
            exp, _ = read_expected(pkg, group)
            unknown = sorted(set(ids) - exp.keys())
            if unknown:
                return [], f"{pkg}/{unknown[0]} in {path} is not a recorded block"
    return [path for path, _ in docs], None


def cmd_absorb(a):
    """Markers for what a run matched, from its result files (the nightly's
    `packages-*` artifacts): no need to run the suites again locally. With
    `--whole-run` (the nightly's bot), nothing unless every shard of the
    run reported with a sound canary: a partial run's markers are not
    wrong, but a run that is not whole is no run to trust."""
    results = a.results
    if getattr(a, "own", False) and not getattr(a, "whole_run", False):
        die("absorb --own goes with --whole-run; without it each result's kind names its group")
    if getattr(a, "whole_run", False):
        if not a.commit:
            die("absorb --whole-run needs --commit")
        if not a.library:
            die("absorb --whole-run needs --library")
        results, why = whole_run(a.results, a.commit, a.library, group_of(a))
        if why:
            print(f"nothing absorbed: {why}")
            return
    added = 0
    for path in results:
        with open(path) as f:
            r = json.load(f)
        kind = r.get("kind")
        if kind == "own-packages":
            group = "own"
        elif kind == "packages":
            group = "cran"
        else:
            die(f"{path} is not a package-suite result")
        if not r["valid"]:
            die(f"{path}: the canary failed in that run ({r['canary'][0]}/{r['canary'][1]})")
        if not os.path.exists(OWN_LOCK if group == "own" else LOCK):
            die(f"no {group} rv.lock to check {path} against")
        if r["lock"] != lock_id(group):
            die(f"{path} was measured against another rv.lock")
        for pkg, ids in r.get("matching", {}).items():
            new = set(ids) - markers(pkg, group)
            add_markers(pkg, new, group)
            added += len(new)
    print(f"{added} new markers")


def cmd_show(a):
    """One package's differences; `--file` narrows, `--all` lists matches too."""
    in_oracle()
    group, sel, built = setup(a, "robigo")
    lib = built.path
    broken = install_state(built, a.package)
    if broken:
        die(f"robigo cannot install {a.package}: {broken} ({failure_log(built, a.package)})")
    check_hosts({a.package: sel[a.package]})
    exp, exp_files = read_expected(a.package, group)
    limits = {f: d["seconds"] for f, d in exp_files.items()}
    only = {f for f in exp_files if fnmatch.fnmatch(f, a.file)} if a.file else None
    got = run_package("robigo", a.package, sel[a.package], lib, limits, only)
    exp = {k: v for k, v in exp.items() if only is None or v["file"] in only}
    _, _, causes, rows = summarize(a.package, sel[a.package], exp, exp_files, got)
    for k, r in rows.items():
        if a.all or r["state"] != "match":
            print(f"{r['state']:<12}{'' if r['scored'] else '(unscored) '}{r['expected']['file']}: "
                  f"{r['expected']['test']}\n    {r['why'] or ''}")
    for cause, count in sorted(causes.items(), key=lambda c: -c[1])[:20]:
        print(f"{count:6} {cause}")
    hand_back(CACHE)


def cmd_install(a):
    """The closure built from source with an engine (robigo by default), each
    installed package loaded in a process of its own, and the causes of what
    failed ranked by the packages each blocks, itself included and through
    its dependents (pkglib.rank). Triage, not a score: GNU R installs and
    loads every one of them. `--union` is the nightly's (#488): one fresh
    build over the suite's and the own group's pins, then each group's
    library from the store."""
    if getattr(a, "union", False):
        given = [f for f, v in (("--own", a.own), ("--sweep", a.sweep), ("--fresh", a.fresh),
                                ("package names", a.packages)) if v]
        if given:
            die(f"install --union builds both groups whole and fresh: {', '.join(given)} do not go with it")
        in_oracle()
        return install_union(a)
    in_oracle()
    group = "sweep" if a.sweep else group_of(a)
    lock, snap, pinned = read_lock(group)
    lib = library(group, a.engine, pinned)
    names = a.packages or None  # (none named: the whole library)
    lib.build(names, jobs=jobs(), fresh=a.fresh)
    if a.fresh and names is None and group == "cran":
        # (the runs' canary comes from the store too: the nightly's shards
        # take this build's)
        canary_library(a.engine, fresh=True)
        print("canary: built again", flush=True)
    kind = "load-sweep" if a.sweep else "own-package-install" if group == "own" else "package-install"
    report_install(lib, names, a.out, kind, lock, snap, a.engine)


def report_install(lib, names, out, kind, lock, snap, engine_name, say=print):
    """Load what `lib` installed, rank the causes of what fails, and write
    the report (`kind`) to `out`."""
    triage = check_loads(lib, names)
    ranked = pkglib.rank(triage)
    os.makedirs(os.path.dirname(os.path.abspath(out)), exist_ok=True)
    with open(out, "w") as f:
        json.dump({"kind": kind, "engine": engine_name, "lock": lock, "snapshot": snap, "library": lib.key,
                   "packages": {k: {"state": v["state"], "cause": v["cause"], "deps": v["deps"]}
                                for k, v in sorted(triage.items())},
                   "causes": [{"cause": c, "blocks": n, "fails": own, "blocked": allp} for c, n, own, allp in ranked]},
                  f, indent=1, sort_keys=True)
    hand_back(out, CACHE)
    states = {}
    for v in triage.values():
        states[v["state"]] = states.get(v["state"], 0) + 1
    say(f"{engine_name}: {states.get('loaded', 0)} of {len(triage)} packages install and load; "
        + ", ".join(f"{k} {v}" for k, v in sorted(states.items())))
    for cause, n, own, _ in ranked:
        say(f"{n:4}  {cause}\n      fails in: {', '.join(own)}")


def union_pins(cran, own):
    """{name: pkglib.Pin} of both groups' pins, or die naming a package the
    two locks pin differently: one store build serves both only while every
    name means one source."""
    out = dict(cran)
    for n, p in own.items():
        if n in out and out[n].ident() != p.ident():
            die(f"rv.lock pins {n} {out[n].version} and own-rv.lock {p.version}: the union build needs one pin "
                "per package (lock both against one snapshot)")
        out[n] = p
    return out


def install_union(a):
    """The nightly's library build (#488). One fresh build over the union of
    the suite's and the own group's pins, so every package is built once a
    night and its fresh report compares all of them with the night before;
    then each group's library, from the store by links only, loaded and
    ranked into a report of its own kind.

    Not two fresh builds, one per group: an entry's key names its
    dependencies' generations, so the second build's new generation of a
    package both pin re-keys every package of the first group built on it,
    and prune then drops them (test-pkglib.py's UnionBuild shows it).

    The own group cannot cost the suite its night: when its pins cannot be
    read (a commit gone, a tree that does not hash as pinned, a malformed
    row, a package pinned unlike the suite), the build is the suite's alone
    and says why. The own entry of `measure` reads the same pins and fails
    on all but the last; that one cannot reach main, where the unit tests
    hold both locks' rows alike and keep the own selection out of the
    suite's pins (OwnPinsAgree in test-package-suite.py)."""
    eng = engine(a.engine)
    lock, snap, cran = read_lock("cran")
    try:
        own_lock, own_snap, own = read_lock("own")
        both = union_pins(cran, own)
    except (Exception, SystemExit) as e:  # noqa: BLE001 - the suite's night is built regardless
        why = e.code if isinstance(e, SystemExit) else f"{type(e).__name__}: {e}"
        print(f"::error::own: not built tonight: {why}", flush=True)
        own, both = None, cran
    union = pkglib.Library(eng, both, CACHE)
    union.build(None, jobs=jobs(), fresh=True)
    canary_library(a.engine, fresh=True)
    print("canary: built again", flush=True)
    lib = library("cran", a.engine, cran)
    lib.build(None, jobs=jobs())
    report_install(lib, None, a.out, "package-install", lock, snap, a.engine)
    if own is not None:
        say = lambda m: print("\n".join(f"own: {x}" for x in m.split("\n")), flush=True)
        try:
            olib = library("own", a.engine, own)
            olib.build(None, jobs=jobs(), progress=say)
            report_install(olib, None, a.own_out, "own-package-install", own_lock, own_snap, a.engine, say)
        except (Exception, SystemExit) as e:  # noqa: BLE001 - the suite's night is saved regardless
            print(f"::error::own: its library failed after the union build: {type(e).__name__}: {e}", flush=True)
    # (the union's view is a build's scratch: the store holds what it built;
    # without the own group it is the suite's library, just reported on)
    if own is not None:
        shutil.rmtree(union.path, ignore_errors=True)


def sweep_list(index, top):
    """From a repository's PACKAGES index: ({name: fields}, the reverse
    dependency count of the last of the `top` packages most depended on,
    those packages and their hard dependencies)."""
    if top < 1:
        die(f"--top {top}: the sweep needs at least one package")
    fields = {}
    for rec in index.split("\n\n"):
        f = pkglib.parse_description(rec)
        if "Package" in f:
            fields[f["Package"]] = f
    deps = {n: sorted(d for d in pkglib.depends(f) if d in fields) for n, f in fields.items()}
    rev = {}
    for n, ds in deps.items():
        for d in ds:
            rev[d] = rev.get(d, 0) + 1
    first = sorted(rev, key=lambda n: (-rev[n], n))[:top]
    if not first:
        die("no package in the index has a reverse dependency")
    want, stack = set(), list(first)
    while stack:
        n = stack.pop()
        if n not in want:
            want.add(n)
            stack += deps[n]
    return fields, rev[first[-1]], want


def sweep_dropped(triage):
    """{package: why} of what leaves the sweep's list: what GNU R does not
    install and load, and what needs one of those through any hard
    dependency. (A package that only links to a dropped one, LinkingTo,
    loads in the control build, but its next source install fails.)"""
    dropped = {n: f"{t['state']}: {t['cause']}" for n, t in triage.items() if t["state"] != "loaded"}
    grew = True
    while grew:
        grew = False
        for n, t in sorted(triage.items()):
            gone = [d for d in t["deps"] or [] if d in dropped]
            if n not in dropped and gone:
                dropped[n], grew = f"needs {gone[0]}, left out", True
    return dropped


def write_sweep(path, top, cut, snap, rows, dropped):
    """sweep.tsv at `path`, whole or not at all: install --sweep may be
    reading it, another lock-sweep writing it. Written under a name of this
    call's own beside it, then renamed; removed if anything fails first."""
    fd, tmp = tempfile.mkstemp(prefix=".sweep-", suffix=".tsv", dir=os.path.dirname(path))
    try:
        with os.fdopen(fd, "w") as f:
            f.write(f"# The load sweep's list (scripts/package-suite.py lock-sweep, #201): the {top} CRAN\n"
                    f"# packages most depended on (Depends, Imports, LinkingTo; at least {cut} reverse\n"
                    f"# dependencies) at snapshot {snap}, and their hard dependencies, with the sha256 of\n"
                    "# each source tarball. GNU R 4.6.2 installs and loads all of them in the suite's image;\n"
                    "# left out because it does not:\n")
            for n, why in sorted(dropped.items(), key=lambda kv: kv[0].lower()):
                f.write(f"#   {n}: {why}\n")
            # (the snapshot the pins download from: the suite's may move on)
            f.write(f"# snapshot: {snap}\n")
            for n, (v, d) in rows.items():
                if n not in dropped:
                    f.write(f"{n}\t{v}\t{d}\n")
        os.chmod(tmp, 0o644)  # (mkstemp's is the owner's alone)
        os.replace(tmp, path)
    except BaseException:
        os.unlink(tmp)
        raise


def cmd_lock_sweep(a):
    """sweep.tsv: the `--top` CRAN packages by reverse dependencies (Depends,
    Imports, LinkingTo) at the suite's snapshot, and their hard
    dependencies, each pinned by sha256. GNU R must install and load every
    one in the suite's image: a package it cannot (a system library the
    image lacks) leaves the list with its dependents, and the file says
    why, so robigo's failures are robigo's."""
    if a.top < 1:
        die(f"--top {a.top}: the sweep needs at least one package")
    in_oracle()
    snap = snapshot()
    fields, cut, want = sweep_list(gzip.decompress(fetch(f"{PPM}/{snap}/src/contrib/PACKAGES.gz")).decode("utf8"),
                                   a.top)
    os.makedirs(CACHE, exist_ok=True)  # (an oracle with no cache yet)
    with tempfile.TemporaryDirectory(prefix="sweep-lock", dir=CACHE) as work:
        rows = {}
        for n in sorted(want, key=str.lower):
            v = fields[n]["Version"]
            # (where the control library below looks for it: fetched once, from this snapshot)
            tar = pkglib.fetch(tarball_url(n, v, snap), os.path.join(work, "src", f"{n}_{v}.tar.gz"), None)
            rows[n] = (v, file_sha(tar))
        # GNU R's control build, in a library of its own
        lib = pkglib.Library(engine("gnur"), {n: pkglib.Pin(n, v, tarball_url(n, v, snap), d) for n, (v, d) in rows.items()},
                             work)
        lib.build(jobs=jobs())
        triage = lib.triage(lib.load(sorted(n for n, o in lib.outcomes().items() if o["state"] == "installed"),
                                     jobs=jobs()))
        dropped = sweep_dropped(triage)
        write_sweep(SWEEP, a.top, cut, snap, rows, dropped)
    hand_back(SWEEP, CACHE)
    print(f"{len(rows) - len(dropped)} packages pinned at {snap} ({a.top} by reverse dependencies and their "
          f"dependencies); {len(dropped)} left out because GNU R does not load them")


# ------------------------------------------------------------ smoke scripts

def smoke_cases():
    """{name: (path, needs, limit)} of tests/packages/smoke/cases/*.R, in
    name order. Leading comment lines carry the directives:
    `# needs: pkg ...` (the case is `absent`, unscored, where a package
    is not in the library) and `# timeout: SECONDS`."""
    cases = {}
    for fn in sorted(os.listdir(SMOKE_CASES)) if os.path.isdir(SMOKE_CASES) else []:
        if not fn.endswith(".R"):
            continue
        path = os.path.join(SMOKE_CASES, fn)
        needs, limit = [], SMOKE_LIMIT
        with open(path) as fh:
            for line in fh:
                m = re.match(r"# (needs|timeout): (.+)", line)
                if not line.startswith("#"):
                    break
                if m and m.group(1) == "needs":
                    needs = m.group(2).split()
                elif m:
                    try:
                        limit = int(m.group(2))
                    except ValueError:
                        die(f"{path}: malformed '# timeout: {m.group(2)}' (want seconds)")
        cases[fn[:-2]] = (path, needs, limit)
    return cases


def smoke_expected(name):
    """(stdout, stderr, status) GNU R recorded for a smoke case, or None."""
    base = os.path.join(SMOKE_EXPECTED, name)
    if not all(os.path.exists(base + ext) for ext in (".stdout", ".stderr", ".status")):
        return None
    return (open(base + ".stdout", "rb").read(), open(base + ".stderr", "rb").read(),
            int(open(base + ".status").read().strip()))


def smoke_mask(data, tmp):
    """A transcript without what names the run: object addresses and the
    temporary directory. Everything else must match byte for byte: that
    equality is the smoke tier's whole claim."""
    s = data.decode("utf8", errors="replace")
    s = re.sub(r"0x[0-9a-fA-F]+", "0x", s)
    # Rtmp paths first: replacing the tmp root first would leave
    # "<tmp>/RtmpXXXX" behind, which the path pattern no longer matches
    s = re.sub(r"/[\w./+-]*/(Rtmp\w+|file[0-9a-f]+)\S*", "<tmp>", s)
    if tmp:
        s = s.replace(tmp, "<tmp>")
    return s


def smoke_state(expected, got, status, rc):
    """The outcome of one smoke case. `expected` is smoke_expected()'s
    triple, `got` the (stdout, stderr) robigo produced, already masked
    (expected is masked the same way by the caller), `status`/`rc` what
    supervise returned. A case passes exactly when stdout, stderr and
    exit status all equal GNU R's recorded ones: a script whose point
    is that it errors (rlang-abort) passes by erroring identically,
    and one that hangs where GNU R exits is a timeout, never a pass."""
    if status in ("timeout", "oom"):
        return status
    if rc < 0:
        return "crash"
    want_out, want_err, want_rc = expected
    if got == (want_out, want_err) and rc == want_rc:
        return "pass"
    return "diff"


def smoke_marker(name):
    return os.path.join(SMOKE_PASSING, f"{name}.pass")


def run_smoke_case(engine, name, path, lib, limit):
    """One smoke script in one fresh process, like `Rscript FILE`;
    (status, rc, seconds, stdout, stderr), the streams masked."""
    with tempfile.TemporaryDirectory(prefix="pkgsmoke-") as tmp:
        home = os.path.join(tmp, "home")
        os.mkdir(home)
        script = os.path.join(tmp, f"{name}.R")
        shutil.copy(path, script)
        out_log, err_log = os.path.join(tmp, "stdout"), os.path.join(tmp, "stderr")
        keep = os.environ.get("ROBIGO_PKG_KEEP_LOGS")
        if keep and engine != "gnur":
            os.makedirs(keep, exist_ok=True)
            out_log = os.path.join(keep, f"smoke-{name}.stdout")
            err_log = os.path.join(keep, f"smoke-{name}.stderr")
        env = dict(os.environ, **ENV, HOME=home, TMPDIR=tmp, R_LIBS=lib,
                   R_DEFAULT_PACKAGES=SMOKE_DEFAULT_PACKAGES)
        env.pop("R_HOME", None)
        cmd = ["Rscript", "--vanilla", script] if engine == "gnur" else [ROBIGO, script]
        status, rc, secs = supervise(offline(cmd), env, tmp, out_log, limit, errlog=err_log)
        out = open(out_log, "rb").read() if os.path.exists(out_log) else b""
        err = open(err_log, "rb").read() if os.path.exists(err_log) else b""
        return status, rc, secs, smoke_mask(out, tmp), smoke_mask(err, tmp)


def smoke_absent(needs, installed, pinned=()):
    """What a case needs that is not installed. An own package that is
    selected (not excluded) must be pinned in the own group: its absence is
    a lock that is out of date, not an absent case."""
    missing = [p for p in needs if p not in installed and p not in BASE_PACKAGES]
    unpinned = [p for p in missing if p in own_selection() and p not in pinned]
    if unpinned:
        die(f"{', '.join(unpinned)}: selected in own-selection.tsv but not in the own lock: "
            "scripts/package-suite.py lock --own")
    return missing


def smoke_group(needs):
    """The group whose library a smoke case runs on: the own group's when it
    needs an own package (its closure has the CRAN packages it needs too)."""
    return "own" if set(needs) & set(own_selection(all_rows=True)) else "cran"


def cmd_smoke(a):
    """User-level scripts against the pinned library, transcript-checked.

    What the block score cannot say: whether a script that attaches
    packages and does representative work produces GNU R's stdout,
    stderr and exit status, in seconds. --record runs GNU R only and
    is the only writer of expected/ (as `record` is for blocks). A
    case in passing/ that stops passing fails the run; one that was
    never marked is a known gap, listed as pending."""
    # --keep-logs before in_oracle(): the re-exec into docker mounts
    # and forwards ROBIGO_PKG_KEEP_LOGS only when the host has it set.
    if getattr(a, "keep_logs", None):
        os.environ["ROBIGO_PKG_KEEP_LOGS"] = a.keep_logs
    in_oracle()
    cases = smoke_cases()
    names = a.cases or list(cases)
    unknown = [n for n in names if n not in cases]
    if unknown:
        die(f"unknown smoke case(s): {', '.join(unknown)} (in {SMOKE_CASES})")
    only = getattr(a, "group", None)
    if only:
        # (package-gate runs the suite's cases only; the own group's run in
        # the nightly, #488: a green gate says nothing of them)
        left = [n for n in names if smoke_group(cases[n][1]) != only]
        names = [n for n in names if smoke_group(cases[n][1]) == only]
        if not names:
            die(f"no {only} smoke cases to run")
        print(f"{len(names)} {only} smoke case(s)" + (
            f"; {len(left)} other case(s) not run here (own cases run in the nightly, packages.yml)"
            if left else ""), flush=True)
    # each case on its group's library, built for what its cases need
    eng = "gnur" if a.record else "robigo"
    by_group = {}
    for name in names:
        by_group.setdefault(smoke_group(cases[name][1]), []).append(name)
    libs = {}
    for group, members in sorted(by_group.items()):
        needs = sorted({p for name in members for p in cases[name][1]})
        pinned = library(group, eng).pins
        built = sync(eng, names=[p for p in needs if p in pinned], group=group)
        libs[group] = (built, {n for n, o in built.outcomes().items() if o["state"] == "installed"})
    # (the nightly's own cases are a report of their own kind: history.py
    # keeps package-gate's `smoke` apart from them)
    result = {"kind": "own-smoke" if only == "own" else "smoke", "snapshot": snapshot(), "lock": lock_id(), "cases": {},
              "locks": {g: lock_id(g) for g in sorted(libs)}}
    states = {}
    for name in names:
        path, needs, limit = cases[name]
        built, installed = libs[smoke_group(needs)]
        lib = built.path
        missing = smoke_absent(needs, installed, built.pins)
        # a pinned package the engine could not install is the engine's
        # failure, not an absent case: GNU R has it
        failed = [p for p in missing if p in built.pins]
        if failed and a.record:
            die(f"{name}: GNU R cannot install {', '.join(failed)}: {install_state(built, failed[0])}")
        if failed:
            states[name] = "install"
            why = install_state(built, failed[0])
            print(f"{name}: install ({failed[0]}: {why})", flush=True)
            result["cases"][name] = {"state": "install", "seconds": 0, "why": f"{failed[0]}: {why}",
                                      "marked": os.path.exists(smoke_marker(name))}
            continue
        if missing:
            states[name] = "absent"
            print(f"{name}: absent (needs {', '.join(missing)})", flush=True)
            continue
        if a.record:
            status, rc, secs, out, err = run_smoke_case("gnur", name, path, lib, limit)
            if status is not None or rc < 0:
                die(f"{name}: GNU R did not finish ({status or rc}); fix the case, then record")
            os.makedirs(SMOKE_EXPECTED, exist_ok=True)
            base = os.path.join(SMOKE_EXPECTED, name)
            # expected streams are stored masked, the form runs compare in
            open(base + ".stdout", "w", encoding="utf8").write(out)
            open(base + ".stderr", "w", encoding="utf8").write(err)
            open(base + ".status", "w", encoding="utf8").write(f"{rc}\n")
            states[name] = "recorded"
            print(f"{name}: recorded from GNU R ({secs:.0f}s, status {rc})", flush=True)
            continue
        exp = smoke_expected(name)
        if exp is None:
            states[name] = "norecord"
            print(f"{name}: no expected transcript; record it with `smoke --record {name}`", flush=True)
            continue
        exp = (exp[0].decode("utf8", errors="replace"), exp[1].decode("utf8", errors="replace"), exp[2])
        status, rc, secs, out, err = run_smoke_case("robigo", name, path, lib, limit)
        state = smoke_state(exp, (out, err), status, rc)
        states[name] = state
        if state == "pass" and a.update:
            os.makedirs(SMOKE_PASSING, exist_ok=True)
            open(smoke_marker(name), "w").close()
        print(f"{name}: {state} ({secs:.0f}s)", flush=True)
        result["cases"][name] = {"state": state, "seconds": round(secs, 2),
                                  "marked": os.path.exists(smoke_marker(name))}
    for name, state in states.items():
        result["cases"].setdefault(name, {"state": state, "marked": os.path.exists(smoke_marker(name))})
    scored = [n for n, s in states.items() if s not in ("absent", "norecord", "recorded")]
    result["pass"] = sum(1 for n in scored if states[n] == "pass")
    result["scored"] = len(scored)
    pending = sorted(n for n, s in states.items()
                       if s not in ("pass", "absent", "recorded") and not os.path.exists(smoke_marker(n)))
    regressed = sorted(n for n, s in states.items()
                        if s not in ("pass", "absent", "recorded") and os.path.exists(smoke_marker(n)))
    result["pending"] = pending
    result["regressions"] = regressed
    if not a.record:
        os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
        with open(a.out, "w") as f:
            json.dump(result, f, indent=1, sort_keys=True)
        hand_back(a.out, SMOKE_PASSING, CACHE)
        print(f"smoke: {result['pass']} of {result['scored']} cases match GNU R"
              + (f"; pending: {', '.join(pending)}" if pending else ""))
        for n in regressed:
            print(f"REGRESSED smoke/{n} ({states[n]})")
        sys.exit(1 if regressed else 0)
    hand_back(SMOKE_EXPECTED, CACHE)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("select")
    p.add_argument("--snapshot", required=True)
    p.set_defaults(fn=cmd_select)
    p = sub.add_parser("lock")
    p.add_argument("--snapshot")
    p.add_argument("--own", action="store_true", help="lock the own-packages group (git-pinned) instead of the CRAN selection")
    p.set_defaults(fn=lambda a: (in_oracle(), cmd_lock(a)))
    p = sub.add_parser("sync")
    p.add_argument("--own", action="store_true")
    p.add_argument("--engine", choices=("robigo", "gnur"), default="robigo")
    p.add_argument("--fresh", action="store_true", help="build the library from nothing")
    p.set_defaults(fn=lambda a: (in_oracle(), cmd_sync(a)))
    p = sub.add_parser("store", help="the engine's package store, which CI caches (.github/actions/package-cache)")
    p.add_argument("--engine", choices=("robigo", "gnur"), default="robigo")
    what = p.add_mutually_exclusive_group(required=True)
    what.add_argument("--key", action="store_true", help="the store's cache key")
    what.add_argument("--pick", metavar="KEY", help="of the cache entries named on stdin, the one to restore for "
                      "the store KEY (`--key`): the newest night's newest main store, by run; prints base= and key=")
    p.add_argument("--repo", help="(--pick) list the entries of this repository's cache (GH_TOKEN) instead of stdin")
    what.add_argument("--manifest", action="store_true", help="a hash of its entries and their outcomes")
    what.add_argument("--prune", type=int, metavar="DAYS", help="drop the entries no build used for DAYS days")
    p.set_defaults(fn=cmd_store)
    p = sub.add_parser("key", help="the library's cache key (CI's actions/cache key)")
    p.add_argument("--engine", choices=("robigo", "gnur"), default="robigo")
    p.set_defaults(fn=lambda a: print(f"{a.engine}-{library('cran', a.engine).key}"))
    p = sub.add_parser("record")
    p.add_argument("packages", nargs="*")
    p.add_argument("--runs", type=int, default=GNU_RUNS)
    p.add_argument("--own", action="store_true")
    p.set_defaults(fn=cmd_record)
    p = sub.add_parser("run")
    p.add_argument("packages", nargs="*")
    p.add_argument("--update", action="store_true")
    p.add_argument("--shard")
    p.add_argument("--ratchet-only", action="store_true",
                   help="run only packages and test files with passing markers, and fail on REGRESSED markers only")
    p.add_argument("--own", action="store_true")
    p.add_argument("--out", help="the result file (default: results/packages.json or own-packages.json in the cache)")
    p.set_defaults(fn=cmd_run)
    p = sub.add_parser("absorb")
    p.add_argument("results", nargs="+")
    p.add_argument("--whole-run", action="store_true",
                   help="absorb nothing unless the files are every shard of one valid run of --commit")
    p.add_argument("--commit", help="with --whole-run: the commit the run measured")
    p.add_argument("--library", help="with --whole-run: the library cache entry it ran on (`library`'s `saved`)")
    p.add_argument("--own", action="store_true", help="with --whole-run: a whole run of the own group")
    p.set_defaults(fn=cmd_absorb)
    p = sub.add_parser("show")
    p.add_argument("package")
    p.add_argument("--file")
    p.add_argument("--all", action="store_true")
    p.add_argument("--own", action="store_true")
    p.set_defaults(fn=cmd_show)
    p = sub.add_parser("install")
    p.add_argument("packages", nargs="*")
    p.add_argument("--engine", choices=("robigo", "gnur"), default="robigo")
    p.add_argument("--fresh", action="store_true", help="build the library from nothing")
    p.add_argument("--sweep", action="store_true", help="the load sweep's list (sweep.tsv), not the suite's")
    p.add_argument("--own", action="store_true", help="the own packages' group (own-rv.lock), not the CRAN tree's")
    p.add_argument("--union", action="store_true",
                   help="the nightly's: one fresh build of both groups' pins, then each group's library from the store")
    p.add_argument("--out", default=os.path.join(CACHE, "results", "package-install.json"))
    p.add_argument("--own-out", default=os.path.join(CACHE, "results", "own-package-install.json"),
                   help="with --union: the own group's report")
    p.set_defaults(fn=cmd_install)
    p = sub.add_parser("lock-sweep", help="pin the load sweep's list (sweep.tsv) at the suite's snapshot")
    p.add_argument("--top", type=int, default=SWEEP_TOP)
    p.set_defaults(fn=cmd_lock_sweep)
    p = sub.add_parser("smoke")
    p.add_argument("cases", nargs="*")
    p.add_argument("--record", action="store_true")
    p.add_argument("--update", action="store_true")
    p.add_argument("--out", default=os.path.join(CACHE, "results", "smoke.json"))
    p.add_argument("--group", choices=("cran", "own"), help="only the cases on this group's library")
    p.add_argument("--keep-logs")
    p.set_defaults(fn=cmd_smoke)
    a = ap.parse_args()
    a.fn(a)


if __name__ == "__main__":
    main()
