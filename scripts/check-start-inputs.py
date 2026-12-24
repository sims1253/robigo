#!/usr/bin/env python3
"""Every read of the process's outside world goes through robigo-inputs, so
a start's input record (ROBIGO_START_INPUTS, #1219) stays complete.

    scripts/check-start-inputs.py            # check the tree, exit 1 on a hit
    scripts/check-start-inputs.py FILE...    # check these Rust or C files

robigo-inputs (crates/robigo-inputs) is the one way the runtime reads the
environment, the file system, the clock, the process id, randomness, the
machine and the C library's locales: each read it makes while a start
records is an entry of the record, and a later start recomputes and
compares them (docs/namespace-snapshot.md, "The boundary and the key").
What keeps it the only way is the compiler, not this script: each gated
crate's `clippy.toml` disallows the `std` and `libc` functions robigo-inputs
replaces (clippy resolves each call's path by type, so `Path::exists` on
any path, a `use`d `File::open` or a re-exported `libc::getenv` are all
caught), and CI's clippy runs with warnings as errors. This script keeps
that gate from eroding:

1. every gated crate has a `clippy.toml` that lists every function of
   `REQUIRED` (the inventory of process-state reads) and every entry of the
   workspace's own `clippy.toml` (which the crate's file replaces), and
   an entry carries `allow-invalid = true` exactly when it is in
   `NOT_ON_WASI`. The `libc::` entries are the exception: clippy resolves
   a path only in the crates the linted one loads, and drops one whose
   first segment names no loaded crate without a word (an unknown function
   of a loaded crate, `std::env::no_such_fn`, does warn). So a crate whose
   dependency graph (Cargo.lock, every target's) has no `libc` lists no
   `libc::` entry, which would be a rule that cannot fire, and one whose
   graph has it lists them all: adding `libc` to a leaf crate fails here
   until its file disallows libc's reads too;
2. every workspace crate the binaries link is gated, or `EXEMPT` says why
   it cannot read the outside world;
3. every `#[allow(clippy::disallowed_methods)]` in a gated crate's sources
   says why the read is no input of a start, or is recorded otherwise: an
   `// inputs: REASON` comment on its line (std's stdout and stderr locks,
   which the workspace's file disallows for another reason, keep theirs);
   a crate-wide allow is a test's, an example's, a build script's or a
   tool binary's (the allow's own line says so, `TOOL`), or
   `cfg_attr(test, ...)`'s in `lib.rs`/`main.rs`, for unit tests. An allow
   is any `allow` or `expect` attribute that names the lint, alone or among
   others; the exception for std's locks covers only an allow whose
   statement takes a lock and calls no other function of `REQUIRED`;
4. no C source or header of a gated crate calls a C library function that
   reads the outside world or writes the environment (clippy does not see
   C): `C_CALLS`, every `libc::` function of `REQUIRED` and `C_ONLY`'s. A
   crate's `vendor/` tree is a third-party library's own source, C or
   Rust, built in as it ships (the vendored libdeflate's CPU-feature probe
   on ARM opens `/proc`): what it reads picks among implementations that
   give the same bytes, and no R code sees it, so no rule checks it;
5. no Rust source of a gated crate declares one of `C_CALLS` itself (an
   `extern` block clippy's list, which names libc's bindings, misses),
   unless the line with its name, or a comment line just above it (where
   rustfmt keeps a reason for a declaration that wraps), says
   `// inputs: REASON`.

Both languages are read with string and character literals emptied and
comments set apart first (`mask`), so a `//` or `/*` inside a literal
neither hides code nor starts a comment, and a reason counts only in a
comment.
"""

import os
import re
import sys
import tomllib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

# The crates whose code a start runs, each with its own clippy.toml.
GATED = [
    "robigo-heap",
    "robigo-rtcore",
    "robigo-rtbuiltins",
    "robigo-stdpkgs",
    "robigo-rt",
    "robigo-session",
    "robigo-rtapi",
    "robigo-syntax",
    "robigo-numerics",
    "robigo-kernels",
    "robigo-text",
]

# Workspace crates that are not gated, and why none reads the outside world
# at a start.
EXEMPT = {
    "robigo-inputs": "the recorder itself: the one crate that reads the outside world directly",
    "robigo-heap-derive": "a procedural macro: it runs in the compiler, never in a start",
    "robigo-collate-data": "baked ICU data: constants, no code that reads",
    "robigo-conformance": "the conformance runner: a dev-dependency of the tests, never in a binary",
    "robigo-cli": "the `robigo` binary's main, which calls robigo-rtapi's run_main and nothing else",
    "robigo-libr": "the `libR.so` embedding library: a C host's front end (never linked into `robigo`), whose host reads outside robigo",
}

