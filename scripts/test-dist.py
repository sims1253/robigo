#!/usr/bin/env python3
"""Tests of the release tarball's pieces that need no robigo binary:
scripts/rhome/configure.py (config.status), scripts/rhome/robigo-probe
(Makeconf's toolchain, on a fake PATH), etc/Makeconf as make reads it, and
scripts/dist-test.py's repository and PATH. scripts/dist-test.py is the
test of a real tarball."""
import contextlib
import gzip
import hashlib
import importlib.util
import io
import os
import pathlib
import shutil
import subprocess
import tarfile
import tempfile
import textwrap
import time
import unittest

HERE = pathlib.Path(__file__).resolve().parent
RHOME = HERE / "rhome"
CONFIGURE = RHOME / "configure.py"
PROBE = RHOME / "robigo-probe"
RSRC = pathlib.Path(os.environ.get("ROBIGO_RESEARCH_CACHE", pathlib.Path.home() / ".cache/robigo-research")) / \
    "rsrc/R-4.6.2-c297040f6392"


def configure(*args):
    return subprocess.run(["python3", str(CONFIGURE), *map(str, args)], capture_output=True, text=True)


class ConfigureTest(unittest.TestCase):
    def setUp(self):
        self.d = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.d)

    def test_substitutes_every_token_and_keeps_the_mode(self):
        t = self.d / "x.in"
        t.write_text("#!@R_SHELL@\nv=@A@@B@ mail@example.org\n@frag@\n")
        t.chmod(0o755)
        (self.d / "frag.mk").write_text(".c.o:\n\tcc\n")
        (self.d / "v.vars").write_text("# a comment\nA\tone\nB\t\nfrag\t<frag.mk\nR_SHELL\t/bin/sh\n")
        p = configure(t, self.d / "x", "--vars", self.d / "v.vars")
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual((self.d / "x").read_text(), "#!/bin/sh\nv=one mail@example.org\n.c.o:\n\tcc\n")
        self.assertEqual((self.d / "x").stat().st_mode & 0o777, 0o755)

    def test_a_token_without_a_value_is_an_error_and_writes_nothing(self):
        t = self.d / "x.in"
        t.write_text("@A@ @MISSING@\n")
        p = configure(t, self.d / "x", "A=1")
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("@MISSING@", p.stderr)
        self.assertFalse((self.d / "x").exists())

    def test_a_vars_file_value_the_template_lacks_is_an_error(self):
        t = self.d / "x.in"
        t.write_text("@A@\n")
        (self.d / "v.vars").write_text("A\t1\nTYPO\t2\n")
        p = configure(t, self.d / "x", "--vars", self.d / "v.vars")
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("@TYPO@", p.stderr)

    def test_a_file_value_loses_only_its_last_newline(self):
        t = self.d / "x.in"
        t.write_text("[@frag@]")
        (self.d / "frag.mk").write_text("a\n\n")
        (self.d / "v.vars").write_text("frag\t<frag.mk\n")
        p = configure(t, self.d / "x", "--vars", self.d / "v.vars")
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual((self.d / "x").read_text(), "[a\n]")

    def test_vars_without_a_file_or_a_missing_file_is_a_clean_error(self):
        t = self.d / "x.in"
        t.write_text("@A@\n")
        for args in (["--vars"], ["--vars", self.d / "nope.vars"]):
            p = configure(t, self.d / "x", *args)
            self.assertNotEqual(p.returncode, 0)
            self.assertIn("configure.py:", p.stderr)
            self.assertNotIn("Traceback", p.stderr)


def fake_tool(d, name, body):
    p = d / name
    p.write_text("#!/bin/sh\n" + body + "\n")
    p.chmod(0o755)


