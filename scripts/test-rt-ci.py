#!/usr/bin/env python3
"""Check scripts/rt-ci.py: which crates the `rt` job tests and its step planning."""
import importlib.util
import os
import re
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("rt_ci", HERE / "rt-ci.py")
rt = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rt)


def pkg(name, path, deps=()):
    return {"id": name, "name": name, "manifest_path": os.path.join(rt.ROOT, path, "Cargo.toml"),
            "dependencies": [{"name": d} for d in deps]}


def meta(*pkgs):
    return {"packages": list(pkgs), "workspace_members": [p["id"] for p in pkgs]}


# The caller's settings that change what rt-ci.py plans and where its pool
# is: no test may see them, and every test sees the same CPU count
# (every ROBIGO_CONF_* variable, and these)
CALLER_ENV = ("GITHUB_ACTIONS", "XDG_RUNTIME_DIR", "RT_CI_MIN_FREE_GB")
CPUS = 8


class RtCi(unittest.TestCase):
    def setUp(self):
        from unittest import mock
        env = mock.patch.dict(os.environ)
        env.start()
        self.addCleanup(env.stop)
        for k in [k for k in os.environ if k in CALLER_ENV or k.startswith("ROBIGO_CONF_")]:
            os.environ.pop(k)
        # the pool's fallback under a directory of the test's own: no test
        # makes the user's real /tmp pool (main() sets one up)
        import shutil, tempfile
        tmp = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, tmp, ignore_errors=True)
        fallback = mock.patch.object(rt.conf_slots, "FALLBACK_ROOT", tmp)
        fallback.start()
        self.addCleanup(fallback.stop)
        # (and the steps' times under it: RT_CI_TIMES_DIR was read at import)
        times = mock.patch.object(rt, "TIMES_DIR", os.path.join(tmp, "times"))
        times.start()
        self.addCleanup(times.stop)
        cpus = mock.patch.object(os, "cpu_count", return_value=CPUS)
        cpus.start()
        self.addCleanup(cpus.stop)

    def test_the_cache_mutation_starts_are_memory_capped(self):
        # every robigo-rt start of scripts/rt-tcache-mutate.py goes through
        # its capped `start` (RLIMIT_AS), and the script checks at its own
        # start that the cap is in force
        src = (HERE / "rt-tcache-mutate.py").read_text()
        self.assertEqual(src.count("subprocess.run("), 1)
        self.assertIn("preexec_fn=cap_memory", src)
        self.assertIn("resource.RLIMIT_AS", src)
        self.assertIn("check_cap(cmd, home, env)", src)

    def test_crates_follow_rt_crates_list(self):
        m = meta(pkg("robigo-rt", "crates/robigo-rt"), pkg("robigo-rtcore", "crates/robigo-rtcore"),
                 pkg("robigo-heap", "crates/robigo-heap"), pkg("robigo-heap-derive", "crates/robigo-heap-derive"),
                 pkg("robigo-cli", "crates/robigo-cli"), pkg("robigo-syntax", "crates/robigo-syntax"))
        self.assertEqual(rt.rt_crates(m), ["robigo-heap", "robigo-heap-derive", "robigo-rt", "robigo-rtcore"])

    def test_every_test_file_of_a_crate_without_autotests_runs(self):
        # A crate with `autotests = false` (robigo-rt, robigo-rtapi,
        # robigo-rtbuiltins: their integration tests are one binary,
        # tests/all.rs, docs/ledger/g4/2026-12-08-release-crate-tests.md)
        # builds only the `[[test]]`s it declares: a tests/*.rs that is
        # neither one of them nor a `#[path]` module of one would never run.
        # Each `[[test]]` that is not a root of modules needs a process of
        # its own, and says why in the comment above it.
        import tomllib
        checked = 0
        modules = {}
        for manifest in sorted(Path(rt.ROOT, "crates").glob("*/Cargo.toml")):
            text = manifest.read_text()
            if not tomllib.loads(text)["package"].get("autotests", True) is False:
                continue
            checked += 1
            crate = manifest.parent
            declared = {(crate / t["path"]).resolve() for t in tomllib.loads(text).get("test", [])}
            covered = set(declared)
            roots = set()
            for d in declared:
                mods = re.findall(r'^#\[path = "([^"]+)"\]\nmod (\w+);$', d.read_text(), re.M)
                if mods:
                    roots.add(d)
                    modules.setdefault(crate.name, set()).update(name for _, name in mods)
                # no attribute (a `#[cfg]`) above a module: one that may not be compiled is not covered
                self.assertIsNone(re.search(r'(?m)^#\[(?!path).*\n#\[path', d.read_text()),
                                  f"{d.relative_to(rt.ROOT)}: an attribute (a #[cfg]?) above a #[path] module")
                for path, name in mods:
                    # the module is the file's stem, so a filter `--test all -- <stem>::` finds it
                    self.assertEqual(name, Path(path).stem, f"{d.relative_to(rt.ROOT)}: mod {name} for {path}")
                    m = (d.parent / path).resolve()
                    # in one binary only: a module that is also a [[test]] runs twice
                    self.assertNotIn(m, declared, f"{m.relative_to(rt.ROOT)} is both a [[test]] and a module of {d.name}")
                    covered.add(m)
            # Cargo's other test layout, tests/<name>/main.rs, is not one this check covers
            self.assertEqual(sorted(str(p.relative_to(crate)) for p in (crate / "tests").glob("*/main.rs")), [])
            for f in sorted((crate / "tests").glob("*.rs")):
                self.assertTrue(f.resolve() in covered,
                                f"{f.relative_to(rt.ROOT)} is not run: add `#[path = \"{f.name}\"]\\nmod {f.stem};` to the "
                                f"crate's tests/all.rs, or (a process of its own) a [[test]] with the reason to Cargo.toml")
            lines = text.split("\n")
            for i, line in enumerate(lines):
                if line == "[[test]]":
                    path = (crate / tomllib.loads("\n".join(lines[i:i + 3]))["test"][0]["path"]).resolve()
                    if path not in roots:
                        self.assertTrue(lines[i - 1].startswith("# "),
                                        f"{manifest.relative_to(rt.ROOT)}: say above [[test]] {path.name} why it "
                                        "needs a process of its own")
        self.assertGreaterEqual(checked, 3)
        # a filter `--test all -- <module>::` runs nothing, and passes, once the
        # module is gone or renamed: each must name a module of that crate's
        # all.rs, and be written in the one form this check reads (another form
        # fails here rather than going unchecked)
        filters = 0
        root = Path(rt.ROOT)
        files = [*sorted((root / ".github/workflows").glob("*.yml")), *sorted((root / "scripts").glob("*.sh")),
                 *sorted(p for p in (root / "scripts").glob("*.py") if p.name != "test-rt-ci.py"),
                 *sorted((root / "docs").glob("*.md"))]
        for f in files:
            text = f.read_text()
            found = re.findall(r"-p (robigo-\w+) --test all -- (\w+)::", text)
            uses = len(re.findall(r'--test all\b|"--test",\s*"all"', text))
            self.assertEqual(uses, len(found), f"{f.relative_to(rt.ROOT)}: write each filter of a merged test "
                             "binary as `-p <crate> --test all -- <module>::`")
            for crate, mod in found:
                filters += 1
                self.assertIn(mod, modules.get(crate, set()), f"{f.relative_to(rt.ROOT)}: {crate} has no module {mod}")
        self.assertGreaterEqual(filters, 4)

    def test_the_shards_cover_every_step_once(self):
        # CI's three rt jobs run the shards; together they are every step,
        # each in one shard (the R_HOME tree, seconds, in all of them)
        crates = ["robigo-rt", "robigo-rtcore"]
        everything = [s[0] for s in rt.builds_first(rt.steps(crates))]
        seen = {}
        for shard in [s for s in rt.SHARDS if s not in rt.OWN_STEPS]:
            plan = rt.shard_steps(crates, shard)
            # (crate-torture builds the crates' tests under its own first
            # run's name; crate-modes and crate-torture warm their quick test
            # database tree after their quick --no-run build)
            own = [c for t, _, c in plan if t not in everything]
            self.assertTrue(all(("--no-run" in c and c in [x[2] for x in rt.builds_first(rt.steps(crates))])
                                or c == ["scripts/rt-test-tree.sh", "--profile", "quick"] for c in own), own)
            titles = [t for t, _, _ in plan if t in everything]
            self.assertEqual(titles, [t for t in everything if t in titles], f"{shard}: steps' order")
            self.assertTrue(any(rt.shard_of(t) == shard for t in titles), f"{shard} runs nothing of its own")
            for t in titles:
                seen.setdefault(t, []).append(shard)
        self.assertEqual(sorted(seen), sorted(everything))
        shared = (rt.RELEASE_BUILD_TITLE, rt.db_tree("")[0])
        for t, shards in seen.items():
            if rt.shard_of(t) is None:
                self.assertEqual(shards, [s for s in rt.SHARDS if s not in rt.OWN_STEPS], t)
            elif t in shared:
                # the release build and its tree: in modes and each shard
                # that runs the binary at the default boot
                self.assertEqual(shards, [s for s in rt.SHARDS if s == "modes" or s in rt.TREE_SHARDS], t)
            else:
                self.assertEqual(shards, [rt.shard_of(t)], t)
        # where each long step goes (the split's point): the crates' tests
        # where the crates' test build is, the long conformance runs apart
        # (each build step goes where its tests run: the lists below name
        # the runs)
        for t in everything:
            if t.endswith(": its tests built (--no-run)"):
                self.assertEqual(rt.shard_of(t), rt.shard_of(t.removesuffix(": its tests built (--no-run)")), t)
        where = {t: rt.shard_of(t) for t in everything if not t.endswith(": its tests built (--no-run)")}
        self.assertEqual(where["the crates' tests (quick profile)"], "crate-modes")
        # (gctorture's steps and the tortured start, the longest, apart: main's only)
        self.assertEqual([t for t, s in where.items() if s == "crate-torture"],
                         ["gctorture (collect at every allocation) and the GC stats check",
                          "ROBIGO_GC_MOVE (move every movable object at every collection), with gctorture"])
        self.assertEqual([t for t, s in where.items() if s == "start-torture"],
                         [rt.start_torture_step()[0]])
        self.assertEqual(where["ROBIGO_MATERIALIZE=1 (every argument slot materialized)"], "crate-modes")
        self.assertEqual([t for t, s in where.items() if s == "jit"],
                         ["hostile byte code through the translator (scripts/rt-bc-mutate.py, #976)",
                          "conformance under the rdb boot with ROBIGO_BC_CROSSCHECK=1 (base.rdb's closures against the "
                          "from-source compiler's)",
                          rt.always_compiler_step(rt.conformance_command())[0],
                          rt.cmp_dispatch_step()[0],
                          rt.jit_sweep_step()[0],
                          rt.witness_step(rt.conformance_command())[0]])
        self.assertEqual([t for t, s in where.items() if s == "gctorture"],
                         ["conformance under gctorture (E3)"])
        self.assertEqual([t for t, s in where.items() if s == "gctorture-move"],
                         [f"conformance under ROBIGO_GC_MOVE={rt.GC_MOVE_YOUNG} with gctorture, the boot heap frozen (E3)"])
        self.assertEqual([t for t, s in where.items() if s == "builtin-diff"],
                         ["builtin differential and its planted divergences (A4, scripts/builtin-diff.py ci)"])
        self.assertEqual([t for t, s in where.items() if s == "feature-builds"],
                         ["ROBIGO_RETRY_TORTURE's build (with poison-dead), built (cargo test --release --no-run)",
                          "base's database tree for ROBIGO_RETRY_TORTURE's build (scripts/rt-home-db.sh)",
                          "conformance under ROBIGO_RETRY_TORTURE=1 (E9: every build's retry runs once)",
                          "a translation-cache verification under ROBIGO_RETRY_TORTURE=1 compares nothing for a "
                          "retry (tests/boot_db.rs)",
                          "ROBIGO_POISON_DEAD=1 (dead slots poisoned), robigo-rt's tests and the planted early clear",
                          "ROBIGO_POISON_DEAD=1, conformance"])
        self.assertEqual([t for t, s in where.items() if s == "no-jit"],
                         [f"{rt.NO_JIT}, built (cargo test --release --no-run --no-default-features)",
                          f"base's database tree for {rt.NO_JIT} (scripts/rt-home-db.sh)",
                          f"conformance of {rt.NO_JIT}"])

    def test_each_step_builds_in_its_profile(self):
        # the crates' tests in the quick profile; everything that runs the
        # binary users get (each conformance step and mode, boot_db) on
        # release; the release-crate-tests shard runs the crates' tests on
        # release; neither shard of its own is in a plain run
        crates = ["robigo-heap", "robigo-rt", "robigo-rtcore"]
        for title, _, cmd in rt.steps(crates):
            if cmd[:2] != ["cargo", "test"]:
                continue
            if rt.CONFORMANCE in cmd and "--skip" not in cmd or "boot_db" in cmd or "--no-run" in cmd:
                self.assertEqual(cmd[2], "--release", title)
            else:
                self.assertEqual(cmd[2:4], ["--profile", "quick"], title)
        # the release binary is built before the first step that runs it
        titles = [t for t, _, _ in rt.steps(crates)]
        built = titles.index("the release binary and the conformance, built (cargo test --release --no-run)")
        self.assertLess(built, titles.index("base's database tree, written by this robigo-rt (scripts/rt-home-db.sh)"))
        self.assertTrue(all(c[2] != "--release" for t, _, c in rt.steps(crates)[:built] if c[:2] == ["cargo", "test"]))
        rel = rt.shard_steps(crates, "release-crate-tests")
        self.assertEqual({c[2] for _, _, c in rel if c[:2] == ["cargo", "test"]}, {"--release"})
        self.assertEqual(rel[0][0], "the R_HOME tree (scripts/rt-home.sh)")
        plain = " ".join(t for t, _, _ in rt.steps(crates))
        self.assertNotIn("release profile", plain)
        self.assertEqual(set(rt.OWN_STEPS), {"debug-assertions", "debug-assertions-crates", "release-crate-tests"})

    def test_the_quick_binary_runs_eval_depth_limit_at_8_mib_without_a_build_of_its_own(self):
        # #1035: the quick robigo-rt the crates' tests built runs the
        # ratcheted case at an 8 MiB soft stack limit, in modes, after them,
        # with their command's build part (so cargo builds nothing more)
        import subprocess
        crates = ["robigo-heap", "robigo-rt", "robigo-rtapi", "robigo-rtcore"]
        pkgs = [x for c in crates for x in ("-p", c)]
        plan = rt.builds_first(rt.steps(crates))
        titles = [t for t, _, _ in plan]
        mine = [i for i, t in enumerate(titles) if t.endswith("at an 8 MiB C stack (#1035)")]
        self.assertEqual(len(mine), 1)
        title, env, cmd = plan[mine[0]]
        self.assertEqual(rt.shard_of(title), "crate-modes")
        self.assertIn(title, [t for t, _, _ in rt.shard_steps(crates, "crate-modes")])
        self.assertLess(titles.index("the crates' tests (quick profile)"), mine[0])
        self.assertFalse(any(t.startswith(title) and t != title for t in titles), "a build step of its own")
        # (and the jobs and allowances every conformance step gets)
        self.assertEqual(env["ROBIGO_CONF_FILTER"], "tests/r/conditions/eval-depth-limit")
        root = HERE.parent
        self.assertTrue((root / "tests/r/conditions/eval-depth-limit.R").exists())
        self.assertTrue((root / "tests/r/passing-rt/conditions/eval-depth-limit.R.pass").exists())
        self.assertEqual(cmd[:2], ["bash", "-c"])
        inner = cmd[4:]
        self.assertEqual(inner, [*rt.CRATE_TEST, *pkgs, "--test", "conformance", "--", "--exact", rt.CONFORMANCE,
                                 "--nocapture"])
        crate_run = next(c for t, _, c in plan if t == "the crates' tests (quick profile)")
        self.assertEqual(inner[:inner.index("--test")], crate_run[:crate_run.index("--")])
        # the wrapper sets the soft limit and runs the command as given (from
        # 4 MiB, so that the assertion sees the wrapper raise it: CI's image
        # starts at 8 MiB already)
        out = subprocess.run(["bash", "-c", 'ulimit -Ss 4096 && exec "$@"', "bash", *cmd[:4], "sh", "-c",
                              'ulimit -Ss; echo "$1"', "sh", "a b"],
                             capture_output=True, text=True, check=True).stdout
        self.assertEqual(out, "8192\na b\n")
        # no robigo-rtapi among the crates: no binary, no step
        self.assertFalse(any("(#1035)" in t for t, _, _ in rt.steps(["robigo-rt", "robigo-rtcore"])))

    def test_the_database_tree_comes_before_every_run_of_the_crates_tests(self):
        # robigo-rtapi's boot_db tests read .robigo/rt-home-db: in every shard
        # that runs the crates' tests the tree is made (rebuilt when stale)
        # first, and each run says it must be there, so it never skips
        from unittest import mock
        crates = ["robigo-heap", "robigo-rt", "robigo-rtapi", "robigo-rtcore"]
        with mock.patch.object(rt, "target_dir", return_value="/t/target"):
            for shard in rt.SHARDS:
                steps = rt.shard_steps(crates, shard)
                # (the runs that include robigo-rtapi's tests, where boot_db is)
                runs = [i for i, (_, _, c) in enumerate(steps) if c[:2] == ["cargo", "test"] and "--no-run" not in c
                        and "--skip" in c and "--test" not in c and "robigo-rtapi" in c]
                tree = [i for i, (t, _, _) in enumerate(steps) if t.startswith("base's database tree")]
                if not runs:
                    continue
                self.assertEqual(len(tree), 1, shard)
                self.assertLess(tree[0], runs[0], shard)
                for i in runs:
                    self.assertEqual(steps[i][1].get("ROBIGO_RT_HOME_DB"), "1", f"{shard}: {steps[i][0]}")
                # the binary that writes the tree is built before it (quick in
                # crate-modes, crate-torture and debug-assertions-crates, release elsewhere)
                profile_flag = "--profile" if shard in ("crate-modes", "crate-torture", "debug-assertions-crates") else "--release"
                built = [i for i, (_, _, c) in enumerate(steps) if "--no-run" in c and profile_flag in c]
                self.assertTrue(built and built[0] < tree[0], shard)

    def test_the_rdb_boot_runs_the_conformance_plain_and_crosschecked_after_its_tree(self):
        # plain, crosschecked, and with the translation cache off (the tree's
        # cache must change nothing a case sees)
        steps = rt.steps(["robigo-rt", "robigo-rtapi"])
        titles = [t for t, _, _ in steps]
        # (the default boot is rdb: a step that names no boot runs it)
        boot_keys = {"ROBIGO_RT_BOOT", "ROBIGO_CONF_JOBS", "ROBIGO_CONF_TIMEOUTS", "ROBIGO_BC_CROSSCHECK",
                     "ROBIGO_BC_CROSSCHECK_REPORT", "ROBIGO_GC_FREEZE", "ROBIGO_TRANSLATION_CACHE"}
        rdb = [i for i, (_, e, c) in enumerate(steps) if e.get("ROBIGO_RT_BOOT", "rdb") == "rdb"
               and rt.CONFORMANCE in c and "--skip" not in c and "--no-default-features" not in c
               and set(e) <= boot_keys]
        # plain, crosschecked, with the boot heap's freeze off, and without
        # the translation cache
        self.assertEqual(len(rdb), 4)
        tree = titles.index("base's database tree, written by this robigo-rt (scripts/rt-home-db.sh)")
        self.assertTrue(all(tree < i for i in rdb))
        self.assertEqual({rt.shard_of(titles[i]) for i in rdb}, {"modes", "jit"})
        # (ROBIGO_CONF_TIMEOUTS: the default-timeout steps' allowances, set apart)
        self.assertEqual(sorted(sorted(k for k in steps[i][1] if k != "ROBIGO_CONF_TIMEOUTS") for i in rdb),
                         [["ROBIGO_BC_CROSSCHECK", "ROBIGO_BC_CROSSCHECK_REPORT", "ROBIGO_CONF_JOBS", "ROBIGO_RT_BOOT"],
                          ["ROBIGO_CONF_JOBS"],
                          ["ROBIGO_CONF_JOBS", "ROBIGO_GC_FREEZE"],
                          ["ROBIGO_CONF_JOBS", "ROBIGO_RT_BOOT", "ROBIGO_TRANSLATION_CACHE"]])
        self.assertEqual(sum(steps[i][1].get("ROBIGO_TRANSLATION_CACHE") == "0" for i in rdb), 1)

    def test_the_build_without_the_native_jit_runs_the_plain_conformance_on_its_own_tree(self):
        # G5 W1: robigo-rt without its `jit` feature, built, its tree written
        # by its binary, then the conformance in no mode, all in that build
        # (every command --no-default-features), all in feature-builds, last:
        # every step before it runs a build with the native JIT
        steps = rt.steps(["robigo-rt", "robigo-rtapi"])
        titles = [t for t, _, _ in steps]
        mine = [i for i, t in enumerate(titles) if rt.NO_JIT in t]
        self.assertEqual(len(mine), 3)
        build, tree, conf = (steps[i] for i in mine)
        self.assertEqual(mine, list(range(mine[0], mine[0] + 3)))
        self.assertIn("--no-run", build[2])
        self.assertEqual(tree[2], ["scripts/rt-home-db.sh", "--robigo-rt", rt.rt_binary()])
        for _, env, cmd in (build, conf):
            self.assertIn("--no-default-features", cmd)
            self.assertEqual(cmd[cmd.index("--test") + 1], "conformance")
        self.assertEqual(build[2][:build[2].index("--no-run")], conf[2][:conf[2].index("--")])
        self.assertEqual({k for k in conf[1] if k not in ("ROBIGO_CONF_JOBS", "ROBIGO_CONF_TIMEOUTS")}, set())
        self.assertEqual(conf[2][conf[2].index("--"):], ["--", "--exact", rt.CONFORMANCE, "--nocapture"])
        self.assertEqual({rt.shard_of(titles[i]) for i in mine}, {"no-jit"})
        self.assertEqual(mine[-1], len(steps) - 1)

    def test_every_crate_test_step_builds_what_the_first_built(self):
        # cargo turns a selected crate's dev-dependency features on, so a
        # step over fewer crates (no --features of its own) rebuilds what
        # the crates' first step built: the MATERIALIZE step did, for 6 minutes
        crates = ["robigo-heap", "robigo-rt", "robigo-rtcore"]
        pkgs = [x for c in crates for x in ("-p", c)]
        for title, _, cmd in rt.steps(crates):
            if cmd[:2] == ["cargo", "test"] and "--features" not in cmd and "--test" not in cmd:
                self.assertEqual([x for x in cmd if x == "-p" or x.startswith("robigo")], pkgs, title)

    def budgets(self):
        import math
        import re
        with open(os.path.join(HERE, "..", ".github", "workflows", "ci.yml")) as f:
            yml = f.read()
        timeouts = {}
        for job in re.split(r"\n(?=  [a-z0-9-]+:\n)", yml):
            m = re.search(r"rt-ci\.py --shard ([a-z-]+)", job)
            if m:
                self.assertNotIn(m.group(1), timeouts, f"two jobs run shard {m.group(1)}")
                timeouts[m.group(1)] = int(re.search(r"timeout-minutes: (\d+)", job).group(1))
        return math, timeouts

    def test_each_shard_has_a_budget_its_timeout_doubles(self):
        # the three relations; the numbers are the measurements'
        math, timeouts = self.budgets()
        self.assertEqual(sorted(rt.BUDGETS), sorted(rt.SHARDS))
        self.assertEqual(sorted(timeouts), sorted(rt.SHARDS), "each shard has one CI job")
        for shard, (budget, measured, where) in rt.BUDGETS.items():
            self.assertEqual(budget, math.ceil(measured * 1.2), f"{shard}: the measured time plus 20%, rounded up")
            self.assertEqual(timeouts[shard], max(2 * budget, rt.TIMEOUT_FLOOR),
                             f"{shard}: its job's timeout is twice its budget, at least the floor")
            self.assertRegex(where, r"^20\d\d-\d\d-\d\d", f"{shard}: when it was measured")
        self.assertEqual(rt.WARN_AT, 0.9)

    def test_the_timing_table_warns_at_90_percent_of_the_budget(self):
        budget = rt.BUDGETS["modes"][0]
        below = budget * 0.9 * 60 - 6
        at = budget * 0.9 * 60 + 6
        self.assertIsNone(rt.budget_warning("modes", below / 60))
        self.assertNotIn("::warning::", rt.timings_report([("release tests", below, True)], "modes"))
        report = rt.timings_report([("release tests", at, True)], "modes")
        self.assertIn("::warning::rt: shard modes took", report)
        self.assertIn(f"{rt.timeout_of(budget)}-minute timeout", report)
        # a plain run (or unbudgeted --full-torture nightly) has no budget
        self.assertNotIn("budget", rt.timings_report([("release tests", at * 3, True)]))
        self.assertNotIn("budget", rt.timings_report([("release tests", at * 3, True)], "modes", budgeted=False))

    def test_the_case_times_report_lists_the_cases_over_half_their_limit(self):
        import tempfile
        path = os.path.join(tempfile.mkdtemp(), "t.tsv")
        with open(path, "w") as f:
            f.write("# secs\tlimit\tstatus\tcase\n"
                    "503.0\t600\tpass\ttests/rt/jit/serialize-write.R\n"
                    "301.0\t600\tfail\ttests/rt/a.R\n"
                    "300.0\t600\tpass\ttests/rt/half.R\n"
                    "11.0\t20\tpass\ttests/rt/b.R\n"
                    "0.4\t20\tpass\ttests/rt/c.R\n")
        self.assertEqual([r[3] for r in rt.slow_cases(path)],
                         ["tests/rt/jit/serialize-write.R", "tests/rt/a.R", "tests/rt/b.R"])
        report = rt.slow_cases_report("conformance under x", path)
        self.assertIn("3 case(s) over 50% of their limit", report)
        self.assertIn("  503.0 s of  600 s  pass  tests/rt/jit/serialize-write.R", report)
        self.assertIn("no case over", rt.slow_cases_report("y", os.path.join(os.path.dirname(path), "none.tsv")))

    def test_the_case_times_report_lists_a_case_with_an_allowance_under_half_of_it(self):
        # a case given longer than the step's limit shows its time against
        # its allowance even when it is under half of it; without the step's
        # limit, the report is the over-half one alone
        import tempfile
        path = os.path.join(tempfile.mkdtemp(), "t.tsv")
        with open(path, "w") as f:
            f.write("# secs\tlimit\tstatus\tcase\n"
                    "332.9\t780\tpass\ttests/r/conditions/c-stack-overflow.R\n"
                    "200.0\t600\tpass\ttests/rt/a.R\n")
        report = rt.slow_cases_report("conformance under gctorture (E3)", path, 600)
        self.assertIn("no case over 50% of its limit", report)
        self.assertIn("the cases with an allowance above the step's 600 s:", report)
        self.assertIn("  332.9 s of  780 s  pass  tests/r/conditions/c-stack-overflow.R", report)
        self.assertNotIn("tests/rt/a.R", report)
        self.assertNotIn("c-stack-overflow", rt.slow_cases_report("x", path))
        # over half of its allowance: listed once, with the over-half cases
        with open(path, "a") as f:
            f.write("700.0\t780\tpass\ttests/r/b.R\n")
        report = rt.slow_cases_report("x", path, 600)
        self.assertEqual(report.count("tests/r/b.R"), 1)
        self.assertIn("1 case(s) over 50%", report)
        self.assertEqual(rt.step_timeout({"ROBIGO_CONF_TIMEOUT": "600"}), 600)
        self.assertEqual(rt.step_timeout({}), 20)

    def test_every_conformance_step_writes_its_case_times_and_lists_them_even_when_it_fails(self):
        # the runner's ROBIGO_CONF_TIMES_REPORT, a file per step, for every
        # conformance step rt-ci runs (the shards', the nightly's): not for
        # a step that runs no conformance
        from unittest import mock
        import contextlib, io, tempfile
        seen = []

        def fake(cmd, cwd, env):
            seen.append(env.get("ROBIGO_CONF_TIMES_REPORT"))
            if env.get("ROBIGO_CONF_TIMES_REPORT"):
                with open(env["ROBIGO_CONF_TIMES_REPORT"], "w") as f:
                    f.write("# secs\tlimit\tstatus\tcase\n700.0\t600\tfail\ttests/rt/x.R\n")
            return mock.Mock(returncode=0 if len(seen) == 1 else 1)
        plan = [("crates' tests", {}, ["cargo", "test", "--", "--skip", rt.CONFORMANCE]),
                ("conformance under gctorture (E3)", {}, rt.conformance_command())]
        out = io.StringIO()
        with mock.patch.object(rt, "TIMES_DIR", tempfile.mkdtemp()), mock.patch.object(rt.subprocess, "run", fake), \
                contextlib.redirect_stdout(out):
            self.assertEqual(rt.run_steps(plan, []), 1)
        self.assertIsNone(seen[0])
        self.assertTrue(seen[1] and seen[1].endswith("01-conformance-under-gctorture-E3.tsv"), seen)
        # two titles that differ only in punctuation have one slug, so the
        # step's index is what keeps their files apart
        self.assertEqual(rt.times_file(3, "conformance under X=1"), rt.times_file(3, "conformance under X-1"))
        self.assertNotEqual(rt.times_file(3, "conformance under X=1"), rt.times_file(4, "conformance under X-1"))
        self.assertIn("1 case(s) over 50% of their limit", out.getvalue())
        self.assertIn("tests/rt/x.R", out.getvalue())
        # the nightly's full-move step is a conformance step like the others
        # (its last: the tree and the build come first)
        self.assertTrue(rt.CONFORMANCE in rt.full_move_steps()[-1][2] and "--exact" in rt.full_move_steps()[-1][2])

    def test_the_free_space_floor_measures_a_path_that_does_not_exist_yet_at_its_ancestor(self):
        # cargo's target directory does not exist on a fresh checkout (CI's
        # first build): its volume is measured at the nearest ancestor
        from unittest import mock
        import collections, contextlib, io, tempfile
        base = tempfile.mkdtemp()
        missing = os.path.join(base, "target")
        deeper = os.path.join(base, "no", "such", "target")
        self.assertEqual(rt.existing_ancestor(missing), base)
        self.assertEqual(rt.existing_ancestor(deeper), base)
        self.assertIsNone(rt.free_space_problem([missing, deeper], 0.0))
        usage = collections.namedtuple("usage", "total used free")
        seen = []

        def du(p):
            seen.append(p)
            return usage(100e9, 97e9, 3e9)
        with mock.patch("shutil.disk_usage", du):
            self.assertIn("3.0 GB free on the volume of " + deeper, rt.free_space_problem([deeper], 8))
        self.assertEqual(seen, [base])
        # a measurement that fails is a warning, never a crash
        # (on stdout: Actions annotates only workflow commands there)
        out = io.StringIO()
        with mock.patch("shutil.disk_usage", side_effect=PermissionError("denied")), contextlib.redirect_stdout(out):
            self.assertIsNone(rt.free_space_problem([missing], 8))
        self.assertIn("::warning::rt-ci: cannot tell the free space", out.getvalue())
        # and so is a path with no existing ancestor
        out = io.StringIO()
        with mock.patch.object(rt, "existing_ancestor", return_value=None), contextlib.redirect_stdout(out):
            self.assertIsNone(rt.free_space_problem(["/nowhere"], 8))
        self.assertIn("cannot tell", out.getvalue())

    def test_a_run_stops_at_its_start_below_the_free_space_floor(self):
        from unittest import mock
        import collections, contextlib, io
        usage = collections.namedtuple("usage", "total used free")
        # main's metadata mocked: no `cargo metadata` run, whatever the workspace
        hermetic = contextlib.ExitStack()
        hermetic.enter_context(mock.patch.object(rt, "metadata", return_value={"target_directory": "/x"}))
        hermetic.enter_context(mock.patch.object(rt, "rt_crates", return_value=["robigo-rt"]))
        hermetic.enter_context(mock.patch.object(rt, "steps", return_value=[]))
        with hermetic, mock.patch("shutil.disk_usage", return_value=usage(100e9, 95e9, 5e9)):
            self.assertIn("5.0 GB free", rt.free_space_problem(["/x"], 8))
            self.assertIsNone(rt.free_space_problem(["/x"], 4))
            for value, said in (("8", "free space first"), ("8GB", "is not a number of GB")):
                out = io.StringIO()
                with mock.patch.object(rt, "run_steps") as run, contextlib.redirect_stdout(out), \
                        mock.patch.dict(os.environ, {"RT_CI_MIN_FREE_GB": value}):
                    self.assertEqual(rt.main([]), 2, value)
                run.assert_not_called()
                self.assertIn("::error::", out.getvalue())
                self.assertIn(said, out.getvalue())
            # RT_CI_MIN_FREE_GB=0 turns the check off
            with mock.patch.object(rt, "run_steps", return_value=0) as run, contextlib.redirect_stdout(io.StringIO()), \
                    mock.patch.dict(os.environ, {"RT_CI_MIN_FREE_GB": "0"}):
                self.assertEqual(rt.main([]), 0)
            run.assert_called_once()

    def test_a_local_run_shares_the_machine_wide_slot_pool(self):
        import tempfile
        d = tempfile.mkdtemp()
        import shutil
        self.addCleanup(shutil.rmtree, d, ignore_errors=True)
        # (the fallback under a directory of the test's own, not /tmp's)
        from unittest import mock
        fallback = mock.patch.object(rt.conf_slots, "FALLBACK_ROOT", os.path.join(d, "tmp"))
        fallback.start()
        self.addCleanup(fallback.stop)
        os.makedirs(os.path.join(d, "tmp"))
        mine = os.path.join(d, "tmp", f"robigo-conf-slots-{os.getuid()}")
        self.assertEqual(rt.conf_slots_dir({"XDG_RUNTIME_DIR": d}), os.path.join(d, "robigo-conf-slots"))
        self.assertEqual(rt.conf_slots_dir({}), mine)
        self.assertEqual(rt.conf_slots_dir({"TMPDIR": d}), mine)
        self.assertEqual(rt.conf_slots_dir({"XDG_RUNTIME_DIR": os.path.join(d, "missing")}), mine)
        # the same directory for every checkout's run: the pool is the user's
        self.assertEqual(rt.conf_slots_dir({"XDG_RUNTIME_DIR": d}), rt.conf_slots_dir({"XDG_RUNTIME_DIR": d}))
        # CI has none; the caller's own setting (empty: none) wins
        self.assertIsNone(rt.conf_slots_dir({"GITHUB_ACTIONS": "true", "XDG_RUNTIME_DIR": d}))
        self.assertIsNone(rt.conf_slots_dir({"ROBIGO_CONF_SLOTS_DIR": ""}))
        self.assertIsNone(rt.conf_slots_dir({"ROBIGO_CONF_SLOTS_DIR": "/x"}))
        # an existing pool that others could write in is not used
        import contextlib, io
        os.chmod(os.path.join(d, "robigo-conf-slots"), 0o777)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertIsNone(rt.conf_slots_dir({"XDG_RUNTIME_DIR": d}))
        self.assertIn("not a private directory", out.getvalue())
        # a regular file where the pool would be: refused with its mode, too
        f = os.path.join(d, "f")
        os.makedirs(f)
        open(os.path.join(f, "robigo-conf-slots"), "w").close()
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertIsNone(rt.conf_slots_dir({"XDG_RUNTIME_DIR": f}))
        self.assertIn("not a private directory", out.getvalue())

    def test_the_crates_tests_take_their_threads_from_the_slot_pool(self):
        import contextlib, fcntl, io, shutil, subprocess, tempfile
        from unittest import mock
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d, ignore_errors=True)
        os.chmod(d, 0o700)
        crate = ["cargo", "test", "--profile", "quick", "--locked", "-p", "x", "--", "--skip", rt.CONFORMANCE]
        seen = []

        def fake_run(cmd, cwd=None, env=None):
            # the slots a step holds while it runs, as another run sees them
            busy = 0
            for i in range(8):
                with open(os.path.join(d, f"slot-{i}"), "a") as f:
                    try:
                        fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    except BlockingIOError:
                        busy += 1
            seen.append((cmd, env.get("ROBIGO_CONF_SLOTS_DIR"), busy))
            return subprocess.CompletedProcess(cmd, 0)

        def run(cmd, env):
            seen.clear()
            with mock.patch.object(rt.subprocess, "run", fake_run), contextlib.redirect_stdout(io.StringIO()), \
                    mock.patch.dict(os.environ, env, clear=False):
                self.assertEqual(rt.run_steps([("step", {}, cmd)], []), 0)
            return seen[0]

        pool = {"ROBIGO_CONF_SLOTS_DIR": d, "ROBIGO_CONF_SLOTS": "8"}
        # a quiet pool: every slot, as many threads; its tests get no pool
        self.assertEqual(run(crate, pool), ([*crate, "--test-threads=8"], "", 8))
        # another run holds one slot: the step takes the other seven
        other = open(os.path.join(d, "slot-1"), "a")
        fcntl.flock(other, fcntl.LOCK_EX)
        self.assertEqual(run(crate, pool), ([*crate, "--test-threads=7"], "", 8))
        other.close()
        # a busy pool: one slot free, still CRATE_TEST_MIN_THREADS threads,
        # without waiting for more slots
        self.assertEqual(rt.CRATE_TEST_MIN_THREADS, 4)
        others = [open(os.path.join(d, f"slot-{i}"), "a") for i in range(7)]
        for f in others:
            fcntl.flock(f, fcntl.LOCK_EX)
        self.assertEqual(run(crate, pool), ([*crate, "--test-threads=4"], "", 8))
        for f in others:
            f.close()
        # no pool (CI, or the caller's empty one): the command as it was
        self.assertEqual(run(crate, {"ROBIGO_CONF_SLOTS_DIR": ""}), (crate, "", 0))
        # the conformance steps take a slot per case in the runner, and a
        # build runs no test: neither changes
        conf = rt.conformance_command()
        self.assertEqual(run(conf, pool), (conf, d, 0))
        build = ["cargo", "test", "--release", "--locked", "--no-run"]
        self.assertEqual(run(build, pool), (build, d, 0))

    def test_a_take_that_fails_fails_the_step_cleanly(self):
        # Pool.take checks the directory again on every take: its PoolError
        # is the step's ::error::, with the group closed and the step's line
        import contextlib, io, shutil, tempfile
        from unittest import mock
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d, ignore_errors=True)
        os.chmod(d, 0o700)
        crate = ["cargo", "test", "-p", "x", "--", "--skip", rt.CONFORMANCE]
        done, out = [], io.StringIO()
        def fail(*a, **k):
            raise rt.conf_slots.PoolError("ROBIGO_CONF_SLOTS_DIR gone")
        with mock.patch.object(rt.conf_slots.Pool, "take", fail), \
                mock.patch.object(rt.subprocess, "run") as run, contextlib.redirect_stdout(out), \
                mock.patch.dict(os.environ, {"ROBIGO_CONF_SLOTS_DIR": d, "ROBIGO_CONF_SLOTS": "2"}):
            self.assertEqual(rt.run_steps([("step", {}, crate)], done), 2)
        run.assert_not_called()
        self.assertIn("::error::rt: step: ROBIGO_CONF_SLOTS_DIR gone", out.getvalue())
        self.assertIn("::endgroup::", out.getvalue())
        self.assertEqual(done, [("step", 0.0, False)])

    def test_every_crate_test_step_is_one_the_pool_bounds(self):
        # every cargo test step that runs tests other than the conformance
        # has a `--` for the thread count to follow (a step with none would
        # run unbounded beside other runs)
        crates = ["robigo-rt", "robigo-rtapi", "robigo-rtcore"]
        for shard in rt.SHARDS:
            for title, _env, cmd in rt.shard_steps(crates, shard):
                if cmd[:2] == ["cargo", "test"] and "--no-run" not in cmd \
                        and not (rt.CONFORMANCE in cmd and "--exact" in cmd):
                    self.assertTrue(rt.crate_test_threads(cmd), f"{shard}: {title}: {cmd}")

    def test_the_torture_steps_torture_the_cases_and_one_step_the_start(self):
        # every conformance step under a torture mode holds it through the
        # start (ROBIGO_TORTURE_AFTER_START=1); the start keeps one step
        # under the moving collector and gctorture from the creation
        crates = ["robigo-rt", "robigo-rtapi", "robigo-rtcore"]
        plans = rt.steps(crates) + rt.full_move_steps() + rt.freeze_check_steps() + rt.boot_move_steps()
        torture = ("ROBIGO_GCTORTURE", "ROBIGO_GC_MOVE", "ROBIGO_RETRY_TORTURE")
        seen = 0
        for title, env, cmd in plans:
            if rt.CONFORMANCE in cmd and "--exact" in cmd and any(k in env for k in torture):
                seen += 1
                self.assertEqual(env.get("ROBIGO_TORTURE_AFTER_START"), "1", title)
                if env.get("ROBIGO_GC_MOVE", "0") not in ("", "0"):
                    # (named either way, and never with the freeze's check,
                    # which the heap refuses under a mover)
                    self.assertIn(env.get("ROBIGO_GC_FREEZE"), ("0", "1"), title)
                    self.assertEqual(env.get("ROBIGO_GC_FREEZE_CHECK", "0"), "0", title)
        self.assertGreaterEqual(seen, 6)
        starts = [(t, e, c) for t, e, c in rt.steps(crates) if t.startswith("the start tortured")]
        self.assertEqual(sorted(e["ROBIGO_RT_BOOT"] for _t, e, _c in starts), ["rdb"])
        for title, env, cmd in starts:
            self.assertEqual(env["ROBIGO_TORTURE_AFTER_START"], "0", title)
            self.assertEqual((env["R_GCTORTURE"], env["R_GCTORTURE_WAIT"], env["ROBIGO_GCTORTURE"], env["ROBIGO_GC_MOVE"]),
                             ("1", "1", "1", "1"), title)
            # (the freeze is off under any move mode; said, as every GC_MOVE step says it)
            self.assertEqual(env["ROBIGO_GC_FREEZE"], "0", title)
            self.assertEqual(cmd[0], rt.rt_binary())
        # the rdb one after base's database tree is written
        titles = [t for t, _e, _c in rt.steps(crates)]
        tree = next(i for i, t in enumerate(titles) if t.startswith("base's database tree"))
        self.assertGreater(titles.index(next(t for t, e, _c in starts if e["ROBIGO_RT_BOOT"] == "rdb")), tree)

    def test_each_shards_crate_tests_are_built_in_a_step_of_their_own(self):
        # a crate-test step's time is its tests' alone: its build (the same
        # command with --no-run, the same RUSTFLAGS and target) comes first,
        # once per build, and a plan's own build is not made twice
        crates = ["robigo-rt", "robigo-rtapi", "robigo-rtcore"]
        plans = {shard: rt.shard_steps(crates, shard) for shard in rt.SHARDS}
        plans["local"] = rt.builds_first(rt.steps(crates))
        for name, plan in plans.items():
            built = []
            for title, env, cmd in plan:
                if cmd[:2] == ["cargo", "test"] and "--no-run" in cmd:
                    built.append((cmd[:cmd.index("--no-run")], {k: env.get(k) for k in rt.BUILD_ENV}))
                elif rt.crate_test_threads(cmd):
                    want = (cmd[:cmd.index("--")], {k: env.get(k) for k in rt.BUILD_ENV})
                    self.assertIn(want, built, f"{name}: {title}")
            self.assertEqual(len(built), len({repr(b) for b in built}), f"{name}: a build made twice")
            self.assertEqual(rt.builds_first(plan), plan, name)
        # a matching build that comes only after the run moves ahead of it
        crate = ["cargo", "test", "-p", "x", "--", "--skip", rt.CONFORMANCE]
        late = rt.builds_first([("run", {}, crate), ("late build", {}, ["cargo", "test", "-p", "x", "--no-run"])])
        self.assertEqual([t for t, _e, _c in late], ["late build", "run"])
        da = [t for t, _e, _c in plans["debug-assertions-crates"]]
        self.assertIn("the crates' tests with debug assertions (-C debug-assertions=on, quick profile): "
                      "its tests built (--no-run)", da)
        self.assertEqual(sum("built" in t for t, _e, c in plans["release-crate-tests"] if "--no-run" in c), 1)

    def test_the_end_to_end_crosscheck_test_clears_every_modes_variables(self):
        # robigo-rtapi's a_lost_crosscheck_record_fails_the_run runs a case
        # as the plain binary does, inside whatever crate-test step runs it:
        # each variable such a step sets is in tests/common/db_tree.rs's
        # MODE_VARS (which boot_db.rs's and lazyload.rs's spawns drop too)
        # or conformance.rs's CASE_VARS, or is one that does not change the
        # case (the runner's own, the crosscheck's, the tree's)
        import re
        tests = HERE.parent / "crates" / "robigo-rtapi" / "tests"
        cleared = set()
        for f, const in (("common/db_tree.rs", "MODE_VARS"), ("conformance.rs", "CASE_VARS")):
            block = re.search(rf"const {const}: &\[&str\] = &\[(.*?)\];", (tests / f).read_text(), re.S)
            self.assertIsNotNone(block, f"{f}: no {const}")
            cleared |= set(re.findall(r'"([A-Z_0-9]+)"', block.group(1)))
            if const == "CASE_VARS":
                # (a case's own, not a mode: a new mode belongs in MODE_VARS,
                # which boot_db.rs and lazyload.rs drop too, so this list
                # does not grow without this test)
                self.assertEqual(set(re.findall(r'"([A-Z_0-9]+)"', block.group(1))),
                                 {"ROBIGO_RT_BOOT", "R_VSIZE", "R_MAX_VSIZE"}, f)
        harmless = {"ROBIGO_RT_HOME_DB", "ROBIGO_TRANSLATION_CACHE", "RUSTFLAGS", "CARGO_TARGET_DIR"}
        crates = ["robigo-rt", "robigo-rtapi", "robigo-rtcore"]
        for shard in rt.SHARDS:
            for title, env, cmd in rt.shard_steps(crates, shard):
                if rt.crate_test_threads(cmd):
                    for k in env:
                        if k.startswith("ROBIGO_CONF_") or k.startswith("ROBIGO_BC_CROSSCHECK") or k in harmless:
                            continue
                        self.assertIn(k, cleared, f"{shard}: {title}: {k} is in neither MODE_VARS nor CASE_VARS")

    def test_the_spawns_that_are_not_the_modes_subject_drop_the_one_list(self):
        # one list of the modes (db_tree::MODE_VARS): boot_db.rs's and
        # lazyload.rs's spawns drop it through without_modes, and keep no
        # hand-written copy that could miss the next mode
        import re
        tests = HERE.parent / "crates" / "robigo-rtapi" / "tests"
        block = re.search(r"const MODE_VARS: &\[&str\] = &\[(.*?)\];", (tests / "common" / "db_tree.rs").read_text(), re.S)
        modes = set(re.findall(r'"([A-Z_0-9]+)"', block.group(1)))
        for f in ("boot_db.rs", "lazyload.rs"):
            src = (tests / f).read_text()
            self.assertIn("db_tree::without_modes(", src, f)
            copies = sorted(modes & set(re.findall(r'env_remove\("([A-Z_0-9]+)"\)', src)))
            self.assertEqual(copies, [], f"{f}: removes modes by hand (db_tree::without_modes drops them)")

    def test_known_features_match_the_runner(self):
        # KNOWN mirrors robigo-conformance's KNOWN_FEATURES
        conf = (HERE.parent / "crates" / "robigo-conformance" / "src" / "lib.rs").read_text()
        block = re.search(r"pub const KNOWN_FEATURES: &\[&str\] = &\[(.*?)\];", conf, re.S)
        self.assertIsNotNone(block, "robigo-conformance: missing KNOWN_FEATURES")
        self.assertEqual(set(re.findall(r'"([a-z0-9_-]+)"', block.group(1))), self.KNOWN)

    def test_a_withheld_feature_is_not_kept(self):
        self.assertIn("glibc-locpath", self.kept_features({}))
        kept = self.kept_features({"ROBIGO_CONF_WITHHOLD": "glibc-locpath, volume"})
        self.assertNotIn("glibc-locpath", kept)
        self.assertNotIn("volume", kept)
        with self.assertRaises(ValueError):
            self.kept_features({"ROBIGO_CONF_WITHHOLD": "glibc-locale"})

    def test_startup_vars_match_between_conformance_and_recorder(self):
        # #1106: robigo-conformance::STARTUP_VARS and scripts/regen-expected.sh's
        # STARTUP_VARS stay identical, and cover every entry of db_tree::USER_VARS.
        import re
        conf = (HERE.parent / "crates" / "robigo-conformance" / "src" / "lib.rs").read_text()
        conf_block = re.search(r"pub const STARTUP_VARS: &\[&str\] = &\[(.*?)\];", conf, re.S)
        self.assertIsNotNone(conf_block, "robigo-conformance: missing STARTUP_VARS")
        conf_vars = re.findall(r'"([A-Z_0-9]+)"', conf_block.group(1))
        self.assertTrue(conf_vars, "robigo-conformance: empty STARTUP_VARS")

        regen = (HERE / "regen-expected.sh").read_text()
        regen_block = re.search(r"STARTUP_VARS=\((.*?)\)", regen, re.S)
        self.assertIsNotNone(regen_block, "regen-expected.sh: missing STARTUP_VARS")
        regen_vars = re.findall(r"[A-Z_][A-Z_0-9]+", regen_block.group(1))
        self.assertEqual(conf_vars, regen_vars, "STARTUP_VARS drifted between robigo-conformance and regen-expected.sh")

        db_tree = (HERE.parent / "crates" / "robigo-rtapi" / "tests" / "common" / "db_tree.rs").read_text()
        user_block = re.search(r"pub const USER_VARS: &\[&str\] = &\[(.*?)\];", db_tree, re.S)
        self.assertIsNotNone(user_block, "db_tree.rs: missing USER_VARS")
        user_vars = set(re.findall(r'"([A-Z_0-9]+)"', user_block.group(1)))
        missing = sorted(user_vars - set(conf_vars))
        self.assertEqual(missing, [], f"USER_VARS missing from STARTUP_VARS: {missing}")

    def test_every_step_that_can_boot_rdb_has_its_binarys_tree_before_it(self):
        # base's database tree is written by one binary (rt-home-db.sh's
        # stamp names it); a step that runs the release binary with no boot
        # set (rdb once it is the default) or ROBIGO_RT_BOOT=rdb needs the
        # tree that same build wrote, earlier in its own plan, under either
        # default. Walked in order: a release build replaces the binary (in
        # its target), a tree step records the binary it saw
        crates = ["robigo-rt", "robigo-rtapi", "robigo-rtcore"]
        plans = {shard: rt.shard_steps(crates, shard) for shard in rt.SHARDS}
        plans["local"] = rt.builds_first(rt.steps(crates))
        plans["full-move"] = rt.full_move_steps()
        plans["freeze-check"] = rt.freeze_check_steps()
        binary_scripts = ("scripts/rt-stress.sh", "scripts/rt-overshoot.py", "scripts/rt-fail-alloc.py",
                          "scripts/rt-tcache-mutate.py", "scripts/rt-bc-mutate.py")

        def build_of(cmd):
            # (a release cargo command's build: its features, or plain)
            return cmd[cmd.index("--features") + 1] if "--features" in cmd else "plain"

        checked = 0
        for name, plan in plans.items():
            binary, tree = {}, {}
            for title, env, cmd in plan:
                target = env.get("CARGO_TARGET_DIR", "")
                # (any release cargo test of robigo-rtapi builds the binary and
                # may run it: the conformance, boot_db, the crates' tests that
                # spawn it, a --no-run build)
                release = cmd[:2] == ["cargo", "test"] and "--release" in cmd and "robigo-rtapi" in cmd
                if release:
                    binary[target] = build_of(cmd)
                if cmd[:1] == ["scripts/rt-home-db.sh"]:
                    # the tree is the named binary's: the release one of this target
                    exe = cmd[cmd.index("--robigo-rt") + 1]
                    self.assertEqual(exe, rt.rt_binary(target or None), f"{name}: {title}: another binary")
                    tree[target] = binary.get(target)
                    continue
                # (or the binary run outright: the start-torture steps)
                runs = (release and "--no-run" not in cmd or any(x in cmd for x in binary_scripts)
                        or cmd[:1] == [rt.rt_binary(target or None)])
                # (unset or empty is rdb, the default)
                if not runs or env.get("ROBIGO_RT_BOOT", "rdb") not in ("", "rdb"):
                    continue
                checked += 1
                self.assertIsNotNone(tree.get(target), f"{name}: {title}: no tree before it")
                self.assertEqual(tree[target], binary.get(target),
                                 f"{name}: {title}: the tree was written by another build")
        self.assertGreater(checked, 20)

    def test_the_overshoot_programs_run_the_default_boot(self):
        # E4 runs every program under the default boot, pinned: run() sets
        # ROBIGO_RT_BOOT=rdb whatever the caller exported
        import tempfile
        from unittest import mock
        spec = importlib.util.spec_from_file_location("rt_overshoot", HERE / "rt-overshoot.py")
        ov = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(ov)
        with tempfile.TemporaryDirectory() as tmp:
            names = [n for n, _p in ov.programs(tmp)]
        seen = {}

        def fake(cmd, env, **_kw):
            seen[cmd[1]] = env.get("ROBIGO_RT_BOOT")
            return mock.Mock(returncode=0, stderr=b"")
        with mock.patch.dict(os.environ, {"ROBIGO_RT_BOOT": "stage0"}), mock.patch.object(ov.subprocess, "run", side_effect=fake):
            for name in names[:3]:
                ov.run("/bin/robigo-rt", name, name, "eval", "/libs")
        self.assertEqual(seen, {name: "rdb" for name in names[:3]})

    # Every file that runs a robigo-rt binary, and how that binary gets base's
    # database tree written by itself (a binary naming no boot boots rdb once
    # it is the default). A file that starts running one fails the test below
    # until it is listed here with its way.
    TREE_CALLERS = {
        "scripts/rt-ci.py": "its plans: each binary's tree before its steps (the walk test above)",
        "scripts/builtin-diff.py": "run/show/ci: rt_trees.ensure builds the tree for the plain robigo-rt "
                                   "binary; the planted quick binary boots that tree; both with ROBIGO_TRANSLATION_CACHE=0",
        "scripts/corpus.py": "rt_trees.ensure in robigo_path / robigo_rt_path; CI unpacks dist/rt-trees.tar",
        "scripts/cran-gate.py": "CI unpacks dist/rt-trees.tar; --rt calls corpus.robigo_rt_path; local runs use .robigo/rt-home-db",
        "scripts/pkglib.py": "robigo CMD INSTALL and loads; package-suite.py hands it the CI artifact's rt-trees.tar, or ROBIGO_RT_CHECKOUT's .robigo/rt-home-db",
        "scripts/wall13.py": "rt_trees.ensure before the first run (local only)",
        "scripts/rt-build-gaps.py": "rt_trees.ensure before its probes (local only)",
        "scripts/rt-startup.py": "make_trees / --pack-trees / --trees-from: perf's rows and starts boot its trees",
        "scripts/perf.py": "rt-startup's trees (rt-starts --trees, rt-bars' make_trees)",
        "scripts/idiom-vs-r.py": "rt-bars hands each binary its own trees home by --robigo-env "
                                 "ROBIGO_RT_CHECKOUT (perf.rt_env); by hand, the binary boots the checkout's "
                                 ".robigo/rt-home-db (scripts/rt-home-db.sh)",
        "scripts/rt_trees.py": "is the way",
        "scripts/rt-home-db.sh": "writes the tree (boots stage0 itself)",
        "scripts/rt-test-tree.sh": "writes a test binary's own tree (rt-home-db.sh into .robigo/test-trees/<key>, "
                                   "never the checkout's): tests/common/db_tree.rs and CI's test job",
        "scripts/rt-base-build.sh": "names its boot (ROBIGO_RT_BOOT=stage0)",
        "scripts/rt-rdb-compare.sh": "reads trees, runs no binary at a default boot",
        "scripts/pgo-build.sh": "L's flip branch makes its training run's tree",
        "scripts/rt-stress.sh": "rt-ci's step after the tree; by hand, the checkout's tree",
        "scripts/rt-overshoot.py": "rt-ci's step after the tree; by hand, the checkout's tree",
        "scripts/rt-fail-alloc.py": "rt-ci's step after the tree; by hand, the checkout's tree",
        "scripts/rt-tcache-mutate.py": "rt-ci's step after the tree; by hand, the checkout's tree",
        "scripts/rt-bc-mutate.py": "rt-ci's step after the tree; by hand, the checkout's tree (--checkout)",
        "scripts/rt-cmp-dispatch.py": "rt_trees.ensure before its compile of every closure (rt-ci's step "
                                       "after the tree)",
        "scripts/rt-jit-sweep.py": "rt_trees.ensure before its runs (rt-ci's step after the tree)",
        "scripts/rt-srcref-tcache.sh": "writes its own tree with the binary it is given (R_KEEP_PKG_SOURCE=yes "
                                       "scripts/rt-home-db.sh --robigo-rt BIN) and boots it at ROBIGO_RT_BOOT=rdb "
                                       "through the install layout",
        ".github/workflows/ci.yml": "rt-ci's shards; perf-rt boots --trees dist/rt-trees.tar",
        ".github/workflows/nightly.yml": "rt-aarch64-corpora packs dist/rt-trees.tar (rt-startup.py --pack-trees) for "
                                         "its release robigo binary before running all 7 corpora in both tiers",
        ".github/workflows/platforms.yml": "suite full: rt-ci's plans (their trees), and the corpora's binary "
                                           "boots dist/rt-trees.tar (rt-startup.py --pack-trees), as ci.yml's build",
        "scripts/dist.sh": "builds the binary's tree with scripts/rt-home-db.sh --robigo-rt BIN, or takes --tree DIR "
                           "when its stamp names BIN (CI's cran job: the unpacked dist/rt-trees.tar); stages it as "
                           "lib/robigo beside bin/robigo (the nightly calls it)",
        "scripts/windows-dist.sh": "builds the Windows relocatable archive's R_HOME tree with scripts/rt-home-db.sh "
                                   "--robigo-rt bin/robigo.exe (or takes --tree DIR) and packs it into OUT.zip",
        "scripts/windows-dist-test.py": "unpacks scripts/windows-dist.sh's release archive (which bundles lib/robigo) "
                                        "and clears ROBIGO_RT_BIN so the unpacked launchers boot their own tree",
    }

    def test_every_robigo_rt_caller_says_how_its_binary_gets_its_tree(self):
        import re
        pat = re.compile(r"--robigo-rt\b|release/robigo-rt|ROBIGO_RT_BIN|dist/robigo-rt|CARGO_BIN_EXE_robigo-rt")
        root = HERE.parent
        found = set()
        for p in list(root.glob("scripts/*.py")) + list(root.glob("scripts/*.sh")) + list(root.glob(".github/workflows/*.yml")):
            rel = str(p.relative_to(root))
            if re.match(r"scripts/test[-_]", rel):
                continue
            if pat.search(p.read_text(errors="replace")):
                found.add(rel)
        self.assertEqual(sorted(found - set(self.TREE_CALLERS)), [], "a robigo-rt caller with no tree listed")
        self.assertEqual(sorted(set(self.TREE_CALLERS) - found), [], "a listed caller that no longer runs one")

    def test_rt_trees_makes_the_tree_only_when_it_is_not_this_binarys_whole_tree(self):
        import importlib.util, shutil, subprocess, tempfile
        from unittest import mock
        spec_ = importlib.util.spec_from_file_location("rt_trees", HERE / "rt_trees.py")
        tr = importlib.util.module_from_spec(spec_)
        spec_.loader.exec_module(tr)
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d, ignore_errors=True)
        os.makedirs(os.path.join(d, "scripts"))
        for n in ("rt-home.sh", "rt-home-db.sh"):
            open(os.path.join(d, "scripts", n), "w").write(n)
        b = os.path.join(d, "robigo-rt")
        open(b, "wb").write(b"binary")
        db = os.path.join(d, ".robigo", "rt-home-db")
        files = [os.path.join(db, "library", "base", "R", "base.rdb"),
                 os.path.join(db, "library", "base", "R", "base.rdx"),
                 os.path.join(db, "library", "base", "R", "base"),
                 os.path.join(db, "library", "compiler", "R", "compiler.rdb"),
                 os.path.join(db, "library", "compiler", "R", "compiler.rdx"),
                 os.path.join(db, "library", "utils", "R", "utils.rdb"),
                 os.path.join(db, "library", "utils", "R", "utils.rdx"),
                 os.path.join(db, "library", "grDevices", "R", "grDevices.rdb"),
                 os.path.join(db, "library", "grDevices", "R", "grDevices.rdx"),
                 os.path.join(db, "library", "graphics", "R", "graphics.rdb"),
                 os.path.join(db, "library", "graphics", "R", "graphics.rdx"),
                 os.path.join(db, "library", "grid", "R", "grid.rdb"),
                 os.path.join(db, "library", "grid", "R", "grid.rdx"),
                 os.path.join(db, "library", "stats", "R", "stats.rdb"),
                 os.path.join(db, "library", "stats", "R", "stats.rdx"),
                 os.path.join(db, "library", "methods", "R", "methods.rdb"),
                 os.path.join(db, "library", "methods", "R", "methods.rdx"),
                 os.path.join(db, "library", "splines", "R", "splines.rdb"),
                 os.path.join(db, "library", "splines", "R", "splines.rdx"),
                 os.path.join(db, "library", "stats4", "R", "stats4.rdb"),
                 os.path.join(db, "library", "stats4", "R", "stats4.rdx"),
                 os.path.join(db, "library", "parallel", "R", "parallel.rdb"),
                 os.path.join(db, "library", "parallel", "R", "parallel.rdx"),
                 os.path.join(db, "library", "datasets", "data", "Rdata.rdb"),
                 os.path.join(db, "library", "datasets", "data", "Rdata.rdx"),
                 os.path.join(db, "library", "datasets", "Meta", "data.rds"),
                 os.path.join(db, "bin", "Rscript"),
                 os.path.join(d, ".robigo", "rt-home-db-cache", "base.rtc"),
                 os.path.join(d, ".robigo", "rt-home-db-cache", "compiler.rtc"),
                 os.path.join(d, ".robigo", "rt-home-db-cache", "utils.rtc"),
                 os.path.join(d, ".robigo", "rt-home-db-cache", "grDevices.rtc"),
                 os.path.join(d, ".robigo", "rt-home-db-cache", "graphics.rtc"),
                 os.path.join(d, ".robigo", "rt-home-db-cache", "grid.rtc"),
                 os.path.join(d, ".robigo", "rt-home-db-cache", "stats.rtc"),
                 os.path.join(d, ".robigo", "rt-home-db-cache", "methods.rtc"),
                 os.path.join(d, ".robigo", "rt-home-db-cache", "tools.rtc"),
                 os.path.join(d, ".robigo", "rt-home-db-cache", "splines.rtc"),
                 os.path.join(d, ".robigo", "rt-home-db-cache", "parallel.rtc"),
                 os.path.join(d, ".robigo", "rt-home-db-cache", "stats4.rtc")]
        def make_whole():
            for f in files:
                os.makedirs(os.path.dirname(f), exist_ok=True)
                open(f, "w").write("x")
            os.chmod(os.path.join(db, "bin", "Rscript"), 0o755)
            home = ["R-4.6.2-x", tr.script_hash(d, "rt-home.sh"), "natives"]
            os.makedirs(os.path.join(d, ".robigo", "rt-home"), exist_ok=True)
            open(os.path.join(d, ".robigo", "rt-home", ".rt-home"), "w").write(" ".join(home) + "\n")
            open(os.path.join(db, ".rt-home-db"), "w").write(
                " ".join(home + [tr.script_hash(d, "rt-home-db.sh"), tr.binary_hash(b)]) + "\n")
        ran = []
        def fake(cmd, **k):
            ran.append(cmd[0])
            return subprocess.CompletedProcess(cmd, 0, "", "")
        with mock.patch.object(tr.subprocess, "run", fake), mock.patch.dict(os.environ, {"ROBIGO_RT_CHECKOUT": "/else"}):
            tr.ensure(b, d)            # no tree: both scripts
            self.assertEqual(ran, ["scripts/rt-home.sh", "scripts/rt-home-db.sh"])
            # and the binary's children boot from this checkout, not an inherited one
            self.assertEqual(os.environ["ROBIGO_RT_CHECKOUT"], os.path.abspath(d))
            make_whole()
            ran.clear()
            tr.ensure(b, d)            # this binary's whole tree: nothing
            self.assertEqual(ran, [])
            open(b, "wb").write(b"another")
            tr.ensure(b, d)            # another binary's: made again
            self.assertEqual(ran, ["scripts/rt-home.sh", "scripts/rt-home-db.sh"])
            open(b, "wb").write(b"binary")
            make_whole()
            for gone in files[:5]:    # a database, an index, the loader: each sends the scripts to decide
                make_whole()
                os.remove(gone)
                ran.clear()
                tr.ensure(b, d)
                self.assertEqual(ran, ["scripts/rt-home.sh", "scripts/rt-home-db.sh"], gone)
            make_whole()
            open(os.path.join(d, "scripts", "rt-home-db.sh"), "w").write("changed")
            ran.clear()
            tr.ensure(b, d)            # the recipe changed: made again
            self.assertEqual(ran, ["scripts/rt-home.sh", "scripts/rt-home-db.sh"])
            # stale stamps and no binary: not fresh (no traceback), and the
            # scripts say what is missing (rt-home-db.sh's "no robigo-rt at")
            make_whole()
            open(os.path.join(d, "scripts", "rt-home.sh"), "w").write("changed too")
            os.remove(b)
            self.assertFalse(tr.fresh(b, d))
            ran.clear()
            tr.ensure(b, d)
            self.assertEqual(ran, ["scripts/rt-home.sh", "scripts/rt-home-db.sh"])

    def test_rt_trees_prebuilt_tree_reuses_and_validates(self):
        import tempfile
        from unittest import mock
        import rt_trees as tr
        td = tempfile.TemporaryDirectory()
        self.addCleanup(td.cleanup)
        d = td.name
        b = os.path.join(d, "wasm-robigo.sh")
        ran = []
        def fake(cmd, **k):
            ran.append(cmd[0])
            return subprocess.CompletedProcess(cmd, 0, "", "")
        with mock.patch.object(tr.subprocess, "run", fake), \
             mock.patch.dict(os.environ, {"ROBIGO_RT_PREBUILT_TREE": "1"}):
            with self.assertRaises(SystemExit) as cm:
                tr.ensure(b, d)
            self.assertIn("incomplete prebuilt database tree", str(cm.exception))
            self.assertEqual(ran, [])
            for f in tr.start_files(d):
                os.makedirs(os.path.dirname(f), exist_ok=True)
                with open(f, "w") as out:
                    out.write("x")
            tr.ensure(b, d)
            self.assertEqual(ran, [])
            self.assertEqual(os.environ["ROBIGO_RT_CHECKOUT"], os.path.abspath(d))

    def test_the_lint_job_runs_lint_job_sh_and_nothing_else(self):
        # the workflow's lint job and scripts/lint-job.sh, which delegates
        # run before pushing, are one list: the job's only command is the
        # script, and the script runs fmt, lint.sh and every test suite the
        # job ran
        import re
        yml = (HERE.parent / ".github" / "workflows" / "ci.yml").read_text()
        job = re.search(r"\n  lint:\n(.*?)\n  [a-z0-9-]+:\n", yml, re.S).group(1)
        runs = re.findall(r"^\s+run: (.*)$", job, re.M)
        self.assertEqual(runs, ["scripts/lint-job.sh"])
        self.assertNotIn("run: |", job)
        script = (HERE / "lint-job.sh").read_text()
        checks = re.search(r"CHECKS=\((.*?)\n\)", script, re.S).group(1)
        listed = re.findall(r'"([^"]+)"', checks)
        self.assertEqual(listed[:2], ["cargo fmt --check", "scripts/lint.sh"])
        # every entry after those is a script suite (a test file that
        # exists) or one of the named checks
        checks = ["python3 scripts/oracle-diff.py --check conformance-rt", "python3 scripts/publish-crates.py check"]
        suites = [c for c in listed[2:] if c not in checks]
        self.assertEqual([c for c in listed[2:] if c in checks], checks)
        for c in suites:
            self.assertRegex(c, r"^python3 scripts/test[-_][\w-]+\.py$")
            self.assertTrue((HERE.parent / c.split()[1]).exists(), c)
        self.assertTrue(os.access(HERE / "lint-job.sh", os.X_OK))
        # docs/verification.md's lint entry names every suite the script
        # runs, and no other (it went stale once: #1024's bot, round 1)
        doc = (HERE.parent / "docs" / "verification.md").read_text()
        entry = re.search(r"2\. \*\*lint:\*\*.*?script suites \((.*?)\)\.", doc, re.S).group(1)
        named = [n.strip() for n in entry.split(",")]
        self.assertEqual(sorted(named), sorted(c.split()[1].removeprefix("scripts/").removesuffix(".py")
                                               for c in suites))
        for c in checks:
            self.assertIn(f"`{c.removeprefix('python3 ')}`", doc)

    def test_lint_job_parallel_pool_reports_failures_and_respects_job_cap(self):
        # Exercise scripts/lint-job.sh's bounded parallel pool, completion-order
        # group replay, and CHECKS-order failure summary via LINT_JOB_CHECKS.
        import subprocess
        stubs_ok = "\n".join([
            "true",
            "true",
            "sleep 0.2",
            "echo fast-second",
            "echo third-ok",
        ])
        p = subprocess.run(
            ["bash", str(HERE / "lint-job.sh")],
            env={**os.environ, "LINT_JOB_CHECKS": stubs_ok, "LINT_JOB_JOBS": "2"},
            capture_output=True, text=True, check=False,
        )
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        self.assertIn("lint-job: all 5 checks passed", p.stdout)
        self.assertLess(
            p.stdout.index("::group::echo fast-second"),
            p.stdout.index("::group::sleep 0.2"),
            f"expected completion-order group replay, got:\n{p.stdout}",
        )

        # Pool saturation (LINT_JOB_JOBS=1) + CHECKS-order failure reporting.
        stubs_fail = "\n".join([
            "true",
            "true",
            "false",
            "echo middle-ok",
            "python3 -c exit(2)",
        ])
        p = subprocess.run(
            ["bash", str(HERE / "lint-job.sh")],
            env={**os.environ, "LINT_JOB_CHECKS": stubs_fail, "LINT_JOB_JOBS": "1"},
            capture_output=True, text=True, check=False,
        )
        self.assertEqual(p.returncode, 1, p.stdout + p.stderr)
        self.assertIn("middle-ok", p.stdout)
        err1 = "::error::lint-job: false failed"
        err2 = "::error::lint-job: python3 -c exit(2) failed"
        self.assertIn(err1, p.stdout)
        self.assertIn(err2, p.stdout)
        self.assertLess(p.stdout.index(err1), p.stdout.index(err2))

    def test_a_crosscheck_that_compares_fewer_than_its_floor_fails(self):
        # the rdb boot's report: a boot that stopped loading the compiler's
        # namespace compares about half as many closures, without any error
        import tempfile
        path = os.path.join(tempfile.mkdtemp(), "bc.txt")
        with open(path, "w") as f:
            f.write("same: f\n" * 3 + "expected (a loop's shape (x)): g\n" + "skipped: h\n")
        errors, counts = rt.bc_report_check(path, 4)
        self.assertEqual((errors, counts["compared"]), ([], 4))
        errors, _ = rt.bc_report_check(path, 5)
        self.assertEqual(len(errors), 1)
        self.assertIn("compared 4 closures, fewer than the 5", errors[0])
        # the rdb report's floor is set
        self.assertEqual(list(rt.BC_FLOORS), [rt.BC_REPORT_RDB])
        self.assertGreater(rt.BC_FLOORS[rt.BC_REPORT_RDB], 46000)
        self.assertGreater(rt.BC_FLOORS[rt.BC_REPORT_RDB], 151961)    # the routing's first cut (#1029)
        self.assertLessEqual(rt.BC_FLOORS[rt.BC_REPORT_RDB], 174701)   # the count since the routing

    def test_a_step_whose_report_fails_is_timed_as_failed(self):
        # the command passed, the crosscheck report did not (it compared
        # nothing: there is none), so the job fails and its time row says so
        from unittest import mock
        import tempfile
        missing = os.path.join(tempfile.mkdtemp(), "none.txt")
        done = []
        ok = mock.Mock(returncode=0)
        with mock.patch.object(rt.subprocess, "run", return_value=ok):
            r = rt.run_steps([("crosscheck", {"ROBIGO_BC_CROSSCHECK_REPORT": missing}, ["true"])], done)
        self.assertEqual(r, 1)
        self.assertEqual([(t, ok_) for t, _, ok_ in done], [("crosscheck", False)])

    def test_a_run_stops_at_its_first_failed_step_unless_told_to_keep_going(self):
        # (platforms.yml's full run measures every step on a platform where
        # several fail: --keep-going runs them all and fails with the first
        # failure's status)
        import contextlib, io
        from unittest import mock
        # (d's program does not exist: an earlier step did not build it)
        plan = [("a", {}, ["true"]), ("b", {}, ["false"]), ("c", {}, ["true"]), ("d", {}, ["missing"])]
        codes = {"true": 0, "false": 1}

        def run(cmd, **_kw):
            if cmd[0] not in codes:
                raise FileNotFoundError(2, "No such file or directory", cmd[0])
            return mock.Mock(returncode=codes[cmd[0]])

        for keep_going, status, ran in ((False, 1, ["a", "b"]), (True, 1, ["a", "b", "c", "d"])):
            done = []
            with mock.patch.object(rt.subprocess, "run", side_effect=run), \
                    contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(rt.run_steps(plan, done, keep_going), status)
            self.assertEqual([t for t, _, _ in done], ran)
            self.assertEqual([ok for _, _, ok in done], [t in ("a", "c") for t in ran])
        with mock.patch.object(rt, "run_steps", return_value=0) as run_steps, \
                mock.patch.object(rt, "metadata", return_value={**meta(pkg("robigo-rt", "crates/robigo-rt")),
                                                                "target_directory": "/nonexistent"}), \
                mock.patch.object(rt, "free_space_problem", return_value=None), \
                contextlib.redirect_stdout(io.StringIO()):
            rt.main(["--keep-going"])
            self.assertIs(run_steps.call_args.args[2], True)
            rt.main([])
            self.assertIs(run_steps.call_args.args[2], False)

    def test_the_debug_assertions_shard_builds_apart(self):
        # its own build (RUSTFLAGS) in its own target directory, never in the
        # plain run, split across release conformance (debug-assertions) and
        # quick crate tests (debug-assertions-crates)
        from unittest import mock
        with mock.patch.object(rt, "target_dir", return_value="/t/target"):
            rel_steps = rt.shard_steps(["robigo-rt"], "debug-assertions")
            crate_steps = rt.shard_steps(["robigo-rt"], "debug-assertions-crates")
        for steps in (rel_steps, crate_steps):
            self.assertEqual([t for t, _, _ in steps][0], "the R_HOME tree (scripts/rt-home.sh)")
            # every step, the R_HOME tree included (rt-home.sh builds robigo-heap
            # for cairo.so headers when Cairo is installed), builds with the flag into the shard's target
            for _, e, _ in steps:
                self.assertEqual(e["RUSTFLAGS"], "-C debug-assertions=on")
                self.assertEqual(e["CARGO_TARGET_DIR"], "/t/target-debug-assertions")
        rel_runs = [(e, c) for _, e, c in rel_steps[1:] if c[:2] == ["cargo", "test"] and "--no-run" not in c]
        self.assertEqual(len(rel_runs), 1)
        self.assertEqual(rel_runs[0][1][:4], ["cargo", "test", "--release", "--locked"])
        self.assertIn(rt.CONFORMANCE, rel_runs[0][1])
        crate_runs = [(e, c) for _, e, c in crate_steps[1:] if c[:2] == ["cargo", "test"] and "--no-run" not in c]
        self.assertEqual(len(crate_runs), 1)
        self.assertEqual(crate_runs[0][1][:5], ["cargo", "test", "--profile", "quick", "--locked"])
        self.assertNotIn("debug assertions", " ".join(t for t, _, _ in rt.steps(["robigo-rt"])))

    def test_the_freeze_off_is_tested_under_the_default_boot(self):
        # the freeze is on by default (step 2); the heap without it is the
        # conformance with it off, under the default boot
        off = [(e, c) for t, e, c in rt.steps(["robigo-rt"]) if e.get("ROBIGO_GC_FREEZE") == "0"
               and rt.CONFORMANCE in c and "ROBIGO_GCTORTURE" not in e]
        boots = sorted(e.get("ROBIGO_RT_BOOT", "rdb") for e, _ in off)
        self.assertEqual(boots, ["rdb"])
        # every step of the moving collector names the freeze: on for the
        # conformance under young:16 and --full-move (the boot heap frozen,
        # docs/ledger/g3/2026-11-29-h-mover-freeze.md), off where the boot
        # objects are to move (the start-torture steps, the crates' mover
        # step, --boot-move); no other step turns it off but the freeze-off
        # ones
        moving = {}
        for t, e, _ in [*rt.steps(["robigo-rt"]), *rt.full_move_steps(), *rt.boot_move_steps()]:
            if "ROBIGO_GC_MOVE" in e:
                moving[t] = e.get("ROBIGO_GC_FREEZE")
            elif e.get("ROBIGO_GC_FREEZE") == "0":
                self.assertIn("freeze off", t)
        self.assertEqual(sorted(t for t, f in moving.items() if f == "1"),
                         ["conformance under ROBIGO_GC_MOVE=1 with gctorture (every collection moves everything), "
                          "the boot heap frozen",
                          f"conformance under ROBIGO_GC_MOVE={rt.GC_MOVE_YOUNG} with gctorture, the boot heap frozen (E3)"])
        self.assertEqual(set(moving.values()), {"0", "1"})
        # the crates' mover step moves everything with the freeze off from
        # the end of each spawned start (the boot objects move there, per PR)
        crates_mover = moving.get("ROBIGO_GC_MOVE (move every movable object at every collection), with gctorture")
        self.assertEqual(crates_mover, "0")
        env = next(e for t, e, _ in rt.steps(["robigo-rt"])
                   if t == "ROBIGO_GC_MOVE (move every movable object at every collection), with gctorture")
        self.assertEqual((env["ROBIGO_GC_MOVE"], env["ROBIGO_TORTURE_AFTER_START"]), ("1", "1"))
        # a step that names the freeze on without a mover is the check's
        for t, e, _ in rt.steps(["robigo-rt"]):
            if e.get("ROBIGO_GC_FREEZE") == "1" and "ROBIGO_GC_MOVE" not in e:
                self.assertIn("ROBIGO_GC_FREEZE_CHECK", e, t)

    def test_the_long_torture_steps_have_a_budget_and_the_nightly_none(self):
        # every step that tortures (gctorture or the retries) but the
        # tortured start; the nightly runs the three shards they are in in full
        crates = ["robigo-rt", "robigo-rtapi"]
        budgeted = {t for t, e, _ in rt.steps(crates) if "ROBIGO_TORTURE_BUDGET" in e}
        torture = {t for t, e, _ in rt.steps(crates)
                   if ("ROBIGO_GCTORTURE" in e or "ROBIGO_RETRY_TORTURE" in e) and "ROBIGO_REQUIRE_RETRY_TORTURE" not in e}
        self.assertEqual(budgeted, torture - {rt.start_torture_step()[0]})
        shards = {rt.shard_of(t) for t in budgeted}
        self.assertEqual(shards, {"crate-torture", "gctorture", "gctorture-move", "feature-builds"})
        for s in shards:
            self.assertFalse(any("ROBIGO_TORTURE_BUDGET" in e for _, e, _ in rt.full_torture(rt.shard_steps(crates, s))))
        for plan in (rt.full_move_steps(), rt.boot_move_steps(), rt.freeze_check_steps()):
            self.assertFalse(any("ROBIGO_TORTURE_BUDGET" in e for _, e, _ in plan))
        yml = (HERE.parent / ".github" / "workflows" / "nightly.yml").read_text()
        self.assertIn("run: python3 scripts/rt-ci.py --shard ${{ matrix.shard }} --full-torture", yml)
        self.assertIn("shard: [crate-torture, gctorture, gctorture-move, feature-builds]", yml)

    def test_the_boot_move_run_moves_the_boot_objects_over_what_fits(self):
        # --boot-move: the nightly's slice with the freeze off under the
        # default boot, so base and the compiler move after the start; the
        # cases that do not finish there are named, each still run by
        # --full-move, which skips nothing
        night = rt.boot_move_steps()
        self.assertEqual(night[0][2], ["scripts/rt-home.sh"])
        self.assertEqual(night[1], rt.release_build())
        self.assertEqual(night[2], rt.db_tree(rt.rt_binary()))
        # the witness, after the tree: the binary's own stats say the boot
        # objects moved
        _, wenv, wcmd = night[3]
        self.assertEqual(wcmd, [sys.executable, "-c", rt.BOOT_MOVE_WITNESS, rt.rt_binary()])
        self.assertEqual((wenv["ROBIGO_GC_MOVE"], wenv["ROBIGO_GC_FREEZE"], wenv["ROBIGO_GC_STATS"], wenv["ROBIGO_RT_BOOT"],
                          wenv["ROBIGO_TORTURE_AFTER_START"]),
                         ("1", "0", "1", "rdb", "1"))
        self.assertIn(f">= {rt.BOOT_MOVE_WITNESS_MIN}", rt.BOOT_MOVE_WITNESS)
        _, env, cmd = night[4]
        self.assertIn(rt.CONFORMANCE, cmd)
        self.assertEqual((env["ROBIGO_GC_MOVE"], env["ROBIGO_GC_FREEZE"], env["ROBIGO_GCTORTURE"]), ("1", "0", "1"))
        self.assertEqual((env["ROBIGO_RT_BOOT"], env["ROBIGO_GC_FREEZE_CHECK"]), ("rdb", "0"))
        skip = env["ROBIGO_CONF_SKIP"].split(",")
        self.assertEqual(skip, rt.BOOT_MOVE_SKIP)
        self.assertEqual(skip, sorted(set(skip)))
        named = dict(item.rsplit("=", 1) for item in env["ROBIGO_CONF_TIMEOUTS"].split(",") if item)
        self.assertFalse(set(named) & set(skip), "a skipped case given an allowance")
        # each skipped case is one --full-move runs: a case id, ratcheted,
        # enabled in its environment (the timeout names' rules, applied to
        # the skips under --full-move's environment); and --full-move skips
        # nothing
        full = [(t, e, c) for t, e, c in rt.full_move_steps() if rt.CONFORMANCE in c]
        self.assertEqual(len(full), 1)
        self.assertEqual(full[0][1]["ROBIGO_CONF_SKIP"], "")
        probe = [(full[0][0], {**full[0][1], "ROBIGO_CONF_TIMEOUTS": ",".join(f"{c}=600" for c in skip)}, full[0][2])]
        self.assertEqual(self.list_name_problems(probe, HERE.parent), [])
        yml = (HERE.parent / ".github" / "workflows" / "nightly.yml").read_text()
        self.assertIn("run: python3 scripts/rt-ci.py --boot-move", yml)
        import contextlib, io
        for flags in (["--boot-move", "--full-move"], ["--boot-move", "--shard", "modes"]):
            err = io.StringIO()
            with self.assertRaises(SystemExit) as e, contextlib.redirect_stderr(err):
                rt.main(flags)
            self.assertEqual(e.exception.code, 2, flags)

    def test_full_move_and_shard_are_refused_together(self):
        # --full-move runs the nightly's one step: with --shard as well the
        # shard would be dropped silently
        import contextlib, io
        err = io.StringIO()
        with self.assertRaises(SystemExit) as e, contextlib.redirect_stderr(err):
            rt.main(["--full-move", "--shard", "modes"])
        self.assertEqual(e.exception.code, 2)
        self.assertIn("--full-move and --shard select different steps", err.getvalue())

    def test_the_freeze_check_runs_at_every_collection_in_the_nightly_only(self):
        # CI's E3 checks every 16th collection for the first 524,288
        # collections and every 64th after, with a full check (I2, I3,
        # the comparison) at the first check and every 16th after; the
        # nightly's --freeze-check its direct check at every collection and
        # its full one at the freezing collection and every 16th after, its
        # slow cases named and given longer (the ledger's amendment to #948
        # (c), and its notes of 2026-11-24 and 2026-11-27)
        e3 = [e for t, e, _ in rt.steps(["robigo-rt"]) if t == "conformance under gctorture (E3)"]
        self.assertEqual(e3[0]["ROBIGO_GC_FREEZE_CHECK"], "16,16,524288")
        # the check runs on the freeze (on by default; named, so the step
        # does not depend on the default)
        self.assertEqual(e3[0]["ROBIGO_GC_FREEZE"], "1")
        tests = [e for t, e, _ in rt.steps(["robigo-rt"]) if t.startswith("gctorture (collect at every allocation)")]
        self.assertEqual(tests[0]["ROBIGO_GC_FREEZE_CHECK"], "1")
        self.assertEqual(tests[0]["ROBIGO_GC_FREEZE"], "1")
        night = rt.freeze_check_steps()
        self.assertEqual(len(night), 4)
        # the R_HOME tree first: the tools cases skip without it (Sol r7 S13);
        # then the binary and base's database tree it writes
        self.assertEqual(night[0][2], ["scripts/rt-home.sh"])
        self.assertEqual(night[1], rt.release_build())
        self.assertEqual(night[2], rt.db_tree(rt.rt_binary()))
        _, env, cmd = night[3]
        # the direct loop at every collection, the full check at every 16th
        # (the full check at every collection over rdb's frozen heap does
        # not fit the nightly's job); the default boot, pinned
        self.assertEqual(rt.FREEZE_CHECK_NIGHTLY, "1,16")
        self.assertEqual((env["ROBIGO_GC_FREEZE_CHECK"], env["ROBIGO_GCTORTURE"], env["ROBIGO_GC_FREEZE"]),
                         (rt.FREEZE_CHECK_NIGHTLY, "1", "1"))
        self.assertEqual((env["ROBIGO_RT_BOOT"], env["ROBIGO_GC_MOVE"]), ("rdb", "0"))
        self.assertIn("in full at every 16th", night[3][0])
        # a failed check fails the step, whatever the case's output (S14)
        self.assertEqual(env["ROBIGO_GC_FREEZE_CHECK_REPORT"], rt.FREEZE_REPORT)
        self.assertEqual(e3[0]["ROBIGO_GC_FREEZE_CHECK_REPORT"], rt.FREEZE_REPORT)
        self.assertIn(rt.CONFORMANCE, cmd)
        named = dict(item.rsplit("=", 1) for item in env["ROBIGO_CONF_TIMEOUTS"].split(","))
        self.assertEqual(set(named), set(rt.FREEZE_CHECK_SLOW))
        for case, secs in named.items():
            self.assertTrue((HERE.parent / case).is_file(), case)
            self.assertGreater(int(secs), int(env["ROBIGO_CONF_TIMEOUT"]), case)
        import contextlib, io
        with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
            rt.main(["--freeze-check", "--full-move"])

    def test_the_step_times_are_reported_slowest_first(self):
        r = rt.timings_report([("a", 60.0, True), ("b", 600.0, True), ("c", 30.0, False)])
        lines = r.splitlines()
        self.assertEqual(lines[0], "rt: step times (wall), slowest first:")
        self.assertIn("10.00 min  b", lines[1])
        self.assertIn("FAILED  c", lines[3])
        self.assertIn("11.50 min  in all", lines[4])

    def test_the_default_timeout_steps_give_the_two_slow_cases_their_allowance(self):
        # temporary (DEFAULT_STEP_SLOW): every conformance step at the
        # runner's 20 s names them, at 60 s; a step with its own timeout
        # (a collector mode's 600 s) does not
        crates = ["robigo-heap", "robigo-rt", "robigo-rtapi", "robigo-rtcore"]
        plans = rt.steps(crates) + rt.full_move_steps()
        for shard in rt.SHARDS:
            plans += rt.shard_steps(crates, shard)
        seen = 0
        for title, env, cmd in plans:
            if rt.CONFORMANCE not in cmd or "--exact" not in cmd:
                continue
            named = dict(i.rsplit("=", 1) for i in env.get("ROBIGO_CONF_TIMEOUTS", "").split(",") if i)
            if "ROBIGO_CONF_TIMEOUT" in env:
                self.assertFalse(set(rt.DEFAULT_STEP_SLOW) & set(named), title)
            else:
                seen += 1
                self.assertEqual(named, {c: str(s) for c, s in rt.DEFAULT_STEP_SLOW.items()}, title)
        self.assertGreater(seen, 5)
        self.assertTrue(all(s == 60 for s in rt.DEFAULT_STEP_SLOW.values()))
        # the caller's environment counts: its global timeout means none, its
        # case list is kept (and the step's wins over both)
        from unittest import mock
        conf = [s for s in rt.steps(crates) if rt.CONFORMANCE in s[2] and "--exact" in s[2]
                and "ROBIGO_CONF_TIMEOUT" not in s[1]][0]
        for v in ("180", ""):    # (present, even empty, is set)
            with mock.patch.dict(os.environ, {"ROBIGO_CONF_TIMEOUT": v}):
                self.assertNotIn("ROBIGO_CONF_TIMEOUTS", rt.every_cpu([(conf[0], {}, conf[2])])[0][1])
        for bad in ("tests/rt/a.R", "tests/rt/a.R=soon", "=90"):
            with mock.patch.dict(os.environ, {"ROBIGO_CONF_TIMEOUTS": bad}), \
                    self.assertRaisesRegex(SystemExit, "is not CASE=SECS"):
                rt.every_cpu([(conf[0], {}, conf[2])])
        with mock.patch.dict(os.environ, {"ROBIGO_CONF_TIMEOUTS": "tests/rt/a.R=90,tests/rt/a.R=91"}), \
                self.assertRaisesRegex(SystemExit, "names 'tests/rt/a.R' twice"):
            rt.every_cpu([(conf[0], {}, conf[2])])
        with mock.patch.dict(os.environ, {"ROBIGO_CONF_TIMEOUTS": "tests/rt/a.R=90,tests/rt/env/large-frames.R=120"}):
            env = rt.every_cpu([(conf[0], {}, conf[2])])[0][1]
        got = dict(i.rsplit("=", 1) for i in env["ROBIGO_CONF_TIMEOUTS"].split(","))
        self.assertEqual(got, {"tests/rt/a.R": "90", "tests/rt/env/large-frames.R": "120",
                               "tests/rt/stress/finalizer-depths.R": "60"})

    def test_conformance_runs_alone_in_its_own_steps(self):
        steps = rt.steps(["robigo-rt", "robigo-rtcore"])
        # (a step's mode is its environment but the runner's job count and
        # the case allowances every default-timeout step names)
        own = [({k: v for k, v in env.items() if k not in ("ROBIGO_CONF_JOBS", "ROBIGO_CONF_TIMEOUTS")}, cmd)
               for _, env, cmd in steps
               if rt.CONFORMANCE in cmd and "--skip" not in cmd and "--no-default-features" not in cmd]
        # once plain (the build without the native JIT has its own, below),
        # once under each observation mode, then only under a collector mode
        # or the byte-code crosscheck (V3: every translated closure also
        # compiled from source and compared, its report read by `main`; kept
        # out of the plain run, which it would not leave plain)
        self.assertEqual(len([e for e, _ in own if not e]), 1)
        modes = [sorted(e) for e, _ in own if e and set(e) & {"ROBIGO_NO_INPLACE", "ROBIGO_MATERIALIZE"}]
        self.assertEqual(modes, [["ROBIGO_NO_INPLACE"], ["ROBIGO_MATERIALIZE"]])
        for env, cmd in own:
            self.assertEqual(cmd[cmd.index("--test") + 1], "conformance")
            self.assertIn("--exact", cmd)
            if env:
                self.assertTrue({"ROBIGO_GCTORTURE", "R_MAX_VSIZE", "ROBIGO_NO_INPLACE", "ROBIGO_MATERIALIZE", "ROBIGO_FRAME_QUARANTINE",
                                 "ROBIGO_BC_CROSSCHECK", "ROBIGO_RETRY_TORTURE", "ROBIGO_POISON_DEAD", "ROBIGO_RT_BOOT",
                                 "ROBIGO_GC_FREEZE", "ROBIGO_RT_COMPILER", "ROBIGO_JIT_WITNESS"} & set(env), env)
            # a crosscheck step writes its report, which `main` reads
            if "ROBIGO_BC_CROSSCHECK" in env:
                self.assertIn("ROBIGO_BC_CROSSCHECK_REPORT", env)
        # the crosscheck step exists at all: dropping it from steps() would
        # leave every assertion above green, and V3's gate (`main` failing on
        # an unexpected or untranslated closure) would leave CI unnoticed
        cross = [e for e, _ in own if "ROBIGO_BC_CROSSCHECK" in e]
        self.assertEqual(len(cross), 1)
        # (under the default boot, with its report)
        self.assertEqual((cross[0]["ROBIGO_RT_BOOT"], cross[0]["ROBIGO_BC_CROSSCHECK_REPORT"]), ("rdb", rt.BC_REPORT_RDB))
        for title, _, cmd in steps:
            # (a build-only step, --no-run, runs no test at all)
            if cmd[0] == "cargo" and rt.CONFORMANCE not in cmd[-1:] and "--exact" not in cmd and "--no-run" not in cmd:
                self.assertEqual(cmd[-2:], ["--skip", rt.CONFORMANCE], title)
        # The test exists under that name: after a rename the conformance step
        # would run nothing, and still pass.
        src = (HERE.parent / "crates/robigo-rtapi/tests/conformance.rs").read_text()
        self.assertIn(f"fn {rt.CONFORMANCE}()", src)

    def test_the_jit_slice_runs_with_the_jits_compiles_by_cmp_r_every_compile_case_required(self):
        # (the council's ruling of 2026-12-01, step 2): one conformance step,
        # in modes, after the default boot's tree, runs tests/rt/jit with
        # ROBIGO_RT_COMPILER=always and requires every compile case, marked
        # or not; no other step sets the compiler (the default, v2, is the
        # rest's)
        crates = ["robigo-rt", "robigo-rtapi"]
        steps = rt.steps(crates)
        titles = [t for t, _, _ in steps]
        always = [i for i, (_, e, _) in enumerate(steps) if "ROBIGO_RT_COMPILER" in e]
        self.assertEqual(len(always), 1)
        t, e, c = steps[always[0]]
        self.assertEqual(e["ROBIGO_RT_COMPILER"], "always")
        self.assertEqual(e["ROBIGO_CONF_FILTER"], "tests/rt/jit/")
        self.assertEqual(e["ROBIGO_CONF_REQUIRE"], str(HERE.parent / rt.ALWAYS_REQUIRED))
        self.assertEqual(c, rt.conformance_command())
        self.assertIn("ROBIGO_CONF_JOBS", e)
        self.assertEqual(rt.shard_of(t), "jit")
        self.assertIn(t, [s[0] for s in rt.shard_steps(crates, "jit")])
        tree = titles.index("base's database tree, written by this robigo-rt (scripts/rt-home-db.sh)")
        self.assertLess(tree, always[0])
        # it requires every compile case by id, and only those (a case added
        # or removed changes the list; the runner fails on a listed id that
        # did not run, filtered out or skipped), and the step's filter
        # selects them all and skips none
        cases = sorted(f"tests/rt/jit/{p.name}" for p in (HERE.parent / "tests/rt/jit").glob("compile-*.R"))
        listed = [l.strip() for l in (HERE.parent / rt.ALWAYS_REQUIRED).read_text().splitlines()
                  if l.strip() and not l.strip().startswith("#")]
        self.assertEqual(sorted(listed), cases)
        self.assertEqual(len(set(listed)), len(listed))
        self.assertGreaterEqual(len(cases), 61)
        self.assertTrue(all(c.startswith(e["ROBIGO_CONF_FILTER"]) for c in cases))
        self.assertFalse(any(c in e.get("ROBIGO_CONF_SKIP", "").split(",") for c in cases))
        # the runner knows the variable
        src = (HERE.parent / "crates/robigo-conformance/src/lib.rs").read_text()
        self.assertIn('"ROBIGO_CONF_REQUIRE"', src)
        # and robigo-rt the value
        jit = (HERE.parent / "crates/robigo-rt/src/jit.rs").read_text()
        self.assertIn('Some(b"always") => Compiler::Always', jit)

    def test_a_step_with_a_failed_freeze_check_fails(self):
        # the cases passed or failed as the ratchet allows, but a process
        # wrote a check failure: the step fails (Sol r7 S14)
        from unittest import mock
        import tempfile
        report = os.path.join(tempfile.mkdtemp(), "freeze.txt")

        def run(cmd, **kw):
            with open(report, "a") as f:
                f.write("robigo: ROBIGO_GC_FREEZE_CHECK: frozen 0x1 (type 4) points to the ordinary 0x2\n")
            return mock.Mock(returncode=0)
        done = []
        with mock.patch.object(rt.subprocess, "run", side_effect=run):
            r = rt.run_steps([("e3", {"ROBIGO_GC_FREEZE_CHECK_REPORT": report}, ["true"])], done)
        self.assertEqual(r, 1)
        self.assertEqual([(t, ok_) for t, _, ok_ in done], [("e3", False)])
        # a report left from an earlier run is removed first; the tally lines
        # are full checks, not failures
        def tally(cmd, **kw):
            with open(report, "a") as f:
                f.write(f"{rt.FULL_CHECK_TALLY}1 in process 11\n{rt.FULL_CHECK_TALLY}2 in process 11\n")
                f.write(f"{rt.FULL_CHECK_TALLY}1 in process 12\n")
            return mock.Mock(returncode=0)
        done = []
        with mock.patch.object(rt.subprocess, "run", side_effect=tally):
            self.assertEqual(rt.run_steps([("e3", {"ROBIGO_GC_FREEZE_CHECK_REPORT": report}, ["true"])], done), 0)
        self.assertEqual(rt.freeze_report(report), ([], 3, 2))
        # a torn or truncated tally is no full check: it is a failure line
        with open(report, "w") as f:
            f.write(f"{rt.FULL_CHECK_TALLY}\n{rt.FULL_CHECK_TALLY}3 in process \n")
            f.write(f"{rt.FULL_CHECK_TALLY}1{rt.FULL_CHECK_TALLY} in process 7\n{rt.FULL_CHECK_TALLY}2 in process 9\n")
        failures, full, processes = rt.freeze_report(report)
        self.assertEqual((len(failures), full, processes), (3, 1, 1))
        # a record cut short at the file's end, its newline missing
        with open(report, "w") as f:
            f.write(f"{rt.FULL_CHECK_TALLY}1 in process 1234\n{rt.FULL_CHECK_TALLY}1 in process 12")
        failures, full, processes = rt.freeze_report(report)
        self.assertEqual((len(failures), full, processes), (1, 1, 1))

    def test_a_step_whose_freeze_check_ran_no_full_check_fails(self):
        # a full-check rate no process reached is the silent failure: a step
        # with the check's report and no tally line fails
        from unittest import mock
        import tempfile
        report = os.path.join(tempfile.mkdtemp(), "freeze.txt")
        done = []
        with mock.patch.object(rt.subprocess, "run", return_value=mock.Mock(returncode=0)):
            self.assertEqual(rt.run_steps([("e3", {"ROBIGO_GC_FREEZE_CHECK_REPORT": report}, ["true"])], done), 1)
        self.assertEqual([(t, ok_) for t, _, ok_ in done], [("e3", False)])

    def test_the_r_home_tree_is_made_before_any_conformance_step(self):
        # the cases that need the R_HOME tree (r-home-tools)
        steps = rt.steps(["robigo-rt", "robigo-rtcore"])
        names = [c for _, _, c in steps]
        tree = names.index(["scripts/rt-home.sh"])
        first = next(i for i, c in enumerate(names) if rt.CONFORMANCE in c and "--exact" in c)
        self.assertLess(tree, first)

    def test_the_check_features_are_built_for_the_last_steps_alone(self):
        # every other step tests the binary users get; the last ones, the
        # modes compiled in (one build for all of them) and each step's on:
        # ROBIGO_RETRY_TORTURE with the collector modes' case timeout, then
        # ROBIGO_POISON_DEAD on robigo-rt's tests and the conformance (then
        # the build without the native JIT, its own test above)
        steps = [s for s in rt.steps(["robigo-rt", "robigo-rtcore"]) if rt.NO_JIT not in s[0]]
        featured = [i for i, (_, _, cmd) in enumerate(steps) if "--features" in cmd]
        # the feature builds come last: the build (its binary replaces the
        # release one), the database tree that binary writes (no flag of its
        # own), retry torture's conformance, the cache's verification under
        # the knob (#979), then the poison-dead steps: the tree before any
        # step that runs the binary
        n = len(steps)
        self.assertEqual(featured, [n - 6, n - 4, n - 3, n - 2, n - 1], "the feature builds come last")
        self.assertIn("--no-run", steps[n - 6][2])
        self.assertEqual(steps[n - 5][2][:3], ["scripts/rt-home-db.sh", "--robigo-rt", rt.rt_binary()])
        self.assertIn("boot_db", steps[featured[2]][2])
        featured = featured[1:]
        for i in featured:
            cmd = steps[i][2]
            self.assertEqual(cmd[cmd.index("--features") + 1], rt.CHECK_FEATURES)
        retry = [t for t, e, _ in steps if e.get("ROBIGO_RETRY_TORTURE") == "1"]
        self.assertEqual(retry, [steps[featured[0]][0]])
        self.assertEqual([t for t, e, _ in steps if "ROBIGO_RETRY_TORTURE" in e], retry)
        self.assertEqual(steps[featured[0]][1].get("ROBIGO_CONF_TIMEOUT"), "600")
        poison = [t for t, e, _ in steps if e.get("ROBIGO_POISON_DEAD") == "1"]
        self.assertEqual(poison, [steps[i][0] for i in featured[2:]])
        self.assertIn("robigo-rt", steps[featured[2]][2])
        self.assertIn(rt.CONFORMANCE, steps[featured[3]][2])
        # each feature exists where the steps name it
        for f in rt.CHECK_FEATURES.split(","):
            crate, feature = f.split("/")
            manifest = (HERE.parent / "crates" / crate / "Cargo.toml").read_text()
            self.assertIn(f"\n{feature} = [", manifest)

    def test_conformance_steps_use_every_cpu(self):
        # they run one test alone, so the runner may run a case per CPU
        steps = rt.steps(["robigo-rt", "robigo-rtcore"]) + rt.full_move_steps()
        conf = [(t, e) for t, e, c in steps if rt.CONFORMANCE in c and "--exact" in c]
        self.assertTrue(conf)
        for title, env in conf:
            self.assertEqual(env.get("ROBIGO_CONF_JOBS"), str(CPUS), title)
        others = [t for t, e, c in steps if "ROBIGO_CONF_JOBS" in e and not (rt.CONFORMANCE in c and "--exact" in c)]
        self.assertEqual(others, [])

    # The runner's KNOWN_FEATURES, and those of them the environment decides
    # (crates/robigo-conformance/src/lib.rs, identity_features; this mirrors
    # them: keep the two in step). r-home-tools, bytecode-fidelity,
    # pcre2-pre-10-49 and the arch-* features depend on the build, not the
    # environment, so a step neither keeps nor turns them off.
    KNOWN = {"address-identity", "arch-aarch64", "arch-x86_64", "bytecode-fidelity", "collection-schedule",
             "default-vsize", "glibc-locpath", "inplace-identity", "inplace-speed", "pcre2-pre-10-49",
             "promise-identity", "r-home-tools", "volume"}
    BY_ENVIRONMENT = {"address-identity", "collection-schedule", "default-vsize", "glibc-locpath", "inplace-identity",
                      "inplace-speed", "promise-identity", "volume"}

    @staticmethod
    def kept_features(env):
        on = lambda name: env.get(name) == "1"
        kept = set()
        if not on("ROBIGO_NO_INPLACE"):
            kept |= {"inplace-identity", "inplace-speed"}
        if not on("ROBIGO_MATERIALIZE"):
            kept.add("promise-identity")
        if not on("ROBIGO_GCTORTURE") and not on("ROBIGO_RETRY_TORTURE"):
            kept |= {"volume", "collection-schedule"}
        if "R_VSIZE" not in env and "R_MAX_VSIZE" not in env:
            kept.add("default-vsize")
        if not env.get("ROBIGO_GC_MOVE") or env.get("ROBIGO_GC_MOVE") == "0":
            kept.add("address-identity")
        # (CI's harness is a linux-gnu one)
        kept.add("glibc-locpath")
        # (the runner's withhold: names split on commas and spaces, each one
        # it knows, else the run stops)
        withheld = {w for w in re.split("[, ]", env.get("ROBIGO_CONF_WITHHOLD", "")) if w}
        unknown = sorted(withheld - RtCi.KNOWN)
        if unknown:
            raise ValueError(f"ROBIGO_CONF_WITHHOLD names {', '.join(unknown)}, which is no conformance feature")
        return kept - withheld

    def list_name_problems(self, plans, root):
        """For every step that names cases in ROBIGO_CONF_TIMEOUTS, each name
        the runner refuses at its start ("names X, which is no case's id ...
        of an enabled case"): not exactly a case id (a `*.R` under tests/rt
        or tests/r, as the runner discovers them, named from the repository
        root), or a case whose .requires names a feature the step's
        environment turns off. And one more than the runner's start checks:
        a tests/r case without its passing-rt marker, which the runner
        accepts but never runs in CI, so the step's timeout for it would
        apply to nothing."""
        ids = {str(p.relative_to(root)) for suite in ("tests/rt", "tests/r") for p in (root / suite).rglob("*.R")
               if p.is_file()}
        problems = []
        for title, env, _ in plans:
            if "ROBIGO_CONF_TIMEOUTS" not in env:
                continue
            kept = self.kept_features(env)
            # (parsed as the runner's parse_case_timeouts: blank items
            # skipped, names trimmed)
            for item in env["ROBIGO_CONF_TIMEOUTS"].split(","):
                if not item.strip():
                    continue
                case = item.rsplit("=", 1)[0].strip()
                path = root / case
                if case not in ids:
                    problems.append(f"{title}: {case}: no case has this id")
                    continue
                if case.startswith("tests/r/"):
                    marker = root / "tests/r/passing-rt" / (case[len("tests/r/"):] + ".pass")
                    if not marker.is_file():
                        problems.append(f"{title}: {case}: not ratcheted for robigo-rt ({marker.relative_to(root)})")
                req = path.with_suffix(".requires")
                need = set(req.read_text().split()) if req.is_file() else set()
                unknown = sorted(need - self.KNOWN)
                if unknown:
                    problems.append(f"{title}: {case}: requires {', '.join(unknown)}, which the runner does not know")
                off = sorted((need & self.BY_ENVIRONMENT) - kept)
                if off:
                    problems.append(f"{title}: {case}: requires {', '.join(off)}, which this step turns off")
        return problems

    def test_every_case_a_step_names_is_one_it_runs(self):
        # (#961's lists named shared-body.R and lazy-promise-code.R, which
        # #966 made `volume`: the gctorture shard's runner refused to start,
        # ten minutes into its build. This finds it in seconds.)
        crates = ["robigo-heap", "robigo-rt", "robigo-rtapi", "robigo-rtcore"]
        plans = rt.steps(crates) + rt.full_move_steps()
        for shard in rt.SHARDS:
            plans += rt.shard_steps(crates, shard)
        self.assertEqual(self.list_name_problems(plans, HERE.parent), [])

    def test_a_named_case_its_step_turns_off_is_found(self):
        import tempfile
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        for case, requires in (("tests/rt/jit/big.R", "volume"), ("tests/rt/jit/ok.R", None),
                               ("tests/r/memory/unmarked.R", None), ("tests/rt/dynload/tools.R", "r-home-tools"),
                               ("tests/rt/jit/odd.R", "no-such-feature")):
            (root / case).parent.mkdir(parents=True, exist_ok=True)
            (root / case).write_text("1\n")
            if requires:
                (root / case).with_suffix(".requires").write_text(requires + "\n")
        plans = [("conformance under gctorture (E3)", {"ROBIGO_GCTORTURE": "1", "ROBIGO_CONF_TIMEOUTS":
                  "tests/rt/jit/big.R=600,tests/rt/jit/ok.R=600,tests/r/memory/unmarked.R=600,tests/rt/gone.R=600"},
                  ["cargo"]),
                 ("conformance (plain)", {"ROBIGO_CONF_TIMEOUTS": "tests/rt/jit/big.R=600"}, ["cargo"])]
        problems = self.list_name_problems(plans, root)
        self.assertEqual(len(problems), 3, problems)
        self.assertIn("conformance under gctorture (E3): tests/rt/jit/big.R: requires volume, which this step turns off",
                      problems)
        self.assertTrue(any("unmarked.R: not ratcheted" in p for p in problems), problems)
        self.assertTrue(any("tests/rt/gone.R: no case has this id" in p for p in problems), problems)
        # a build-dependent requirement is not the step's to turn off; an
        # unknown one the runner itself refuses
        build = [("conformance under gctorture (E3)", {"ROBIGO_GCTORTURE": "1", "ROBIGO_CONF_TIMEOUTS":
                  "tests/rt/dynload/tools.R=600,tests/rt/jit/odd.R=600"}, ["cargo"])]
        self.assertEqual(self.list_name_problems(build, root),
                         ["conformance under gctorture (E3): tests/rt/jit/odd.R: requires no-such-feature, "
                          "which the runner does not know"])
        # not ids, though the files exist; and an empty list names nothing
        (root / "tests/rt/R-4.6.2").mkdir(parents=True)
        (root / "tests/rt/R-4.6.2/ok.Rout").write_text("1\n")
        odd = [("step", {"ROBIGO_CONF_TIMEOUTS": "./tests/rt/jit/ok.R=600,tests/rt/R-4.6.2/ok.Rout=600"}, ["cargo"]),
               ("empty", {"ROBIGO_CONF_TIMEOUTS": rt.case_timeouts({})}, ["cargo"]),
               ("spaced", {"ROBIGO_CONF_TIMEOUTS": " tests/rt/jit/ok.R =600, "}, ["cargo"])]
        self.assertEqual(sorted(self.list_name_problems(odd, root)),
                         ["step: ./tests/rt/jit/ok.R: no case has this id",
                          "step: tests/rt/R-4.6.2/ok.Rout: no case has this id"])

    def test_the_moving_conformance_step_is_young_and_the_full_run_nightly(self):
        # H8: the job's GC_MOVE + gctorture conformance step moves the young
        # objects, with YOUNG_MOVE_SLOW's longer timeouts and no other step's;
        # the nightly's --full-move run moves everything, with
        # FULL_MOVE_SLOW's; each names a case that exists
        steps = rt.steps(["robigo-rt"])
        moving = [e for t, e, c in steps if "ROBIGO_GC_MOVE" in e and "--exact" in c]
        self.assertEqual(len(moving), 1)
        self.assertEqual(moving[0]["ROBIGO_GC_MOVE"], rt.GC_MOVE_YOUNG)
        # under the default boot with the boot heap frozen: the frozen
        # objects stay where they are and the rest moves (the council's
        # ruling, docs/ledger/g3/2026-11-29-h-mover-freeze.md); --boot-move
        # moves the boot objects
        self.assertEqual((moving[0]["ROBIGO_RT_BOOT"], moving[0]["ROBIGO_GC_FREEZE"]), ("rdb", "1"))
        self.assertEqual({k: moving[0][k] for k in rt.MOVING_PINNED}, rt.MOVING_PINNED)
        # (and the plain gctorture step, which names GCTORTURE_FIRST at its
        # own limit: started first, not given longer)
        plain = [e for t, e, c in steps if t == "conformance under gctorture (E3)"]
        # (every default-timeout step names DEFAULT_STEP_SLOW: set apart)
        named = [t for t, e, _ in steps if "ROBIGO_CONF_TIMEOUTS" in e and "ROBIGO_CONF_TIMEOUT" in e]
        self.assertEqual(sorted(named), sorted(["conformance under gctorture (E3)",
                                                f"conformance under ROBIGO_GC_MOVE={rt.GC_MOVE_YOUNG} with gctorture, the boot heap frozen (E3)"]))
        first = dict(item.rsplit("=", 1) for item in plain[0]["ROBIGO_CONF_TIMEOUTS"].split(","))
        self.assertEqual(first, {c: str(s) for c, s in {**rt.GCTORTURE_FIRST, **rt.GCTORTURE_SLOW}.items()})
        # GCTORTURE_SLOW's get longer (c-stack-overflow.R's interim 780 s);
        # every other case keeps the step's 600 s
        self.assertEqual(first["tests/r/conditions/c-stack-overflow.R"], "780")
        self.assertEqual(first["tests/rt/jit/serialize-write.R"], "600")
        for case, secs in first.items():
            self.assertTrue((HERE.parent / case).is_file(), case)
            if case in rt.GCTORTURE_SLOW:
                self.assertGreater(int(secs), int(plain[0]["ROBIGO_CONF_TIMEOUT"]), case)
            else:
                self.assertEqual(int(secs), int(plain[0]["ROBIGO_CONF_TIMEOUT"]), case)
        young = dict(item.rsplit("=", 1) for item in moving[0]["ROBIGO_CONF_TIMEOUTS"].split(","))
        self.assertEqual(set(young), set(rt.YOUNG_MOVE_SLOW) | set(rt.GCTORTURE_FIRST) | set(rt.YOUNG_MOVE_FIRST))
        for case, secs in young.items():
            self.assertTrue((HERE.parent / case).is_file(), case)
            # YOUNG_MOVE_SLOW's get longer; GCTORTURE_FIRST's and
            # YOUNG_MOVE_FIRST's are only started first
            if case in rt.YOUNG_MOVE_SLOW:
                self.assertGreater(int(secs), int(moving[0]["ROBIGO_CONF_TIMEOUT"]), case)
            else:
                self.assertEqual(int(secs), int(moving[0]["ROBIGO_CONF_TIMEOUT"]), case)
        # (the step's own limit stays: a hung case still fails in ten minutes)
        self.assertEqual(moving[0]["ROBIGO_CONF_TIMEOUT"], "600")
        self.assertTrue(rt.GC_MOVE_YOUNG.startswith("young:") and int(rt.GC_MOVE_YOUNG[6:]) >= 1)
        full = rt.full_move_steps()
        self.assertEqual([c for _t, _e, c in full[:3]],
                         [["scripts/rt-home.sh"], rt.release_build()[2], rt.db_tree(rt.rt_binary())[2]])
        self.assertEqual(len(full), 4)
        _, env, cmd = full[3]
        self.assertEqual((env["ROBIGO_GC_MOVE"], env["ROBIGO_GCTORTURE"]), ("1", "1"))
        # the default boot with the boot heap frozen (--boot-move moves the
        # boot objects)
        self.assertEqual((env["ROBIGO_RT_BOOT"], env["ROBIGO_GC_FREEZE"]), ("rdb", "1"))
        self.assertEqual({k: env[k] for k in rt.MOVING_PINNED}, rt.MOVING_PINNED)
        self.assertIn("the boot heap frozen", full[3][0])
        self.assertIn(rt.CONFORMANCE, cmd)
        named = dict(item.rsplit("=", 1) for item in env["ROBIGO_CONF_TIMEOUTS"].split(","))
        self.assertEqual(set(named), set(rt.FULL_MOVE_SLOW))
        for case, secs in named.items():
            self.assertTrue((HERE.parent / case).is_file(), case)
            self.assertGreater(int(secs), int(env["ROBIGO_CONF_TIMEOUT"]), case)

    def test_the_pin_report_expects_only_the_probes(self):
        import tempfile
        probe = ("robigo pin report: kind=finalizer key=EXTPTRSXP@0x1 weakref=0x2 word=0x1@0x3 "
                 "dll=capi_test routine=capi_pp_probe pid=1")
        other = probe.replace("capi_pp_probe", "rt_nested")
        with tempfile.NamedTemporaryFile("w", suffix=".txt", delete=False) as f:
            f.write(probe + "\n" + other + "\n" + probe.replace("capi_pp_probe", "capi_eb_probe") + "\n")
        try:
            self.assertEqual(rt.pin_report_hits(f.name), [other])
        finally:
            os.unlink(f.name)
        self.assertEqual(rt.pin_report_hits(f.name + ".missing"), [])

    def test_a_crosscheck_report_with_merged_records_fails(self):
        # two processes' appends interleaved: a record, then another's, then
        # both newlines; the merged line counts once by its first word, so
        # the count fell under the floor on a 24-core box with no error
        import tempfile
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        good = "same: f: at 0: translated A; from source A\n"
        clean = os.path.join(tmp.name, "clean.txt")
        with open(clean, "w") as f:
            f.write(good * 3 + "skipped: { x }: the from-source compile would force a binding (y)\n"
                    + "same: g(\"same: inside a string\")\n"
                    + "same: h(\"notsame: a kind's name after a letter\")\n")
        errors, counts = rt.bc_report_check(clean, 5)
        self.assertEqual((errors, counts["compared"]), ([], 5))
        merged = os.path.join(tmp.name, "merged.txt")
        with open(merged, "w") as f:
            f.write(good + "same: f: at 1: translated B; from source Bsame: g: at 0: translated C; from source C\n\n"
                    + "skipped: { y }: force (z)expected (a loop's shape (x)): h: at 2: translated D; from source D\n\n")
        errors, counts = rt.bc_report_check(merged, 1)
        self.assertEqual(counts["compared"], 2)       # what a merge does to the count
        self.assertIn("2 empty line(s)", errors[0])
        self.assertEqual(sum(e.startswith("two records in one line: ") for e in errors), 2, errors)
        # a record a case could not write: its marker fails the report,
        # whatever the count
        open(clean + ".lost", "w").close()
        errors, counts = rt.bc_report_check(clean, 5)
        self.assertEqual(counts["compared"], 5)
        self.assertEqual(len(errors), 1)
        self.assertIn("could not write a record", errors[0])

    def test_the_crosscheck_report_passes_only_with_every_difference_classed(self):
        import tempfile

        def check(text):
            with tempfile.NamedTemporaryFile("w", suffix=".txt", delete=False) as f:
                f.write(text)
            try:
                return rt.bc_report_check(f.name)
            finally:
                os.unlink(f.name)

        loop = "expected (a loop's shape (checkSkipLoopCntxt, cmpForBody))"
        ok = (f"{loop}: for (v in x) v: at 2: translated Jmp regs [] imm [] consts 0 target Some(4); "
              "from source Loop regs [] imm [] consts 0 target Some(6)\n"
              "same: function(x) x + 1\n"
              "skipped: f(x): the from-source compile would force a binding\n")
        self.assertEqual(check(ok), ([], {loop: 1, "same": 1, "skipped": 1, "compared": 2}))
        bad = ("unexpected: g(x): at 0: translated GetVar regs [0] imm [] consts 1 target None; "
               "from source GetFun regs [0] imm [0] consts 2 target None")
        self.assertEqual(check(ok + bad + "\n")[0], [bad])
        # a malformed line, a kind matched only by its prefix, or nothing
        # compared (only skipped closures, an empty or a missing report)
        # fails rather than passing
        self.assertEqual(len(check(ok + "garbage\n")[0]), 1)
        self.assertEqual(len(check(ok + "sameness: h(x)\n")[0]), 1)
        self.assertEqual(len(check(ok + "skipped (why): h(x)\n")[0]), 1)
        self.assertEqual(check("skipped: f(x): the from-source compile would force a binding\n")[1]["compared"], 0)
        self.assertEqual(len(check("skipped: f(x): the from-source compile would force a binding\n")[0]), 1)
        self.assertEqual(len(check("")[0]), 1)
        self.assertEqual(len(rt.bc_report_check("/nonexistent/robigo-bc-report.txt")[0]), 1)

    def test_the_witness_report_passes_only_clean_and_watching(self):
        import tempfile

        def check(text, floor=3):
            with tempfile.NamedTemporaryFile("w", suffix=".txt", delete=False) as f:
                f.write(text)
            try:
                return rt.witness_report_check(f.name, floor)
            finally:
                os.unlink(f.name)

        ok = "watched\t/r/tests/rt/a.R\t2\nwatched\t/r/tests/rt/b.R\t1\n"
        self.assertEqual(check(ok), ([], 3))
        bad = "violation\t/r/tests/rt/a.R\tf(x)\ta condition was signalled\n"
        errors, watched = check(ok + bad)
        self.assertEqual(watched, 3)
        self.assertEqual(len(errors), 1)
        self.assertIn("a condition was signalled", errors[0])
        # a line of no kind, too few compiles watched, or no report at all
        self.assertEqual(len(check(ok + "garbage\n")[0]), 1)
        self.assertEqual(len(check(ok + "watched\tx\tmany\n")[0]), 1)
        self.assertEqual(len(check("watched\t/r/a.R\t2\n")[0]), 1)
        self.assertEqual(len(rt.witness_report_check("/nonexistent/robigo-witness.txt", 1)[0]), 1)
        self.assertEqual(rt.witness_report_check("/nonexistent/robigo-witness.txt", 0), ([], 0))

    def test_the_handoff_report_matches_the_list_both_ways(self):
        import tempfile
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        listed = os.path.join(tmp.name, "list.txt")
        with open(listed, "w") as f:
            f.write("# a comment\ntests/rt/jit/a.R\tforce\t2\ntests/rt/jit/b.R\tactive\t1\n")
        report = os.path.join(tmp.name, "report.txt")
        root = rt.ROOT
        with open(report, "w") as f:
            # (the same case twice, once by its absolute path: two hand-offs;
            # a case outside tests/rt, which the list does not name)
            f.write(f"{root}/tests/rt/jit/a.R\tforce\ntests/rt/jit/a.R\tforce\n"
                    f"tests/rt/jit/b.R\tactive\n{root}/tests/r/x.R\tfold\n")
        self.assertEqual(rt.handoff_report_check(report, listed), ([], 3))
        with open(report, "a") as f:
            f.write("tests/rt/jit/c.R\tdepth\n")
        errors, _ = rt.handoff_report_check(report, listed)
        self.assertEqual(len(errors), 1)
        self.assertIn("tests/rt/jit/c.R (depth) 1 time(s), which", errors[0])
        # a listed hand-off that did not happen fails too, as does no report
        with open(report, "w") as f:
            f.write("tests/rt/jit/a.R\tforce\ntests/rt/jit/a.R\tforce\n")
        errors, _ = rt.handoff_report_check(report, listed)
        self.assertEqual(len(errors), 1)
        self.assertIn("did not hand off", errors[0])
        self.assertEqual(len(rt.handoff_report_check(os.path.join(tmp.name, "none.txt"), listed)[0]), 2)

    def test_the_handoff_census_counts_each_case_and_reason(self):
        # (Sol's R1 on round 2: a second compile handed off for the same
        # reason, which a set of pairs could not tell from one, is a
        # routing change; so is one fewer)
        import tempfile
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        listed = os.path.join(tmp.name, "list.txt")
        with open(listed, "w") as f:
            f.write("tests/rt/jit/a.R\tforce\t1\n")
        report = os.path.join(tmp.name, "report.txt")
        with open(report, "w") as f:
            f.write("tests/rt/jit/a.R\tforce\ntests/rt/jit/a.R\tforce\n")
        errors, n = rt.handoff_report_check(report, listed)
        self.assertEqual(n, 2)
        self.assertEqual(errors, [f"the routing handed off tests/rt/jit/a.R (force) 2 time(s), where {rt.JIT_HANDOFFS} says 1"])
        with open(listed, "w") as f:
            f.write("tests/rt/jit/a.R\tforce\t3\n")
        self.assertIn("where", rt.handoff_report_check(report, listed)[0][0])
        # a list line with no count, a zero count, or a pair listed twice is
        # a broken list, never a pass
        for bad in ("tests/rt/jit/a.R\tforce\n", "tests/rt/jit/a.R\tforce\t0\n",
                    "tests/rt/jit/a.R\tforce\tmany\n", "tests/rt/jit/a.R\tforce\t1\ntests/rt/jit/a.R\tforce\t1\n"):
            with open(listed, "w") as f:
                f.write(bad)
            with self.assertRaises(ValueError):
                rt.handoff_report_check(report, listed)

    def test_a_malformed_handoff_report_is_the_checks_error(self):
        # (#1127's review: a report line with one field or three is an
        # error the step reports, its path in it, not a traceback that ends
        # the run with the step counted as passed)
        import tempfile
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        listed = os.path.join(tmp.name, "list.txt")
        with open(listed, "w") as f:
            f.write("tests/rt/jit/a.R\tforce\t1\n")
        report = os.path.join(tmp.name, "report.txt")
        for bad, why in (("tests/rt/jit/a.R\n", "no reason of hand-off"),
                         ("tests/rt/jit/a.R\tforce\textra\n", "more than a case and a reason")):
            with open(report, "w") as f:
                f.write("tests/rt/jit/a.R\tforce\n" + bad)
            errors, seen = rt.handoff_report_check(report, listed)
            self.assertEqual(seen, 0)
            self.assertEqual(len(errors), 1)
            self.assertTrue(errors[0].startswith(f"the hand-off report is malformed: {report}: a "), errors[0])
            self.assertIn(why, errors[0])
        # (and read_handoffs itself names the file of a line with one field)
        with open(report, "w") as f:
            f.write("tests/rt/jit/a.R\n")
        with self.assertRaisesRegex(ValueError, f"^{re.escape(report)}: a line with no reason of hand-off"):
            rt.read_handoffs(report)

    def test_an_unrouted_compile_fails_the_handoff_report_in_any_case(self):
        # (jit.rs count_unrouted: a V2 compile no routing decided under auto
        # could run an effectful fold, #1029; tests/r's cases count too, and
        # the line is no hand-off the list would name)
        import tempfile
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        listed = os.path.join(tmp.name, "list.txt")
        with open(listed, "w") as f:
            f.write("tests/rt/jit/a.R\tforce\t1\n")
        report = os.path.join(tmp.name, "report.txt")
        with open(report, "w") as f:
            f.write(f"tests/rt/jit/a.R\tforce\n{rt.ROOT}/tests/r/x.R\tunrouted-closure\n"
                    "tests/rt/jit/a.R\tunrouted-promise\n")
        errors, seen = rt.handoff_report_check(report, listed)
        self.assertEqual(seen, 1)
        self.assertEqual(len(errors), 2)
        self.assertTrue(all("no routing decided" in e for e in errors))
        self.assertIn("tests/r/x.R made a V2 compile no routing decided (unrouted-closure)", errors[0])
        self.assertIn("(unrouted-promise)", errors[1])

    def test_the_checked_in_handoff_list_is_well_formed(self):
        text = (HERE.parent / rt.JIT_HANDOFFS).read_text()
        names = {"fold", "fold-condition", "literal", "force", "active", "check-call", "options",
                 "entry-point", "warning", "stop", "run", "depth", "browser", "srcref", "dispatch", "unported"}
        for line in text.splitlines():
            if not line.strip() or line.startswith("#"):
                continue
            case, reason, count = line.split("\t")
            self.assertTrue((HERE.parent / case).is_file(), case)
            self.assertIn(reason, names, line)
            self.assertTrue(count.isdigit() and int(count) > 0, line)
        # (sorted and unique, as the header says to regenerate it)
        body = [line for line in text.splitlines() if line.strip() and not line.startswith("#")]
        self.assertEqual(len({tuple(line.split("\t")[:2]) for line in body}), len(body))
        rt.read_handoffs(HERE.parent / rt.JIT_HANDOFFS, counted=True)

    def test_the_witness_step_runs_the_conformance_with_both_reports(self):
        title, env, cmd = rt.witness_step(["conformance"])
        self.assertEqual(env, {"ROBIGO_JIT_WITNESS": rt.WITNESS_REPORT, "ROBIGO_JIT_HANDOFF_REPORT": rt.HANDOFF_REPORT})
        self.assertEqual(cmd, ["conformance"])
        self.assertIn(rt.JIT_HANDOFFS, title)

    def test_this_workspace_lists_all_rt_crates(self):
        m = rt.metadata()
        crates = rt.rt_crates(m)
        self.assertEqual(crates, sorted(rt.RT_CRATES))
        self.assertNotIn("robigo-cli", crates)


