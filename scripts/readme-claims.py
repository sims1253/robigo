#!/usr/bin/env python3
"""Check that the numerical claims in README.md hold against measured sources of truth (#581).

Runs as part of CI's `lint` job (`scripts/lint-job.sh`, via its test suite)
and of CI's build job (`--robigo dist/robigo`).

Marker and implemented-builtin counts only grow, so README's figures for
them are floors: the check passes while README claims no more than is
measured (it prints how far each count lags) and fails when README claims
more. Pull requests that add markers leave README alone; the nightly bot's
marker PR, or anyone, brings it up to date with `--update`. Constants of
GNU R (the names.c total) must match exactly.

Every claim has a positive control: a README pattern that matches nothing
(or more than once) or a measurement of zero fails the script instead of
letting it pass silently.

    python3 scripts/readme-claims.py [--robigo BIN]           # floors; exit 1 if README claims too much
    python3 scripts/readme-claims.py [--robigo BIN] --exact   # every count must equal its measurement
    python3 scripts/readme-claims.py --update                # rewrite README's counts to the measurements
"""

import argparse
from dataclasses import dataclass
import functools
from pathlib import Path
import re
import subprocess
import sys
from typing import Callable

ROOT = Path(__file__).resolve().parent.parent
README = ROOT / "README.md"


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


@dataclass(frozen=True)
class Claim:
    """One number in README.md: group 1 of `pattern` is the claimed count,
    `measure()` the truth. `exact` claims must equal it; the others are floors."""

    label: str
    pattern: str
    measure: Callable[[], int]
    exact: bool = False


def claims(robigo_bin=None):
    """The table of README claims, in README order of importance."""
    if robigo_bin is not None:
        builtins = functools.cache(lambda: measure_builtins(robigo_bin))
        have_label, total_label = "implemented builtins", "builtin-coverage.py total"
    else:
        builtins = functools.cache(measure_baseline_builtins)
        have_label, total_label = "implemented builtins (baseline)", "GNU R 4.6.2 names.c entries"

    def passing(*parts):
        return lambda: count_pass_files(ROOT.joinpath(*parts, "passing-rt"))

    return [
        Claim(
            have_label,
            r"\*\*(\d[\d,]*)\s+of GNU R 4\.6\.2's \d[\d,]*\*\*\s+`\.Primitive`/`\.Internal`",
            lambda: builtins()[0],
        ),
        Claim(
            total_label,
            r"\*\*\d[\d,]*\s+of GNU R 4\.6\.2's (\d[\d,]*)\*\*\s+`\.Primitive`/`\.Internal`",
            lambda: builtins()[1],
            exact=True,
        ),
        Claim(
            "validated ratchet markers total",
            r"\*\*(\d[\d,]*)\*\*\s+validated ratchet markers",
            measure_ratchet_total,
        ),
        Claim("tests/r passing-rt markers", r"`(\d[\d,]*)`\s+`tests/r`", passing("tests", "r")),
        Claim("tests/rt passing-rt markers", r"`(\d[\d,]*)`\s+`tests/rt`", passing("tests", "rt")),
        Claim("fastr passing-rt markers", r"`(\d[\d,]*)`\s+`fastr`", passing("tests", "corpora", "fastr")),
        Claim(
            "gnur-examples passing-rt markers",
            r"`(\d[\d,]*)`\s+`gnur-examples`",
            passing("tests", "corpora", "gnur-examples"),
        ),
        Claim(
            "gnur-tests passing-rt markers",
            r"`(\d[\d,]*)`\s+`gnur-tests`",
            passing("tests", "corpora", "gnur-tests"),
        ),
        Claim("capi passing-rt markers", r"`(\d[\d,]*)`\s+`capi`", passing("tests", "corpora", "capi")),
    ]


@dataclass(frozen=True)
class Reading:
    """A claim as found in README (`span` of its number) and as measured."""

    claim: Claim
    claimed: int
    measured: int
    span: tuple

    @property
    def lie(self):
        """README claims more than is measured (or, for an exact claim, anything else)."""
        if self.claim.exact:
            return self.claimed != self.measured
        return self.claimed > self.measured

    @property
    def lag(self):
        """How many counts README is behind a floor claim (0 when it is not)."""
        return 0 if self.claim.exact else max(self.measured - self.claimed, 0)

    def describe(self):
        return f"{self.claim.label}: README claims {self.claimed:,}, measured {self.measured:,}"


def read_claims(text, robigo_bin=None):
    """Find and measure every claim in `text` -> [Reading]. Raises ValueError
    when a positive control fails (a pattern matching nothing or more than once,
    a measurement of zero)."""
    readings = []
    for claim in claims(robigo_bin):
        matches = list(re.finditer(claim.pattern, text))
        if len(matches) != 1:
            what = "matched nothing" if not matches else f"matched {len(matches)} times"
            raise ValueError(
                f"positive control failed: README pattern for {claim.label!r} {what} ({claim.pattern})"
            )
        m = matches[0]
        readings.append(Reading(claim, int(m.group(1).replace(",", "")), claim.measure(), m.span(1)))
    return readings


def check_readme(text, robigo_bin=None, exact=False):
    """-> (errors, behind): descriptions of claims README gets wrong (more than
    measured, or any difference with `exact`), and of floors it lags."""
    readings = read_claims(text, robigo_bin)
    errors = [r.describe() for r in readings if (r.claimed != r.measured if exact else r.lie)]
    behind = [] if exact else [f"{r.describe()} (behind by {r.lag:,})" for r in readings if r.lag]
    return errors, behind


def update_readme(text):
    """-> (text with every claimed count set to its measurement in the tree, [changes])."""
    readings = read_claims(text)
    changes = []
    for r in sorted(readings, key=lambda r: r.span[0], reverse=True):
        if r.claimed == r.measured:
            continue
        start, end = r.span
        text = text[:start] + f"{r.measured:,}" + text[end:]
        changes.append(f"{r.claim.label}: {r.claimed:,} -> {r.measured:,}")
    changes.reverse()
    return text, changes


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--robigo", help="optional robigo binary to also verify implemented builtin count")
    mode = ap.add_mutually_exclusive_group()
    mode.add_argument("--exact", action="store_true", help="every count must equal its measurement")
    mode.add_argument("--update", action="store_true", help="rewrite README.md's counts to the measurements")
    args = ap.parse_args()
    if args.update and args.robigo is not None:
        # The lint job judges README against the tree (the builtin baseline,
        # which may lag the binary), so --update writes what the tree measures.
        ap.error("--update measures the tree; it does not take --robigo")
    try:
        text = README.read_text(encoding="utf-8")
        if args.update:
            new, changes = update_readme(text)
            if new != text:
                README.write_text(new, encoding="utf-8")
            for c in changes:
                print(f"readme-claims: updated {c}")
            if not changes:
                print("readme-claims: README counts already match")
            return 0
        errors, behind = check_readme(text, robigo_bin=args.robigo, exact=args.exact)
    except ValueError as exc:
        print(f"readme-claims: {exc}", file=sys.stderr)
        return 1
    for b in behind:
        print(f"readme-claims: {b}")
    if errors:
        for e in errors:
            print(f"readme-claims: {e}", file=sys.stderr)
        return 1
    if behind:
        print("readme-claims: README is behind (allowed); `python3 scripts/readme-claims.py --update` brings it up to date")
    else:
        print("readme-claims: all README counts match")
    return 0


if __name__ == "__main__":
    sys.exit(main())