class ProbeTest(unittest.TestCase):
    """robigo-probe on a PATH of fake tools: what it names when a tool is
    there, and when it is not."""

    def setUp(self):
        self.d = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.d)
        self.bin = self.d / "bin"
        self.bin.mkdir()
        # the commands the probe itself runs
        for tool in ("sed", "mktemp", "rm", "cat", "dirname", "grep"):
            os.symlink(shutil.which(tool), self.bin / tool)
        # the probe as R_HOME has it, with the C++ tests' features
        self.rhome = self.d / "r home"
        (self.rhome / "bin").mkdir(parents=True)
        (self.rhome / "share/robigo").mkdir(parents=True)
        shutil.copy(PROBE, self.rhome / "bin/robigo-probe")
        shutil.copy(RHOME / "cxx-features.cc", self.rhome / "share/robigo/cxx-features.cc")

    def probe(self, var, *args, cwd=None, **env):
        e = {"PATH": str(self.bin), "TMPDIR": str(self.d), **env}
        p = subprocess.run(["/bin/sh", str(self.rhome / "bin/robigo-probe"), var, *args], capture_output=True,
                           text=True, env=e, cwd=cwd)
        self.assertEqual(p.returncode, 0, p.stderr)
        return p.stdout.strip()

    def fake_cxx(self, name, values):
        """A C++ compiler that, given -std=S, is a compiler whose
        __cplusplus is values[S] (values[None] without -std=), and rejects
        an S it has no value for: it runs the C preprocessor on the
        conftest's __cplusplus test (what precedes its #else), so that the
        test's own #if decides."""
        cpp = shutil.which("cpp")
        if not cpp:
            self.skipTest("needs cpp")
        table = self.d / f"{name}.stds"
        table.write_text("".join(f"{k or '-'} {v}\n" for k, v in values.items()))
        fake_tool(self.bin, name, f"""std=-; src=
for a; do case "$a" in -std=*|+std=*|-std:*) std=$a;; *.cpp) src=$a;; esac; done
v=$(while read -r k val; do [ "$k" = "${{std#?std?}}" ] && [ "$std" = - -o "${{std%%std*}}" = - ] && echo "$val"; done < "{table}")
[ "$std" = - ] && v=$(while read -r k val; do [ "$k" = - ] && echo "$val"; done < "{table}")
[ -n "$v" ] && [ -n "$src" ] || exit 1
sed '/^#else$/,$d' "$src" > "$src.gate.c" && echo '#endif' >> "$src.gate.c"
exec {cpp} -x c -D__cplusplus="$v" "$src.gate.c" -o /dev/null""")

    def test_without_tools_it_names_the_usual_ones(self):
        self.assertEqual(self.probe("CC"), "gcc")
        self.assertEqual(self.probe("CXX0"), "g++")
        self.assertEqual(self.probe("FC"), "gfortran")
        self.assertEqual(self.probe("BLAS_LIBS"), "-lblas")
        self.assertEqual(self.probe("LAPACK_LIBS"), "-llapack")
        # nothing that would break a package with no Fortran code
        self.assertEqual(self.probe("FLIBS"), "")
        self.assertEqual(self.probe("CXX20"), "")
        self.assertEqual(self.probe("CXX20STD"), "")
        self.assertEqual(self.probe("SHLIB_OPENMP_CFLAGS"), "")
        self.assertEqual(self.probe("SHLIB_OPENMP_FFLAGS"), "")
        self.assertEqual(self.probe("C_VISIBILITY"), "")

    def test_a_compiler_that_compiles_everything(self):
        # (a compiler that "links" by writing an executable that succeeds)
        fake_tool(self.bin, "gcc", 'while [ $# -gt 0 ]; do [ "$1" = -o ] && { printf "#!/bin/sh\\n" > "$2"; '
                                   'chmod +x "$2"; }; shift; done')
        fake_tool(self.bin, "g++", 'exec gcc "$@"')
        fake_tool(self.bin, "chmod", 'exec /bin/chmod "$@"')
        self.assertEqual(self.probe("CC"), "gcc")
        self.assertEqual(self.probe("CC17"), "gcc -std=gnu17")
        self.assertEqual(self.probe("CXX20"), "g++")
        self.assertEqual(self.probe("CXX20STD"), "-std=gnu++20")
        # R_OPENMP: no flag first, so a compiler that needs none gets none
        self.assertEqual(self.probe("SHLIB_OPENMP_CFLAGS"), "")

    def test_a_relative_tmpdir(self):
        # (the probe changes into its scratch directory: a relative TMPDIR
        # must still name it, and nothing is left behind)
        fake_tool(self.bin, "gcc", 'while [ $# -gt 0 ]; do [ "$1" = -o ] && { printf "#!/bin/sh\\n" > "$2"; '
                                   'chmod +x "$2"; }; shift; done')
        fake_tool(self.bin, "g++", 'exec gcc "$@"')
        fake_tool(self.bin, "chmod", 'exec /bin/chmod "$@"')
        work = self.d / "work"
        work.mkdir()
        self.assertEqual(self.probe("CXX20", cwd=work, TMPDIR="."), "g++")
        self.assertEqual(self.probe("CC17", cwd=work, TMPDIR="."), "gcc -std=gnu17")
        self.assertEqual(list(work.iterdir()), [])

    def test_openmp_tries_configures_flags_in_order(self):
        # a gcc that links an OpenMP program only with -fopenmp
        fake_tool(self.bin, "gcc", 'case " $* " in *" -fopenmp "*) ;; *) exit 1;; esac\n'
                                   'while [ $# -gt 0 ]; do [ "$1" = -o ] && { printf "#!/bin/sh\\n" > "$2"; '
                                   'chmod +x "$2"; }; shift; done')
        fake_tool(self.bin, "chmod", 'exec /bin/chmod "$@"')
        self.assertEqual(self.probe("SHLIB_OPENMP_CFLAGS", CC="gcc"), "-fopenmp")

    def test_cxx_standards_by_cplusplus(self):
        """configure's C++ tests by the compiler's __cplusplus: C++17 and
        C++20 below the next standard's value, C++23 and C++26 anything
        above the previous one's (cxx.m4: GCC 12-13 and older Clang say
        202100L or 202101L for C++23, GCC 14-15 202400L for C++26)."""
        gcc13 = {"gnu++17": "201703L", "gnu++20": "202002L", "gnu++23": "202100L", "gnu++2b": "202100L"}
        self.fake_cxx("g++", gcc13)
        self.assertEqual(self.probe("CXX17"), "g++")
        self.assertEqual(self.probe("CXX17STD"), "-std=gnu++17")
        self.assertEqual(self.probe("CXX20STD"), "-std=gnu++20")
        self.assertEqual(self.probe("CXX23"), "g++")
        self.assertEqual(self.probe("CXX23STD"), "-std=gnu++23")
        self.assertEqual(self.probe("CXX26"), "")
        self.assertEqual(self.probe("CXX26STD"), "")
        for v in ("202101L", "202302L"):
            self.fake_cxx("g++", {**gcc13, "gnu++23": v})
            self.assertEqual(self.probe("CXX23STD"), "-std=gnu++23", v)
        # a draft C++26: anything above C++23's value
        self.fake_cxx("g++", {**gcc13, "gnu++23": "202302L", "gnu++26": "202400L"})
        self.assertEqual(self.probe("CXX26STD"), "-std=gnu++26")
        # C++20's value is not C++23, and a C++20 compiler is not C++17's
        self.fake_cxx("g++", {**gcc13, "gnu++23": "202002L", "gnu++2b": "202002L"})
        self.assertEqual(self.probe("CXX23"), "")
        self.fake_cxx("g++", {"gnu++17": "202002L", "gnu++1z": "202002L", "gnu++20": "202002L"})
        self.assertEqual(self.probe("CXX17"), "")
        # ... and without C++17 there is no C++20 (R_STDCXX: CXX20 is CXX17)
        self.assertEqual(self.probe("CXX20"), "")
        # the old spelling when the new one is refused; then the strict modes
        self.fake_cxx("g++", {"gnu++17": "201703L", "gnu++20": "202002L", "gnu++2b": "202101L"})
        self.assertEqual(self.probe("CXX23STD"), "-std=gnu++2b")
        self.fake_cxx("g++", {"c++17": "201703L"})
        self.assertEqual(self.probe("CXX17STD"), "-std=c++17")
        # only the compiler as it is: configure's switch is the last it tried
        self.fake_cxx("g++", {None: "201703L"})
        self.assertEqual(self.probe("CXX17STD"), "-std:c++1z")

    def test_the_cxx_conftest_is_configures(self):
        """The probe's C++ conftest for each standard is configure's,
        byte for byte (GNU R 4.6.2's configure, from m4/cxx.m4)."""
        conf = RSRC / "configure"
        if not conf.exists():
            self.skipTest("needs GNU R 4.6.2's sources (scripts/r-src.sh)")
        text = conf.read_text(encoding="utf8", errors="replace")
        for n, msg in ((17, "This is not a C++17 compiler"), (20, "This is not a C++20 or later compiler"),
                       (23, "This is not a C++23 compiler"), (26, "This is not a C++26 compiler")):
            i = text.index(msg)
            start = text.rindex("/* end confdefs.h.  */\n", 0, i) + len("/* end confdefs.h.  */\n")
            want = text[start:text.index("\n_ACEOF\n", i) + 1]
            self.assertEqual(self.probe("--cxx-conftest", str(n)) + "\n", want.rstrip("\n") + "\n", n)

    def test_the_environments_compiler_without_its_standard(self):
        # (configure's sed: the first -std= and, for C++, the blanks before it)
        self.assertEqual(self.probe("CXX0", CXX="clang++ -std=gnu++17"), "clang++ -std=gnu++17")
        self.assertEqual(self.probe("CC", CC="clang -std=gnu99"), "clang -std=gnu99")
        self.assertEqual(self.probe("FC", FC="flang-new"), "flang-new")

    def test_gfortran_links_its_runtime(self):
        gcc_lib = self.d / "gcc-lib"
        gcc_lib.mkdir()
        fake_tool(self.bin, "gcc", f"""
for a; do case "$a" in -c) exit 0;; -v)
  echo " /usr/libexec/collect2 -L{gcc_lib} -L/usr/lib -lgcc_s -lc" >&2
  exit 0;; esac; done
exit 0""")
        fake_tool(self.bin, "gfortran", f"""
for a; do case "$a" in -c) exit 0;; -v)
  echo "COLLECT_GCC_OPTIONS='-v'" >&2
  echo "LIBRARY_PATH=/usr/lib" >&2
  echo " /usr/libexec/collect2 -L{gcc_lib} -L/usr/lib -lgfortran -lm -lgcc_s -lgcc -lquadmath -lm -lc" >&2
  exit 0;; esac; done
exit 0""")
        self.assertEqual(self.probe("FLIBS"), "-lgfortran -lm -lquadmath")

    def test_flibs_for_flang_and_ifx(self):
        gcc_lib = self.d / "gcc-lib"
        flang_lib = self.d / "flang-lib"
        ifx_lib = self.d / "ifx-lib"
        for d in (gcc_lib, flang_lib, ifx_lib):
            d.mkdir()
        fake_tool(self.bin, "gcc", f"""
for a; do case "$a" in -c) exit 0;; -v)
  echo " /usr/bin/ld -L{gcc_lib} -L/usr/lib -lgcc_s -lc" >&2
  exit 0;; esac; done
exit 0""")
        # flang-new with quoted -### output, -mllvm defense, and its own -L dir
        # (kept because gcc's CLIBS does not include flang_lib; /usr/lib and
        # nonexistent dirs are dropped)
        fake_tool(self.bin, "flang-new", f"""
for a; do case "$a" in -c) exit 0;; '-###')
  echo ' "/usr/bin/ld" "-mllvm" "-loopopt=0" "-L{flang_lib}" "-L{gcc_lib}" "-L/nonexistent/dir" "-L/usr/lib" "-lFortranRuntime" "-lFortranDecimal" "-lm" "-lc" "-lgcc_s"' >&2
  exit 0;; esac; done
exit 0""")
        self.assertEqual(
            self.probe("FLIBS", FC="flang-new"),
            f"-L{flang_lib.resolve()} -lFortranRuntime -lFortranDecimal -lm",
        )
        # Intel ifx with -mGLOB_options_string, space-separated -L, -l: archive,
        # and -lfrtbegin stripped
        fake_tool(self.bin, "ifx", f"""
for a; do case "$a" in -c) exit 0;; -v)
  echo 'ld "-mGLOB_options_string=-L/fake -lfake" -L {ifx_lib} -lfrtbegin -lifport -lifcoremt -l:libsvml.a -lm -lc' >&2
  exit 0;; esac; done
exit 0""")
        self.assertEqual(
            self.probe("FLIBS", FC="ifx"),
            f"-L{ifx_lib.resolve()} -lifport -lifcoremt -Wl,-l:libsvml.a -lm",
        )

    def test_flibs_warns_when_compiler_exists_but_emits_no_flags(self):
        # No Fortran compiler: silent empty FLIBS.
        e = {"PATH": str(self.bin), "TMPDIR": str(self.d)}
        p = subprocess.run(["/bin/sh", str(self.rhome / "bin/robigo-probe"), "FLIBS"],
                           capture_output=True, text=True, env=e)
        self.assertEqual((p.returncode, p.stdout.strip(), p.stderr.strip()), (0, "", ""))
        # Fortran compiler present on PATH, compiles conftest, but verbose output
        # yields no linker flags: empty FLIBS with a diagnostic warning on stderr.
        fake_tool(self.bin, "flang", "exit 0")
        p = subprocess.run(["/bin/sh", str(self.rhome / "bin/robigo-probe"), "FLIBS"],
                           capture_output=True, text=True, env={**e, "FC": "flang"})
        self.assertEqual((p.returncode, p.stdout.strip()), (0, ""))
        self.assertIn("robigo-probe: FLIBS:", p.stderr)
        self.assertIn("flang", p.stderr)

    def test_darwin_probe_defaults_and_visibility(self):
        fake_tool(self.bin, "uname", 'echo Darwin')
        self.assertEqual(self.probe("CC"), "clang")
        self.assertEqual(self.probe("CXX0"), "clang++")
        self.assertEqual(self.probe("BLAS_LIBS"), "-framework Accelerate")
        self.assertEqual(self.probe("LAPACK_LIBS"), "-framework Accelerate")
        fake_tool(self.bin, "clang", 'case " $* " in *" -fvisibility=hidden "*) exit 0;; esac\n'
                                     'while [ $# -gt 0 ]; do [ "$1" = -o ] && { printf "#!/bin/sh\\n" > "$2"; '
                                     'chmod +x "$2"; }; shift; done')
        fake_tool(self.bin, "chmod", 'exec /bin/chmod "$@"')
        self.assertEqual(self.probe("C_VISIBILITY"), "-fvisibility=hidden")

    def test_pkg_config_names_blas(self):
        fake_tool(self.bin, "pkg-config", '[ "$1" = --exists ] && [ "$2" = blas ] && exit 0\n'
                                          '[ "$1" = --exists ] && exit 1\necho "-L/opt/blas -lopenblas "')
        self.assertEqual(self.probe("BLAS_LIBS"), "-L/opt/blas -lopenblas")
        self.assertEqual(self.probe("LAPACK_LIBS"), "-llapack")


