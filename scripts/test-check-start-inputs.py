#!/usr/bin/env python3
"""Positive and negative controls for scripts/check-start-inputs.py (#1219):
a check that cannot fail looks exactly like a clean tree."""

import importlib.util
import os
import shutil
import sys
import tempfile
import traceback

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
    ("#[allow(clippy::disallowed_methods)]\nlet std_io = (std::io::stdout().lock(), std::io::stderr().lock());", "src", 0),
    ("#[allow(clippy::disallowed_methods)]\nlet mut out: Box<dyn Write> = if a {\n    Box::new(BufWriter::new(stdout.lock()))", "src", 0),
    # ... but only for a statement that does nothing else of the list
    ("#[allow(clippy::disallowed_methods)]\nlet io = (stdout().lock(), std::env::var(\"X\"));", "src", 1),
    ("#[allow(clippy::disallowed_methods)]\nlet io = (stdout().lock(), Command::new(\"sh\"));", "src", 1),
    ("#[allow(clippy::disallowed_methods)]\nlet n = std::process::id();\nlet mut out = stdout().lock();", "src", 1),
    # (the next statement is not the allow's: clippy itself sees its read)
    ("#[allow(clippy::disallowed_methods)]\nlet mut out = stdout().lock();\nlet v = std::env::var(\"X\");", "src", 0),
    # ... and a comment mentioning stdout().lock( must never satisfy the lock exemption
    ("#[allow(clippy::disallowed_methods)]\n// stdout().lock()\nlet v = std::env::var(\"X\");", "src", 1),
    ("#[allow(clippy::disallowed_methods)]\nlet v = std::env::var(\"X\"); // stdout().lock()", "src", 1),
    ("#[allow(clippy::disallowed_methods)]\n/* stderr().lock() */\nlet v = std::env::var(\"X\");", "src", 1),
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
    ("let s = \"#[allow(clippy::disallowed_methods)]\";", "src", 0),
    # the lint among others, with a reason argument, expected, cfg_attr, or wrapped across lines
    ("#[allow(unused, clippy::disallowed_methods)]\nlet v = 1;", "src", 1),
    ("#[allow(clippy::disallowed_methods, unused)]\nlet v = 1;", "src", 1),
    ("#[allow(unused, clippy::disallowed_methods)] // inputs: justified multi-lint allow\nlet v = 1;", "src", 0),
    ("#[allow(clippy::disallowed_methods, reason = \"no input\")]\nlet v = 1;", "src", 1),
    ("#[expect(clippy::disallowed_methods)]\nlet v = 1;", "src", 1),
    ("#[expect(unused, clippy::disallowed_methods)]\nlet v = 1;", "src", 1),
    ("#[expect(clippy::disallowed_methods)] // inputs: justified expect reason here\nlet v = 1;", "src", 0),
    ("#![expect(clippy::disallowed_methods)]\npub fn f() {}", "src", 1),
    ("#![allow(unused, clippy::disallowed_methods)]\npub fn f() {}", "src", 1),
    ("#[allow(\n    unused,\n    clippy::disallowed_methods,\n)]\nlet v = 1;", "src", 1),
    ("#[allow(\n    unused,\n    clippy::disallowed_methods,\n)] // inputs: justified wrapped allow reason\nlet v = 1;", "src", 0),
    ("#[allow(\n    clippy::disallowed_methods,\n)]\nlet mut out = std::io::stdout().lock();", "src", 0),
    ("#![allow(\n    unused,\n    clippy::disallowed_methods,\n)]\npub fn f() {}", "src", 1),
    ("#[cfg_attr(feature = \"x\", allow(clippy::disallowed_methods))]\nlet v = 1;", "src", 1),
    ("#[cfg_attr(\n    feature = \"x\",\n    allow(clippy::disallowed_methods)\n)]\nlet v = 1;", "src", 1),
    ("#[cfg_attr(\n    all(unix, feature = \"x\"),\n    expect(unused, clippy::disallowed_methods)\n)]\nlet v = 1;", "src", 1),
    ("#[cfg_attr(\n    feature = \"x\",\n    allow(clippy::disallowed_methods)\n)] // inputs: justified cfg_attr allow reason\nlet v = 1;", "src", 0),
    ("#![cfg_attr(\n    not(test),\n    allow(clippy::disallowed_methods)\n)]\npub mod a;", "root", 1),
    # nested Rust block comments (`/* /* */ */`) keep their whole interior commented out
    ("/* outer /* inner */ #[allow(clippy::disallowed_methods)] let v = 1; */", "src", 0),
    ("/* outer /* inner */ extern \"C\" { fn getenv(n: *const c_char) -> *mut c_char; } */", "src", 0),
    ("/* a /* b */ c */ #[allow(clippy::disallowed_methods)]\nlet v = 1;", "src", 1),
    # a `//`, a quote or a reason inside a literal (including C-strings) is none
    ("let u = \"file://x\"; #[allow(clippy::disallowed_methods)] let v = 1;", "src", 1),
    ("let u = b\"ASCII//TRANSLIT\"; #[allow(clippy::disallowed_methods)] let v = 1;", "src", 1),
    ("let u = c\"http://host\"; #[allow(clippy::disallowed_methods)] let v = 1;", "src", 1),
    ("let u = cr#\"a \"quoted\" // b\"#; #[allow(clippy::disallowed_methods)] let v = 1;", "src", 1),
    ("#[allow(clippy::disallowed_methods)] let u = c\"// inputs: a c-string, not a reason\";", "src", 1),
    ("let u = c\"/* inputs: not a comment */\"; #[allow(clippy::disallowed_methods)] let v = 1;", "src", 1),
    ("let u = c\"{\"; extern \"C\" { fn getenv(n: *const c_char) -> *mut c_char; }", "src", 1),
    ("let q = '\"'; #[allow(clippy::disallowed_methods)] let v = 1;", "src", 1),
    ("fn f<'a>(x: &'a str) { #[allow(clippy::disallowed_methods)] let v = 1; }", "src", 1),
    ("#[allow(clippy::disallowed_methods)] let v = \"// inputs: a string, not a reason\";", "src", 1),
    ("let r = r#\"a \"quoted\" // b\"#; #[allow(clippy::disallowed_methods)] let v = 1;", "src", 1),
    # a crate's own declaration of a C library read, which clippy's list misses
    ("unsafe extern \"C\" {\n    fn tzset();\n}", "src", 1),
    # (a declaration that wraps is one too)
    ("extern \"C\" {\n    pub fn getlogin_r(name: *mut c_char,\n        size: usize) -> c_int;\n    fn dlopen(f: *const c_char, flags: c_int) -> *mut c_void;\n}", "src", 2),
    ("unsafe extern \"C\" {\n    // inputs: WASI only, where no start records\n    pub fn glob(\n        p: *const c_char,\n    ) -> c_int;\n}", "src", 0),
    ("unsafe extern \"C\" {\n    // inputs: WASI only, where no start records\n    fn strlen(s: *const c_char) -> usize;\n    pub fn glob(\n        p: *const c_char,\n    ) -> c_int;\n}", "src", 1),
    # a block that opens and closes on one line (including multiple fns), any ABI; an `extern "C" fn` is a definition
    ("extern \"C\" { fn getenv(n: *const c_char) -> *mut c_char; }", "src", 1),
    ("extern \"C\" { fn strlen(s: *const c_char) -> usize; fn getenv(n: *const c_char) -> *mut c_char; fn time(t: *mut i64) -> i64; }", "src", 2),
    ("unsafe extern \"C-unwind\" {\n    fn time(t: *mut i64) -> i64;\n}", "src", 1),
    ("pub extern \"C\" fn time(t: *mut i64) -> i64 { 0 }", "src", 0),
    # the environment's writes and every other C function of REQUIRED too
    ("unsafe extern \"C\" {\n    fn setenv(n: *const c_char, v: *const c_char, o: c_int) -> c_int;\n}", "src", 1),
    ("unsafe extern \"C\" {\n    fn getppid() -> pid_t;\n    fn setlocale(c: c_int, l: *const c_char) -> *mut c_char;\n}", "src", 2),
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
    # the environment's writes
    ("setenv(\"A\", \"1\", 1);\nunsetenv(\"B\");", "src", 2),
    ("putenv(s); clearenv();", "src", 2),
    ("int r = faccessat(AT_FDCWD, p, R_OK, 0);", "src", 1),
    # a `//`, `/*`, quote or reason inside a literal is none
    ("const char *u = \"http://x\"; char *h = getenv(\"HOME\");", "src", 1),
    ("const char *g = \"dir/*\";\nchar *h = getenv(\"HOME\");\n/* */", "src", 1),
    ("char q = '\"'; char *h = getenv(\"HOME\");", "src", 1),
    ("const char *m = \"/* inputs: a string, not a reason */\"; char *h = getenv(\"A\");", "src", 1),
]

