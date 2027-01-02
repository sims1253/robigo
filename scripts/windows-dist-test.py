#!/usr/bin/env python3
"""Clean-machine verification of the relocatable Windows x86_64 release
archive (`robigo-x86_64-pc-windows-gnu.zip`, #1323): unpacked into a fresh
directory with no R_HOME and no GNU R on PATH, verifies:

  1. archive layout (single top-level directory, bin/{R.dll,robigo.exe,R.exe,
     Rscript.exe}, lib/libR.dll.a, lib/robigo/{lib/libR.dll.a,etc/Makeconf,
     include/Rinternals.h,bin/{R,Rterm,Rscript,Rcmd}.exe}, lib/robigo-cache);
  2. front ends: robigo.exe --version, R.exe RHOME, Rscript.exe -e (R.home(),
     .Platform$OS.type == "windows", .Platform$dynlib.ext == ".dll",
     R.version$platform == "x86_64-w64-mingw32", bundled LAPACK solve/qr/eigen);
  3. R.exe CMD config CC / --cppflags / --ldflags and compiling + running a
     real embedded C host against the unpacked archive's R.dll / libR.dll.a;
  4. real source package installation (`R.exe CMD INSTALL` and
     `install.packages(..., repos = NULL, type = "source")`) of a compiled C
     package exercising Rf_allocVector, 6-arg Win64 spilled stub Rf_qnbeta,
     R_NilValue, and Rf_error SEH longjmp, then library(), native calls, gc(),
     and `R.exe CMD REMOVE`.

    python3 scripts/windows-dist-test.py ARCHIVE.zip [--work DIR] [--keep]
"""
import argparse
import os
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
import textwrap
import zipfile


REQUIRED_FILES = (
    "README.md",
    "LICENSE",
    "LICENSE-LAPACK",
    "THIRD_PARTY_LICENSES.md",
    "bin/R.dll",
    "bin/robigo.exe",
    "bin/R.exe",
    "bin/Rscript.exe",
    "lib/libR.dll.a",
    "lib/robigo/lib/libR.dll.a",
    "lib/robigo/etc/Makeconf",
    "lib/robigo/etc/Renviron",
    "lib/robigo/etc/ldpaths",
    "lib/robigo/include/R.h",
    "lib/robigo/include/Rinternals.h",
    "lib/robigo/include/Rembedded.h",
    "lib/robigo/include/robigo_capi.h",
    "lib/robigo/bin/R.exe",
    "lib/robigo/bin/Rterm.exe",
    "lib/robigo/bin/Rscript.exe",
    "lib/robigo/bin/Rcmd.exe",
    "lib/robigo/bin/Rcmd",
    "lib/robigo/bin/INSTALL",
    "lib/robigo/bin/config",
    "lib/robigo/library/base/R/base.rdb",
    "lib/robigo-cache/base.rtc",
)


def win_path(p):
    """Convert a POSIX/MSYS path to a forward-slash Windows drive path (`C:/...`)
    for R scripts and Makeconf comparisons."""
    if shutil.which("cygpath"):
        r = subprocess.run(["cygpath", "-ma", p], capture_output=True, text=True, check=False)
        if r.returncode == 0 and r.stdout.strip():
            return r.stdout.strip()
    return os.path.abspath(p).replace("\\", "/")


def clean_path_without_r(prefix_bin):
    """Build PATH starting with `prefix_bin` and stripping any existing
    directory containing GNU R (`R.exe` or `Rscript.exe`)."""
    sep = os.pathsep
    kept = [prefix_bin]
    for d in os.environ.get("PATH", "").split(sep):
        if not d or not os.path.isdir(d):
            continue
        has_r = any(os.path.isfile(os.path.join(d, name)) for name in ("R.exe", "Rscript.exe", "R", "Rscript"))
        if has_r:
            continue
        kept.append(d)
    return sep.join(kept)