class MakeconfTest(unittest.TestCase):
    """etc/Makeconf as rt-home.sh makes it, read by make as R CMD config
    reads it: toolchain values come from the probe, once per make."""

    def setUp(self):
        if not (RSRC / "etc/Makeconf.in").exists() or not shutil.which("make"):
            self.skipTest("needs GNU R 4.6.2's sources (scripts/r-src.sh) and make")
        self.d = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.d)
        for sub in ("bin", "etc", "share/make"):
            (self.d / sub).mkdir(parents=True)
        self.make_conf("x86_64")
        for f in ("vars.mk", "config.mk"):
            shutil.copy(RSRC / "share/make" / f, self.d / "share/make" / f)
        # a probe that logs its calls
        (self.d / "bin/robigo-probe").write_text(
            f'#!/bin/sh\necho "$1" >> "{self.d}/calls"\n'
            f'echo "$1 CC=[${{CC-unset}}] CXX=[${{CXX-unset}}] FC=[${{FC-unset}}]" >> "{self.d}/given"\n'
            'echo "probed-$1"\n')

    def make_conf(self, host_cpu, host_os="Linux"):
        """etc/Makeconf as rt-home.sh writes it on a machine whose `uname -m`
        is host_cpu and `uname -s` is host_os."""
        args = ["--vars", RHOME / "Makeconf.vars", "--vars", RHOME / f"Makeconf.{host_cpu}.vars"]
        if host_os == "Darwin":
            args += ["--vars", RHOME / "Makeconf.darwin.vars"]
        elif host_os == "Windows":
            args += ["--vars", RHOME / "Makeconf-windows.vars"]
        p = configure(RSRC / "etc/Makeconf.in", self.d / "etc/Makeconf.gnur", *args)
        self.assertEqual(p.returncode, 0, p.stderr)
        tail = (RHOME / "Makeconf-windows.tail.mk").read_text() if host_os == "Windows" else ""
        (self.d / "etc/Makeconf").write_text((RHOME / "Makeconf.head.mk").read_text() +
                                             (self.d / "etc/Makeconf.gnur").read_text() + tail)

    def query(self, var, **env):
        p = subprocess.run(["make", "-s", "-f", self.d / "etc/Makeconf", "-f", self.d / "share/make/config.mk",
                            "print", f"R_HOME={self.d}", f"VAR={var}"], capture_output=True, text=True,
                           env={"PATH": os.environ["PATH"], "R_SHARE_DIR": str(self.d / "share"), **env})
        self.assertEqual(p.returncode, 0, p.stderr)
        return p.stdout.strip()

    def calls(self):
        f = self.d / "calls"
        return f.read_text().split() if f.exists() else []

    def test_values(self):
        self.assertEqual(self.query("LIBR"), "")
        self.assertEqual(self.calls(), [], "a variable that is not the toolchain's probes nothing")
        (self.d / "lib").mkdir()
        (self.d / "lib/libR.so").write_bytes(b"")
        self.assertEqual(self.query("LIBR"), f"-L{self.d}/lib -lR")
        self.assertEqual(self.query("LIBS"), "-lrt -ldl -lm")
        self.assertEqual(self.query("CC"), "probed-CC")
        self.assertEqual(self.query("CXX"), "probed-CXX20 probed-CXX20STD")
        self.assertEqual(self.query("SHLIB_CXX17LD"), "probed-CXX17 probed-CXX17STD")
        self.assertEqual(self.query("FLIBS"), "probed-FLIBS")
        self.assertEqual(self.query("ALL_CPPFLAGS"), "-I -I/gnur -DNDEBUG -I/usr/local/include")
        self.assertEqual(self.query("STATIC_LIBR"), "")
        self.assertEqual(self.query("SHLIB_LDFLAGS"), "-shared")

    def test_the_probe_gets_the_environments_compilers_not_makes(self):
        # R CMD INSTALL runs configure with CXX='g++ -std=gnu++20' (R CMD
        # config CXX); make exports CXX to $(shell) with Makeconf's own value
        # (CXX20's probe), so the probe must be handed the environment's.
        # (make expands the exported CC and CXX for each $(shell), so their
        # probes run too, each once.)
        given = self.d / "given"

        def seen(var, **env):
            given.unlink(missing_ok=True)
            (self.d / "calls").unlink(missing_ok=True)
            self.query(var, **env)
            lines = given.read_text().splitlines()
            names = [ln.split()[0] for ln in lines]
            self.assertIn(var, names)
            self.assertEqual(len(names), len(set(names)), "each probe once")
            return {ln.split(" ", 1)[1] for ln in lines}

        self.assertEqual(seen("CXX17", CC="gcc -std=gnu23", CXX="g++ -std=gnu++20"),
                         {"CC=[gcc -std=gnu23] CXX=[g++ -std=gnu++20] FC=[]"})
        self.assertEqual(seen("CXX17STD", CXX="it's g++"), {"CC=[] CXX=[it's g++] FC=[]"})
        # not given: empty, which the probe takes as none
        self.assertEqual(seen("CC"), {"CC=[] CXX=[] FC=[]"})

    def test_openmp_flags_probe_the_toolchain(self):
        # #1306: OpenMP worker threads read C API constants through the
        # process-wide fallback block, so etc/Makeconf probes SHLIB_OPENMP_*.
        for var in ("SHLIB_OPENMP_CFLAGS", "SHLIB_OPENMP_CXXFLAGS", "SHLIB_OPENMP_FFLAGS"):
            self.assertEqual(self.query(var), f"probed-{var}", var)
        self.assertEqual(self.calls(), ["SHLIB_OPENMP_CFLAGS", "SHLIB_OPENMP_CXXFLAGS", "SHLIB_OPENMP_FFLAGS"])

    def test_host_cpu_values(self):
        # R: configure.ac (Step 2: -fPIC on aarch64 and the others it names,
        # else -fpic; SAFE_FFLAGS: SSE2 on x86 only; Makeconf.darwin.vars for macOS)
        want = {"x86_64": ("-fpic", "-g -O2 -msse2 -mfpmath=sse"), "aarch64": ("-fPIC", "-g -O2")}
        self.assertEqual(sorted(f.name for f in RHOME.glob("Makeconf.*.vars")),
                         sorted([*(f"Makeconf.{c}.vars" for c in want), "Makeconf.darwin.vars"]))
        for cpu, (pic, safe) in want.items():
            with self.subTest(cpu):
                self.make_conf(cpu)
                for var in ("CPICFLAGS", "CXXPICFLAGS", "FPICFLAGS"):
                    self.assertEqual(self.query(var), pic, var)
                self.assertEqual(self.query("CXX17PICFLAGS"), pic)
                self.assertEqual(self.query("SAFE_FFLAGS"), safe)

    def test_darwin_makeconf(self):
        for cpu in ("aarch64", "x86_64"):
            with self.subTest(cpu):
                self.make_conf(cpu, host_os="Darwin")
                self.assertEqual(self.query("DYLIB_EXT"), ".dylib")
                self.assertEqual(self.query("SHLIB_EXT"), ".so")
                want_ld = "-dynamiclib -Wl,-headerpad_max_install_names -undefined dynamic_lookup"
                for var in ("SHLIB_LDFLAGS", "SHLIB_CXXLDFLAGS", "SHLIB_CXX17LDFLAGS",
                            "SHLIB_CXX20LDFLAGS", "SHLIB_FCLDFLAGS", "DYLIB_LDFLAGS"):
                    self.assertEqual(self.query(var), want_ld, var)
                for var in ("CPICFLAGS", "CXXPICFLAGS", "FPICFLAGS"):
                    self.assertEqual(self.query(var), "-fPIC", var)
                self.assertEqual(self.query("MAIN_LDFLAGS"), "-Wl,-headerpad_max_install_names")
                self.assertEqual(self.query("LIBS"), "-lm")
                self.assertEqual(self.query("STRIP_SHARED_LIB"), "strip -x")
                self.assertEqual(self.query("STRIP_STATIC_LIB"), "strip -S")
                self.assertEqual(self.query("NM"), "nm")
                self.assertEqual(self.query("FOUNDATION_LIBS"), "-framework Foundation")
                self.assertEqual(self.query("LIBR"), "")
                (self.d / "lib").mkdir(exist_ok=True)
                (self.d / "lib/libR.dylib").write_bytes(b"")
                try:
                    self.assertEqual(self.query("LIBR"), f"-L{self.d}/lib -lR")
                finally:
                    (self.d / "lib/libR.dylib").unlink()

    def test_windows_makeconf(self):
        self.make_conf("x86_64", host_os="Windows")
        self.assertEqual(self.query("SHLIB_EXT"), ".dll")
        self.assertEqual(self.query("DYLIB_EXT"), ".dll")
        self.assertEqual(self.query("LIBR"), f"-L{self.d}/lib -lR")
        self.assertEqual(self.query("LIBS"), "-lm")
        self.assertEqual(self.query("MAIN_LDFLAGS"), "")
        self.assertEqual(self.query("SYMPAT"), "s/^.* [BCDRT] / /p")
        self.assertEqual(self.query("RM"), "rm -f")
        self.assertEqual(self.query("CPICFLAGS"), "")

    def test_each_probe_runs_once_per_make(self):
        self.query("SHLIB_CXX20LD")
        self.assertEqual(self.calls(), ["CXX20", "CXX20STD"])