# (a file of robigo-rt, the number of hits): files by where they are and
# what they hold, through check_file (a vendored library is not checked, C
# or Rust; a test's C is not either)
FILES = [
    ("src/x.c", 1),
    ("src/x.h", 1),
    ("tests/x.c", 0),
    ("tests/x.h", 0),
    ("vendor/lib/x.c", 0),
    ("vendor/lib/x.h", 0),
    ("src/x.rs", 1),
    ("vendor/lib/src/x.rs", 0),
]
FILE_SRC = {
    "c": "static inline int f(void) { return open(\"/proc/cpuinfo\", 0); }\n",
    "h": "static inline int f(void) { return open(\"/proc/cpuinfo\", 0); }\n",
    "rs": "#[allow(clippy::disallowed_methods)]\nfn f() {}\n",
}

# (what the lists say, the answer wanted)
INVENTORY = [
    ("setlocale(3), which reads LC_* and LANG for \"\", is required", lambda: "libc::setlocale" in check.REQUIRED, True),
    ("localtime(3), which reads TZ, is required", lambda: "libc::localtime" in check.REQUIRED, True),
    ("every C library function of REQUIRED is refused in C and declarations",
     lambda: sorted({p.removeprefix("libc::") for p in check.REQUIRED if p.startswith("libc::")} - set(check.C_CALLS)), []),
    ("C_ONLY names no function REQUIRED does (libc binds those)",
     lambda: sorted(set(check.C_ONLY) & {p.removeprefix("libc::") for p in check.REQUIRED}), []),
    ("filesystem writes, File::metadata and DirEntry::file_type are required",
     lambda: sorted({
         "std::fs::write", "std::fs::File::create", "std::fs::remove_file", "std::fs::rename",
         "std::fs::create_dir", "std::fs::create_dir_all", "std::fs::File::metadata",
         "std::fs::DirEntry::file_type",
     } - set(check.REQUIRED)), []),
]