def rust_src_snippets(root):
    """The places where the crates' compile-fail expectations (trybuild's
    tests/**/*.stderr) quote the standard library's source. rustc prints a
    location in std (`--> $RUST/core/src/marker.rs`, or `::: $RUST/...`)
    either way, but the source lines under it (the `|` gutter and the code)
    only where the rust-src component is installed; an expectation blessed
    there fails on CI's minimal toolchain (#954: robigo-rtcore's
    env_writer_not_sync.stderr, CI run 45063956014)."""
    import re
    location = re.compile(r"^\s*(-->|:::)\s+\$RUST/")
    out = []
    for path in sorted(root.glob("crates/*/tests/**/*.stderr")):
        lines = path.read_text(errors="replace").splitlines()
        for n, line in enumerate(lines, 1):
            if location.match(line) and n < len(lines) and lines[n].lstrip().startswith("|"):
                out.append(f"{path.relative_to(root)}:{n}: {line.strip()} (and the source under it)")
    return out


class CmpDispatch(unittest.TestCase):
    """scripts/rt-cmp-dispatch.py: the dispatch log's lines checked against
    tests/rt/cmp-dispatch.txt, the closed table of cmp.R's dispatches, in
    rt-ci's always step and a step of its own."""

    cd = rt.rt_cmp_dispatch

    def log(self, lines):
        import tempfile
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        path = os.path.join(tmp.name, "log.txt")
        with open(path, "w") as f:
            f.write("".join(line + "\n" for line in lines))
        return path

    def test_a_line_s_keys_are_its_classes_then_default_or_a_category(self):
        k = self.cd.keys
        self.assertEqual(k("UseMethod", "as.list", ["call"], False), [("as.list", "call"), ("as.list", "default")])
        self.assertEqual(k("internal", "rev", ["integer", "numeric"], False),
                         [("rev", "integer"), ("rev", "numeric"), ("rev", "default")])
        # an NA class entry is its method name's spelling, `NA`
        self.assertEqual(k("internal", "length", ["NA"], True), [("length", "<object>")])
        self.assertEqual(k("internal", "$", ["compiler_context"], True),
                         [("$", "compiler_context"), ("$", "default")])
        self.assertEqual(k("internal", "length", ["srcref"], True), [("length", "srcref"), ("length", "default")])
        self.assertEqual(k("internal", "$", ["simpleError", "error", "condition"], True), [("$", "<condition>")])
        self.assertEqual(k("internal", "[[", ["restart"], True), [("[[", "<restart>")])
        self.assertEqual(k("internal", "length", ["mysrc"], True), [("length", "<object>")])
        # an object's category is its operator's or generic's alone
        self.assertEqual(k("group", "+|Ops", ["foo"], True), [("+", "<object>")])
        self.assertEqual(k("NextMethod", "[|Ops", ["foo", "bar"], True), [("[", "<object>")])

    def test_a_group_dispatch_or_nextmethod_demands_both_names_and_nextmethod_its_default(self):
        k = self.cd.keys
        # findmethod tries the operator's method, then the group's, class
        # by class, and no default (eval.c:findmethod)
        self.assertEqual(k("group", "+|Ops", ["compiler_context"], True),
                         [("+", "compiler_context"), ("Ops", "compiler_context")])
        self.assertEqual(k("group", "==|Ops", ["srcref", "compiler_context"], True),
                         [("==", "srcref"), ("Ops", "srcref"), ("==", "compiler_context"),
                          ("Ops", "compiler_context")])
        # NextMethod tries the generic's and the group's per class, then the
        # generic's default (do_nextmethod); outside a group its two names
        # are the one generic
        self.assertEqual(k("NextMethod", "print|print", ["call"], False), [("print", "call"), ("print", "default")])
        self.assertEqual(k("NextMethod", "==|Ops", ["srcref"], True),
                         [("==", "srcref"), ("Ops", "srcref"), ("==", "default")])
        # (a NextMethod that tries no class: only the default)
        self.assertEqual(k("NextMethod", "length|length", [], True), [("length", "default")])
        # cbind/rbind's search: the classes only
        self.assertEqual(k("bind", "cbind", ["srcref"], True), [("cbind", "srcref")])
        # a name with `|` in it: only a group's and a NextMethod's field is
        # two names, the group (or a NextMethod's repeated generic) a name
        # without one
        self.assertEqual(k("UseMethod", "%|%", ["call"], False), [("%|%", "call"), ("%|%", "default")])
        self.assertEqual(k("internal", "a|a", ["srcref"], True), [("a|a", "srcref"), ("a|a", "default")])
        self.assertEqual(k("group", "||Ops", ["srcref"], True), [("|", "srcref"), ("Ops", "srcref")])
        self.assertEqual(k("NextMethod", "|||", ["srcref"], True), [("|", "srcref"), ("|", "default")])
        self.assertEqual(k("NextMethod", "||Ops", ["srcref"], True),
                         [("|", "srcref"), ("Ops", "srcref"), ("|", "default")])

    def test_a_class_name_with_a_separator_or_none_is_one_class(self):
        # dispatch_log.rs's `escape`: `%XX` and a bare `%` for the empty name
        self.assertEqual(self.cd.unescape("srcref%3Bsrcref"), "srcref;srcref")
        self.assertEqual(self.cd.unescape("a%2Cb%25c%09d"), "a,b%c\td")
        self.assertEqual(self.cd.unescape("%"), "")
        self.assertEqual(self.cd.unescape("srcref"), "srcref")
        # each is one class not cmp.R's own: an object's, at a site no row names
        table = {("length", "srcref", "*"): "watch", ("length", "default", "*"): "watch",
                 ("[[", "srcref", "*"): "watch", ("[[", "default", "*"): "watch"}
        for line in ("UseMethod\tlength\tsrcref%2Csrcref\texplicit\tcmp\tf",
                     "NextMethod\t[[|[[\tsrcref%3Bsrcref\texplicit\tcmp\tf",
                     "UseMethod\tlength\t%\texplicit\tcmp\tf"):
            errors, _ = self.cd.check([self.log([line])], table)
            self.assertEqual(len(errors), 1, (line, errors))
            self.assertIn("<object>", errors[0])

    def test_a_nextmethod_s_category_is_its_whole_class_vector_s(self):
        k = self.cd.keys
        # the classes before the current method's decide the category, the
        # ones after it the rows: an object's class used up is still the
        # object's (no `default` row demanded for it)
        self.assertEqual(k("NextMethod", "[|[", [], True, ["factor"]), [("[", "<object>")])
        self.assertEqual(k("NextMethod", "[|[", ["srcref"], True, ["foo"]), [("[", "<object>")])
        self.assertEqual(k("NextMethod", "$|$", [], True, ["simpleError", "error", "condition"]),
                         [("$", "<condition>")])
        self.assertEqual(k("NextMethod", "[[|[[", [], True, ["srcref"]), [("[[", "default")])
        # the log's `skipped;tried`, or all tried when the method's class
        # was not found
        table = {("[", "<object>", "cmpCall"): "object"}
        for classes in ("factor;", "foo;bar", "foo,bar"):
            line = f"NextMethod\t[|[\t{classes}\texplicit\tcmp\tcmpCall"
            self.assertEqual(self.cd.check([self.log([line])], table)[0], [], line)
        table = {("[[", "srcref", "*"): "watch", ("[[", "default", "*"): "watch"}
        self.assertEqual(self.cd.check([self.log(["NextMethod\t[[|[[\tsrcref;\texplicit\tcmp\tf",
                                                  "NextMethod\t[[|[[\tsrcref\texplicit\tcmp\tf"])], table)[0], [])
        errors, _ = self.cd.check([self.log(["NextMethod\t[[|[[\tsrcref;\texplicit\tcmp\tf"])],
                                  {("[[", "srcref", "*"): "watch"})
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("[[ on default", errors[0])
        # the check demands each: a table with the operator's rows alone
        # fails the group's name, a table without the default NextMethod's
        table = {("==", "srcref", "*"): "watch"}
        errors, _ = self.cd.check([self.log(["group\t==|Ops\tsrcref\texplicit\tcmp\tf"])], table)
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("Ops on srcref", errors[0])
        errors, _ = self.cd.check([self.log(["NextMethod\t==|==\tsrcref\texplicit\tcmp\tf"])], table)
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("== on default", errors[0])

    def test_check_names_each_unlisted_pair_once_and_skips_user_lines(self):
        table = {("as.list", "call", "*"): "watch", ("as.list", "default", "*"): "watch"}
        path = self.log([
            "UseMethod\tas.list\tcall\timplicit\tcmp\tmayCallBrowserList",
            "UseMethod\tunique\tcharacter\timplicit\tcmp\tfindLocalsList",
            "UseMethod\tunique\tcharacter\timplicit\tcmp\tfindLocalsList",
            "UseMethod\tprint\tpairlist\timplicit\tuser\tf",
        ])
        errors, counts = self.cd.check([path], table)
        self.assertEqual(counts, {"lines": 4, "cmp": 3, "user": 1})
        self.assertEqual(len(errors), 2, errors)
        self.assertTrue(any("unique on character" in e and "2 time(s)" in e for e in errors), errors)
        self.assertTrue(any("unique on default" in e for e in errors), errors)
        self.assertFalse(any("print" in e for e in errors), errors)
        self.assertEqual(self.cd.check([path], {**table, ("unique", "character", "*"): "watch",
                                                ("unique", "default", "*"): "watch"}), ([], counts))

    def test_an_object_is_listed_only_at_the_functions_its_rows_name(self):
        table = {("length", "<object>", "checkConst"): "object", ("==", "<object>", "getInlineInfo"): "object"}
        ok = ["internal\tlength\tcls\texplicit\tcmp\tcheckConst",
              "group\t==|Ops\tframename\texplicit\tcmp\tgetInlineInfo"]
        self.assertEqual(self.cd.check([self.log(ok)], table)[0], [])
        # the same generic on an object at another site, or another
        # operator of the group at the same one
        for line in ("internal\tlength\timplist\texplicit\tcmp\tfindHomeNS",
                     "group\t>|Ops\tcls\texplicit\tcmp\tgetInlineInfo",
                     "group\t==|Ops\tframename\texplicit\tcmp\tgetInlineHandler"):
            errors, _ = self.cd.check([self.log([line])], table)
            self.assertEqual(len(errors), 1, (line, errors))
            self.assertIn("no hand-off covers", errors[0])

    def test_check_fails_a_malformed_line_and_a_log_under_its_floor(self):
        errors, _ = self.cd.check([self.log(["UseMethod\tas.list\tcall"])], {})
        self.assertEqual(len(errors), 1)
        self.assertIn("no kind", errors[0])
        # a kind dispatch_log.rs's SearchKind does not write
        errors, _ = self.cd.check([self.log(["usemethod\tas.list\tcall\timplicit\tcmp\tf"])], {})
        self.assertEqual(len(errors), 1)
        self.assertIn("no kind", errors[0])
        errors, counts = self.cd.check([self.log([])], {}, floor=1)
        self.assertEqual(counts["lines"], 0)
        self.assertIn("fewer than 1", errors[0])

    def test_check_fails_a_log_that_does_not_exist(self):
        import io
        from unittest import mock
        missing = self.log([]) + ".none"
        errors, counts = self.cd.check([missing], {})
        self.assertEqual(counts["lines"], 0)
        self.assertEqual(len(errors), 1, errors)
        self.assertIn(f"{missing}: no such dispatch log", errors[0])
        # as the command line's --check, with its floor of 0
        with mock.patch("sys.stdout", new_callable=io.StringIO) as out:
            self.assertEqual(self.cd.main(["--check", missing]), 1)
        self.assertIn("no such dispatch log", out.getvalue())

    def test_the_logs_and_the_table_read_as_utf_8_in_any_locale(self):
        # a class and a function of non-ASCII names, and a byte that is no
        # UTF-8 (replaced, as the writer's from_utf8_lossy would have)
        import subprocess
        import tempfile
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        log, table = os.path.join(tmp.name, "log.txt"), os.path.join(tmp.name, "table.txt")
        with open(log, "wb") as f:
            f.write("UseMethod\tas.list\tcallé\timplicit\tcmp\tfé\n".encode())
            f.write(b"UseMethod\tas.list\tcall\xff\timplicit\tcmp\tf\n")
        with open(table, "wb") as f:
            f.write("# a comment: é\nas.list\tcallé\t*\twatch\tsite é\nas.list\tdefault\t*\twatch\tx\n".encode())
        prog = ("import importlib.util, sys; spec = importlib.util.spec_from_file_location('m', sys.argv[1]); "
                "m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m); "
                "errors, counts = m.check([sys.argv[2]], m.read_table(sys.argv[3])); "
                "print(counts['lines'], len(errors)); print(errors[0].encode('ascii', 'backslashreplace').decode())")
        # an ASCII locale, without Python's coercion of it to UTF-8
        env = {**os.environ, "LC_ALL": "C", "PYTHONCOERCECLOCALE": "0", "PYTHONUTF8": "0"}
        p = subprocess.run([sys.executable, "-c", prog, os.path.join(rt.ROOT, "scripts", "rt-cmp-dispatch.py"), log, table],
                           env=env, capture_output=True, text=True)
        self.assertEqual(p.returncode, 0, p.stderr)
        first, second = p.stdout.splitlines()
        self.assertEqual(first, "2 1")
        self.assertIn("as.list on call\\ufffd", second)

    def test_the_table_is_well_formed_and_reads_back(self):
        table = self.cd.read_table()
        self.assertIn(("as.list", "call", "*"), table)
        self.assertIn(("unique", "character", "*"), table)
        self.assertEqual(table[("length", "srcref", "*")], "watch")
        self.assertEqual(table[("$", "<object>", "findHomeNS")], "object")
        for (generic, klass, fun), status in table.items():
            self.assertIn(status, self.cd.STATUSES)
            self.assertTrue(klass not in self.cd.OWN_CLASSES or status == "watch", (generic, klass))
            self.assertEqual(status == "object", fun != "*", (generic, klass, fun))
        # the generic's `default` is watched wherever a class of it is
        for (generic, klass, _), status in table.items():
            if status == "watch":
                self.assertEqual(table.get((generic, "default", "*")), "watch", generic)
        bad = self.log(["as.list\tcall\t*\twatch"])
        with self.assertRaises(ValueError):
            self.cd.read_table(bad)
        twice = self.log(["as.list\tcall\t*\twatch\tx", "as.list\tcall\t*\tsignal\ty"])
        with self.assertRaises(ValueError):
            self.cd.read_table(twice)
        unknown = self.log(["as.list\tcall\t*\tmaybe\tx"])
        with self.assertRaises(ValueError):
            self.cd.read_table(unknown)
        # a byte that is no UTF-8 (a log's replaced byte would match it)
        latin1 = self.log([])
        with open(latin1, "wb") as f:
            f.write(b"as.list\tcall\xe9\t*\twatch\tx\n")
        with self.assertRaisesRegex(ValueError, "not UTF-8"):
            self.cd.read_table(latin1)
        # an object row names its function, and only an object row does
        for row in ("length\t<object>\t*\tobject\tx", "as.list\tcall\tcmpCall\twatch\tx"):
            with self.assertRaises(ValueError):
                self.cd.read_table(self.log([row]))

    def test_rt_ci_logs_the_always_step_and_runs_the_compile_of_every_closure(self):
        crates = ["robigo-rt", "robigo-rtapi"]
        steps = rt.steps(crates)
        always = [s for s in steps if s[1].get("ROBIGO_RT_COMPILER") == "always"]
        self.assertEqual(len(always), 1)
        self.assertEqual(always[0][1]["ROBIGO_DISPATCH_LOG"], rt.DISPATCH_LOG)
        mine = [s for s in steps if s[2][:2] == ["python3", "scripts/rt-cmp-dispatch.py"]]
        self.assertEqual(len(mine), 1)
        title, env, cmd = mine[0]
        self.assertEqual(cmd[2:], ["--robigo-rt", rt.rt_binary()])
        self.assertIn(title, [s[0] for s in rt.shard_steps(crates, "jit")])
        tree = [s[0] for s in steps].index("base's database tree, written by this robigo-rt (scripts/rt-home-db.sh)")
        self.assertLess(tree, steps.index(mine[0]))
        self.assertEqual(rt.CMP_DISPATCH, os.path.relpath(self.cd.TABLE, self.cd.ROOT))

    def test_run_steps_checks_the_log_and_fails_a_pair_the_table_does_not_list(self):
        import contextlib, io
        from unittest import mock
        path = self.log([])
        line = "UseMethod\tas.list\tcall\timplicit\tcmp\tmayCallBrowserList\n"

        def run(cmd, **kw):
            with open(path, "w") as f:
                f.write(line * n)
            return mock.Mock(returncode=0)
        for n, table, want in ((3, None, 0), (3, {}, 1), (0, None, 1)):
            done = []
            out = io.StringIO()
            tab = self.cd.read_table() if table is None else table
            with mock.patch.object(rt.subprocess, "run", run), mock.patch.object(rt, "DISPATCH_FLOOR", 1), \
                    mock.patch.object(rt.rt_cmp_dispatch, "read_table", return_value=tab), \
                    contextlib.redirect_stdout(out):
                got = rt.run_steps([("always", {"ROBIGO_DISPATCH_LOG": path}, ["true"])], done)
            self.assertEqual(got, want, (n, table, out.getvalue()))
            self.assertEqual(done[-1][2], want == 0)
            self.assertFalse(os.path.exists(path))