class DistTestHelpersTest(unittest.TestCase):
    def setUp(self):
        spec = importlib.util.spec_from_file_location("dist_test", HERE / "dist-test.py")
        self.dt = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.dt)
        self.d = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.d)

    def test_a_timeout_ends_the_whole_process_group(self):
        # the grandchild (what R CMD INSTALL would start) must not outlive the timeout
        pidfile = self.d / "grandchild.pid"
        c = self.dt.Checks(dict(os.environ), str(self.d))
        with contextlib.redirect_stdout(io.StringIO()):
            r = c.run("hang", ["sh", "-c", f"sleep 300 & echo $! > {pidfile}; wait"], limit=1)
        self.assertIsNone(r)
        self.assertEqual(c.failed, ["hang"])
        pid = int(pidfile.read_text())

        def alive():
            # a zombie is dead: in a container whose pid 1 reaps no orphans,
            # the killed grandchild stays one
            try:
                with open(f"/proc/{pid}/stat") as f:
                    return f.read().rsplit(")", 1)[1].split()[0] != "Z"
            except OSError:
                return False

        for _ in range(50):
            if not alive():
                break
            time.sleep(0.1)
        else:
            self.fail(f"grandchild {pid} still running")

    def tarball(self, name, version, desc):
        p = self.d / f"{name}_{version}.tar.gz"
        data = textwrap.dedent(desc).encode()
        with tarfile.open(p, "w:gz") as t:
            info = tarfile.TarInfo(f"{name}/DESCRIPTION")
            info.size = len(data)
            t.addfile(info, io.BytesIO(data))
        return str(p)

    def test_the_repository_indexes_each_tarball(self):
        a = self.tarball("a", "1.0", """\
            Package: a
            Version: 1.0
            Imports: b (>= 0.1),
                utils
            Title: not indexed
            NeedsCompilation: yes
            """)
        b = self.tarball("b", "0.2", "Package: b\nVersion: 0.2\nLicense: MIT\n")
        self.dt.make_repo(str(self.d / "repo"), [a, b])
        contrib = self.d / "repo/src/contrib"
        text = (contrib / "PACKAGES").read_text()
        self.assertEqual(text, "Package: a\nVersion: 1.0\nImports: b (>= 0.1),\n    utils\nNeedsCompilation: yes\n\n"
                               "Package: b\nVersion: 0.2\nLicense: MIT\n")
        self.assertEqual(gzip.decompress((contrib / "PACKAGES.gz").read_bytes()).decode(), text)
        self.assertTrue((contrib / "a_1.0.tar.gz").exists())

    def test_the_path_has_no_r(self):
        shim = self.dt.path_without_r(str(self.d / "path"))
        names = os.listdir(shim)
        self.assertNotIn("R", names)
        self.assertNotIn("Rscript", names)
        self.assertIn("sh", names)

    def test_rt_home_sets_robigo_own_user_and_site_libraries(self):
        # scripts/rt-home.sh must give robigo its own R_LIBS_USER and R_LIBS_SITE
        # in etc/Renviron, never GNU R's paths.
        rt_home = (HERE / "rt-home.sh").read_text(encoding="utf8")
        self.assertIn("R_LIBS_USER=\\${R_LIBS_USER:-'~/R/robigo-%p-library/%v'}", rt_home)
        self.assertIn("R_LIBS_SITE=\\${R_LIBS_SITE:-'/usr/local/lib/robigo/site-library:%S'}", rt_home)
        self.assertNotIn("/usr/local/lib/R/site-library", rt_home)

    def test_r_cmd_link_message_explains_libtool_and_config_flags(self):
        rt_home = (HERE / "rt-home.sh").read_text(encoding="utf8")
        self.assertIn(
            'WHY=GNU libtool front-end linking is not supported; use cc \\$(R CMD config --cppflags) ... \\$(R CMD config --ldflags)',
            rt_home,
        )
        self.assertNotIn("robigo has no libR to link a front end against", rt_home)
        out = self.d / "LINK"
        p = configure(
            RHOME / "notimpl.in",
            out,
            "CMD=LINK",
            "WHY=GNU libtool front-end linking is not supported; use cc \\$(R CMD config --cppflags) ... \\$(R CMD config --ldflags)",
        )
        self.assertEqual(p.returncode, 0, p.stderr)
        run = subprocess.run(["sh", str(out)], capture_output=True, text=True)
        self.assertEqual(run.returncode, 1)
        self.assertEqual(run.stdout, "")
        self.assertEqual(
            run.stderr,
            "robigo: 'R CMD LINK' is not implemented yet (GNU libtool front-end linking is not supported; use cc $(R CMD config --cppflags) ... $(R CMD config --ldflags))\n",
        )