def make_win_smoke_pkg(root):
    """Create a complete compiled C R source package exercising the Windows
    C API, Win64 6-arg spilled stub (Rf_qnbeta), and SEH longjmp (Rf_error)."""
    pkg = os.path.join(root, "robigoWinSmoke")
    for sub in ("R", "src"):
        os.makedirs(os.path.join(pkg, sub), exist_ok=True)
    with open(os.path.join(pkg, "DESCRIPTION"), "w", encoding="utf8", newline="\n") as f:
        f.write(textwrap.dedent("""\
            Package: robigoWinSmoke
            Type: Package
            Title: Windows Relocatable Archive Smoke Package
            Version: 0.1.0
            Author: Robigo Tester
            Maintainer: Robigo Tester <test@example.org>
            Description: Verifies R CMD INSTALL, C API, Win64 spilled stubs, and SEH longjmp on Windows.
            License: MIT
            """))
    with open(os.path.join(pkg, "NAMESPACE"), "w", encoding="utf8", newline="\n") as f:
        f.write("useDynLib(robigoWinSmoke, .registration = TRUE)\nexport(win_add, win_err)\n")
    with open(os.path.join(pkg, "R", "smoke.R"), "w", encoding="utf8", newline="\n") as f:
        f.write(textwrap.dedent("""\
            win_add <- function(a, b) .Call(C_win_smoke_add, as.double(a), as.double(b))
            win_err <- function() .Call(C_win_smoke_err)
            """))
    with open(os.path.join(pkg, "src", "smoke.c"), "w", encoding="utf8", newline="\n") as f:
        f.write(textwrap.dedent("""\
            #include <R.h>
            #include <Rinternals.h>
            #include <Rmath.h>
            #include <R_ext/Rdynload.h>

            static SEXP C_win_smoke_add(SEXP a, SEXP b) {
                SEXP res = PROTECT(Rf_allocVector(REALSXP, 2));
                REAL(res)[0] = Rf_asReal(a) + Rf_asReal(b);
                /* 6-arg mixed double + int C API call across Win64 spilled stub */
                REAL(res)[1] = Rf_qnbeta(0.5, 2.0, 3.0, 1.0, 1, 0);
                if (R_NilValue == NULL) Rf_error("R_NilValue missing");
                UNPROTECT(1);
                return res;
            }

            static SEXP C_win_smoke_err(void) {
                Rf_error("win64 dll longjmp ok");
                return R_NilValue;
            }

            static const R_CallMethodDef CallEntries[] = {
                {"C_win_smoke_add", (DL_FUNC) &C_win_smoke_add, 2},
                {"C_win_smoke_err", (DL_FUNC) &C_win_smoke_err, 0},
                {NULL, NULL, 0}
            };

            void R_init_robigoWinSmoke(DllInfo *dll) {
                R_registerRoutines(dll, NULL, CallEntries, NULL, NULL);
                R_useDynamicSymbols(dll, FALSE);
            }
            """))
    tar_path = os.path.join(root, "robigoWinSmoke_0.1.0.tar.gz")
    with tarfile.open(tar_path, "w:gz", format=tarfile.USTAR_FORMAT) as tf:
        tf.add(pkg, arcname="robigoWinSmoke")
    return pkg, tar_path


def validate_zip_layout(archive_path):
    """Verify `archive_path` unpacks to a single top-level directory and
    contains every required file; returns (top_dir, missing_files)."""
    with zipfile.ZipFile(archive_path, "r") as zf:
        names = [n.replace("\\", "/") for n in zf.namelist() if n]
    tops = {n.split("/", 1)[0] for n in names}
    if len(tops) != 1:
        raise ValueError(f"{archive_path} does not unpack to one directory: {sorted(tops)}")
    top = next(iter(tops))
    present = set(names)
    missing = [rel for rel in REQUIRED_FILES if f"{top}/{rel}" not in present]
    return top, missing