class JitSweep(unittest.TestCase):
    """scripts/rt-jit-sweep.py: the JIT's compile of malformed calls of
    cmp.R's handlers, routed and by cmp.R, against GNU R's recording."""

    @classmethod
    def setUpClass(cls):
        spec_ = importlib.util.spec_from_file_location("rt_jit_sweep", HERE / "rt-jit-sweep.py")
        cls.js = importlib.util.module_from_spec(spec_)
        spec_.loader.exec_module(cls.js)

    def test_rt_ci_runs_it_in_the_jit_shard_after_the_tree(self):
        crates = ["robigo-rt", "robigo-rtapi"]
        steps = rt.steps(crates)
        mine = [s for s in steps if s[2][:2] == ["python3", "scripts/rt-jit-sweep.py"]]
        self.assertEqual(len(mine), 1)
        title, env, cmd = mine[0]
        self.assertEqual(cmd[2:], ["--robigo-rt", rt.rt_binary()])
        self.assertEqual(env, {})
        self.assertIn(title, [s[0] for s in rt.shard_steps(crates, "jit")])
        tree = [s[0] for s in steps].index("base's database tree, written by this robigo-rt (scripts/rt-home-db.sh)")
        self.assertLess(tree, steps.index(mine[0]))

    def test_the_recording_is_whole(self):
        rec = self.js.read_recording()
        self.assertGreaterEqual(rec["count"], 10000)
        self.assertEqual(rec["value"], self.js.VALUE)
        # GNU R stops on a ninth of the forms, of each handler's kind
        self.assertGreater(len(rec["stops"]), 1000)
        # (`$`'s "bytes" name: a head alone in its handler meets every kind;
        # `&&` with one argument, break in a running loop)
        for id_ in (".Internal/0", "if/1", "for/2/mis1", "return/1/mis1", "$/2/long2", "<<-/target:call0",
                    "<-/placefun:bytes", "$/2/bytes2", "loop:&&/break/a1/repeat", "loop:(/break/a2/inner"):
            self.assertEqual(id_ in rec["stops"], id_ not in ("return/1/mis1", "loop:(/break/a2/inner"), id_)

    def test_the_handler_table_is_shape_rs(self):
        # the script's HANDLERS (its cut's classes) against robigo-rt's
        # Handler::of and MATH1, head by head
        with open(self.js.SCRIPT) as f:
            text = f.read()
        table = text[text.index("HANDLERS <- list(\n"):text.index("\n)\n", text.index("HANDLERS <- list(\n"))]
        script = {}
        for m in re.finditer(r"^    (\w+) = c\(([^)]*)\),?$", table, re.M):
            for h in re.findall(r'"([^"]*)"', m.group(2)):
                script[h] = m.group(1)
        with open(HERE.parent / "crates/robigo-rt/src/compile/shape.rs") as f:
            rs = f.read()
        body = rs[rs.index("    pub(super) fn of(name: &[u8]) -> Handler {"):]
        body = body[:body.index("\n    }\n")]
        math1 = rs[rs.index("const MATH1: &[&[u8]] = &["):]
        math1 = re.findall(r'b"([^"]*)"', math1[:math1.index("];")])
        shape = {}
        for m in re.finditer(r"((?:\|?\s*b\"[^\"]*\"\s*)+)=> (\w+),", body):
            for h in re.findall(r'b"([^"]*)"', m.group(1)):
                shape[h] = m.group(2)
        self.assertIn("f if MATH1.contains(&f) => Prim,", body)
        for h in math1:
            shape[h] = "Prim"
        self.assertGreater(len(shape), 80)
        self.assertEqual(script, shape)

    def test_the_script_covers_every_handler_table(self):
        src = self.js.SCRIPT
        with open(src) as f:
            text = f.read()
        for table in ("inlineHandlers", "getterInlineHandlers", "setterInlineHandlers"):
            self.assertIn(f"cns${table}", text)
        self.assertIn("ROBIGO_SWEEP_SHARD", text)

    def judge(self, always, auto, ho=None, bad=(), watched=None, stops=("a",), runs=None, output=None, known=()):
        ids = list(always)
        rec = {"count": len(ids), "sha": self.js.ids_digest(ids), "value": "2", "stops": set(stops)}
        runs = runs or {}
        rows = {"always": {k: (v, "2", "V:1") for k, v in always.items()},
                "auto": {k: (v, "2", runs.get(k, "V:1")) for k, v in auto.items()}}
        ho = {} if ho is None else ho
        kept = sum(1 for k in auto if not ho.get(k))
        return self.js.judge(rec, {len(ids)}, rows, ids, ho, list(bad), kept if watched is None else watched,
                             output, known)

    def test_known_stops_excuse_the_runtime_gap_and_must_excuse_something(self):
        import re
        # `k/1` GNU R stops on, robigo-rt's cmp.R compiles (always), V2
        # kept (auto): excused by its pattern, and by no other
        always, auto = {"a": "language", "k/1": "bytecode"}, {"a": "language", "k/1": "language"}
        stops = ("a", "k/1")
        got = self.judge(always, auto, {"a": ["stop"]}, stops=stops)
        self.assertTrue(any(p.startswith("always: outcome: k/1") for p in got), got)
        self.assertTrue(any(p.startswith("auto: stop kept: k/1") for p in got), got)
        known = [(r"^k/", "a gap")]
        self.assertEqual(self.judge(always, auto, {"a": ["stop"]}, stops=stops, known=known), [])
        # a pattern that excuses nothing: the gap is fixed
        got = self.judge({"a": "language", "b": "bytecode"}, {"a": "language", "b": "language"}, {"a": ["stop"]},
                         known=known)
        self.assertTrue(any(p.startswith("known stop: ^k/: excused no form") for p in got), got)
        # a known form GNU R compiles is not excused
        got = self.judge({"a": "language", "k/1": "language"}, {"a": "language", "k/1": "language"},
                         {"a": ["stop"], "k/1": ["stop"]}, known=known)
        self.assertTrue(any(p.startswith("always: outcome: k/1") for p in got), got)
        # the script's own patterns each name the gap, and its ids are the
        # recording's: each excuses a form GNU R stops on
        rec = self.js.read_recording()
        for pat, why in self.js.KNOWN_STOPS:
            self.assertTrue(why, pat)
            self.assertTrue(any(re.search(pat, i) for i in rec["stops"]), pat)

    def test_runs_are_gnu_rs_but_for_known_runs_that_must_excuse_something(self):
        # `a` stopped by cmp.R and handed off; the two checked forms kept
        always = {"a": "language", "m:x": "bytecode", "top:m:y": "bytecode"}
        auto = {k: "language" for k in always}
        ids = list(always)
        rec = {"count": 3, "sha": self.js.ids_digest(ids), "value": "2", "stops": {"a"},
               "runs": {"m:x": "V:1", "top:m:y": "V:2"}}
        f13 = "ERROR: robigo: translating a complex assignment with a getter or setter whose end is dead code (x)"

        def judge(runs, known, values=None):
            rows = {m: {k: (always[k] if m == "always" else auto[k], (values or {}).get(k, "2"), runs.get(k, "V:1"))
                        for k in ids} for m in ("always", "auto")}
            stats = {}
            got = self.js.judge(rec, {3}, rows, ids, {"a": ["stop"]}, [], 2, None, (), known, stats)
            return got, stats

        known = [(r"^top:m:", r"^ERROR: robigo: translating a complex assignment", "f13")]
        # every run GNU R's
        got, stats = judge({"top:m:y": "V:2"}, known)
        self.assertEqual([p for p in got if not p.startswith("known run")], [])
        self.assertTrue(any(p.startswith("known run: ^top:m:: excused no run") for p in got), got)
        self.assertEqual(stats, {"runs": 2, "excused_runs": 0, "excused_values": 0})
        # a silent wrong value, in a closure: a problem, though auto is always's
        got, _ = judge({"m:x": "V:9", "top:m:y": f13}, known)
        self.assertEqual(got, ["always: run: m:x: 'V:9', GNU R's 'V:1'"])
        # f13's loud refusal at top level: excused, and counted
        got, stats = judge({"top:m:y": f13}, known)
        self.assertEqual(got, [])
        self.assertEqual(stats["excused_runs"], 1)
        # but not in a closure, nor another error at top level
        got, _ = judge({"m:x": f13, "top:m:y": "ERROR: subscript out of bounds"}, known)
        self.assertEqual(sorted(p.split(":")[2].strip() for p in got if p.startswith("always: run")), ["m", "top"])
        # a closure's row: the refusal at each call, f(1L)'s value too, is
        # excused in both modes; a value of another error, or a form the
        # row does not name, is not
        rows2 = known + [(r"^m:", r"^ERROR: robigo: translating a complex assignment", "f13")]
        got, stats = judge({"m:x": f13, "top:m:y": "V:2"}, rows2, {"m:x": f13})
        self.assertEqual([p for p in got if not p.startswith("known run: ^top:m:")], [])
        self.assertEqual((stats["excused_runs"], stats["excused_values"]), (1, 2))
        got, _ = judge({"m:x": f13, "top:m:y": "V:2"}, rows2, {"m:x": "ERROR: subscript out of bounds"})
        self.assertEqual(sorted(p.split(":")[0] for p in got if ": value: " in p), ["always", "auto"])
        got, _ = judge({"m:x": f13, "top:m:y": "V:2"}, known, {"m:x": f13})
        self.assertTrue(any(p.startswith("always: value: m:x") for p in got), got)
        # the script's own rows (each excusing some run), and the
        # recording has the runs of the forms RUN_CHECKED names
        rec = self.js.read_recording()
        self.assertGreaterEqual(len(rec["runs"]), 1184)
        self.assertTrue(all(re.search(self.js.RUN_CHECKED, i) for i in rec["runs"]))
        for ip, rp, why in self.js.KNOWN_RUNS:
            self.assertTrue(why, ip)
            self.assertTrue(any(re.search(ip, i) for i in rec["runs"]), ip)

    def test_judge_passes_the_routing_that_matches(self):
        # `a` stopped by cmp.R and handed off; `b` kept by V2
        got = self.judge({"a": "language", "b": "bytecode"}, {"a": "language", "b": "language"}, {"a": ["stop"]})
        self.assertEqual(got, [])

    def test_judge_fails_each_kind_of_difference(self):
        cases = [
            # always is not GNU R's
            (({"a": "bytecode", "b": "bytecode"}, {"a": "bytecode", "b": "language"}, {"a": ["check-call"]}),
             "always: outcome: a"),
            # V2 kept a compile cmp.R stops on
            (({"a": "language", "b": "bytecode"}, {"a": "language", "b": "language"}, {}), "auto: stop kept: a"),
            # a stop hand-off of a form cmp.R compiles
            (({"a": "language", "b": "bytecode"}, {"a": "language", "b": "bytecode"}, {"a": ["stop"], "b": ["stop"]}),
             "auto: false stop: b"),
            # a hand-off whose compile did not keep byte code
            (({"a": "language", "b": "bytecode"}, {"a": "language", "b": "language"},
              {"a": ["stop"], "b": ["dispatch"]}), "auto: outcome: b"),
        ]
        for args, want in cases:
            got = self.judge(*args)
            self.assertTrue(any(p.startswith(want) for p in got), (want, got))
        got = self.judge({"a": "language", "b": "bytecode"}, {"a": "language", "b": "language"}, {"a": ["stop"]},
                         bad=["violation\t--vanilla\tf\ta condition was signalled"])
        self.assertTrue(any(p.startswith("witness: violation") for p in got), got)
        got = self.judge({"a": "language", "b": "bytecode"}, {"a": "language", "b": "language"}, {"a": ["stop"]},
                         watched=0)
        self.assertTrue(any(p.startswith("witness: watched") for p in got), got)
        # the run of a form: its value, and what it printed, as always's
        got = self.judge({"a": "language", "b": "bytecode"}, {"a": "language", "b": "language"}, {"a": ["stop"]},
                         runs={"b": "I:NULL"})
        self.assertTrue(any(p.startswith("auto: run: b") for p in got), got)
        got = self.judge({"a": "language", "b": "bytecode"}, {"a": "language", "b": "language"}, {"a": ["stop"]},
                         output={"always": {"b": ["Warning in f(1000L) :"]}, "auto": {"b": []}})
        self.assertTrue(any(p.startswith("auto: output: b") for p in got), got)
        # a plain auto run (no witness) that differs from the witnessed one:
        # the witness ran other code than a plain run runs
        always, auto = {"a": "language", "b": "bytecode"}, {"a": "language", "b": "language"}
        ids = list(always)
        rec = {"count": 2, "sha": self.js.ids_digest(ids), "value": "2", "stops": {"a"}}
        rows = {"always": {k: (v, "2", "V:1") for k, v in always.items()},
                "auto": {k: (v, "2", "V:1") for k, v in auto.items()},
                "plain": {k: (v, "2", "V:2" if k == "b" else "V:1") for k, v in auto.items()}}
        got = self.js.judge(rec, {2}, rows, ids, {"a": ["stop"]}, [], 1, None, ())
        self.assertEqual([p for p in got if p.startswith("plain: run: b")], got)
        rows["plain"] = dict(rows["auto"])
        out = {"always": {}, "auto": {}, "plain": {"b": ["Warning in f(1000L) :"]}}
        got = self.js.judge(rec, {2}, rows, ids, {"a": ["stop"]}, [], 1, out, ())
        self.assertEqual([p for p in got if p.startswith("plain: output: b")], got)
        del rows["plain"]["b"]
        got = self.js.judge(rec, {2}, rows, ids, {"a": ["stop"]}, [], 1, None, ())
        self.assertTrue(any(p.startswith("plain: forms run: 1 of 2") for p in got), got)
        # forms that did not run, or other ids than the recording's
        rec = {"count": 3, "sha": "x", "value": "2", "stops": set()}
        got = self.js.judge(rec, {2}, {"always": {}, "auto": {}}, ["a", "b"], {}, [], 0)
        self.assertTrue(any("re-record" in p for p in got), got)
        self.assertTrue(any(p.startswith("always: forms run: 0 of 3") for p in got), got)

    def test_rows_and_output_are_the_scripts(self):
        count, rows = self.js.parse_rows("forms\t2\na\tbytecode\t2\tV:1\nb\tlanguage\t2\t-\nnoise\n")
        self.assertEqual((count, rows), (2, [("a", "bytecode", "2", "V:1"), ("b", "language", "2", "-")]))
        got = self.js.form_output("before\n#form\ta\n#form\tb\nWarning in g() :\n  w\n")
        self.assertEqual(got, {"a": [], "b": ["Warning in g() :", "  w"]})

    def test_handoffs_are_the_forms_marked_before_them(self):
        import tempfile
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        path = os.path.join(d.name, "h.txt")
        with open(path, "w") as f:
            f.write("--vanilla\tbrowser\n#form\ta\n#form\tb\n--vanilla\tstop\n--vanilla\tcheck-call\n"
                    "#form\tb\trun\n--vanilla\tstop\n")
        self.assertEqual(self.js.handoffs(path), {"b": ["stop", "check-call"]})
        self.assertEqual(self.js.handoffs(os.path.join(d.name, "none")), {})