DIST = HERE / "dist.sh"

# a binary for scripts/dist.sh's smoke tests: `--version`, `-e 'cat(1+1...'`
# and bin/Rscript's `-e 'cat(R.home()...'` as robigo answers them (FAIL: a
# test's failing case)
FAKE_ROBIGO = """#!/bin/sh
d=$(dirname "$0")
if false FAIL; then echo "boom: $*" >&2; exit 3; fi
case "$*" in
  --version) echo "robigo 0 (fake)" ;;
  *R.home*) echo "$(cd "$d/../lib/robigo" && pwd -P) " ;;
  *) echo "2 " ;;
esac
"""


class DistShTest(unittest.TestCase):
    """scripts/dist.sh with a fake binary and tree: its arguments, its smoke
    tests' failures, and what it leaves behind when it fails."""

    def setUp(self):
        self.d = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.d)
        self.bin = self.d / "bin" / "robigo"
        self.bin.parent.mkdir()
        self.tree = self.d / "tree"
        self.tree.mkdir()
        (self.d / "tree-cache").mkdir()
        self.binary(FAKE_ROBIGO)

    def binary(self, text):
        """BIN, and the tree's stamp naming it."""
        self.bin.write_text(text)
        self.bin.chmod(0o755)
        sha = hashlib.sha256(self.bin.read_bytes()).hexdigest()[:16]
        (self.tree / ".rt-home-db").write_text(f"stamp {sha}\n")

    def dist(self, *args, path=None):
        env = dict(os.environ)
        if path:
            env["PATH"] = f"{path}:{env['PATH']}"
        return subprocess.run(["bash", str(DIST), *map(str, args)], capture_output=True, text=True, env=env)

    def test_a_tree_with_a_trailing_slash(self):
        out = self.d / "out" / "robigo-x.tar.gz"
        p = self.dist("--tree", f"{self.tree}//", "--no-libr", self.bin, out)
        self.assertEqual(p.returncode, 0, p.stderr)
        with tarfile.open(out) as t:
            names = t.getnames()
        self.assertIn("robigo-x/lib/robigo/.rt-home-db", names)
        self.assertIn("robigo-x/lib/robigo-cache", names)
        self.assertIn("robigo-x/LICENSE", names)
        self.assertIn("robigo-x/LICENSE-LAPACK", names)
        self.assertIn("robigo-x/THIRD_PARTY_LICENSES.md", names)
        self.assertEqual(sorted(os.listdir(out.parent)), ["robigo-x.tar.gz"])

    def test_missing_libr_fails_cleanly(self):
        out = self.d / "out" / "robigo-x.tar.gz"
        p = self.dist("--tree", self.tree, self.bin, out)
        self.assertEqual(p.returncode, 2)
        self.assertIn("no libR.", p.stderr)
        p2 = self.dist("--tree", self.tree, "--libr", self.d / "missing.so", self.bin, out)
        self.assertEqual(p2.returncode, 2)
        self.assertIn("no libR at", p2.stderr)

    def test_a_failing_smoke_test_says_what_failed(self):
        self.binary(FAKE_ROBIGO.replace("false FAIL", '[ "$1" = --vanilla ]'))
        p = self.dist("--tree", self.tree, "--no-libr", self.bin, self.d / "out" / "r.tar.gz")
        self.assertEqual(p.returncode, 1)
        self.assertIn("/bin/robigo --vanilla -e cat(1+1, \"\\n\")' exited with status 3; its stderr:", p.stderr)
        self.assertIn("boom: --vanilla -e", p.stderr)
        self.assertEqual(os.listdir(self.d / "out"), [])

    def test_a_failing_tar_leaves_nothing(self):
        tools = self.d / "tools"
        tools.mkdir()
        fake_tool(tools, "tar", 'echo partial > "$2"; exit 1')
        p = self.dist("--tree", self.tree, "--no-libr", self.bin, self.d / "out" / "r.tar.gz", path=tools)
        self.assertEqual(p.returncode, 1, p.stderr)
        self.assertEqual(os.listdir(self.d / "out"), [])