# The functions that read process state (or write the environment, which a
# record must know about), each replaced by robigo-inputs.
REQUIRED = [
    # the environment
    "std::env::var", "std::env::var_os", "std::env::vars", "std::env::vars_os",
    "std::env::set_var", "std::env::remove_var", "std::env::temp_dir",
    "std::env::current_dir", "std::env::set_current_dir", "std::env::current_exe",
    "std::env::home_dir",
    "libc::getenv", "libc::setenv", "libc::unsetenv", "libc::putenv",
    "libc::clearenv",
    # the file system
    "std::fs::read", "std::fs::read_to_string", "std::fs::read_dir", "std::fs::metadata",
    "std::fs::symlink_metadata", "std::fs::canonicalize", "std::fs::read_link", "std::fs::exists",
    "std::fs::DirEntry::metadata", "std::fs::DirEntry::file_type",
    "std::fs::File::open", "std::fs::File::create", "std::fs::File::metadata",
    "std::fs::OpenOptions::open",
    "std::fs::write", "std::fs::remove_file", "std::fs::rename",
    "std::fs::create_dir", "std::fs::create_dir_all",
    "std::path::Path::exists", "std::path::Path::try_exists", "std::path::Path::is_file",
    "std::path::Path::is_dir", "std::path::Path::is_symlink", "std::path::Path::metadata",
    "std::path::Path::symlink_metadata", "std::path::Path::read_dir",
    "std::path::Path::canonicalize", "std::path::Path::read_link",
    "libc::open", "libc::openat", "libc::fopen", "libc::opendir", "libc::stat", "libc::lstat",
    "libc::access", "libc::faccessat", "libc::readlink", "libc::realpath", "libc::getcwd",
    "libc::glob", "libc::dlopen",
    # the clock, the process, randomness, the machine, the locale
    "std::time::SystemTime::now", "std::time::Instant::now", "std::process::id",
    "libc::time", "libc::clock_gettime", "libc::gettimeofday", "libc::getrusage", "libc::times",
    "libc::getpid", "libc::getppid", "libc::getuid", "libc::geteuid",
    "libc::getgid", "libc::getegid", "libc::gethostname", "libc::uname", "libc::sysconf",
    "libc::getpwuid_r", "libc::getpwnam_r", "libc::getgrgid_r",
    "libc::rand", "libc::getrandom", "libc::mkdtemp", "libc::mkstemp",
    "libc::localtime", "libc::localtime_r", "libc::setlocale", "libc::newlocale", "libc::isatty",
    "std::io::IsTerminal::is_terminal", "std::thread::available_parallelism",
    # a child process (what it reads and prints)
    "std::process::Command::new", "libc::popen", "libc::system", "libc::execv", "libc::execvp",
    "libc::execve", "libc::posix_spawn", "libc::posix_spawnp",
]

# Entries of `REQUIRED` the libc crate does not bind for wasm32-wasip1,
# where robigo-heap and the crates it links build
# (docs/ledger/g5/2026-12-09-heap.md): each carries `allow-invalid = true`,
# or clippy for that target warns that the path names nothing. Every other
# entry must not, so a misspelt path still warns on Linux.
NOT_ON_WASI = {
    "libc::dlopen", "libc::execv", "libc::execve", "libc::execvp", "libc::getegid", "libc::geteuid",
    "libc::getgid", "libc::getgrgid_r", "libc::gethostname", "libc::getpid", "libc::getppid",
    "libc::getpwnam_r", "libc::getpwuid_r", "libc::getrandom", "libc::getuid", "libc::glob",
    "libc::mkdtemp", "libc::mkstemp", "libc::popen", "libc::posix_spawn", "libc::posix_spawnp",
    "libc::system", "libc::uname",
}

# The C library functions of the same reads that the libc crate does not
# bind for linux-gnu (libc 0.2's src/unix/linux_like), so clippy's list
# cannot name them; a C source would call them, or a crate's own
# `extern "C" { fn tzset(); }` declare them.
C_ONLY = ["clock", "getlogin_r", "random", "secure_getenv", "tzset"]

# What a gated crate's C may not call, nor its Rust declare (rules 4 and 5):
# every C library function `REQUIRED` names, the environment's writes
# included, and `C_ONLY`'s. Taken from `REQUIRED`, so the two lists cannot
# part.
C_CALLS = sorted({p.removeprefix("libc::") for p in REQUIRED if p.startswith("libc::")} | set(C_ONLY))
# an `extern` block's start (any ABI: its string is emptied by `mask`, and
# `extern "C" fn` is a definition, not a block), and a foreign function's
# declaration in it, by name: a block holds nothing else, so the parameters
# may wrap over lines
EXTERN = re.compile(r'\bextern\s+(?:"\s*"\s*)?\{')
FOREIGN = re.compile(r"\bfn\s+(" + "|".join(C_CALLS) + r")\s*\(")