class OvershootReportOnly(unittest.TestCase):
    """scripts/rt-overshoot.py's report-only programs (benchmarks/rt/mem-report):
    reported, their overshoot never failing the step (a missing report
    does); nothing in benchmarks/rt/mem is one."""

    @classmethod
    def setUpClass(cls):
        spec_ = importlib.util.spec_from_file_location("rt_overshoot", HERE / "rt-overshoot.py")
        cls.ov = importlib.util.module_from_spec(spec_)
        spec_.loader.exec_module(cls.ov)

    def result(self, program, over):
        return {"program": program, "profile": "eval", "exit": 0, "collections": 1, "max": 40 << 20,
                "live": 1 << 20, "total": 40 << 20, "over": over, "exit_due": None, "ratio": 1.2}

    def test_a_report_only_program_over_the_bound_never_fails_the_step(self):
        p = "benchmarks/rt/mem-report/x.R"
        report = {p: ("a family", "a PR")}
        self.assertEqual(self.ov.verdict([self.result(p, 1)], report), 0)
        # the same result for a gated program fails it, and so does a gated
        # program's missing report beside a report-only one
        self.assertEqual(self.ov.verdict([self.result("benchmarks/rt/mem/x.R", 1)], report), 1)
        self.assertEqual(self.ov.verdict([self.result(p, 1), {"program": "tests/rt/a.R", "error": "timeout"}], report), 1)
        # a report-only program that gives no report, or times out, fails it
        # too: its number is missing, not merely over
        self.assertEqual(self.ov.verdict([{"program": p, "error": "timeout"}], report), 1)
        self.assertEqual(self.ov.verdict([{"program": p, "error": "no report (exit 1)"}], report), 1)

    def test_every_mem_report_program_names_its_family_and_cure_and_is_run(self):
        d = Path(self.ov.ROOT) / "benchmarks" / "rt" / "mem-report"
        files = sorted(f.name for f in d.glob("*.R")) if d.is_dir() else []
        report = self.ov.report_only()
        self.assertEqual(sorted(os.path.basename(p) for p in report), files)
        for p, (family, cure) in report.items():
            self.assertTrue(family.strip() and cure.strip(), p)
        import tempfile
        with tempfile.TemporaryDirectory() as tmp:
            names = {n for n, _ in self.ov.programs(tmp)}
        self.assertTrue(set(report) <= names)
        # Every E4 program originally in mem-report has graduated to mem/.
        mem = {f.name for f in (Path(self.ov.ROOT) / "benchmarks" / "rt" / "mem").glob("*.R")}
        self.assertTrue({"ascharacter1e6.R", "c1e6.R", "format1e6.R", "sprintf1e6.R", "strsplit1e6.R"} <= mem)

    def test_nothing_in_mem_is_report_only(self):
        d = Path(self.ov.ROOT) / "benchmarks" / "rt" / "mem"
        for f in sorted(d.glob("*.R")):
            self.assertIsNone(self.ov.report_header(os.path.join("benchmarks", "rt", "mem", f.name)), f.name)


