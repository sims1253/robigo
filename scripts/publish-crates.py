#!/usr/bin/env python3
"""The crates robigo publishes to crates.io, the gate that keeps them
publishable, and the publish itself (docs/distribution.md, crates.io).

    scripts/publish-crates.py list                # the set, in dependency order
    scripts/publish-crates.py check               # the gate (scripts/lint-job.sh)
    scripts/publish-crates.py publish [--dry-run] # .github/workflows/publish.yml

There is no list of crates here or anywhere else: the set is every
workspace member whose manifest does not say `publish = false`, as
`cargo metadata` reads them. A crate joins by losing that line, and a new
crate that does not carry it is checked from its first commit.

`check` refuses, before building anything, a publishable crate that
depends (normal or build) on a workspace member that is not publishable:
crates.io could not resolve it. It then packages the whole set in one
`cargo package` and so builds each packaged crate out of the tree, from its
`.crate` alone, against the other packages of the set as cargo packed them:
a dependency without a version, a file the package leaves out, or a
`build.rs` or `include!` that reads outside the crate fails here rather
than at release.

`publish` is one `cargo publish` over the same set in the same order: cargo
publishes the members in dependency order and waits for each to be in the
index before the next (and a `--dry-run` resolves them against each other,
as `check` does).
"""

import argparse
import json
import os
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def metadata(root=ROOT):
    """`cargo metadata` of the workspace at `root`, without its dependencies."""
    try:
        out = subprocess.run(["cargo", "metadata", "--no-deps", "--format-version", "1"], cwd=root, check=True,
                             capture_output=True, text=True).stdout
    except subprocess.CalledProcessError as e:
        sys.exit(f"publish-crates: cargo metadata failed:\n{e.stderr}")
    return json.loads(out)


def members(meta):
    """{name: package} of the workspace's members."""
    ids = set(meta["workspace_members"])
    return {p["name"]: p for p in meta["packages"] if p["id"] in ids}


def publishable(pkg):
    """A manifest's `publish`: absent is null in the metadata (any registry),
    `publish = false` is []."""
    return pkg.get("publish") != []


def internal_deps(pkg, names):
    """The workspace members `pkg` depends on in its normal and build
    dependencies (a dev-dependency does not travel to crates.io: cargo drops
    one without a version from the package)."""
    return sorted({d["name"] for d in pkg["dependencies"] if d["name"] in names and d.get("kind") != "dev"})


def plan(meta):
    """(order, errors): the publishable members, each after the members it
    depends on (ties by name, so the order is the same on every machine),
    and one message per dependency of a publishable member on a member that
    is not."""
    ws = members(meta)
    pub = {n for n, p in ws.items() if publishable(p)}
    errors = []
    deps = {}
    for n in sorted(pub):
        deps[n] = []
        for d in internal_deps(ws[n], ws):
            if d in pub:
                deps[n].append(d)
            else:
                errors.append(f"{n} depends on {d}, which is `publish = false`: crates.io cannot resolve it "
                              f"(publish {d} too, or drop the dependency)")
    order, done = [], set()
    while len(order) < len(pub):
        ready = [n for n in sorted(pub - done) if all(d in done for d in deps[n])]
        if not ready:
            errors.append("no publish order for " + ", ".join(sorted(pub - done))
                          + " (a dependency cycle among them, or behind one)")
            break
        order += ready
        done.update(ready)
    return order, errors


def cargo_args(order):
    return [a for n in order for a in ("-p", n)]


def run(cmd):
    print("+ " + " ".join(cmd), flush=True)
    return subprocess.run(cmd, cwd=ROOT).returncode


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("list", help="print the publishable crates in dependency order")
    sub.add_parser("check", help="package and build every publishable crate out of the tree")
    p = sub.add_parser("publish", help="cargo publish the set in dependency order")
    p.add_argument("--dry-run", action="store_true", help="package and verify, upload nothing")
    a = ap.parse_args(argv)

    order, errors = plan(metadata())
    for e in errors:
        print(f"publish-crates: {e}", file=sys.stderr)
    if a.cmd == "list":
        print("\n".join(order))
    if errors or a.cmd == "list":
        return 1 if errors else 0
    if not order:
        print("publish-crates: no workspace member is publishable", file=sys.stderr)
        return 1
    if a.cmd == "check":
        # --allow-dirty: the gate certifies the working tree, as every other
        # check of scripts/lint-job.sh does (CI's checkout is clean anyway)
        rc = run(["cargo", "package", "--allow-dirty", *cargo_args(order)])
        if rc == 0:
            print(f"publish-crates: {len(order)} crates package and build out of the tree: {' '.join(order)}")
        return 1 if rc else 0
    return 1 if run(["cargo", "publish", *(["--dry-run"] if a.dry_run else []), *cargo_args(order)]) else 0


if __name__ == "__main__":
    sys.exit(main())
