#!/usr/bin/env python3
"""Tests of scripts/pgo-build.sh that need no build: robigo-rt's training
checks, CARGO_ENCODED_RUSTFLAGS preservation, value-profile counter flags for
both robigo-cli and robigo-rtapi, and the use subcommand's --profile,
--emit-relocs, and -p robigo-libr support (via fake cargo/rustc shims)."""
import json
import os
import re
import shlex
import shutil
import stat
import subprocess
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "pgo-build.sh")
SEP = "\x1f"


def function(name):
    """The shell function `name` as the script defines it."""
    with open(SCRIPT) as f:
        text = f.read()
    m = re.search(rf"^{name}\(\) {{\n.*?^}}\n", text, re.M | re.S)
    assert m, f"no {name}() in pgo-build.sh"
    return m.group(0)


def write_exec(path, body):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        f.write(body)
    os.chmod(path, os.stat(path).st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


class FakeToolchain:
    """Temp PATH with fake rustc, cargo, and llvm-profdata shims that record
    every cargo invocation (argv and selected env vars) as JSON lines."""

    def __init__(self, tmpdir, host="x86_64-unknown-linux-gnu"):
        self.tmpdir = tmpdir
        self.host = host
        self.bindir = os.path.join(tmpdir, "bin")
        self.sysroot = os.path.join(tmpdir, "sysroot")
        self.log = os.path.join(tmpdir, "cargo.jsonl")
        os.makedirs(self.bindir, exist_ok=True)
        write_exec(
            os.path.join(self.bindir, "rustc"),
            f"""#!/usr/bin/env python3
import sys
if sys.argv[1:] == ["-vV"]:
    print("rustc 1.90.0")
    print("host: {host}")
elif sys.argv[1:] == ["--print", "sysroot"]:
    print({self.sysroot!r})
else:
    sys.exit(f"unexpected rustc args: {{sys.argv[1:]}}")
""",
        )
        write_exec(
            os.path.join(self.bindir, "llvm-profdata"),
            """#!/usr/bin/env python3
import os, sys
if len(sys.argv) >= 4 and sys.argv[1] == "merge" and sys.argv[2] == "-o":
    out = sys.argv[3]
    os.makedirs(os.path.dirname(out), exist_ok=True)
    with open(out, "wb") as f:
        f.write(b"profdata")
    sys.exit(0)
sys.exit(f"unexpected llvm-profdata args: {sys.argv[1:]}")
""",
        )
        write_exec(
            os.path.join(self.bindir, "cargo"),
            f"""#!/usr/bin/env python3
import json, os, stat, sys
argv = sys.argv[1:]
rec = {{
    "argv": argv,
    "CARGO_ENCODED_RUSTFLAGS": os.environ.get("CARGO_ENCODED_RUSTFLAGS"),
    "RUSTFLAGS": os.environ.get("RUSTFLAGS"),
    "CARGO_INCREMENTAL": os.environ.get("CARGO_INCREMENTAL"),
    "CARGO_TARGET_DIR": os.environ.get("CARGO_TARGET_DIR"),
}}
with open({self.log!r}, "a") as f:
    f.write(json.dumps(rec) + "\\n")
if argv and argv[0] == "build":
    target_dir = os.environ.get("CARGO_TARGET_DIR")
    target = argv[argv.index("--target") + 1] if "--target" in argv else {host!r}
    bin_name = argv[argv.index("--bin") + 1] if "--bin" in argv else "robigo"
    if target_dir:
        out_bin = os.path.join(target_dir, target, "release", bin_name)
        os.makedirs(os.path.dirname(out_bin), exist_ok=True)
        with open(out_bin, "w") as bf:
            bf.write("#!/usr/bin/env bash\\nexit 0\\n")
        os.chmod(out_bin, stat.S_IRWXU)
    sys.exit(0)
if argv and argv[0] == "test":
    print("ok   tests/rt/a.R")
    print("robigo-rt conformance against GNU R 4.6.2: 1/1 pass; 1 stdout, 1 stderr, 1 exit status match")
    sys.exit(0)
sys.exit(f"unexpected cargo args: {{argv}}")
""",
        )

    def env(self, extra=None):
        e = {k: v for k, v in os.environ.items() if k not in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_INCREMENTAL")}
        e["PATH"] = self.bindir + os.pathsep + e.get("PATH", "")
        if extra:
            e.update(extra)
        return e

    def calls(self):
        if not os.path.exists(self.log):
            return []
        with open(self.log) as f:
            return [json.loads(line) for line in f if line.strip()]


class Training(unittest.TestCase):
    def ran(self, log):
        with tempfile.NamedTemporaryFile("w", suffix=".log", delete=False) as f:
            f.write(log)
        try:
            return subprocess.run(["bash", "-c", function("ran_cases") + 'ran_cases "$1"', "bash", f.name]).returncode
        finally:
            os.unlink(f.name)

    def test_a_run_with_cases_counts(self):
        log = ("ok   tests/rt/a.R\nFAIL tests/rt/b.R\n\n"
               "robigo-rt conformance against GNU R 4.6.2: 1/2 pass; 2 stdout, 1 stderr, 2 exit status match\n")
        self.assertEqual(self.ran(log), 0)
        self.assertEqual(self.ran(log.replace("ok   tests/rt/a.R\nFAIL", "none")), 0)

    def test_a_summary_of_nothing_does_not(self):
        # the runner prints its summary for 0/0 too
        self.assertNotEqual(self.ran("\nrobigo-rt conformance against GNU R 4.6.2: 0/0 pass; 0 stdout, 0 stderr, "
                                     "0 exit status match\n(no robigo-rt case selected)\n"), 0)
        self.assertNotEqual(self.ran("error: could not compile `robigo-rtapi`\n"), 0)

    def test_the_tree_is_made_before_the_first_boot(self):
        body = function("train_rt").splitlines()
        home = next(i for i, l in enumerate(body) if "scripts/rt-home.sh" in l)
        boot = next(i for i, l in enumerate(body) if '"$bin"' in l)
        self.assertLess(home, boot)


class EncodedRustflags(unittest.TestCase):
    def run_helper(self, args, extra_env):
        script = function("append_encoded_rustflags") + """
append_encoded_rustflags "$@"
python3 - <<'PY'
import json, os
print(json.dumps({
    "CARGO_ENCODED_RUSTFLAGS": os.environ.get("CARGO_ENCODED_RUSTFLAGS"),
    "RUSTFLAGS": os.environ.get("RUSTFLAGS"),
    "CARGO_INCREMENTAL": os.environ.get("CARGO_INCREMENTAL"),
}))
PY
"""
        env = {k: v for k, v in os.environ.items() if k not in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_INCREMENTAL")}
        env.update(extra_env)
        proc = subprocess.run(["bash", "-euo", "pipefail", "-c", script, "bash", *args],
                              env=env, check=True, capture_output=True, text=True)
        return json.loads(proc.stdout)

    def test_splits_ambient_rustflags_on_whitespace(self):
        out = self.run_helper(
            ["-Cprofile-use=/tmp/dir with space/a.profdata"],
            {"RUSTFLAGS": "  -Ctarget-cpu=x86-64-v3\t-C  link-arg=-fuse-ld=lld\n-Zfoo  "},
        )
        self.assertEqual(
            out["CARGO_ENCODED_RUSTFLAGS"],
            SEP.join(["-Ctarget-cpu=x86-64-v3", "-C", "link-arg=-fuse-ld=lld", "-Zfoo",
                      "-Cprofile-use=/tmp/dir with space/a.profdata"]),
        )
        self.assertIsNone(out["RUSTFLAGS"])
        self.assertEqual(out["CARGO_INCREMENTAL"], "0")

    def test_preserves_existing_encoded_rustflags_over_rustflags(self):
        existing = SEP.join(["-Ctarget-cpu=native", "-Clink-arg=/path with space/extra.o"])
        out = self.run_helper(
            ["-Cprofile-generate=/tmp/pgo raw", "-Cllvm-args=-vp-counters-per-site=8"],
            {"CARGO_ENCODED_RUSTFLAGS": existing, "RUSTFLAGS": "-Cshould-be-ignored"},
        )
        self.assertEqual(
            out["CARGO_ENCODED_RUSTFLAGS"],
            SEP.join([existing, "-Cprofile-generate=/tmp/pgo raw", "-Cllvm-args=-vp-counters-per-site=8"]),
        )
        self.assertIsNone(out["RUSTFLAGS"])
        self.assertEqual(out["CARGO_INCREMENTAL"], "0")

    def test_empty_encoded_rustflags_wins_over_rustflags(self):
        out = self.run_helper(
            ["-Cprofile-use=/tmp/a.profdata"],
            {"CARGO_ENCODED_RUSTFLAGS": "", "RUSTFLAGS": "-Cshould-be-ignored"},
        )
        self.assertEqual(out["CARGO_ENCODED_RUSTFLAGS"], "-Cprofile-use=/tmp/a.profdata")
        self.assertIsNone(out["RUSTFLAGS"])
        self.assertEqual(out["CARGO_INCREMENTAL"], "0")

    def test_neither_set_has_no_leading_separator(self):
        out = self.run_helper(["-Cprofile-use=/tmp/a.profdata"], {})
        self.assertEqual(out["CARGO_ENCODED_RUSTFLAGS"], "-Cprofile-use=/tmp/a.profdata")
        self.assertIsNone(out["RUSTFLAGS"])
        self.assertEqual(out["CARGO_INCREMENTAL"], "0")


class PgoBuildCommands(unittest.TestCase):
    def make_stub_repo(self, tmpdir):
        repo = os.path.join(tmpdir, "repo")
        os.makedirs(os.path.join(repo, "scripts"), exist_ok=True)
        os.makedirs(os.path.join(repo, "benchmarks", "rt"), exist_ok=True)
        os.makedirs(os.path.join(repo, "benchmarks", "suite"), exist_ok=True)
        shutil.copy2(SCRIPT, os.path.join(repo, "scripts", "pgo-build.sh"))
        for name in ("rt-home.sh", "rt-home-db.sh"):
            write_exec(os.path.join(repo, "scripts", name), "#!/usr/bin/env bash\nexit 0\n")
        write_exec(
            os.path.join(repo, "scripts", "perf.py"),
            """#!/usr/bin/env python3
import json, sys
def rows_with_setups(doc):
    return []
if __name__ == "__main__":
    if len(sys.argv) >= 2 and sys.argv[1] == "fetch":
        sys.exit(0)
    if "--out" in sys.argv:
        out = sys.argv[sys.argv.index("--out") + 1]
        with open(out, "w") as f:
            json.dump({"results": {"bench": {"robigo": {"status": 0}}}}, f)
        sys.exit(0)
    sys.exit(f"unexpected perf.py args: {sys.argv[1:]}")
""",
        )
        with open(os.path.join(repo, "benchmarks", "rt", "calls-rows.toml"), "w") as f:
            f.write("")
        for prog in ("calls.R", "fib.R", "binarytrees.R"):
            with open(os.path.join(repo, "benchmarks", "suite", prog), "w") as f:
                f.write("1\n")
        return repo

    def test_profile_cli_and_rtapi_enable_vp_counters_and_preserve_rustflags(self):
        for extra_args, pkg, expected_tail in (
            (["profile"], "robigo-cli", ["-p", "robigo-cli", "--target", "x86_64-unknown-linux-gnu"]),
            (["-p", "robigo-rtapi", "profile"], "robigo-rtapi",
             ["-p", "robigo-rtapi", "--bin", "robigo-rt", "--target", "x86_64-unknown-linux-gnu"]),
        ):
            with self.subTest(pkg=pkg), tempfile.TemporaryDirectory() as tmpdir:
                tc = FakeToolchain(tmpdir)
                repo = self.make_stub_repo(tmpdir)
                pgo_dir = os.path.join(tmpdir, "pgo work dir")
                q_raw = shlex.quote(os.path.join(pgo_dir, "raw"))
                # Create a profraw after pgo-build.sh clears $work/raw.
                write_exec(
                    os.path.join(repo, "scripts", "rt-home-db.sh"),
                    f"""#!/usr/bin/env bash
mkdir -p {q_raw}
touch {q_raw}/sample.profraw
""",
                )
                proc = subprocess.run(
                    [os.path.join(repo, "scripts", "pgo-build.sh"), *extra_args],
                    env=tc.env({"PGO_DIR": pgo_dir, "RUSTFLAGS": "-Ctarget-cpu=x86-64-v3 -Clink-arg=-fuse-ld=lld"}),
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(proc.returncode, 0, proc.stderr)
                calls = tc.calls()
                build = calls[0]
                self.assertEqual(build["argv"], ["build", "--release", "--locked", *expected_tail])
                self.assertEqual(build["CARGO_INCREMENTAL"], "0")
                self.assertIsNone(build["RUSTFLAGS"])
                self.assertEqual(build["CARGO_TARGET_DIR"], os.path.join(pgo_dir, "target"))
                flags = build["CARGO_ENCODED_RUSTFLAGS"].split(SEP)
                self.assertEqual(flags, [
                    "-Ctarget-cpu=x86-64-v3",
                    "-Clink-arg=-fuse-ld=lld",
                    f"-Cprofile-generate={os.path.join(pgo_dir, 'raw')}",
                    "-Cllvm-args=-vp-counters-per-site=8",
                ])
                if pkg == "robigo-rtapi":
                    # Subsequent cargo test in train_rt must not inherit profile-generate.
                    test_call = calls[1]
                    self.assertEqual(test_call["argv"][0], "test")
                    self.assertNotIn("-Cprofile-generate", test_call["CARGO_ENCODED_RUSTFLAGS"] or "")
                    self.assertEqual(test_call["RUSTFLAGS"], "-Ctarget-cpu=x86-64-v3 -Clink-arg=-fuse-ld=lld")

    def test_use_preserves_encoded_rustflags_and_spaces_in_profdata_path(self):
        with tempfile.TemporaryDirectory() as tmpdir:
            tc = FakeToolchain(tmpdir)
            prof_dir = os.path.join(tmpdir, "dir with spaces")
            os.makedirs(prof_dir)
            prof = os.path.join(prof_dir, "robigo profile.profdata")
            with open(prof, "wb") as f:
                f.write(b"profdata")
            existing = SEP.join(["-Ctarget-cpu=native", "-Clink-arg=-Wl,--as-needed"])
            proc = subprocess.run(
                [SCRIPT, "use", prof, "aarch64-unknown-linux-gnu"],
                env=tc.env({"CARGO_ENCODED_RUSTFLAGS": existing, "RUSTFLAGS": "-Cignored"}),
                capture_output=True,
                text=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            calls = tc.calls()
            self.assertEqual(len(calls), 1)
            self.assertEqual(calls[0]["argv"],
                             ["build", "--release", "--locked", "-p", "robigo-cli", "--target", "aarch64-unknown-linux-gnu"])
            self.assertEqual(calls[0]["CARGO_INCREMENTAL"], "0")
            self.assertIsNone(calls[0]["RUSTFLAGS"])
            self.assertEqual(calls[0]["CARGO_ENCODED_RUSTFLAGS"].split(SEP), [
                "-Ctarget-cpu=native",
                "-Clink-arg=-Wl,--as-needed",
                f"-Cprofile-use={os.path.realpath(prof)}",
            ])

    def test_use_profile_and_emit_relocs_flags(self):
        with tempfile.TemporaryDirectory() as tmpdir:
            tc = FakeToolchain(tmpdir)
            prof = os.path.join(tmpdir, "robigo.profdata")
            with open(prof, "wb") as f:
                f.write(b"profdata")
            cases = [
                (["use", prof, "--profile", "dist", "--emit-relocs"],
                 ["build", "--profile", "dist", "--locked", "-p", "robigo-cli", "--target", "x86_64-unknown-linux-gnu"],
                 True),
                (["use", "--profile=dist", prof, "aarch64-unknown-linux-gnu"],
                 ["build", "--profile", "dist", "--locked", "-p", "robigo-cli", "--target", "aarch64-unknown-linux-gnu"],
                 False),
                (["-p", "robigo-rtapi", "use", "--emit-relocs", "--profile", "dist", prof],
                 ["build", "--profile", "dist", "--locked", "-p", "robigo-rtapi", "--bin", "robigo-rt",
                  "--target", "x86_64-unknown-linux-gnu"],
                 True),
                (["-p", "robigo-libr", "use", prof, "x86_64-unknown-linux-gnu"],
                 ["build", "--release", "--locked", "-p", "robigo-libr", "--lib",
                  "--target", "x86_64-unknown-linux-gnu"],
                 False),
            ]
            for idx, (args, expected_argv, want_relocs) in enumerate(cases):
                with self.subTest(args=args):
                    proc = subprocess.run([SCRIPT, *args], env=tc.env(), capture_output=True, text=True)
                    self.assertEqual(proc.returncode, 0, proc.stderr)
                    call = tc.calls()[idx]
                    self.assertEqual(call["argv"], expected_argv)
                    self.assertEqual(call["CARGO_INCREMENTAL"], "0")
                    self.assertIsNone(call["RUSTFLAGS"])
                    expected_flags = [f"-Cprofile-use={os.path.realpath(prof)}"]
                    if want_relocs:
                        expected_flags.append("-Clink-arg=-Wl,--emit-relocs")
                    self.assertEqual(call["CARGO_ENCODED_RUSTFLAGS"].split(SEP), expected_flags)

    def test_invalid_invocations_exit_2(self):
        with tempfile.TemporaryDirectory() as tmpdir:
            tc = FakeToolchain(tmpdir)
            for args in (
                ["-p", "robigo-libr", "profile"],
                ["use", "--profile"],
                ["use", "--profile="],
                ["use", "--bogus", "file"],
                ["use"],
                ["use", "a", "b", "c"],
            ):
                with self.subTest(args=args):
                    proc = subprocess.run([SCRIPT, *args], env=tc.env(), capture_output=True, text=True)
                    self.assertEqual(proc.returncode, 2, (args, proc.stderr))
            self.assertEqual(tc.calls(), [])


if __name__ == "__main__":
    unittest.main()