class CompileFailExpectations(unittest.TestCase):
    def test_no_expectation_depends_on_rust_src(self):
        found = rust_src_snippets(HERE.parent)
        self.assertEqual(found, [], "a compile-fail expectation quotes the standard library's source under a "
                         "$RUST/ location, which rustc shows only with the rust-src component: CI's toolchain has "
                         "none, so the test fails there. Keep the location line and drop the `|` lines under it "
                         "(or re-bless without rust-src: `rustup component remove rust-src`, then "
                         "TRYBUILD=overwrite):\n  " + "\n  ".join(found))

    def test_a_quoted_std_source_is_found_and_a_bare_location_is_not(self):
        import tempfile
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        ui = root / "crates/x/tests/ui"
        ui.mkdir(parents=True)
        # what B's machine wrote (#954), and what CI prints
        (ui / "with-rust-src.stderr").write_text(
            "note: required because it appears within the type `PhantomData<*const ()>`\n"
            " --> $RUST/core/src/marker.rs\n  |\n  | pub struct PhantomData<T: PointeeSized>;\n"
            "  |            ^^^^^^^^^^^\nnote: next\n")
        (ui / "without.stderr").write_text(
            "note: required because it appears within the type `PhantomData<*const ()>`\n"
            " --> $RUST/core/src/marker.rs\nnote: required because it appears within the type `X`\n"
            " --> src/clib.rs\n  |\n  | struct X {\n")
        self.assertEqual(rust_src_snippets(root),
                         ["crates/x/tests/ui/with-rust-src.stderr:2: --> $RUST/core/src/marker.rs "
                          "(and the source under it)"])

