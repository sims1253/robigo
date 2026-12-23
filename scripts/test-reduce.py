#!/usr/bin/env python3
"""Tests of scripts/rast.py, scripts/rcheck.py, scripts/reduce.py and
scripts/fuzz-eval.py --bisect.

    python3 scripts/test-reduce.py

They need GNU R (Rscript; the oracle test: 4.6.2, else it is skipped) but no
robigo: a stand-in "robigo" runs GNU R and corrupts its output in one tier,
or crashes on one word, so each failure the reducer preserves is known.
"""
import atexit
import pathlib
import random
import shutil
import stat
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))
import fuzz_gen  # noqa: E402
import rast  # noqa: E402
import rcheck  # noqa: E402

RSCRIPT = str(rcheck.find_oracle())
TMP = pathlib.Path(tempfile.mkdtemp(prefix="robigo-test-reduce-"))
atexit.register(shutil.rmtree, TMP, ignore_errors=True)
NOISE = """a <- 1:10
b <- sum(a) # 55
print(b)
f <- function(x, y = 2) {
    z <- x * y
    w <- z - 1
    z
}
print(f(3))
"""


def fake(name, body):
    """A robigo stand-in: bash BODY with $f the script, $out GNU R's stdout."""
    p = TMP / name
    p.write_text(f"""#!/bin/bash
f="${{@: -1}}"
out=$("{RSCRIPT}" --vanilla "$f" 2>/tmp/null-{name}-$$); st=$?
err=$(cat /tmp/null-{name}-$$); rm -f /tmp/null-{name}-$$
{body}
printf '%s\\n' "$out"; [ -n "$err" ] && printf '%s\\n' "$err" >&2
exit $st
""")
    p.chmod(p.stat().st_mode | stat.S_IEXEC)
    return p


def reduce(args, expect_ok=True):
    r = subprocess.run([sys.executable, str(ROOT / "scripts/reduce.py"), *args, "--seconds", "300", "--jobs", "4"],
                       capture_output=True, text=True)
    if expect_ok:
        assert r.returncode == 0, r.stderr
    return r


def test_parse_seeds():
    p = rast.Parser(RSCRIPT)
    trees = []
    for f in sorted((ROOT / "tests/r").rglob("*.R")):
        t = p.parse(f.read_text(encoding="utf-8", errors="surrogateescape"), strict=True)
        if t:
            trees.append(t)
    assert len(trees) > 100, len(trees)
    pool = [x for t in trees for x in rast.fragments(t)]
    rnd = random.Random(7)
    n, parsed, round_trip = 300, 0, 0
    for _ in range(n):
        t = rnd.choice(trees)
        parsed += p.parse(rast.mutate(rnd, t, pool)) is not None
        d = p.parse(rast.insert_dead(rnd, t))
        round_trip += d is not None and rast.strip_dead(d) == t.src
    gen = sum(p.parse(fuzz_gen.program(rnd)) is not None for _ in range(100))
    p.close()
    print(f"  AST mutants parse {parsed}/{n}, EMI round trips {round_trip}/{n}, generated parse {gen}/100")
    assert parsed >= 0.95 * n and round_trip == n and gen == 100


def test_groups_and_hoists():
    p = rast.Parser(RSCRIPT)
    t = p.parse("g(1, b = 2, 3); h <- function(x, y) { x; y }\n")
    gs = rast.groups(t)
    texts = {g.render(set()) for g in gs} | {gs[0].render({1})}
    assert " h <- function(x, y) { x; y }\n" in texts, texts         # a statement and its `;`
    assert " \n" in texts, texts                                       # every top-level statement
    assert "g(); h <- function(x, y) { x; y }\n" in texts, texts      # call arguments
    assert "g(1, b = 2, 3); h <- function() { x; y }\n" in texts, texts  # formals
    assert "g(1, b = 2, 3); h <- function(x, y) {   }\n" in texts, texts  # a block's statements
    assert any(h.startswith("1;") for h in rast.hoists(t))
    assert all(p.parse(c) is not None for c in texts)
    p.close()


def test_signature_and_blame():
    exp = (b"[1] 1\n[1] 2\n", b"", 0)
    assert rcheck.signature(exp, (b"[1] 1\n[1] 3\n", b"", 0)) == ("out: '[1] 2' -> '[1] 3'",)
    assert rcheck.signature(exp, (b"[1] 1\n", b"", 0)) == ("out: '[1] 2' -> ''",)
    assert rcheck.signature(exp, (exp[0], b"Error\n", 1)) == ("err: '' -> 'Error'", "status: 0 -> 1")
    assert rcheck.signature(exp, (b"", b"E\n", 1), loose=True) == ("out", "err", "status")
    x, y = (b"a", b"", 0), (b"b", b"", 0)
    assert rcheck.blame({"jit": x, "vm": x, "interp": x}) is None
    assert rcheck.blame({"jit": y, "vm": x, "interp": x}) == ("jit", "interp")
    assert rcheck.blame({"jit": x, "vm": y, "interp": x}) == ("vm", "interp")
    assert rcheck.blame({"jit": x, "vm": x, "interp": y}) == ("interp", "vm")
    z = (b"c", b"", 0)
    assert rcheck.blame({"jit": x, "vm": y, "interp": z}) == ("all", "interp")


