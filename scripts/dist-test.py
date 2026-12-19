#!/usr/bin/env python3
"""The release tarball on a machine without GNU R: unpacked anywhere, it
installs source packages with compiled code.

    scripts/dist-test.py TARBALL [--work DIR] [--keep]

TARBALL is scripts/dist.sh's. It is unpacked into a fresh directory (not
where it was built) and every command runs with an environment of its own:
no R_HOME, a new HOME and TMPDIR, and a PATH of the prefix's bin/ and the
system's commands without any `R` or `Rscript` (a GNU R on the machine,
such as CI's image's, is hidden). Then, each checked:

  1. the front ends: `R RHOME`, `Rscript -e` (R.home() is the prefix's
     lib/robigo), `R CMD config CC`, `--ldflags`, `--cppflags` (robigo has
     no libR: GNU R's "R was not built as a library"), `R CMD` of a tool
     robigo does not have (an explicit error);
  2. `R CMD INSTALL` of a pinned source tarball with C code (digest), then
     library() and a call into its native code;
  3. `install.packages()` from a CRAN-like repository of pinned tarballs
     (file://, built here: no network after the pinned downloads) of a C
     package whose dependencies are a C++ package and another C package
     (cachem: fastmap, rlang), into a fresh library; then library() and
     calls into each one's native code;
  4. `R CMD REMOVE` of one of them;
  5. the prefix elsewhere: reached through a symbolic link, and read-only
     (when not run as root, whom permissions do not stop): R RHOME,
     Rscript, R CMD config CC, R CMD INSTALL of the C package into a new
     library and a call into it; and unpacked under a directory whose name
     has a space, where R, Rscript and the packages installed above work
     and each R CMD tool that runs make (INSTALL, SHLIB, COMPILE, config,
     check, build), and so install.packages(), stops with robigo's error
     naming the cause (GNU make cannot name such a path; GNU R's configure
     refuses such a prefix).

The pinned tarballs are tests/packages/sources.tsv's (the package suite's
snapshot), downloaded once into the package suite's cache
($ROBIGO_PKG_CACHE, default ~/.cache/robigo-packages/src) and checked
against their sha256. Exit status 0 when every check passed.
"""
import argparse
import gzip
import os
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import tomllib

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pkglib  # noqa: E402

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PKGS = os.path.join(ROOT, "tests", "packages")
CACHE = os.environ.get("ROBIGO_PKG_CACHE", os.path.expanduser("~/.cache/robigo-packages"))
PPM = "https://packagemanager.posit.co/cran"
# the packages: one R CMD INSTALL'd, one install.packages()'d with its
# dependencies (the repository holds exactly these)
INSTALL = "digest"
REPO = ("cachem", "fastmap", "rlang")
# R CMD INSTALL and install.packages() of rlang (C) compile for minutes on a
# CI runner
LIMIT = 1800


def pinned(name):
    with open(os.path.join(PKGS, "rproject.toml"), "rb") as f:
        snap = tomllib.load(f)["project"]["repositories"][0]["url"].rstrip("/").rsplit("/", 1)[1]
    for line in open(os.path.join(PKGS, "sources.tsv"), encoding="utf8"):
        if line.strip() and not line.startswith("#"):
            n, version, digest = line.split()
            if n == name:
                url = f"{PPM}/{snap}/src/contrib/{name}_{version}.tar.gz"
                return pkglib.fetch(url, os.path.join(CACHE, "src", f"{name}_{version}.tar.gz"), digest)
    sys.exit(f"dist-test: {name} is not in tests/packages/sources.tsv")


def description(tar):
    name = os.path.basename(tar).split("_")[0]
    with tarfile.open(tar) as t:
        return t.extractfile(f"{name}/DESCRIPTION").read().decode("utf8", "replace")


# R: tools::write_PACKAGES's fields (tools:::.get_standard_repository_db_fields)
FIELDS = ("Package", "Version", "Priority", "Depends", "Imports", "LinkingTo", "Suggests", "Enhances",
          "License", "License_is_FOSS", "License_restricts_use", "OS_type", "Archs", "MD5sum",
          "NeedsCompilation")


def make_repo(repo, tars):
    """A CRAN-like repository at `repo` of the tarballs `tars`
    (src/contrib with PACKAGES and PACKAGES.gz, as tools::write_PACKAGES
    writes them, without running R)."""
    contrib = os.path.join(repo, "src", "contrib")
    os.makedirs(contrib)
    entries = []
    for tar in tars:
        shutil.copy(tar, contrib)
        text = description(tar)
        fields = {}
        key = None
        for line in text.splitlines():
            if line[:1] in (" ", "\t") and key:
                fields[key] += "\n" + line
            elif ":" in line:
                key, v = line.split(":", 1)
                fields[key] = v.strip()
        entries.append("\n".join(f"{k}: {fields[k]}" for k in FIELDS if k in fields))
    text = "\n\n".join(entries) + "\n"
    with open(os.path.join(contrib, "PACKAGES"), "w", encoding="utf8") as f:
        f.write(text)
    with gzip.open(os.path.join(contrib, "PACKAGES.gz"), "wt", encoding="utf8") as f:
        f.write(text)