class BuildOraclePull(unittest.TestCase):
    """scripts/build-oracle.sh --pull: a failed pull names the ref, the
    login for an auth error, and the local build (docker faked on PATH)."""

    def run_pull(self, docker_stderr):
        import subprocess
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            fake = Path(d, "docker")
            fake.write_text("#!/bin/sh\n[ \"$1\" = pull ] || exit 3\n"
                            f"echo '{docker_stderr}' >&2\nexit 1\n")
            fake.chmod(0o755)
            env = dict(os.environ, PATH=f"{d}:{os.environ['PATH']}", HOME=d)
            return subprocess.run([str(HERE / "build-oracle.sh"), "--pull", "4.6.2"], env=env,
                                  capture_output=True, text=True)

    def test_auth_error_says_login_and_fallback(self):
        p = self.run_pull("Error response from daemon: Head \"https://ghcr.io/v2/x\": unauthorized")
        self.assertEqual(p.returncode, 1)
        self.assertIn("unauthorized", p.stderr)  # docker's own error is kept
        self.assertRegex(p.stderr, r"docker pull ghcr\.io/\S+:oracle-4\.6\.2-\S+ failed")
        self.assertIn("docker login ghcr.io", p.stderr)
        self.assertIn("scripts/build-oracle.sh --image 4.6.2", p.stderr)

    def test_other_error_gives_fallback_without_login(self):
        p = self.run_pull("Error response from daemon: manifest unknown")
        self.assertEqual(p.returncode, 1)
        self.assertNotIn("docker login", p.stderr)
        self.assertIn("scripts/build-oracle.sh --image 4.6.2", p.stderr)


