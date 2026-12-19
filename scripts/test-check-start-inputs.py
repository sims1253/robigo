#!/usr/bin/env python3
"""Positive and negative controls for scripts/check-start-inputs.py (#1219):
a check that cannot fail looks exactly like a clean tree."""

import importlib.util
import os
import shutil
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("check", os.path.join(HERE, "check-start-inputs.py"))
check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)

TOOL = "#![allow(clippy::disallowed_methods)] " + check.TOOL

# (Rust source, how its file is checked, the number of hits)
RUST = [
    ("let v = robigo_inputs::var_os(\"HOME\");", "src", 0),
    ("#[allow(clippy::disallowed_methods)] // inputs: a write to /dev/null, no input\nlet fd = 1;", "src", 0),
    ("#[allow(clippy::disallowed_methods)]\nlet v = std::env::var(\"X\");", "src", 1),
    ("#[allow(clippy::disallowed_methods)] // inputs:\nlet v = 1;", "src", 1),
    ("#[allow(clippy::disallowed_methods)] // inputs: short\nlet v = 1;", "src", 1),
    ("#[allow(clippy::disallowed_methods)] // a reason, but not the check's form\nlet v = 1;", "src", 1),
    ("#[allow( clippy::disallowed_methods )]\nlet v = 1;", "src", 1),
    # std's stdout and stderr locks keep their own reason
    ("// no robigo lock while it is held\n#[allow(clippy::disallowed_methods)]\nlet mut out = std::io::stdout().lock();", "src", 0),
    ("#[allow(clippy::disallowed_methods)]\nlet mut err = stderr.lock();", "src", 0),
    # crate-wide allows: a tool's, with its line, or a crate root's for unit tests
    (TOOL + "\nfn main() {}", "tool", 0),
    ("#![allow(clippy::disallowed_methods)]\nfn main() {}", "tool", 1),
    (TOOL + "\npub fn f() {}", "src", 1),
    (TOOL + "\npub fn f() {}", "root", 1),
    (check.UNIT_ALLOW + " // inputs: unit tests read the machine directly, no start\npub mod a;", "root", 0),
    (check.UNIT_ALLOW + " // inputs: unit tests read the machine directly, no start\npub mod a;", "src", 1),
    ("#![cfg_attr(not(test), allow(clippy::disallowed_methods))]\npub mod a;", "root", 1),
    # an allow in a comment or a string is not one
    ("// #[allow(clippy::disallowed_methods)]\nlet v = 1;", "src", 0),
    # a crate's own declaration of a C library read, which clippy's list misses
    ("unsafe extern \"C\" {\n    fn tzset();\n}", "src", 1),
    ("extern \"C\" {\n    pub fn getlogin_r(name: *mut c_char,\n        size: usize) -> c_int;\n    fn dlopen(f: *const c_char, flags: c_int) -> *mut c_void;\n}", "src", 1),
    ("unsafe extern \"C\" {\n    fn tzset(); // inputs: each call notes the time zone first\n}", "src", 0),
    ("unsafe extern \"C\" {\n    fn tzset();\n}", "tool", 0),
    # a trait's method of the same name, and a declaration after the block, are not one
    ("trait F {\n    fn stat(&self) -> io::Result<Stat>;\n}", "src", 0),
    ("extern \"C\" {\n    fn strlen(s: *const c_char) -> usize;\n}\ntrait F {\n    fn isatty(&self) -> bool;\n}", "src", 0),
]

# (C source, how its file is checked, the number of hits)
C = [
    ("int f(void) { return 0; }", "src", 0),
    ("char *h = getenv(\"HOME\");", "src", 1),
    ("FILE *f = fopen(p, \"r\");\nint t = time(NULL);", "src", 2),
    ("d = opendir(name); /* inputs: recorded by robigo_rtapi_note_dir_listed above */", "src", 0),
    ("d = opendir(name); /* inputs: */", "src", 1),
    ("/* getenv(\"HOME\") in a comment */\n// stat(p)\nint x;", "src", 0),
    ("const char *m = \"cannot open(file)\";", "src", 0),
    ("x->open(p); y.stat(q);", "src", 0),
    ("char *h = getenv(\"HOME\");", "tool", 0),
]