def path_without_r(shim):
    """A directory of links to every command of the system's PATH but `R` and
    `Rscript` (the first of each name, as PATH finds it)."""
    os.makedirs(shim)
    for d in ("/usr/local/sbin", "/usr/local/bin", "/usr/sbin", "/usr/bin", "/sbin", "/bin"):
        if not os.path.isdir(d):
            continue
        for n in sorted(os.listdir(d)):
            p = os.path.join(d, n)
            if n in ("R", "Rscript") or os.path.lexists(os.path.join(shim, n)):
                continue
            if os.path.isfile(p) and os.access(p, os.X_OK):
                os.symlink(p, os.path.join(shim, n))
    return shim


class Checks:
    def __init__(self, env, cwd):
        self.env, self.cwd = env, cwd
        self.failed = []

    def run(self, what, cmd, limit=600):
        print(f"\n$ {' '.join(cmd)}", flush=True)
        try:
            # its own process group, so a timeout ends what R CMD INSTALL
            # started under it (make, the compilers, robigo's sessions) too
            child = subprocess.Popen(cmd, env=self.env, cwd=self.cwd, stdout=subprocess.PIPE,
                                     stderr=subprocess.PIPE, text=True, start_new_session=True)
        except OSError as e:
            # (a front end missing from the tarball, or not executable)
            self.fail(what, f"cannot run {cmd[0]}: {e}")
            return None
        try:
            out, err = child.communicate(timeout=limit)
        except subprocess.TimeoutExpired:
            os.killpg(child.pid, signal.SIGKILL)
            child.communicate()
            self.fail(what, f"timed out after {limit}s")
            return None
        p = subprocess.CompletedProcess(cmd, child.returncode, out, err)
        if p.stdout:
            print(p.stdout.rstrip()[-6000:])
        if p.stderr:
            print("[stderr]", p.stderr.rstrip()[-6000:])
        print(f"[exit {p.returncode}]", flush=True)
        return p

    def fail(self, what, why):
        print(f"FAIL {what}: {why}", flush=True)
        self.failed.append(what)

    def check(self, what, cmd, ok, limit=600):
        p = self.run(what, cmd, limit)
        if p is None:
            return None
        why = ok(p)
        if why:
            self.fail(what, why)
        else:
            print(f"ok   {what}", flush=True)
        return p


def status0(p):
    return None if p.returncode == 0 else f"exit status {p.returncode}"


def unpack(tarball, into):
    os.makedirs(into)
    with tarfile.open(tarball) as t:
        t.extractall(into, filter="tar")
    (top,) = os.listdir(into)
    return os.path.join(into, top)


DIGEST = """
library(digest, lib.loc = "%s")
stopifnot(identical(digest("a", algo = "md5", serialize = FALSE), "0cc175b9c0f1b6a831c399e269772661"))
cat("digest ok\\n")"""
# the R CMD tools that run make on R_HOME's etc/Makeconf (crates/robigo-rtapi/src/cli.rs, MAKE_TOOLS)
MAKE_TOOLS = ("INSTALL", "SHLIB", "COMPILE", "config", "check", "build")


