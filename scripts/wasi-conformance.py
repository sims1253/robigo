#!/usr/bin/env python3
"""Run and account for byte-for-byte WASI (`wasm32-wasip1`) conformance under Wasmtime.

Reads `tests/wasi-conformance-skip.txt`, validates every skipped case and its
WASI OS-capability category, prints the per-category accounting table, and
invokes `cargo test -p robigo-cli --test conformance` through
`scripts/wasm-robigo.sh` so every remaining ratcheted script in `tests/rt/` and
`tests/r/` is strictly gated byte-for-byte against GNU R 4.6.2.
"""

import argparse
import os
import re
import subprocess
import sys
from collections import OrderedDict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_MANIFEST = ROOT / "tests" / "wasi-conformance-skip.txt"
CATEGORY_RE = re.compile(r"^#\s*\[([a-z0-9-]+)\]\s*(.*)$")


def parse_manifest(path: Path):
    """Parse categorized skip entries from `path`.

    Returns `(categories, all_cases)` where `categories` is an OrderedDict of
    `cat -> (description, [case_id, ...])`. Raises `ValueError` on format,
    duplicate, sorting, or missing-file errors.
    """
    categories = OrderedDict()
    seen = {}
    current = None
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except OSError as e:
        raise ValueError(f"cannot read manifest {path}: {e}") from e
    for lineno, raw in enumerate(lines, 1):
        line = raw.strip()
        if not line:
            continue
        if line.startswith("#"):
            m = CATEGORY_RE.match(line)
            if m:
                cat, desc = m.group(1), m.group(2).strip()
                if cat in categories:
                    raise ValueError(f"{path}:{lineno}: duplicate category [{cat}]")
                categories[cat] = (desc, [])
                current = cat
            continue
        if current is None:
            raise ValueError(f"{path}:{lineno}: case {line!r} before any `# [category]` header")
        if line in seen:
            raise ValueError(f"{path}:{lineno}: duplicate case {line!r} (first in [{seen[line]}])")
        case_path = ROOT / line
        if not case_path.is_file():
            raise ValueError(f"{path}:{lineno}: case {line!r} does not exist")
        seen[line] = current
        categories[current][1].append(line)

    for cat, (_, cases) in categories.items():
        if not cases:
            raise ValueError(f"{path}: category [{cat}] has no cases")
        if cases != sorted(cases):
            raise ValueError(f"{path}: cases in [{cat}] are not sorted")

    all_cases = [c for _, cases in categories.values() for c in cases]
    return categories, all_cases


def print_accounting(categories, all_cases):
    print("WASI conformance skip accounting (tests/wasi-conformance-skip.txt):")
    for cat, (desc, cases) in categories.items():
        print(f"  {cat:36s} {len(cases):4d}  {desc}")
    print(f"  {'TOTAL SKIPPED':36s} {len(all_cases):4d}")


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--manifest", type=Path, default=DEFAULT_MANIFEST, help="Skip manifest path")
    ap.add_argument("--check-manifest", action="store_true", help="Only validate the skip manifest and print counts")
    ap.add_argument("--wasm", type=Path, default=None, help="Path to robigo.wasm or precompiled robigo.cwasm")
    ap.add_argument("--checkout", type=Path, default=None, help="Host checkout containing .robigo/rt-home-db")
    ap.add_argument("--jobs", type=int, default=os.cpu_count() or 2, help="Parallel conformance jobs")
    ap.add_argument("--timeout", type=int, default=40, help="Per-case timeout in seconds")
    ap.add_argument("--profile", default="quick", help="Cargo profile for the conformance test harness")
    ap.add_argument("--filter", default=None, help="Optional ROBIGO_CONF_FILTER substring")
    args = ap.parse_args(argv)

    try:
        categories, all_cases = parse_manifest(args.manifest)
    except ValueError as e:
        sys.stderr.write(f"wasi-conformance: {e}\n")
        return 1

    print_accounting(categories, all_cases)
    if args.check_manifest:
        return 0

    env = os.environ.copy()
    env["LC_ALL"] = "C.UTF-8"
    env["ROBIGO_CONF_BIN"] = str(ROOT / "scripts" / "wasm-robigo.sh")
    env["ROBIGO_RT_PREBUILT_TREE"] = "1"
    env["ROBIGO_CONF_WITHHOLD"] = "glibc-locpath,arch-x86_64,arch-aarch64"
    env["ROBIGO_CONF_SKIP"] = ",".join(all_cases)
    env["ROBIGO_CONF_TIMEOUT"] = str(args.timeout)
    env["ROBIGO_CONF_JOBS"] = str(args.jobs)
    env["ROBIGO_CONF_DIFF"] = "1"
    if args.wasm is not None:
        env["ROBIGO_WASM_BIN"] = str(args.wasm.resolve())
    if args.checkout is not None:
        env["ROBIGO_RT_CHECKOUT"] = str(args.checkout.resolve())
    if args.filter:
        env["ROBIGO_CONF_FILTER"] = args.filter

    cmd = [
        "cargo", "test",
        "--profile", args.profile,
        "--locked",
        "-p", "robigo-cli",
        "--test", "conformance",
        "--", "--exact", "conformance", "--nocapture",
    ]
    return subprocess.call(cmd, cwd=ROOT, env=env)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