class Checks:
    def __init__(self, env, cwd):
        self.env, self.cwd = env, cwd
        self.failed = []

    def run(self, what, cmd, limit=600):
        print(f"\n$ {' '.join(cmd)}", flush=True)
        try:
            p = subprocess.run(cmd, env=self.env, cwd=self.cwd, capture_output=True, text=True, timeout=limit)
        except (OSError, subprocess.TimeoutExpired) as e:
            self.fail(what, str(e))
            return None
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


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("archive", help="path to robigo-x86_64-pc-windows-gnu.zip")
    ap.add_argument("--work", help="directory to unpack and work in (default: a new temporary one)")
    ap.add_argument("--keep", action="store_true", help="keep the work directory")
    a = ap.parse_args()
    archive = os.path.abspath(a.archive)
    top, missing = validate_zip_layout(archive)
    if missing:
        sys.exit("windows-dist-test: archive missing required files:\n  " + "\n  ".join(missing))
    print(f"ok   archive layout ({top}, {len(REQUIRED_FILES)} required entries present)", flush=True)

    work = os.path.abspath(a.work) if a.work else tempfile.mkdtemp(prefix="robigo-win-dist-test-")
    os.makedirs(work, exist_ok=True)
    try:
        with zipfile.ZipFile(archive, "r") as zf:
            zf.extractall(work)
        prefix = os.path.join(work, top)
        prefix_bin = os.path.join(prefix, "bin")
        r_home_posix = os.path.join(prefix, "lib", "robigo")
        r_home_win = win_path(r_home_posix)
        home = os.path.join(work, "home")
        tmp = os.path.join(work, "tmp")
        lib1 = os.path.join(work, "lib1")
        lib2 = os.path.join(work, "lib2")
        for d in (home, tmp, lib1, lib2):
            os.makedirs(d, exist_ok=True)

        env = {k: v for k, v in os.environ.items()
               if k.upper() not in ("R_HOME", "R_LIBS", "R_LIBS_USER", "R_LIBS_SITE",
                                    "ROBIGO", "ROBIGO_RT_BIN", "ROBIGO_RT_CHECKOUT")}
        env["PATH"] = clean_path_without_r(prefix_bin)
        env["HOME"] = win_path(home)
        env["USERPROFILE"] = win_path(home).replace("/", "\\")
        env["TMPDIR"] = win_path(tmp)
        env["TMP"] = win_path(tmp).replace("/", "\\")
        env["TEMP"] = win_path(tmp).replace("/", "\\")
        env["TZ"] = "UTC"

        c = Checks(env, work)
        robigo_exe = os.path.join(prefix_bin, "robigo.exe")
        r_exe = os.path.join(prefix_bin, "R.exe")
        rscript_exe = os.path.join(prefix_bin, "Rscript.exe")

        # 1. Front ends & Windows platform/LAPACK checks
        c.check("robigo.exe --version", [robigo_exe, "--version"],
                lambda p: status0(p) or (None if "robigo " in p.stdout else f"unexpected version: {p.stdout!r}"))
        c.check("R.exe RHOME", [r_exe, "RHOME"],
                lambda p: status0(p) or (
                    None if p.stdout.strip().replace("\\", "/").lower() == r_home_win.lower()
                    else f"got {p.stdout.strip()!r}, expected {r_home_win!r}"
                ))
        # Also exercise the R_HOME/bin Win32 shim launchers (which load
        # <prefix>\bin\R.dll four components up) since package configure
        # scripts invoke ${R_HOME}/bin/R and ${R_HOME}/bin/Rscript directly.
        rhome_r_exe = os.path.join(r_home_posix, "bin", "R.exe")
        rhome_rscript_exe = os.path.join(r_home_posix, "bin", "Rscript.exe")
        c.check("lib/robigo/bin/R.exe (shim) RHOME", [rhome_r_exe, "RHOME"],
                lambda p: status0(p) or (
                    None if p.stdout.strip().replace("\\", "/").lower() == r_home_win.lower()
                    else f"got {p.stdout.strip()!r}, expected {r_home_win!r}"
                ))
        c.check("lib/robigo/bin/Rscript.exe (shim) R.home()",
                [rhome_rscript_exe, "-e", 'cat(R.home(), "\\n", sep = "")'],
                lambda p: status0(p) or (
                    None if p.stdout.strip().replace("\\", "/").lower() == r_home_win.lower()
                    else f"got {p.stdout.strip()!r}, expected {r_home_win!r}"
                ))
        c.check("Rscript.exe platform, R.home(), and bundled LAPACK", [rscript_exe, "-e", f"""
cat("R.home:", R.home(), "\\n")
stopifnot(tolower(chartr("\\\\", "/", R.home())) == tolower("{r_home_win}"))
stopifnot(identical(.Platform$OS.type, "windows"))
stopifnot(identical(.Platform$dynlib.ext, ".dll"))
stopifnot(identical(R.version$platform, "x86_64-w64-mingw32"))
A <- matrix(c(4, 2, 2, 3), 2, 2)
stopifnot(all.equal(solve(A, c(1, 2)), c(-0.125, 0.75)))
q <- qr(A, LAPACK = TRUE)
stopifnot(identical(q$rank, 2L))
ev <- eigen(A, symmetric = TRUE)$values
stopifnot(all.equal(ev, c(5.56155281280883, 1.43844718719117)))
cat("platform and lapack ok\\n")"""], status0)

        # 2. R CMD config and embedded C host against R.dll / libR.dll.a
        p_cc = c.check("R.exe CMD config CC", [r_exe, "CMD", "config", "CC"],
                       lambda p: status0(p) or (None if p.stdout.strip() else "empty"))
        r_inc_win = f"{r_home_win}/include"
        r_lib_win = f"{r_home_win}/lib"
        p_cppflags = c.check("R.exe CMD config --cppflags", [r_exe, "CMD", "config", "--cppflags"],
                             lambda p: status0(p) or (
                                 f"unexpected stderr: {p.stderr.strip()!r}" if p.stderr.strip()
                                 else None if any(tok.lower() == f"-i{r_inc_win}".lower() for tok in shlex.split(p.stdout))
                                 else f"missing -I{r_inc_win} in {p.stdout.strip()!r}"
                             ))
        p_ldflags = c.check("R.exe CMD config --ldflags", [r_exe, "CMD", "config", "--ldflags"],
                            lambda p: status0(p) or (
                                f"unexpected stderr: {p.stderr.strip()!r}" if p.stderr.strip()
                                else None if (any(tok.lower() == f"-l{r_lib_win}".lower() for tok in shlex.split(p.stdout))
                                              and "-lR" in shlex.split(p.stdout))
                                else f"missing -L{r_lib_win} -lR in {p.stdout.strip()!r}"
                            ))
        if p_cc and p_cc.returncode == 0 and p_cppflags and p_cppflags.returncode == 0 and p_ldflags and p_ldflags.returncode == 0:
            embed_dir = os.path.join(work, "embed-host")
            os.makedirs(embed_dir, exist_ok=True)
            embed_src = os.path.join(embed_dir, "host.c")
            embed_exe = os.path.join(embed_dir, "host.exe")
            with open(embed_src, "w", encoding="utf8", newline="\n") as f:
                f.write(textwrap.dedent("""\
                    #include <stdio.h>
                    #include <Rinternals.h>
                    #include <Rembedded.h>

                    int main(void) {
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
                        printf("embed ok: %.0f\\n", REAL(val)[0]);
                        UNPROTECT(1);
                        Rf_endEmbeddedR(0);
                        return 0;
                    }
                    """))
            cc_cmd = (shlex.split(p_cc.stdout) + shlex.split(p_cppflags.stdout)
                      + [win_path(embed_src), "-o", win_path(embed_exe)] + shlex.split(p_ldflags.stdout))
            p_comp = c.check("compile Windows embedded C host against libR.dll.a", cc_cmd, status0)
            if p_comp and p_comp.returncode == 0:
                c_embed = Checks({**env, "R_HOME": r_home_win}, embed_dir)
                c_embed.check("run Windows embedded C host against R.dll", [embed_exe],
                              lambda p: status0(p) or (None if p.stdout.strip() == "embed ok: 42"
                                                       else f"unexpected stdout: {p.stdout!r}"))
                c.failed += c_embed.failed

        # 3. Clean-machine source package installation (R CMD INSTALL + install.packages)
        pkg_src, pkg_tar = make_win_smoke_pkg(work)
        lib1_win, lib2_win = win_path(lib1), win_path(lib2)
        pkg_check_expr = lambda lib: f"""
library(robigoWinSmoke, lib.loc = "{lib}")
out <- win_add(19.5, 22.5)
cat("add:", out[1], "qnbeta:", out[2], "\\n")
stopifnot(out[1] == 42)
stopifnot(out[2] > 0.4 && out[2] < 0.6)
msg <- tryCatch(win_err(), error = conditionMessage)
cat("err:", msg, "\\n")
stopifnot(identical(msg, "win64 dll longjmp ok"))
gc()
stopifnot(file.exists(file.path("{lib}", "robigoWinSmoke", "libs", "robigoWinSmoke.dll")))
cat("robigoWinSmoke ok\\n")"""

        p_inst = c.check("R.exe CMD INSTALL compiled C package",
                         [r_exe, "CMD", "INSTALL", f"--library={lib1_win}", win_path(pkg_src)], status0)
        if p_inst and p_inst.returncode == 0:
            c.check("library(robigoWinSmoke) + C API + Win64 SEH longjmp (R CMD INSTALL)",
                    [rscript_exe, "-e", pkg_check_expr(lib1_win)], status0)
            c.check("R.exe CMD REMOVE robigoWinSmoke",
                    [r_exe, "CMD", "REMOVE", f"--library={lib1_win}", "robigoWinSmoke"],
                    lambda p: status0(p) or (None if not os.path.exists(os.path.join(lib1, "robigoWinSmoke"))
                                             else "robigoWinSmoke still installed"))

        p_ip = c.check("install.packages() compiled C source tarball", [rscript_exe, "-e", f"""
options(warn = 1)
install.packages("{win_path(pkg_tar)}", lib = "{lib2_win}", repos = NULL, type = "source")
stopifnot("robigoWinSmoke" %in% rownames(installed.packages("{lib2_win}")))"""], status0)
        if p_ip and p_ip.returncode == 0:
            c.check("library(robigoWinSmoke) + C API + Win64 SEH longjmp (install.packages)",
                    [rscript_exe, "-e", pkg_check_expr(lib2_win)], status0)

        print()
        if c.failed:
            print(f"windows-dist-test: {len(c.failed)} failed: " + "; ".join(c.failed))
            return 1
        print("windows-dist-test: all passed")
        return 0
    finally:
        if not a.keep and not a.work:
            shutil.rmtree(work, ignore_errors=True)
        elif not a.work:
            print(f"windows-dist-test: kept the work directory {work}", flush=True)


if __name__ == "__main__":
    sys.exit(main())