def elsewhere(tarball, work, env, tars, lib1):
    """Section 5: the checks of the prefix reached through a symbolic
    link, read-only, and under a directory with a space; the names of the
    failed ones."""
    failed = []

    def front_ends(c, what, prefix):
        r_home = os.path.realpath(os.path.join(prefix, "lib", "robigo"))
        c.check(f"{what}: R RHOME", ["R", "RHOME"],
                lambda p: status0(p) or (None if p.stdout.strip() == r_home else f"not {r_home}"))
        c.check(f"{what}: Rscript -e", ["Rscript", "-e", "cat(R.home(), sep = '\\n')"],
                lambda p: status0(p) or (None if p.stdout.strip() == r_home else f"R.home() is not {r_home}"))

    def installs(c, what, lib):
        c.check(f"{what}: R CMD config CC", ["R", "CMD", "config", "CC"],
                lambda p: status0(p) or (None if p.stdout.strip() else "empty"))
        os.makedirs(lib)
        p = c.check(f"{what}: R CMD INSTALL {INSTALL}", ["R", "CMD", "INSTALL", f"--library={lib}", tars[INSTALL]],
                    status0, LIMIT)
        if p and p.returncode == 0:
            c.check(f"{what}: library({INSTALL}) and its C code", ["Rscript", "-e", DIGEST % lib], status0)

    def checks(prefix_bin):
        return Checks({**env, "PATH": f"{prefix_bin}:{env['PATH'].split(':', 1)[1]}"}, work)

    # through a symbolic link: PATH names the link's bin/
    prefix = unpack(tarball, os.path.join(work, "linked-target"))
    link = os.path.join(work, "linked")
    os.symlink(prefix, link)
    c = checks(os.path.join(link, "bin"))
    front_ends(c, "symlinked prefix", link)
    installs(c, "symlinked prefix", os.path.join(work, "lib-linked"))
    failed += c.failed

    # read-only
    prefix = unpack(tarball, os.path.join(work, "read-only"))
    if os.geteuid() == 0:
        print("\nskip read-only prefix: run as root, whom permissions do not stop", flush=True)
    else:
        subprocess.run(["chmod", "-R", "a-w", prefix], check=True)
        try:
            c = checks(os.path.join(prefix, "bin"))
            front_ends(c, "read-only prefix", prefix)
            installs(c, "read-only prefix", os.path.join(work, "lib-read-only"))
            failed += c.failed
        finally:
            subprocess.run(["chmod", "-R", "u+w", prefix], check=True)

    # under a directory with a space (HOME, TMPDIR and the libraries stay
    # where they are: GNU R itself refuses a temporary directory with one)
    prefix = unpack(tarball, os.path.join(work, "with space"))
    c = checks(os.path.join(prefix, "bin"))
    what = "prefix with a space"
    front_ends(c, what, prefix)
    r_home = os.path.realpath(os.path.join(prefix, "lib", "robigo"))
    if lib1:
        c.check(f"{what}: library({INSTALL}) installed by the first prefix", ["Rscript", "-e", DIGEST % lib1], status0)
    for tool in MAKE_TOOLS:
        want = (f"robigo: R_HOME '{r_home}' contains spaces; 'R CMD {tool}' and installing packages need a prefix "
                "without them")
        c.check(f"{what}: R CMD {tool} stops", ["R", "CMD", tool, "--help"],
                lambda p, want=want: None if p.returncode == 1 and p.stderr.strip() == want and not p.stdout
                else "not robigo's error alone")
    lib = os.path.join(work, "lib-space")
    os.makedirs(lib)
    want = f"robigo: R_HOME '{r_home}' contains spaces; 'R CMD INSTALL' and installing packages need a prefix"
    c.check(f"{what}: install.packages() stops", ["Rscript", "-e", f"""
options(warn = 1)
install.packages("{tars[INSTALL]}", lib = "{lib}", repos = NULL, type = "source")
stopifnot(!dir.exists(file.path("{lib}", "{INSTALL}")))"""],
            lambda p: status0(p) or (None if want in p.stdout + p.stderr and "make:" not in p.stdout + p.stderr
                                     else "no robigo error, or make ran"))
    failed += c.failed
    return failed


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("tarball")
    ap.add_argument("--work", help="the directory to unpack and work in (default: a new temporary one)")
    ap.add_argument("--keep", action="store_true", help="keep the work directory")
    a = ap.parse_args()
    tarball = os.path.abspath(a.tarball)
    tars = {n: pinned(n) for n in (INSTALL,) + REPO}
    work = os.path.abspath(a.work) if a.work else tempfile.mkdtemp(prefix="robigo-dist-test-")
    os.makedirs(work, exist_ok=True)
    try:
        with tarfile.open(tarball) as t:
            top = {m.name.split("/", 1)[0] for m in t.getmembers()}
            if len(top) != 1:
                sys.exit(f"dist-test: {tarball} does not unpack to one directory: {sorted(top)}")
            t.extractall(work, filter="tar")
        prefix = os.path.join(work, top.pop())
        home, tmp, lib1, lib2, repo = (os.path.join(work, d) for d in ("home", "tmp", "lib1", "lib2", "repo"))
        for d in (home, tmp, lib1, lib2):
            os.makedirs(d)
        make_repo(repo, [tars[n] for n in REPO])
        shim = path_without_r(os.path.join(work, "path"))
        env = {"PATH": f"{prefix}/bin:{shim}", "HOME": home, "TMPDIR": tmp, "LANG": "C.UTF-8",
               "LC_ALL": "C.UTF-8", "TZ": "UTC", "MAKEFLAGS": f"-j{os.cpu_count() or 1}"}
        c = Checks(env, work)
        R, Rscript = os.path.join(prefix, "bin", "R"), os.path.join(prefix, "bin", "Rscript")
        r_home = os.path.realpath(os.path.join(prefix, "lib", "robigo"))

        # 1. the front ends
        c.check("PATH's R is the prefix's", ["sh", "-c", "command -v R; command -v Rscript"],
                lambda p: None if p.stdout.splitlines() == [R, Rscript] else f"got {p.stdout.splitlines()}")
        c.check("R RHOME", ["R", "RHOME"],
                lambda p: status0(p) or (None if p.stdout.strip() == r_home else f"not {r_home}"))
        c.check("Rscript -e", ["Rscript", "-e", 'cat(R.home(), Sys.getenv("R_HOME"), R.version.string, sep = "\\n")'],
                lambda p: status0(p) or (None if p.stdout.split("\n")[:2] == [r_home, r_home]
                                         else "R.home() and R_HOME are not the prefix's lib/robigo"))
        c.check("R CMD config CC", ["R", "CMD", "config", "CC"],
                lambda p: status0(p) or (None if p.stdout.strip() else "empty"))
        c.check("R CMD config CXX", ["R", "CMD", "config", "CXX"],
                lambda p: status0(p) or (None if "-std=" in p.stdout else "no C++ standard"))
        for flag in ("--ldflags", "--cppflags"):
            c.check(f"R CMD config {flag}", ["R", "CMD", "config", flag],
                    lambda p: status0(p) or (None if p.stderr.strip() == "R was not built as a library"
                                             else "not GNU R's message for a build without libR"))
        c.check("R CMD config BLAS_LIBS", ["R", "CMD", "config", "BLAS_LIBS"], status0)
        c.check("R CMD config NOSUCH", ["R", "CMD", "config", "NOSUCH"],
                lambda p: None if p.returncode == 1 and "ERROR: no information for variable 'NOSUCH'" in p.stdout
                else "not config's error")
        c.check("R CMD LINK", ["R", "CMD", "LINK", "cc"],
                lambda p: None if p.returncode != 0 and "is not implemented yet" in p.stderr
                else "not an explicit error")

        # 2. R CMD INSTALL of a C package
        p = c.check(f"R CMD INSTALL {INSTALL}", ["R", "CMD", "INSTALL", f"--library={lib1}", tars[INSTALL]],
                    status0, LIMIT)
        if p and p.returncode == 0:
            c.check(f"library({INSTALL}) and its C code", ["Rscript", "-e", f"""
library(digest, lib.loc = "{lib1}")
stopifnot(identical(digest("a", algo = "md5", serialize = FALSE), "0cc175b9c0f1b6a831c399e269772661"))
stopifnot(startsWith(packageDescription("digest", lib.loc = "{lib1}")$Built, "R 4.6.2;"))
cat("digest ok\\n")"""], status0)

        # 3. install.packages() of a C package with a C++ and a C dependency
        p = c.check("install.packages(cachem) and its dependencies", ["Rscript", "-e", f"""
options(warn = 1)
install.packages("cachem", lib = "{lib2}", repos = "file://{repo}", type = "source")
stopifnot(all(c({", ".join(f'"{n}"' for n in REPO)}) %in% rownames(installed.packages("{lib2}"))))"""],
                    status0, LIMIT)
        if p and p.returncode == 0:
            c.check("library() of each and their native code", ["Rscript", "-e", f"""
.libPaths("{lib2}")
library(cachem)
m <- cache_mem()
m$set("a", 1)
stopifnot(identical(m$get("a"), 1))
fm <- fastmap::fastmap()
fm$set("k", 2)
stopifnot(identical(fm$get("k"), 2), identical(fm$keys(), "k"))
stopifnot(identical(rlang::hash(1L), rlang::hash(1L)), is.character(rlang::hash(1L)))
for (p in c({", ".join(f'"{n}"' for n in REPO)}))
  stopifnot(startsWith(packageDescription(p)$Built, "R 4.6.2;"),
            file.exists(file.path("{lib2}", p, "libs", paste0(p, ".so"))))
cat("cachem, fastmap and rlang ok\\n")"""], status0)

        # 4. R CMD REMOVE
        c.check("R CMD REMOVE", ["R", "CMD", "REMOVE", f"--library={lib2}", "cachem"],
                lambda p: status0(p) or (None if not os.path.exists(os.path.join(lib2, "cachem"))
                                         else "cachem is still installed"))

        # 5. the prefix elsewhere
        lib1_ok = os.path.isdir(os.path.join(lib1, INSTALL))
        failed = c.failed + elsewhere(tarball, work, env, tars, lib1 if lib1_ok else None)

        print()
        if failed:
            print(f"dist-test: {len(failed)} failed: " + "; ".join(failed))
            return 1
        print("dist-test: all passed")
        return 0
    finally:
        if not a.keep and not a.work:
            shutil.rmtree(work, ignore_errors=True)
        elif not a.work:
            print(f"dist-test: kept the work directory {work}", flush=True)


if __name__ == "__main__":
    sys.exit(main())