class CiImageEnsure(unittest.TestCase):
    """scripts/ci-image.sh ensure: only a tag the registry says it lacks is
    built and pushed; another failure (an auth or network error) stops,
    since a rebuild would push over a tag that exists with other packages,
    and caches key on the tag. docker faked on PATH."""

    def ensure(self, inspect_err):
        import subprocess
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            log = Path(d, "calls")
            fake = Path(d, "docker")
            fake.write_text("#!/bin/sh\n"
                            f"echo \"$*\" >> {log}\n"
                            "case \"$1 $2\" in\n"
                            f"  'manifest inspect') echo '{inspect_err}' >&2; exit 1 ;;\n"
                            "esac\n"
                            "exit 0\n")
            fake.chmod(0o755)
            env = dict(os.environ, PATH=f"{d}:{os.environ['PATH']}")
            p = subprocess.run([str(HERE / "ci-image.sh"), "ensure"], env=env, capture_output=True, text=True)
            calls = log.read_text().splitlines() if log.exists() else []
            return p, calls

    def test_a_missing_tag_is_built_and_pushed(self):
        p, calls = self.ensure("manifest unknown")
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertTrue(any(c.startswith("build ") for c in calls), calls)
        self.assertTrue(any(c.startswith("push ") for c in calls), calls)

    def test_a_registry_error_builds_nothing(self):
        # (docker's "no such manifest" also stands for an unauthorized or
        # unexpected answer: not proof the tag is missing)
        for err in ("unauthorized: authentication required", "no such manifest: ghcr.io/x:y"):
            p, calls = self.ensure(err)
            self.assertNotEqual(p.returncode, 0, err)
            self.assertFalse([c for c in calls if c.startswith(("build ", "push "))], (err, calls))
        p, calls = self.ensure("unauthorized: authentication required")
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("cannot tell whether", p.stderr)
        self.assertFalse([c for c in calls if c.startswith(("build ", "push "))], calls)


if __name__ == "__main__":
    unittest.main()
