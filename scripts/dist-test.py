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
     lib/robigo), robigo's own `R_LIBS_USER` and `R_LIBS_SITE` (isolated
     from GNU R's user/site libraries), bundled LAPACK (`lib/libRlapack.so`
     and `lib/libRblas.so` running `solve()`, `qr()`, `eigen()` without
     system `liblapack.so.3` or `libgfortran.so`), staged `lib/libR.{so,dylib}`,
     `R CMD config CC`, `--ldflags`, `--cppflags`, compiling and
     running a real embedded C host against the unpacked tarball, `R CMD` of
     a tool robigo does not have (an explicit error), and `R CMD BATCH`
     (`--save` / `--restore`);
  2. `R CMD INSTALL` of a pinned source tarball with C code (digest), then
     library() and a call into its native code;
  3. `install.packages()` from a CRAN-like repository of pinned tarballs
     (file://, built here: no network after the pinned downloads) of a C
     package whose dependencies are a C++ package and another C package
     (cachem: fastmap, rlang), into a fresh library; then library() and
     calls into each one's native code;
  4. `R CMD REMOVE` of one of them, plus `R CMD build` and `R CMD check
     --no-manual` on a small compiled C package;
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
import platform
import shlex
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import textwrap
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


def make_sample_pkg(root):
    """A minimal compiled C package for `R CMD build` and `R CMD check`."""
    pkg = os.path.join(root, "robigoCheckPkg")
    for sub in ("R", "src", "man", "tests"):
        os.makedirs(os.path.join(pkg, sub))
    with open(os.path.join(pkg, "DESCRIPTION"), "w", encoding="utf8") as f:
        f.write(textwrap.dedent("""\
            Package: robigoCheckPkg
            Type: Package
            Title: Minimal Compiled Package for Dist Check
            Version: 0.1.0
            Authors@R: person("Robigo", "Tester", email = "test@example.org", role = c("aut", "cre"))
            Description: Exercises R CMD build and R CMD check with compiled C code.
            License: MIT + file LICENSE
            Encoding: UTF-8
            """))
    with open(os.path.join(pkg, "LICENSE"), "w", encoding="utf8") as f:
        f.write("YEAR: 2026\nCOPYRIGHT HOLDER: Robigo Tester\n")
    with open(os.path.join(pkg, "NAMESPACE"), "w", encoding="utf8") as f:
        f.write("useDynLib(robigoCheckPkg, .registration = TRUE)\nexport(add_one)\n")
    with open(os.path.join(pkg, "R", "add.R"), "w", encoding="utf8") as f:
        f.write("add_one <- function(x) .Call(C_add_one, as.double(x))\n")
    with open(os.path.join(pkg, "src", "add.c"), "w", encoding="utf8") as f:
        f.write(textwrap.dedent("""\
            #include <R.h>
            #include <Rinternals.h>
            #include <R_ext/Rdynload.h>

            SEXP C_add_one(SEXP x) {
                R_xlen_t n = XLENGTH(x);
                SEXP out = PROTECT(allocVector(REALSXP, n));
                const double *xp = REAL(x);
                double *op = REAL(out);
                for (R_xlen_t i = 0; i < n; i++) op[i] = xp[i] + 1.0;
                UNPROTECT(1);
                return out;
            }

            static const R_CallMethodDef CallEntries[] = {
                {"C_add_one", (DL_FUNC) &C_add_one, 1},
                {NULL, NULL, 0}
            };

            void R_init_robigoCheckPkg(DllInfo *dll) {
                R_registerRoutines(dll, NULL, CallEntries, NULL, NULL);
                R_useDynamicSymbols(dll, FALSE);
            }
            """))
    with open(os.path.join(pkg, "man", "add_one.Rd"), "w", encoding="utf8") as f:
        f.write(textwrap.dedent("""\
            \\name{add_one}
            \\alias{add_one}
            \\title{Add One to a Numeric Vector}
            \\description{Adds one to each element of a numeric vector.}
            \\usage{
            add_one(x)
            }
            \\arguments{
              \\item{x}{A numeric vector.}
            }
            \\value{A numeric vector.}
            \\examples{
            add_one(c(1, 2, 3))
            }
            """))
    with open(os.path.join(pkg, "tests", "test.R"), "w", encoding="utf8") as f:
        f.write("stopifnot(identical(robigoCheckPkg::add_one(c(1, 2, 3)), c(2, 3, 4)))\n")
    return pkg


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
        locale = "en_US.UTF-8" if sys.platform == "darwin" else "C.UTF-8"
        env = {"PATH": f"{prefix}/bin:{shim}", "HOME": home, "TMPDIR": tmp, "LANG": locale,
               "LC_ALL": locale, "TZ": "UTC", "MAKEFLAGS": f"-j{os.cpu_count() or 1}"}
        c = Checks(env, work)
        R, Rscript = os.path.join(prefix, "bin", "R"), os.path.join(prefix, "bin", "Rscript")
        r_home = os.path.realpath(os.path.join(prefix, "lib", "robigo"))

        # 1. the front ends and license attribution files
        for lic in ("LICENSE", "LICENSE-LAPACK", "THIRD_PARTY_LICENSES.md"):
            if os.path.isfile(os.path.join(prefix, lic)):
                print(f"ok   {lic} present", flush=True)
            else:
                c.fail(f"{lic} present", f"missing in {prefix}")
        c.check("PATH's R is the prefix's", ["sh", "-c", "command -v R; command -v Rscript"],
                lambda p: None if p.stdout.splitlines() == [R, Rscript] else f"got {p.stdout.splitlines()}")
        c.check("R RHOME", ["R", "RHOME"],
                lambda p: status0(p) or (None if p.stdout.strip() == r_home else f"not {r_home}"))
        c.check("Rscript -e", ["Rscript", "-e", 'cat(R.home(), Sys.getenv("R_HOME"), R.version.string, sep = "\\n")'],
                lambda p: status0(p) or (None if p.stdout.split("\n")[:2] == [r_home, r_home]
                                         else "R.home() and R_HOME are not the prefix's lib/robigo"))
        p_cc = c.check("R CMD config CC", ["R", "CMD", "config", "CC"],
                       lambda p: status0(p) or (None if p.stdout.strip() else "empty"))
        c.check("R CMD config CXX", ["R", "CMD", "config", "CXX"],
                lambda p: status0(p) or (None if "-std=" in p.stdout else "no C++ standard"))
        r_lib_dir = os.path.join(r_home, "lib")
        r_inc_dir = os.path.join(r_home, "include")
        dylib_ext = "dylib" if sys.platform == "darwin" else "so"
        libr_path = os.path.join(r_lib_dir, f"libR.{dylib_ext}")
        if os.path.isfile(libr_path):
            print(f"ok   staged libR.{dylib_ext} present", flush=True)
            if sys.platform == "darwin" and shutil.which("otool"):
                c.check("libR.dylib install_name is @rpath/libR.dylib", ["otool", "-D", libr_path],
                        lambda p: status0(p) or (
                            None if p.stdout.strip().splitlines()[-1:] == ["@rpath/libR.dylib"]
                            else f"unexpected install_name: {p.stdout.strip()!r}"
                        ))
                c.check("libR.dylib has zero Homebrew runtime deps", ["otool", "-L", libr_path],
                        lambda p: status0(p) or (
                            "unexpected Homebrew dependency"
                            if any(bad in p.stdout for bad in ("/opt/homebrew", "/usr/local/opt", "/usr/local/Cellar"))
                            else None
                        ))
                c.check("bin/robigo links @rpath/libR.dylib with zero Homebrew deps",
                        ["otool", "-L", os.path.join(prefix, "bin", "robigo")],
                        lambda p: status0(p) or (
                            "missing @rpath/libR.dylib" if "@rpath/libR.dylib" not in p.stdout
                            else "unexpected Homebrew dependency"
                            if any(bad in p.stdout for bad in ("/opt/homebrew", "/usr/local/opt", "/usr/local/Cellar"))
                            else None
                        ))
            elif shutil.which("readelf"):
                c.check("libR.so has SONAME libR.so", ["readelf", "-d", libr_path],
                        lambda p: status0(p) or (
                            None if "[libR.so]" in p.stdout else "missing SONAME [libR.so]"
                        ))
        else:
            c.fail(f"staged libR.{dylib_ext}", f"missing in {r_lib_dir}")

        p_cppflags = c.check("R CMD config --cppflags", ["R", "CMD", "config", "--cppflags"],
                             lambda p: status0(p) or (
                                 f"unexpected stderr: {p.stderr.strip()!r}" if p.stderr.strip()
                                 else None if f"-I{r_inc_dir}" in shlex.split(p.stdout)
                                 else f"missing -I{r_inc_dir} in {p.stdout.strip()!r}"
                             ))
        p_ldflags = c.check("R CMD config --ldflags", ["R", "CMD", "config", "--ldflags"],
                            lambda p: status0(p) or (
                                f"unexpected stderr: {p.stderr.strip()!r}" if p.stderr.strip()
                                else None if (f"-L{r_lib_dir}" in shlex.split(p.stdout) and "-lR" in shlex.split(p.stdout))
                                else f"missing -L{r_lib_dir} -lR in {p.stdout.strip()!r}"
                            ))
        embed_bin = None
        if (p_cc and p_cc.returncode == 0 and p_cppflags and p_cppflags.returncode == 0
                and p_ldflags and p_ldflags.returncode == 0 and os.path.isfile(libr_path)):
            embed_dir = os.path.join(work, "embed-host")
            os.makedirs(embed_dir, exist_ok=True)
            embed_src = os.path.join(embed_dir, "host.c")
            embed_bin = os.path.join(embed_dir, "host")
            with open(embed_src, "w", encoding="utf8") as f:
                f.write(textwrap.dedent("""\
                    #include <stdio.h>
                    #include <string.h>
                    #include <Rinternals.h>
                    #include <Rembedded.h>

                    int main(int argc, char **argv) {
                        char *r_argv[] = {"R", "--vanilla", "--silent"};
                        int err = 0;
                        Rf_initEmbeddedR(3, r_argv);
                        SEXP call = PROTECT(lang2(install("sqrt"), ScalarReal(1764.0)));
                        SEXP val = R_tryEval(call, R_GlobalEnv, &err);
                        if (err || !isReal(val) || REAL(val)[0] != 42.0) {
                            fprintf(stderr, "embed sqrt(1764) failed (err=%d)\\n", err);
                            UNPROTECT(1);
                            Rf_endEmbeddedR(1);
                            return 1;
                        }
                        UNPROTECT(1);
                        if (argc > 1) {
                            char buf[2048];
                            snprintf(buf, sizeof(buf),
                                     "library(digest, lib.loc = '%s'); "
                                     "stopifnot(identical(digest('a', algo = 'md5', serialize = FALSE), "
                                     "'0cc175b9c0f1b6a831c399e269772661')); "
                                     "cat('embed digest ok\\n')",
                                     argv[1]);
                            SEXP parse_call = PROTECT(lang2(install("parse"), mkString(buf)));
                            SET_TAG(CDR(parse_call), install("text"));
                            SEXP parsed = PROTECT(R_tryEval(parse_call, R_GlobalEnv, &err));
                            if (err) {
                                fprintf(stderr, "embed parse failed\\n");
                                UNPROTECT(2);
                                Rf_endEmbeddedR(1);
                                return 1;
                            }
                            SEXP eval_call = PROTECT(lang2(install("eval"), parsed));
                            R_tryEval(eval_call, R_GlobalEnv, &err);
                            UNPROTECT(3);
                            if (err) {
                                fprintf(stderr, "embed digest eval failed\\n");
                                Rf_endEmbeddedR(1);
                                return 1;
                            }
                        } else {
                            printf("embed ok: %.0f\\n", REAL(val)[0]);
                        }
                        Rf_endEmbeddedR(0);
                        return 0;
                    }
                    """))
            cc_cmd = (shlex.split(p_cc.stdout) + shlex.split(p_cppflags.stdout)
                      + [embed_src, "-o", embed_bin] + shlex.split(p_ldflags.stdout)
                      + [f"-Wl,-rpath,{r_lib_dir}"])
            p_compile = c.check("compile embedded C host with R CMD config --cppflags/--ldflags", cc_cmd, status0)
            if p_compile and p_compile.returncode == 0:
                c_embed = Checks({**env, "R_HOME": r_home}, embed_dir)
                c_embed.check("run embedded C host against libR", [embed_bin],
                              lambda p: status0(p) or (None if p.stdout.strip() == "embed ok: 42"
                                                       else f"unexpected stdout: {p.stdout!r}"))
                c.failed += c_embed.failed
            else:
                embed_bin = None
        c.check("R CMD config BLAS_LIBS", ["R", "CMD", "config", "BLAS_LIBS"], status0)
        c.check("R CMD config NOSUCH", ["R", "CMD", "config", "NOSUCH"],
                lambda p: None if p.returncode == 1 and "ERROR: no information for variable 'NOSUCH'" in p.stdout
                else "not config's error")
        c.check("R CMD LINK", ["R", "CMD", "LINK", "cc"],
                lambda p: None if p.returncode != 0 and "is not implemented yet" in p.stderr
                and "R CMD config --ldflags" in p.stderr
                else "not an explicit error")

        # 1b. robigo's own R_LIBS_USER and R_LIBS_SITE (never GNU R's)
        mach = platform.machine()
        if sys.platform == "darwin":
            cpu = "aarch64" if mach == "arm64" else mach
            r_plat = f"{cpu}-apple-darwin"
        else:
            r_plat = "x86_64-pc-linux-gnu" if mach == "x86_64" else f"{mach}-unknown-linux-gnu"
        gnur_user_lib = os.path.join(home, "R", f"{r_plat}-library", "4.6")
        robigo_user_lib = os.path.join(home, "R", f"robigo-{r_plat}-library", "4.6")
        os.makedirs(gnur_user_lib, exist_ok=True)
        os.makedirs(robigo_user_lib, exist_ok=True)
        c.check("own R_LIBS_USER and R_LIBS_SITE (apart from GNU R)", ["Rscript", "-e", f"""
u <- Sys.getenv("R_LIBS_USER")
s <- Sys.getenv("R_LIBS_SITE")
lp <- .libPaths()
stopifnot(identical(u, "~/R/robigo-{r_plat}-library/4.6"))
stopifnot(identical(s, paste0("/usr/local/lib/robigo/site-library:", file.path(R.home(), "site-library"))))
stopifnot(!grepl("%", s, fixed = TRUE))
stopifnot(!grepl("/usr/local/lib/R/site-library", s, fixed = TRUE))
stopifnot(normalizePath("{robigo_user_lib}", "/") %in% lp)
stopifnot(!(normalizePath("{gnur_user_lib}", "/") %in% lp))
cat("own libs ok\\n")"""], status0)

        # 1c. bundled LAPACK (lib/libRlapack.{so,dylib} + lib/libRblas.{so,dylib})
        rlapack = os.path.join(r_home, "lib", f"libRlapack.{dylib_ext}")
        rblas = os.path.join(r_home, "lib", f"libRblas.{dylib_ext}")
        lapack_expr = """
A <- matrix(c(4, 2, 2, 3), 2, 2)
stopifnot(all.equal(solve(A, c(1, 2)), c(-0.125, 0.75)))
q <- qr(A, LAPACK = TRUE)
stopifnot(identical(q$rank, 2L))
ev <- eigen(A, symmetric = TRUE)$values
stopifnot(all.equal(ev, c(5.56155281280883, 1.43844718719117)))
lib <- .Internal(La_library())
cat(lib, "\\n", sep = "")"""
        if os.path.isfile(rlapack) and os.path.isfile(rblas):
            print(f"ok   bundled libRlapack.{dylib_ext} and libRblas.{dylib_ext} present", flush=True)
            if sys.platform == "darwin" and shutil.which("otool"):
                c.check("bundled libRlapack.dylib uses @loader_path/libRblas.dylib and no libgfortran dep",
                        ["otool", "-L", rlapack],
                        lambda p: status0(p) or (
                            "missing @loader_path/libRblas.dylib" if "@loader_path/libRblas.dylib" not in p.stdout
                            else "unexpected libgfortran dep" if "libgfortran" in p.stdout
                            else None
                        ))
            elif shutil.which("readelf"):
                c.check("bundled libRlapack.so has $ORIGIN RUNPATH and no libgfortran dep",
                        ["readelf", "-d", rlapack],
                        lambda p: status0(p) or (
                            "missing $ORIGIN RUNPATH" if "$ORIGIN" not in p.stdout
                            else "unexpected libgfortran NEEDED" if "libgfortran" in p.stdout
                            else None
                        ))
            c_lapack = Checks({**env, "ROBIGO_LAPACK": rlapack}, work)
            c_lapack.check(f"bundled libRlapack.{dylib_ext} runs solve(), qr(), eigen()", ["Rscript", "-e", lapack_expr],
                           lambda p: status0(p) or (None if p.stdout.strip() == rlapack
                                                    else f"La_library() was {p.stdout.strip()!r}, not {rlapack!r}"))
            c.failed += c_lapack.failed
        elif sys.platform != "darwin":
            c.fail("bundled libRlapack.so and libRblas.so", f"missing in {os.path.join(r_home, 'lib')}")
        c.check("default LAPACK runs solve(), qr(), eigen()", ["Rscript", "-e", lapack_expr], status0)

        # 1d. R CMD BATCH (--save and --restore end to end)
        batch_dir = os.path.join(work, "batch")
        os.makedirs(batch_dir)
        with open(os.path.join(batch_dir, "step1.R"), "w", encoding="utf8") as f:
            f.write("batch_x <- 21L * 2L\ncat('step1=', batch_x, '\\n', sep = '')\n")
        with open(os.path.join(batch_dir, "step2.R"), "w", encoding="utf8") as f:
            f.write("stopifnot(identical(batch_x, 42L))\ncat('step2=', batch_x + 1L, '\\n', sep = '')\n")
        c_batch = Checks(env, batch_dir)
        c_batch.check("R CMD BATCH saves .RData", ["R", "CMD", "BATCH", "step1.R"],
                      lambda p: status0(p) or (
                          "missing .RData" if not os.path.isfile(os.path.join(batch_dir, ".RData"))
                          else "step1.Rout missing output" if not os.path.isfile(os.path.join(batch_dir, "step1.Rout"))
                          or "step1=42" not in open(os.path.join(batch_dir, "step1.Rout"), encoding="utf8").read()
                          else None
                      ))
        c_batch.check("R CMD BATCH restores .RData", ["R", "CMD", "BATCH", "step2.R"],
                      lambda p: status0(p) or (
                          "step2.Rout missing restored output"
                          if not os.path.isfile(os.path.join(batch_dir, "step2.Rout"))
                          or "step2=43" not in open(os.path.join(batch_dir, "step2.Rout"), encoding="utf8").read()
                          else None
                      ))
        c.failed += c_batch.failed

        # 1e. Stage 4 start images (Linux): unpacked-elsewhere misses tree
        # image cleanly, captures into user cache on run 1, and hits user cache
        # on run 2; a fresh unpack at the matching `.built-at` path hits the
        # read-only tree image on run 1 even when the user cache is unwritable.
        if sys.platform == "linux":
            tree_start = os.path.join(prefix, "lib", "robigo-cache", "start")
            rsi_files = []
            if os.path.isdir(tree_start):
                for root_d, _dirs, files in os.walk(tree_start):
                    for fn in files:
                        if fn.endswith(".rsi"):
                            rsi_files.append(os.path.join(root_d, fn))
            if not rsi_files:
                c.fail("start-image tree cache present", f"no .rsi files under {tree_start}")
            else:
                print(f"ok   start-image tree cache present ({len(rsi_files)} .rsi files)", flush=True)
                user_xdg = os.path.join(work, "start-user-cache")
                os.makedirs(user_xdg, exist_ok=True)
                si_env = {**env, "XDG_CACHE_HOME": user_xdg,
                          "ROBIGO_START_IMAGE": "1", "ROBIGO_START_IMAGE_DEBUG": "1"}
                c_si = Checks(si_env, work)
                expr = 'cat(1+1, length(getLoadedDLLs()), "\\n")'
                p1 = c_si.check(
                    "start-image unpacked-elsewhere run 1 (miss + capture)",
                    ["Rscript", "--vanilla", "-e", expr],
                    lambda p: status0(p) or (
                        f"unexpected stdout {p.stdout!r}" if p.stdout != "2 6 \n"
                        else "expected miss on unpacked-elsewhere run 1" if "miss" not in p.stderr
                        else None
                    ),
                )
                if p1 and p1.returncode == 0:
                    import time
                    deadline = time.monotonic() + 15.0
                    user_rsi = []
                    while time.monotonic() < deadline and not user_rsi:
                        for root_d, _dirs, files in os.walk(user_xdg):
                            user_rsi.extend(os.path.join(root_d, fn) for fn in files if fn.endswith(".rsi"))
                        if not user_rsi:
                            time.sleep(0.05)
                    if not user_rsi:
                        c_si.fail("start-image unpacked-elsewhere capture", f"no .rsi written under {user_xdg}")
                    else:
                        c_si.check(
                            "start-image unpacked-elsewhere run 2 (user-cache hit)",
                            ["Rscript", "--vanilla", "-e", expr],
                            lambda p: status0(p) or (
                                f"unexpected stdout {p.stdout!r}" if p.stdout != "2 6 \n"
                                else "expected 'hit user' on run 2" if "hit user " not in p.stderr
                                else None
                            ),
                        )
                c.failed += c_si.failed

                built_at_file = os.path.join(tree_start, ".built-at")
                if os.path.isfile(built_at_file):
                    built_at = open(built_at_file, encoding="utf8").read().strip()
                    parent_dir = os.path.dirname(built_at)
                    grandparent = os.path.dirname(parent_dir)
                    # Unpack a fresh copy at the exact `.built-at` path when it
                    # does not exist and its ancestor is writable (the normal
                    # post-`dist.sh` case where `dist.sh` cleaned its staging dir).
                    if built_at and not os.path.exists(built_at) and (
                        os.path.isdir(parent_dir) and os.access(parent_dir, os.W_OK)
                        or (not os.path.exists(parent_dir) and os.path.isdir(grandparent) and os.access(grandparent, os.W_OK))
                    ):
                        created_parent = not os.path.exists(parent_dir)
                        try:
                            os.makedirs(parent_dir, exist_ok=True)
                            with tarfile.open(tarball) as t:
                                t.extractall(parent_dir, filter="tar")
                            unwritable_xdg = os.path.join(work, "unwritable-xdg")
                            os.makedirs(unwritable_xdg, exist_ok=True)
                            if os.geteuid() == 0:
                                # permissions do not stop root: the "user cache
                                # unwritable" premise of the check below degrades
                                # to writable
                                print("\nskip unwritable user cache: run as root, "
                                      "whom permissions do not stop", flush=True)
                            else:
                                os.chmod(unwritable_xdg, 0o555)
                            match_env = {
                                "PATH": "/usr/bin:/bin",
                                "HOME": os.environ.get("HOME", home),
                                "LC_ALL": locale,
                                "LANG": locale,
                                "TZ": "UTC",
                                "XDG_CACHE_HOME": unwritable_xdg,
                                "ROBIGO_START_IMAGE": "1",
                                "ROBIGO_START_IMAGE_DEBUG": "1",
                            }
                            c_m = Checks(match_env, work)
                            c_m.check(
                                "start-image matching-path fresh unpack run 1 (tree hit)",
                                [os.path.join(built_at, "bin", "robigo"), "--vanilla", "-e", expr],
                                lambda p: status0(p) or (
                                    f"unexpected stdout {p.stdout!r}" if p.stdout != "2 6 \n"
                                    else "expected 'hit tree ' on matching-path run 1" if "hit tree " not in p.stderr
                                    else None
                                ),
                            )
                            c.failed += c_m.failed
                        finally:
                            if os.path.isdir(os.path.join(work, "unwritable-xdg")):
                                os.chmod(os.path.join(work, "unwritable-xdg"), 0o755)
                            if created_parent:
                                shutil.rmtree(parent_dir, ignore_errors=True)
                            else:
                                shutil.rmtree(built_at, ignore_errors=True)

        # 2. R CMD INSTALL of a C package
        p = c.check(f"R CMD INSTALL {INSTALL}", ["R", "CMD", "INSTALL", f"--library={lib1}", tars[INSTALL]],
                    status0, LIMIT)
        if p and p.returncode == 0:
            c.check(f"library({INSTALL}) and its C code", ["Rscript", "-e", f"""
library(digest, lib.loc = "{lib1}")
stopifnot(identical(digest("a", algo = "md5", serialize = FALSE), "0cc175b9c0f1b6a831c399e269772661"))
stopifnot(startsWith(packageDescription("digest", lib.loc = "{lib1}")$Built, "R 4.6.2;"))
cat("digest ok\\n")"""], status0)
            if embed_bin and os.path.isfile(embed_bin):
                c_embed_pkg = Checks({**env, "R_HOME": r_home}, work)
                c_embed_pkg.check(f"embedded C host loads installed {INSTALL}", [embed_bin, lib1],
                                  lambda p: status0(p) or (None if "embed digest ok" in p.stdout
                                                           else f"missing embed digest ok: {p.stdout!r}"))
                c.failed += c_embed_pkg.failed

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

        # 4b. R CMD build and R CMD check --no-manual on a small compiled package
        check_dir = os.path.join(work, "check-pkg")
        os.makedirs(check_dir)
        sample_pkg = make_sample_pkg(check_dir)
        c_pkg = Checks(env, check_dir)
        built_tar = os.path.join(check_dir, "robigoCheckPkg_0.1.0.tar.gz")
        p_build = c_pkg.check("R CMD build (compiled C package)", ["R", "CMD", "build", sample_pkg],
                              lambda p: status0(p) or (None if os.path.isfile(built_tar) else "no built tarball"),
                              LIMIT)
        if p_build and p_build.returncode == 0:
            c_pkg.check("R CMD check --no-manual (compiled C package)",
                        ["R", "CMD", "check", "--no-manual", built_tar], status0, LIMIT)
        c.failed += c_pkg.failed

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