def case(label, run, want):
    """One control: `run()`'s answer against `want`. A checker that raises
    fails the case, and the others still run."""
    try:
        got = run()
    except Exception:
        print(f"FAIL: {label}: the checker raised")
        traceback.print_exc()
        return 1
    if got != want:
        print(f"FAIL: {label}: {got}, want {want}")
        return 1
    return 0


KINDS = [
    ("crates/robigo-rt/src/lib.rs", "root"),
    ("crates/robigo-rtapi/src/main.rs", "root"),
    ("crates/robigo-rt/src/eval.rs", "src"),
    ("crates/robigo-rt/src/connections/stdio.rs", "src"),
    ("crates/robigo-rt/tests/vm.rs", "tool"),
    ("crates/robigo-rt/build.rs", "tool"),
    ("crates/robigo-syntax/src/bin/parse-batch.rs", "tool"),
    ("crates/robigo-heap/examples/install_cost.rs", "tool"),
    ("crates/robigo-rt/vendor/libdeflate/lib/arm/cpu_features.c", "vendor"),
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
        try:
            build(d, drop, members, missing, flip, no_libc, keep_libc, via)
        except BaseException:
            shutil.rmtree(d)
            raise
        return d

    def build(d, drop, members, missing, flip, no_libc, keep_libc, via):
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

    def hits(kw, extra=None):
        d = tree(**kw)
        try:
            if extra:
                extra(d)
            return len(check.check_config(d))
        finally:
            shutil.rmtree(d)

    def workspace_entry(d):
        with open(os.path.join(d, "clippy.toml"), "a") as f:
            f.write('disallowed-methods-extra = [\n    { path = "std::io::Stderr::lock", reason = "r" },\n]\n')

    cases = [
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
    ]
    for name, kw, want in cases:
        bad += case(f"config, {name}", lambda: hits(kw), want)
    # the workspace's own entries are required too
    bad += case("config, a workspace entry not in the crates' files", lambda: hits({}, workspace_entry), len(check.GATED))
    return bad, len(cases) + 1


def main():
    bad = 0
    for src, kind, want in RUST:
        bad += case(f"rust ({kind}) {src!r}", lambda: len(check.rust_hits("t.rs", src, kind)), want)
    for src, kind, want in C:
        bad += case(f"c ({kind}) {src!r}", lambda: len(check.c_hits("t.c", src)), want)
    # how files are classified
    for rel, want in KINDS:
        bad += case(f"kind({rel})", lambda: check.kind(rel.replace("/", os.sep)), want)
    d = tempfile.mkdtemp()
    try:
        for rel, want in FILES:
            p = os.path.join(d, "crates", "robigo-rt", *rel.split("/"))
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w") as f:
                f.write(FILE_SRC[rel.rsplit(".", 1)[1]])
            bad += case(f"the file {rel}", lambda: len(check.check_file(p, root=d)), want)
    finally:
        shutil.rmtree(d)
    for label, run, want in INVENTORY:
        bad += case(label, run, want)
    cbad, ccount = config_cases()
    bad += cbad
    total = len(RUST) + len(C) + len(KINDS) + len(FILES) + len(INVENTORY) + ccount
    print(f"check-start-inputs: {total - bad}/{total} cases")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