# an attribute that allows (or expects) the lint, alone, among others,
# inside cfg_attr(...), or wrapped across multiple lines
ATTR_START = re.compile(r"#\s*(!?)\s*\[")
ATTR_LINT = re.compile(r"\b(?:allow|expect)\s*\([^()]*\bclippy::disallowed_methods\b")
UNIT_ALLOW = "#![cfg_attr(test, allow(clippy::disallowed_methods))]"
REASON = re.compile(r"//\s*inputs:\s*(?P<reason>\S.{9,})")
LOCK = re.compile(r"\b(?:stdout|stderr)\s*(?:\(\s*\))?\s*\.\s*lock\s*\(")
TOOL = "// inputs: a test, an example or a build script reads the machine directly, no start"
# the names a call of a `REQUIRED` function ends in (`Command::new` by its
# type: a bare `new` is every constructor), for the lock exception
CALLED = re.compile(
    r"(?<![\w])(" + "|".join(sorted({p.rsplit("::", 1)[1] for p in REQUIRED} - {"new"})) + r"|Command\s*::\s*new)\s*\("
)


def disallowed(path):
    """The `path` entries of a clippy.toml's disallowed-methods."""
    return list(entries(path))


def entries(path):
    """A clippy.toml's disallowed-methods, `path` to whether the entry says
    `allow-invalid = true`."""
    with open(path) as f:
        text = f.read()
    out = {}
    for e in re.findall(r"\{[^{}]*\}", text):
        m = re.search(r'\bpath\s*=\s*"([^"]+)"', e)
        if m:
            out[m.group(1)] = re.search(r"\ballow-invalid\s*=\s*true\b", e) is not None
    return out


def loads_libc(root=ROOT):
    """The packages of Cargo.lock whose dependency graph (every target's,
    dev and build dependencies too: the lock does not tell them apart) holds
    `libc`."""
    with open(os.path.join(root, "Cargo.lock"), "rb") as f:
        lock = tomllib.load(f)
    deps = {}
    for p in lock.get("package", []):
        # a dependency is "name" or, where two versions are locked, "name version"
        deps.setdefault(p["name"], set()).update(d.split()[0] for d in p.get("dependencies", []))
    out = set()
    for name in deps:
        seen, todo = {name}, [name]
        while todo:
            for d in deps.get(todo.pop(), ()):
                if d not in seen:
                    seen.add(d)
                    todo.append(d)
        if "libc" in seen:
            out.add(name)
    return out


def check_config(root=ROOT):
    """Rules 1 and 2."""
    out = []
    workspace = disallowed(os.path.join(root, "clippy.toml"))
    with_libc = loads_libc(root)
    for c in GATED:
        p = os.path.join(root, "crates", c, "clippy.toml")
        if not os.path.exists(p):
            out.append(f"crates/{c}: no clippy.toml disallowing the outside world's reads")
            continue
        have = entries(p)
        libc = c in with_libc
        for want in workspace + REQUIRED:
            if want not in have and (libc or not want.startswith("libc::")):
                out.append(f"crates/{c}/clippy.toml: does not disallow {want}")
        if not libc:
            for path in sorted(have):
                if path.startswith("libc::"):
                    out.append(f"crates/{c}/clippy.toml: disallows {path}, but no libc is in the crate's "
                               "dependency graph (Cargo.lock): clippy drops the entry without a word")
        for path, invalid in sorted(have.items()):
            if invalid and path not in NOT_ON_WASI:
                out.append(f"crates/{c}/clippy.toml: {path} says allow-invalid, but it is no NOT_ON_WASI entry")
            elif not invalid and path in NOT_ON_WASI:
                out.append(f"crates/{c}/clippy.toml: {path} is not bound for wasm32-wasip1 (NOT_ON_WASI): "
                           "it needs `allow-invalid = true`")
    with open(os.path.join(root, "Cargo.toml")) as f:
        members = re.findall(r'"crates/([\w-]+)"', f.read())
    for m in members:
        if m not in GATED and m not in EXEMPT:
            out.append(f"crates/{m}: a workspace crate neither gated (check-start-inputs.py GATED) nor EXEMPT")
    return out


