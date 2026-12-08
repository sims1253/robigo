#!/usr/bin/env python3
"""Check that the numerical claims in README.md match measured sources of truth (#581).

Runs as part of CI's `lint` job (`scripts/lint-job.sh`). Every claim has a
positive control: if a README pattern fails to match or a measurement returns
zero, the script fails instead of passing silently.

    python3 scripts/readme-claims.py [--robigo BIN]
"""

import argparse
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parent.parent
README = ROOT / "README.md"


def parse_int(text, pattern, label):
    """Extract a single comma-formatted integer from `text`, failing if absent."""
    m = re.search(pattern, text)
    if not m:
        raise ValueError(f"positive control failed: README pattern for {label!r} matched nothing ({pattern})")
    return int(m.group(1).replace(",", ""))


def count_pass_files(path):
    """Count `.pass` ratchet markers under `path`."""
    if not path.is_dir():
        raise ValueError(f"positive control failed: missing directory {path}")
    n = sum(1 for _ in path.rglob("*.pass"))
    if n == 0:
        raise ValueError(f"positive control failed: zero .pass markers under {path}")
    return n


def measure_ratchet_total():
    """Run `scripts/ratchet.py check` and extract its `total: N ratcheted case(s)`."""
    proc = subprocess.run(
        [sys.executable, str(ROOT / "scripts" / "ratchet.py"), "check"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise ValueError(f"ratchet.py check failed (exit {proc.returncode}): {proc.stderr.strip()}")
    m = re.search(r"^total:\s+(\d+)\s+ratcheted case\(s\)$", proc.stdout, re.M)
    if not m:
        raise ValueError(f"positive control failed: could not parse ratchet.py total from:\n{proc.stdout}")
    total = int(m.group(1))
    if total == 0:
        raise ValueError("positive control failed: ratchet.py reported 0 total markers")
    return total


def measure_names_total():
    """Count GNU R 4.6.2 names.c entries in scripts/names-4.6.2.tsv."""
    tsv = ROOT / "scripts" / "names-4.6.2.tsv"
    n = sum(1 for line in tsv.read_text(encoding="utf-8").splitlines() if line.strip())
    if n == 0:
        raise ValueError(f"positive control failed: {tsv} is empty")
    return n


def measure_baseline_builtins():
    """Count (implemented, total) builtins from names-4.6.2.tsv and
    builtin-coverage.baseline (`missing` lines), which CI's build job gates
    against the live binary."""
    total = measure_names_total()
    baseline = ROOT / "scripts" / "builtin-coverage.baseline"
    lines = [
        line for line in baseline.read_text(encoding="utf-8").splitlines()
        if line.strip() and not line.startswith("#")
    ]
    unknown = [line for line in lines if not line.startswith(("missing ", "kind ", "gap "))]
    if unknown:
        raise ValueError(
            f"positive control failed: unrecognized builtin-coverage.baseline lines: {unknown[:3]}"
        )
    missing = sum(1 for line in lines if line.startswith("missing "))
    have = total - missing
    if have <= 0:
        raise ValueError(f"positive control failed: baseline reports {have}/{total} builtins")
    return have, total


def measure_builtins(robigo_bin):
    """Run scripts/builtin-coverage.py against `robigo_bin` -> (implemented, total)."""
    proc = subprocess.run(
        [sys.executable, str(ROOT / "scripts" / "builtin-coverage.py"), str(robigo_bin)],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise ValueError(f"builtin-coverage.py failed (exit {proc.returncode}): {proc.stderr.strip()}")
    m = re.search(r"^(\d+)/(\d+)\s+builtins implemented$", proc.stdout, re.M)
    if not m:
        raise ValueError(f"positive control failed: could not parse builtin-coverage.py output:\n{proc.stdout[:200]}")
    have, total = int(m.group(1)), int(m.group(2))
    if have == 0 or total == 0:
        raise ValueError(f"positive control failed: builtin-coverage.py reported {have}/{total}")
    return have, total


def check_readme(text, robigo_bin=None):
    """Return a list of mismatch descriptions (empty when all claims match)."""
    errors = []

    def expect(label, claimed, measured):
        if claimed != measured:
            errors.append(f"{label}: README claims {claimed:,}, measured {measured:,}")

    # Builtin table total (and implemented count when --robigo is given).
    claimed_have = parse_int(
        text,
        r"\*\*(\d[\d,]*)\s+of GNU R 4\.6\.2's \d[\d,]*\*\*\s+`\.Primitive`/`\.Internal`",
        "builtins implemented",
    )
    claimed_total = parse_int(
        text,
        r"\*\*\d[\d,]*\s+of GNU R 4\.6\.2's (\d[\d,]*)\*\*\s+`\.Primitive`/`\.Internal`",
        "builtins total",
    )
    if robigo_bin is not None:
        have, total = measure_builtins(robigo_bin)
        expect("implemented builtins", claimed_have, have)
        expect("builtin-coverage.py total", claimed_total, total)
    else:
        have, total = measure_baseline_builtins()
        expect("implemented builtins (baseline)", claimed_have, have)
        expect("GNU R 4.6.2 names.c entries", claimed_total, total)

    # Ratchet marker counts.
    expect(
        "validated ratchet markers total",
        parse_int(text, r"\*\*(\d[\d,]*)\*\*\s+validated ratchet markers", "ratchet total"),
        measure_ratchet_total(),
    )
    ratchet_dirs = [
        ("tests/r", r"`(\d[\d,]*)`\s+`tests/r`", ROOT / "tests" / "r" / "passing-rt"),
        ("tests/rt", r"`(\d[\d,]*)`\s+`tests/rt`", ROOT / "tests" / "rt" / "passing-rt"),
        ("fastr", r"`(\d[\d,]*)`\s+`fastr`", ROOT / "tests" / "corpora" / "fastr" / "passing-rt"),
        ("gnur-examples", r"`(\d[\d,]*)`\s+`gnur-examples`", ROOT / "tests" / "corpora" / "gnur-examples" / "passing-rt"),
        ("gnur-tests", r"`(\d[\d,]*)`\s+`gnur-tests`", ROOT / "tests" / "corpora" / "gnur-tests" / "passing-rt"),
        ("capi", r"`(\d[\d,]*)`\s+`capi`", ROOT / "tests" / "corpora" / "capi" / "passing-rt"),
    ]
    for label, pattern, path in ratchet_dirs:
        expect(f"{label} passing-rt markers", parse_int(text, pattern, label), count_pass_files(path))

    return errors


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--robigo", help="optional robigo binary to also verify implemented builtin count")
    args = ap.parse_args()
    try:
        errors = check_readme(README.read_text(), robigo_bin=args.robigo)
    except ValueError as exc:
        print(f"readme-claims: {exc}", file=sys.stderr)
        return 1
    if errors:
        for e in errors:
            print(f"readme-claims: {e}", file=sys.stderr)
        return 1
    print("readme-claims: all README counts match")
    return 0


if __name__ == "__main__":
    sys.exit(main())