class WindowsDistTestHelpersTest(unittest.TestCase):
    def setUp(self):
        spec = importlib.util.spec_from_file_location("windows_dist_test", HERE / "windows-dist-test.py")
        self.wdt = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.wdt)
        self.d = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.d)

    def test_validate_zip_layout_checks_required_files(self):
        import zipfile
        z = self.d / "robigo-x86_64-pc-windows-gnu.zip"
        with zipfile.ZipFile(z, "w") as zf:
            for rel in self.wdt.REQUIRED_FILES:
                zf.writestr(f"robigo-x86_64-pc-windows-gnu/{rel}", b"x")
        top, missing = self.wdt.validate_zip_layout(str(z))
        self.assertEqual((top, missing), ("robigo-x86_64-pc-windows-gnu", []))

        z2 = self.d / "incomplete.zip"
        with zipfile.ZipFile(z2, "w") as zf:
            zf.writestr("robigo-x86_64-pc-windows-gnu/bin/R.dll", b"x")
        top2, missing2 = self.wdt.validate_zip_layout(str(z2))
        self.assertEqual(top2, "robigo-x86_64-pc-windows-gnu")
        self.assertIn("lib/robigo/etc/Makeconf", missing2)
        self.assertIn("lib/robigo/bin/Rcmd.exe", missing2)

    def test_make_win_smoke_pkg_builds_tarball(self):
        pkg_dir, tar_path = self.wdt.make_win_smoke_pkg(str(self.d))
        self.assertTrue(os.path.isfile(os.path.join(pkg_dir, "src", "smoke.c")))
        with tarfile.open(tar_path) as tf:
            names = tf.getnames()
        self.assertIn("robigoWinSmoke/DESCRIPTION", names)
        self.assertIn("robigoWinSmoke/src/smoke.c", names)


if __name__ == "__main__":
    unittest.main()