def config_cases():
    """Rules 1 and 2 on a made tree: (what is changed, hits wanted)."""
    bad = 0

    libc_entries = [p for p in check.REQUIRED if p.startswith("libc::")]

    def tree(drop=None, members=None, missing=None, flip=None, no_libc=(), keep_libc=False, via=None):
        # no_libc: gated crates whose graph has no libc (their files list
        # libc's entries only with keep_libc); via: a gated crate that
        # reaches libc through another package only
        d = tempfile.mkdtemp(prefix="check-start-inputs-")
        with open(os.path.join(d, "clippy.toml"), "w") as f:
            f.write('disallowed-methods = [\n    { path = "std::io::Stdout::lock", reason = "r" },\n]\n')
        for c in check.GATED:
            if c == missing:
                continue
            os.makedirs(os.path.join(d, "crates", c))
            paths = ["std::io::Stdout::lock"] + [p for p in check.REQUIRED if p != drop]
            if c in no_libc and not keep_libc:
                paths = [p for p in paths if not p.startswith("libc::")]
            with open(os.path.join(d, "crates", c, "clippy.toml"), "w") as f:
                f.write("disallowed-methods = [\n")
                for p in paths:
                    invalid = (p in check.NOT_ON_WASI) != (p == flip)
                    f.write(f'    {{ path = "{p}", {"allow-invalid = true, " if invalid else ""}reason = "r" }},\n')
                f.write("]\n")
        with open(os.path.join(d, "Cargo.lock"), "w") as f:
            f.write('version = 4\n\n[[package]]\nname = "libc"\nversion = "0.2.0"\n')
            f.write('\n[[package]]\nname = "shim"\nversion = "0.1.0"\ndependencies = ["libc 0.2.0"]\n')
            for c in check.GATED:
                dep = ['"shim"'] if c == via else [] if c in no_libc else ['"libc"']
                f.write(f'\n[[package]]\nname = "{c}"\nversion = "0.0.1"\ndependencies = [{", ".join(dep)}]\n')
        ms = members if members is not None else check.GATED + list(check.EXEMPT)
        with open(os.path.join(d, "Cargo.toml"), "w") as f:
            f.write("[workspace]\nmembers = [\n" + "".join(f'    "crates/{m}",\n' for m in ms) + "]\n")
        return d

    for name, kw, want in [
        ("whole", {}, 0),
        ("one read not disallowed", {"drop": "std::env::var_os"}, len(check.GATED)),
        ("nothing dropped", {"drop": None}, 0),
        ("a gated crate with no clippy.toml", {"missing": "robigo-rt"}, 1),
        ("a new crate neither gated nor exempt", {"members": check.GATED + list(check.EXEMPT) + ["robigo-new"]}, 1),
        ("a wasi-less entry without allow-invalid", {"flip": "libc::dlopen"}, len(check.GATED)),
        ("allow-invalid on an entry wasi has", {"flip": "std::env::var_os"}, len(check.GATED)),
        ("a crate with no libc lists none of libc's", {"no_libc": ("robigo-text",)}, 0),
        ("a crate with no libc lists libc's: rules that cannot fire",
         {"no_libc": ("robigo-text",), "keep_libc": True}, len(libc_entries)),
        ("a crate with no libc still lists std's", {"no_libc": ("robigo-text",), "drop": "std::env::var"},
         len(check.GATED)),
        ("libc through another package needs libc's entries",
         {"no_libc": ("robigo-text",), "via": "robigo-text"}, len(libc_entries)),
    ]:
        d = tree(**kw)
        try:
            got = len(check.check_config(d))
        finally:
            shutil.rmtree(d)
        if got != want:
            print(f"FAIL: config, {name}: {got} hits, want {want}")
            bad += 1
    # the workspace's own entries are required too
    d = tree()
    try:
        with open(os.path.join(d, "clippy.toml"), "a") as f:
            f.write('disallowed-methods-extra = [\n    { path = "std::io::Stderr::lock", reason = "r" },\n]\n')
        got = len(check.check_config(d))
    finally:
        shutil.rmtree(d)
    if got != len(check.GATED):
        print(f"FAIL: config, a workspace entry not in the crates' files: {got} hits, want {len(check.GATED)}")
        bad += 1
    return bad, 12


def main():
    bad = 0
    for src, kind, want in RUST:
        got = len(check.rust_hits("t.rs", src, kind))
        if got != want:
            print(f"FAIL: rust ({kind}) {src!r}: {got} hits, want {want}")
            bad += 1
    for src, kind, want in C:
        got = 0 if kind == "tool" else len(check.c_hits("t.c", src))
        if got != want:
            print(f"FAIL: c ({kind}) {src!r}: {got} hits, want {want}")
            bad += 1
    # how files are classified
    for rel, want in [
        ("crates/robigo-rt/src/lib.rs", "root"),
        ("crates/robigo-rtapi/src/main.rs", "root"),
        ("crates/robigo-rt/src/eval.rs", "src"),
        ("crates/robigo-rt/src/connections/stdio.rs", "src"),
        ("crates/robigo-rt/tests/vm.rs", "tool"),
        ("crates/robigo-rt/build.rs", "tool"),
        ("crates/robigo-syntax/src/bin/parse-batch.rs", "tool"),
        ("crates/robigo-heap/examples/install_cost.rs", "tool"),
        ("crates/robigo-rt/vendor/libdeflate/lib/arm/cpu_features.c", "vendor"),
    ]:
        got = check.kind(rel.replace("/", os.sep))
        if got != want:
            print(f"FAIL: kind({rel}) is {got}, want {want}")
            bad += 1
    # a vendored library's C is not checked; robigo's own is
    d = tempfile.mkdtemp()
    try:
        for sub in ("vendor/lib", "src"):
            os.makedirs(os.path.join(d, "crates", "robigo-rt", sub))
            with open(os.path.join(d, "crates", "robigo-rt", sub, "x.c"), "w") as f:
                f.write("int f(void) { return open(\"/proc/cpuinfo\", 0); }\n")
        for sub, want in (("vendor/lib", 0), ("src", 1)):
            got = len(check.check_file(os.path.join(d, "crates", "robigo-rt", sub, "x.c"), root=d))
            if got != want:
                print(f"FAIL: C under {sub}: {got} hits, want {want}")
                bad += 1
    finally:
        shutil.rmtree(d)
    cbad, ccount = config_cases()
    bad += cbad
    total = len(RUST) + len(C) + 9 + 2 + ccount
    print(f"check-start-inputs: {total - bad}/{total} cases")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