def test_tiers_all_differ_and_tier_crash():
    # every tier prints something else; a VM-only crash reduces in tiers mode
    robigo = fake("each", 'out="$out ${ROBIGO_REF_EVAL:-0}:${ROBIGO_JIT:-1}"')
    src = TMP / "t.R"
    src.write_text("print(1)\n")
    v = rcheck.Checker(robigo).tiers(src)
    assert v.kind == "diff" and v.key[:2] == ("tier", "all"), v
    robigo = fake("vmboom", 'if [ "$ROBIGO_JIT" = 0 ] && [ "${ROBIGO_REF_EVAL:-0}" != 1 ] && grep -q boom "$f"; then '
                  'echo "thread \'main\' panicked at src/vm.rs:1:1:" >&2; exit 101; fi')
    src = TMP / "tier-crash-0123456789.R"
    src.write_text(NOISE + "boom <- 1\n")
    small = reduce([str(src), "--robigo", str(robigo)]).stdout
    print(f"  vm-only crash: -> {small.strip()!r}")
    assert "boom" in small and len(small) < 20, small


def test_reduce_tiers():
    # the JIT tier alone prints 43 where R prints 42
    robigo = fake("jit42", 'if [ "${ROBIGO_REF_EVAL:-0}" != 1 ] && [ "${ROBIGO_JIT:-1}" != 0 ]; then out=${out//42/43}; fi')
    src = TMP / "tier-case.R"
    src.write_text(NOISE + "k <- function(v) v + 40\nprint(k(2))\n" + NOISE)
    r = reduce([str(src), "--robigo", str(robigo)])
    small = r.stdout
    print(f"  tiers: {len(src.read_text())} -> {len(small)} bytes: {small.strip()!r}")
    assert small == "k <- function(v) v + 40\nk(2)\n", small
    assert (TMP / "tier-case.min.R").read_text() == small


def test_tier_variants():
    # the JIT tier is right by default and wrong with -summary: blamed as
    # that ROBIGO_JIT_OPT variant (its seed out of the key); the reproducer's
    # .opt makes the reducer run the same variant
    robigo = fake("nosum", 'case "$ROBIGO_JIT_OPT" in *-summary*) out=${out//42/43};; esac')
    src = TMP / "t.R"
    src.write_text("print(42)\n")
    assert rcheck.Checker(robigo, variants=["eager,verify"]).tiers(src).kind == "ok"
    v = rcheck.Checker(robigo, variants=["eager,verify", "eager,-summary,sample=17:0.5"]).tiers(src)
    assert v.kind == "diff" and v.key[:2] == ("tier", "jit[eager,-summary,sample]"), v
    assert v.detail.startswith("[jit ROBIGO_JIT_OPT=eager,-summary,sample=17:0.5]\n"), v.detail
    assert rcheck.opt_class("verify,only=ab:cd") == "verify,only"
    src = TMP / "tier-variant.R"
    src.write_text(NOISE + "k <- function(v) v + 40\nprint(k(2))\n" + NOISE)
    src.with_suffix(".opt").write_text("eager,-summary")
    small = reduce([str(src), "--robigo", str(robigo)]).stdout
    print(f"  variant: -> {small.strip()!r}")
    assert small == "k <- function(v) v + 40\nk(2)\n", small


def test_bisect():
    # of three sites the report lists, native code of bbbb... alone changes
    # 42 into 43: --bisect names it, and only it
    report = ("== robigo JIT report: 3 loops (2 native), 0 closures (0 native)\n"
              "loop    aaaaaaaaaaaaaaaa native     runs 1, deopts 0, compiled 1 in 0.10 ms | for (i in 1:3) a\n"
              "loop    bbbbbbbbbbbbbbbb native     runs 2, deopts 1, compiled 1 in 0.10 ms (at Call 1) | while (b) b\n"
              "loop    cccccccccccccccc never      unsupported op | repeat c")
    robigo = fake("bisect", f"""
if [ "$ROBIGO_JIT" != 0 ] && [ "$ROBIGO_COMPILE" != 0 ]; then
  case "$ROBIGO_JIT_OPT" in *only=*bbbbbbbbbbbbbbbb*) bad=1;; *only=*) ;; *) bad=1;; esac
  [ -n "$bad" ] && out=${{out//42/43}}
  case "$ROBIGO_JIT_OPT" in *report*) err="${{err:+$err
}}{report}";; esac
fi""")
    src = TMP / "b.R"
    src.write_text("print(42)\n")
    r = subprocess.run([sys.executable, str(ROOT / "scripts/fuzz-eval.py"), "--bisect", str(src),
                        "--robigo", str(robigo), "--jobs", "2"], capture_output=True, text=True)
    print("  " + r.stdout.strip().replace("\n", "\n  "))
    assert r.returncode == 0, r.stderr
    assert "bbbbbbbbbbbbbbbb  while (b) b" in r.stdout and "aaaa" not in r.stdout.split("changes the output")[1], r.stdout
    assert "ROBIGO_JIT_OPT=eager,only=bbbbbbbbbbbbbbbb" in r.stdout, r.stdout