# comments, then string and character literals, in source order (a token
# that starts inside an earlier one is never seen): Rust's raw, byte and
# C-string literals (`c"..."`, `cr#"..."#`) and its char literals (a
# lifetime is no literal: `'a'` is, `'a` not). Block comments start at `/*`
# and are scanned with nesting depth in `mask(..., nested_block_comments=True)`.
RUST_TOKENS = re.compile(
    r"(?P<c>//[^\n]*|/\*)"
    r'|(?<!\w)[bc]?r(?P<h>#*)"[\s\S]*?"(?P=h)'
    r'|(?<!\w)[bc]?"(?:\\[\s\S]|[^"\\])*"'
    r"|(?<!\w)b?'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]{1,6}\}|.)|[^'\\\n])'"
)
C_TOKENS = re.compile(
    r"(?P<c>//[^\n]*|/\*[\s\S]*?\*/)"
    r'|"(?:\\[\s\S]|[^"\\\n])*"'
    r"|'(?:\\.|[^'\\\n])+'"
)


def _scan_nested_block_comment(src, start):
    """Return end index of a Rust nested block comment starting at `start` (`/*`)."""
    depth = 0
    i = start
    n = len(src)
    while i < n:
        if src[i : i + 2] == "/*":
            depth += 1
            i += 2
        elif src[i : i + 2] == "*/":
            depth -= 1
            i += 2
            if depth == 0:
                return i
        else:
            i += 1
    return n


def mask(src, tokens, nested_block_comments=False):
    """`src` as code and as comments, each the length of `src` with its
    newlines kept: the code with comments blanked and literals emptied (their
    delimiters kept), the comments with everything else blanked."""
    code, comments, at = [], [], 0

    def blank(t):
        return re.sub(r"[^\n]", " ", t)

    while True:
        m = tokens.search(src, at)
        if not m:
            break
        gap = src[at : m.start()]
        code.append(gap)
        comments.append(blank(gap))
        t = m.group(0)
        end = m.end()
        if m.group("c"):
            if nested_block_comments and t == "/*":
                end = _scan_nested_block_comment(src, m.start())
                t = src[m.start() : end]
            code.append(blank(t))
            comments.append(t)
        else:
            if '"' in t and t[-1] != "'":
                q = t.index('"')
                r = t.rindex('"')
                code.append(t[: q + 1] + blank(t[q + 1 : r]) + t[r:])
            elif "'" in t:
                q = t.index("'")
                r = t.rindex("'")
                code.append(t[: q + 1] + blank(t[q + 1 : r]) + t[r:])
            else:
                code.append(blank(t))
            comments.append(blank(t))
        at = end
    code.append(src[at:])
    comments.append(blank(src[at:]))
    return "".join(code), "".join(comments)


def iter_attributes(masked):
    """Yield `(is_inner, start_line, end_line, attr_text)` for every Rust
    attribute (`#[...]` or `#![...]`) in `masked` (0-indexed line numbers),
    matching balanced brackets across any number of wrapped lines."""
    n = len(masked)
    pos = 0
    while True:
        m = ATTR_START.search(masked, pos)
        if not m:
            break
        is_inner = bool(m.group(1))
        depth = 1
        i = m.end()
        while i < n and depth > 0:
            ch = masked[i]
            if ch == "[":
                depth += 1
            elif ch == "]":
                depth -= 1
            i += 1
        start_line = masked.count("\n", 0, m.start())
        end_line = masked.count("\n", 0, i)
        yield is_inner, start_line, end_line, masked[m.start() : i]
        pos = i