def test_bisect_rt_subsystems_and_matrix():
    # Every MATRIX entry uses only valid robigo-rt native_jit/config.rs tokens.
    import importlib.util
    spec = importlib.util.spec_from_file_location("fuzz_eval", ROOT / "scripts/fuzz-eval.py")
    fe = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(fe)
    known = {"-loops", "+loops", "-closures", "+closures", "eager", "verify", "trace", "report", "dump"}
    assert fe.MATRIX and fe.MATRIX[0] == "eager,verify"
    for entry in fe.MATRIX:
        toks = [t.strip() for t in entry.split(",") if t.strip()]
        assert toks and all(t in known for t in toks), f"unknown token in MATRIX entry: {entry!r}"

    # robigo-rt Tier 1 report summary line + subsystem (-loops / -closures) bisection.
    report = ("robigo: ROBIGO_JIT_OPT=report: loops compiled=1 rejected=1 entries=2 deopts=0; "
              "closures compiled=1 rejected=0 entries=3 bails=0; "
              "code_bytes=4096 compile_ns=100000 (analyze=10000 clif=20000 codegen=65000 finalize=5000)\n"
              "robigo: ROBIGO_JIT_OPT=report: rejections loops(op=1)")
    robigo = fake("bisect-rt", f"""
if [ "${{ROBIGO_JIT:-1}}" != 0 ] && [ "${{ROBIGO_REF_EVAL:-0}}" != 1 ]; then
  case "$ROBIGO_JIT_OPT" in *-loops*) ;; *) out=${{out//42/43}};; esac
  case "$ROBIGO_JIT_OPT" in *report*) err="${{err:+$err
}}{report}";; esac
fi""")
    src = TMP / "b-rt.R"
    src.write_text("print(42)\n")
    r = subprocess.run([sys.executable, str(ROOT / "scripts/fuzz-eval.py"), "--bisect", str(src),
                        "--robigo", str(robigo), "--jobs", "2"], capture_output=True, text=True)
    print("  " + r.stdout.strip().replace("\n", "\n  "))
    assert r.returncode == 0, r.stderr
    assert "native loops change the output" in r.stdout, r.stdout
    assert "ROBIGO_JIT_OPT=eager,-closures" in r.stdout, r.stdout


def test_reduce_crash():
    robigo = fake("boom", 'if grep -q boom "$f"; then echo "thread \'main\' panicked at src/fake.rs:1:1:" >&2; exit 101; fi')
    src = TMP / "crash-case.R"
    src.write_text(NOISE + "x <- c(boom = 1)\n" + NOISE)
    small = reduce([str(src), "--robigo", str(robigo)]).stdout
    print(f"  crash: -> {small.strip()!r}")
    assert "boom" in small and len(small) < 20, small


def test_reduce_emi():
    # with dead code, the default tier drops a line of output
    robigo = fake("emi", 'if [ "${ROBIGO_REF_EVAL:-0}" != 1 ] && [ "${ROBIGO_COMPILE:-1}" != 0 ] && grep -q "emi" "$f"; then out=${out/\\[1\\] 55/}; fi')
    p = rast.Parser(RSCRIPT)
    variant = rast.insert_dead(random.Random(3), p.parse(NOISE), 2)
    p.close()
    src = TMP / "emi-case.R"
    src.write_text(variant)
    small = reduce([str(src), "--robigo", str(robigo)]).stdout
    print(f"  emi: {len(variant)} -> {len(small)} bytes: {small.strip()!r}")
    assert "emi" in small and "sum(a)" in small and len(small) < 60, small


def test_reduce_oracle():
    if rcheck.oracle_info(RSCRIPT)[0] != rcheck.ORACLE_VERSION:
        print(f"  oracle: skipped (no GNU R {rcheck.ORACLE_VERSION})")
        return
    robigo = fake("always42", "out=${out//55/56}")
    src = TMP / "case.R"
    src.write_text(NOISE)
    small = reduce([str(src), "--robigo", str(robigo), "--oracle", RSCRIPT]).stdout
    print(f"  oracle: -> {small.strip()!r}")
    assert small == "a <- 1:10\nsum(a)\n", small
    # a script that does not fail is refused
    ok = TMP / "ok.R"
    ok.write_text("print(1)\n")
    r = reduce([str(ok), "--robigo", str(robigo), "--oracle", RSCRIPT], expect_ok=False)
    assert r.returncode != 0 and "does not fail" in r.stderr, r.stderr


def main():
    tests = [v for k, v in sorted(globals().items()) if k.startswith("test_")]
    for t in tests:
        print(t.__name__)
        t()
    print(f"{len(tests)} tests passed")


if __name__ == "__main__":
    main()