def rust_hits(path, src, entry):
    """Rule 3 and 5 for one Rust file; `entry` when it is a crate root
    (lib.rs, main.rs) or a whole-file tool (tests, examples, build.rs,
    src/bin)."""
    masked, notes_text = mask(src, RUST_TOKENS, nested_block_comments=True)
    lines = masked.split("\n")
    notes = notes_text.split("\n")
    out = []

    # Rule 3: audit every attribute (single-line or wrapped) that allows or
    # expects `clippy::disallowed_methods`, alone, in a list, or inside cfg_attr.
    for is_inner, start_line, end_line, attr_text in iter_attributes(masked):
        if not ATTR_LINT.search(attr_text):
            continue
        attr_notes = "\n".join(notes[start_line : end_line + 1])
        if is_inner:
            if "cfg_attr" in attr_text:
                if entry != "root" or attr_text.strip() != UNIT_ALLOW:
                    out.append(
                        f"{path}:{start_line + 1}: only a crate root may allow the reads, for its unit tests ({UNIT_ALLOW})"
                    )
            else:
                if entry != "tool" or TOOL.removeprefix("// ") not in attr_notes:
                    out.append(
                        f"{path}:{start_line + 1}: a crate-wide allow of the outside world's reads outside a test, example, build script or tool"
                    )
            continue
        if REASON.search(attr_notes):
            continue
        if lock_statement(lines, end_line + 1):
            continue
        out.append(f"{path}:{start_line + 1}: allows a read of the outside world without an `// inputs: REASON` comment")

    # Rule 5: no Rust source of a gated crate declares one of C_CALLS itself
    # in an `extern` block without an `// inputs: REASON` comment.
    foreign = 0  # brace depth inside an `extern "C" { ... }` block
    for i, code in enumerate(lines):
        note = notes[i]
        opened = EXTERN.search(code)
        inside = foreign or opened  # (a block may open and close on one line)
        if foreign == 0 and opened:
            foreign = max(code.count("{") - code.count("}"), 0)
        elif foreign:
            foreign = max(foreign + code.count("{") - code.count("}"), 0)
        if not inside or entry == "tool":
            continue
        search_area = code[opened.end() :] if opened else code
        reason = REASON.search(note) or (i and not lines[i - 1].strip() and REASON.search(notes[i - 1]))
        if not reason:
            for m in FOREIGN.finditer(search_area):
                out.append(
                    f"{path}:{i + 1}: declares the C library's {m.group(1)}(), which reads the outside world past robigo-inputs"
                )
    return out


def lock_statement(lines, i):
    """Whether the statement that starts at line `i` (to its `;`, at most
    three lines) takes std's stdout or stderr lock and calls no function of
    `REQUIRED`: what an allow with no reason may cover, the lock's own
    reason being the workspace's file's."""
    stmt = []
    for line in lines[i : i + 3]:
        stmt.append(line)
        if ";" in line:
            break
    stmt = "\n".join(stmt)
    return bool(LOCK.search(stmt)) and not CALLED.search(LOCK.sub("", stmt))


REASON_C = re.compile(r"/\*\s*inputs:\s*\S.{9,}\*/")


def c_hits(path, src):
    """Rule 4 for one C source or header (a call whose line says
    `/* inputs: REASON */` is recorded otherwise)."""
    code, notes = mask(src, C_TOKENS)
    notes = notes.split("\n")
    out = []
    call = re.compile(r"(?<![\w.>])(" + "|".join(C_CALLS) + r")\s*\(")
    for i, line in enumerate(code.split("\n")):
        if REASON_C.search(notes[i]):
            continue
        for m in call.finditer(line):
            out.append(f"{path}:{i + 1}: C calls {m.group(1)}(), which reads the outside world past robigo-inputs")
    return out


def kind(rel):
    """How a file of a gated crate is checked: `root`, `tool`, `src`,
    `vendor` (a third-party library's source, rule 4), or None (not a
    source of the crate)."""
    parts = rel.split(os.sep)
    if len(parts) < 3:
        return None
    rest = parts[2:]
    if rest[0] in ("tests", "examples", "benches") or rest == ["build.rs"]:
        return "tool"
    if rest[0] == "vendor":
        return "vendor"
    if rest[0] == "src":
        if len(rest) >= 2 and rest[1] == "bin":
            return "tool"
        if rest[1:] in (["lib.rs"], ["main.rs"]):
            return "root"
        return "src"
    return None


def files(root=ROOT):
    for c in GATED:
        base = os.path.join(root, "crates", c)
        for dirpath, _, names in os.walk(base):
            if "target" in dirpath.split(os.sep):
                continue
            for n in sorted(names):
                if n.endswith((".rs", ".c", ".h")):
                    yield os.path.join(dirpath, n)


def check_file(path, root=ROOT):
    rel = os.path.relpath(path, root)
    with open(path, errors="replace") as f:
        src = f.read()
    if kind(rel) == "vendor":
        # a vendored library is not robigo's code, C or Rust (rule 4)
        return []
    if path.endswith((".c", ".h")):
        # (a test's C support may read what it likes)
        return [] if kind(rel) == "tool" else c_hits(rel, src)
    return rust_hits(rel, src, kind(rel))


def main(argv):
    found = []
    if argv[1:]:
        for p in argv[1:]:
            found += check_file(os.path.abspath(p))
    else:
        found += check_config()
        for p in files():
            found += check_file(p)
    for h in found:
        print(h)
    if found:
        print(
            f"{len(found)} read(s) of the outside world past robigo-inputs: read through robigo-inputs "
            "(the start's input record, docs/namespace-snapshot.md), or allow the call with an "
            "`// inputs: REASON` comment saying why it is no input of a start (scripts/check-start-inputs.py, #1219)",
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
