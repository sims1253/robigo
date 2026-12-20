#!/usr/bin/env python3
"""Generate exact platform symbol export allowlists for robigo's C API and libR
(Part of #1275, Stage 2b; #1268 macOS; #1269 Windows).

    python3 scripts/gen-exports.py          # write all 6 allowlist files
    python3 scripts/gen-exports.py --check  # exit 1 if any file is out of date

Single source of truth (no hand-maintained symbol lists):
  - crates/robigo-rtapi/src/lib.rs:
      `exports! { ... }`     -> public C API function exports
      `data_exports! { ... }` -> public C data globals (`DATA` in .def)
      `TLS_EXPORTS`          -> public C thread-local globals (`robigo_cg`)
  - crates/robigo-rtapi/libr-4.6.tsv:
      header-declared function rows with empty `owner` -> weak-stub functions
  - crates/robigo-libr/src/lib.rs:
      `libr_exports! { ... }` -> embedding functions and data globals (libR only)
  - crates/robigo-rtcore/include/robigo_capi.h:
      `ROBIGO_CAPI_SYMBOLS(X)` -> the 41 SEXP symbol-shortcut globals (libR only)

Outputs:
  - crates/robigo-rtapi/rtapi-exports.ver  (ELF version script for robigo / robigo-rt)
  - crates/robigo-rtapi/rtapi-exports.exp  (Mach-O -exported_symbols_list)
  - crates/robigo-rtapi/rtapi-exports.def  (Windows .def)
  - crates/robigo-libr/libr-exports.ver    (ELF version script for libR.so)
  - crates/robigo-libr/libr-exports.exp    (Mach-O -exported_symbols_list for libR.dylib)
  - crates/robigo-libr/libr-exports.def    (Windows .def for R.dll)
"""

import argparse
import difflib
import os
import re
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
C_IDENT = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")


def strip_comments(src):
    """Strip C/Rust line (`//`) and block (`/* ... */`) comments."""
    src = re.sub(r"/\*.*?\*/", "", src, flags=re.S)
    src = re.sub(r"//[^\n]*", "", src)
    return src


def extract_macro_body(src, macro_name):
    """Return the braced body of `<macro_name>! { ... }` with balanced braces."""
    m = re.search(rf"\b{re.escape(macro_name)}!\s*\{{", src)
    if not m:
        raise ValueError(f"could not find `{macro_name}! {{ ... }}`")
    i = m.end()
    depth = 1
    while i < len(src) and depth > 0:
        if src[i] == "{":
            depth += 1
        elif src[i] == "}":
            depth -= 1
        i += 1
    if depth != 0:
        raise ValueError(f"unterminated `{macro_name}! {{ ... }}`")
    return src[m.end() : i - 1]


def validate_idents(names, source):
    seen = set()
    for n in names:
        if not C_IDENT.match(n):
            raise ValueError(f"{source}: invalid C identifier {n!r}")
        if n in seen:
            raise ValueError(f"{source}: duplicate symbol {n!r}")
        seen.add(n)
    return names


def parse_rtapi_lib(root=ROOT):
    """Parse EXPORTS, INTERNAL_ENTRIES, DATA_EXPORTS, and TLS_EXPORTS from
    crates/robigo-rtapi/src/lib.rs."""
    path = os.path.join(root, "crates", "robigo-rtapi", "src", "lib.rs")
    with open(path, encoding="utf-8") as f:
        src = strip_comments(f.read())

    def parse_arrow_table(macro_name):
        body = extract_macro_body(src, macro_name)
        syms = []
        for stmt in body.split(";"):
            stmt = stmt.strip()
            if not stmt:
                continue
            if "=>" not in stmt:
                raise ValueError(f"{path}: {macro_name}!: expected `=>` in {stmt!r}")
            _, rhs = stmt.split("=>", 1)
            syms.extend(rhs.split())
        return validate_idents(syms, f"{path}:{macro_name}!")

    exports = parse_arrow_table("exports")
    internal = parse_arrow_table("internal_entries")

    data_body = extract_macro_body(src, "data_exports")
    data = []
    for stmt in data_body.split(";"):
        stmt = stmt.strip()
        if not stmt:
            continue
        if "=>" not in stmt:
            raise ValueError(f"{path}: data_exports!: expected `=>` in {stmt!r}")
        lhs, _ = stmt.split("=>", 1)
        data.append(lhs.strip())
    validate_idents(data, f"{path}:data_exports!")

    m_tls = re.search(r"pub\s+static\s+TLS_EXPORTS\s*:\s*&\[&str\]\s*=\s*&\[(.*?)\];", src, re.S)
    if not m_tls:
        raise ValueError(f"{path}: could not find `pub static TLS_EXPORTS`")
    tls = re.findall(r'"([^"]+)"', m_tls.group(1))
    validate_idents(tls, f"{path}:TLS_EXPORTS")

    return {
        "funcs": exports,
        "internal": internal,
        "data": data,
        "tls": tls,
    }


def parse_libr_tsv_stubs(root=ROOT):
    """Parse weak-stub function symbols from crates/robigo-rtapi/libr-4.6.tsv
    (matching crates/robigo-rtapi/build.rs's exact filter)."""
    path = os.path.join(root, "crates", "robigo-rtapi", "libr-4.6.tsv")
    with open(path, encoding="utf-8") as f:
        lines = [l.rstrip("\r\n") for l in f if l.strip() and not l.startswith("#")]
    if not lines:
        raise ValueError(f"{path}: libr-4.6.tsv has no column header")
    head = lines[0].split("\t")
    col = {h: i for i, h in enumerate(head)}
    for req in ("symbol", "kind", "header", "owner"):
        if req not in col:
            raise ValueError(f"{path}: missing column {req!r}")
    stubs = []
    for line in lines[1:]:
        fields = line.split("\t")
        if len(fields) != len(head):
            raise ValueError(f"{path}: row has {len(fields)} columns, expected {len(head)}: {line!r}")
        if fields[col["kind"]] == "function" and fields[col["header"]] and not fields[col["owner"]]:
            stubs.append(fields[col["symbol"]])
    return validate_idents(stubs, path)


def parse_capi_symbols_from_text(src, source="<memory>"):
    """Parse SEXP symbol-shortcut names from `#define ROBIGO_CAPI_SYMBOLS(X)`
    by following C preprocessor line continuations (`\\`) rather than relying
    on a terminating blank line."""
    lines = src.splitlines()
    start = None
    for idx, line in enumerate(lines):
        if re.match(r"^\s*#\s*define\s+ROBIGO_CAPI_SYMBOLS\s*\(\s*X\s*\)", line):
            start = idx
            break
    if start is None:
        raise ValueError(f"{source}: could not find ROBIGO_CAPI_SYMBOLS(X)")
    macro_lines = []
    for line in lines[start:]:
        macro_lines.append(line)
        if not line.rstrip().endswith("\\"):
            break
    body = strip_comments("\n".join(macro_lines))
    names = re.findall(r"X\(\s*([A-Za-z_][A-Za-z0-9_]*)\s*,", body)
    if not names:
        raise ValueError(f"{source}: ROBIGO_CAPI_SYMBOLS(X) had no entries")
    return validate_idents(names, source)


def parse_capi_symbols_header(root=ROOT):
    """Parse the 41 SEXP symbol-shortcut names from ROBIGO_CAPI_SYMBOLS(X) in
    crates/robigo-rtcore/include/robigo_capi.h."""
    path = os.path.join(root, "crates", "robigo-rtcore", "include", "robigo_capi.h")
    with open(path, encoding="utf-8") as f:
        src = f.read()
    return parse_capi_symbols_from_text(src, path)


def parse_libr_lib(root=ROOT):
    """Parse LIBR_FUNC_EXPORTS and LIBR_DATA_EXPORTS from
    crates/robigo-libr/src/lib.rs."""
    path = os.path.join(root, "crates", "robigo-libr", "src", "lib.rs")
    with open(path, encoding="utf-8") as f:
        src = strip_comments(f.read())
    body = extract_macro_body(src, "libr_exports")
    funcs, data = [], []
    for stmt in body.split(";"):
        stmt = stmt.strip()
        if not stmt:
            continue
        if "=>" not in stmt:
            raise ValueError(f"{path}: libr_exports!: expected `=>` in {stmt!r}")
        lhs, rhs = stmt.split("=>", 1)
        lhs = lhs.strip()
        if lhs == "funcs":
            funcs.extend(rhs.split())
        elif lhs == "data":
            data.extend(rhs.split())
        else:
            raise ValueError(f"{path}: libr_exports!: unknown section {lhs!r}")
    validate_idents(funcs, f"{path}:libr_exports!(funcs)")
    validate_idents(data, f"{path}:libr_exports!(data)")
    return {"funcs": funcs, "data": data}


def header_declared_robigo_symbols(root=ROOT):
    """Every `robigo_*` symbol explicitly declared in robigo's C headers for
    external shared libraries (robigo_capi.h's `robigo_cg`, plus the L6
    per-isolate macro getters in crates/robigo-rtapi/internal/*.h)."""
    found = set()
    capi_h = os.path.join(root, "crates", "robigo-rtcore", "include", "robigo_capi.h")
    with open(capi_h, encoding="utf-8") as f:
        src = strip_comments(f.read())
    for m in re.finditer(r"\bextern\b[^;]*\b(robigo_[A-Za-z0-9_]+)\s*;", src):
        found.add(m.group(1))
    for line in src.splitlines():
        if line.lstrip().startswith("#"):
            continue
        for m in re.finditer(r"\b(robigo_[A-Za-z0-9_]+)\s*\(", line):
            found.add(m.group(1))

    internal_dir = os.path.join(root, "crates", "robigo-rtapi", "internal")
    for fname in sorted(os.listdir(internal_dir)):
        if not fname.endswith(".h"):
            continue
        with open(os.path.join(internal_dir, fname), encoding="utf-8") as f:
            src = strip_comments(f.read())
        # Declarations like `char *robigo_rtapi_R_Home(void);` (exclude #define lines)
        for line in src.splitlines():
            if line.lstrip().startswith("#"):
                continue
            for m in re.finditer(r"\b(robigo_[A-Za-z0-9_]+)\s*\(", line):
                found.add(m.group(1))
    return found


def collect_exports(root=ROOT):
    """Return the exact symbol sets for `rtapi` and `libr`."""
    rtapi = parse_rtapi_lib(root)
    stubs = parse_libr_tsv_stubs(root)
    libr = parse_libr_lib(root)
    capi_syms = parse_capi_symbols_header(root)

    rtapi_funcs = set(rtapi["funcs"]) | set(stubs)
    rtapi_data = set(rtapi["data"]) | set(rtapi["tls"])
    overlap = rtapi_funcs & rtapi_data
    if overlap:
        raise ValueError(f"rtapi symbols listed as both function and data: {sorted(overlap)}")

    libr_funcs = rtapi_funcs | set(libr["funcs"])
    libr_data = rtapi_data | set(libr["data"]) | set(capi_syms)
    overlap_libr = libr_funcs & libr_data
    if overlap_libr:
        raise ValueError(f"libr symbols listed as both function and data: {sorted(overlap_libr)}")

    return {
        "rtapi": {
            "funcs": sorted(rtapi_funcs),
            "data": sorted(rtapi_data),
            "all": sorted(rtapi_funcs | rtapi_data),
        },
        "libr": {
            "funcs": sorted(libr_funcs),
            "data": sorted(libr_data),
            "all": sorted(libr_funcs | libr_data),
        },
        "internal_entries": sorted(rtapi["internal"]),
        "tls": sorted(rtapi["tls"]),
    }


def render_ver(all_syms):
    """Render an ELF anonymous version script with explicit global list and
    `local: *;` (`global:` before `local:` for GNU ld on aarch64 Linux)."""
    lines = [
        "/* Generated by scripts/gen-exports.py -- do not edit by hand.",
        " * Regenerate: python3 scripts/gen-exports.py",
        " *",
        " * global: before local: GNU ld (the linker on aarch64 Linux) accepts only",
        " * that order; rust-lld (x86_64 Linux, libR.so) takes either. */",
        "{",
        "  global:",
    ]
    for s in all_syms:
        lines.append(f"    {s};")
    lines.extend([
        "  local:",
        "    *;",
        "};",
        "",
    ])
    return "\n".join(lines)


def render_exp(all_syms):
    """Render a Mach-O `-exported_symbols_list` (leading `_` per Darwin C ABI)."""
    lines = [
        "# Generated by scripts/gen-exports.py -- do not edit by hand.",
        "# Regenerate: python3 scripts/gen-exports.py",
        "# Mach-O -exported_symbols_list (leading '_' per Darwin C ABI; #1268).",
    ]
    for s in all_syms:
        lines.append(f"_{s}")
    lines.append("")
    return "\n".join(lines)


def render_def(all_syms, data_set, library_name=None):
    """Render a Windows module-definition (.def) file marking data/TLS symbols
    with `DATA` (#1269)."""
    lines = [
        "; Generated by scripts/gen-exports.py -- do not edit by hand.",
        "; Regenerate: python3 scripts/gen-exports.py",
        f"; Windows module-definition file for {library_name or 'robigo / robigo-rt'} (#1269).",
    ]
    if library_name:
        lines.append(f"LIBRARY {library_name}")
    lines.append("EXPORTS")
    for s in all_syms:
        if s in data_set:
            lines.append(f"    {s} DATA")
        else:
            lines.append(f"    {s}")
    lines.append("")
    return "\n".join(lines)


def expected_files(root=ROOT):
    """Return {relative_path: expected_text} for all 6 generated allowlists.
    Windows PE/COFF cannot export `__thread` TLS variables across DLLs, so
    `TLS_EXPORTS` (`robigo_cg`) are excluded from `.def` files (on Windows
    `robigo_capi.h` maps `robigo_cg` to the exported `robigo_rtcore_cg()`)."""
    exports = collect_exports(root)
    rt = exports["rtapi"]
    lr = exports["libr"]
    tls = set(exports["tls"])
    rt_def = [s for s in rt["all"] if s not in tls]
    lr_def = [s for s in lr["all"] if s not in tls]
    return {
        "crates/robigo-rtapi/rtapi-exports.ver": render_ver(rt["all"]),
        "crates/robigo-rtapi/rtapi-exports.exp": render_exp(rt["all"]),
        "crates/robigo-rtapi/rtapi-exports.def": render_def(rt_def, set(rt["data"]) - tls),
        "crates/robigo-libr/libr-exports.ver": render_ver(lr["all"]),
        "crates/robigo-libr/libr-exports.exp": render_exp(lr["all"]),
        "crates/robigo-libr/libr-exports.def": render_def(lr_def, set(lr["data"]) - tls, library_name="R.dll"),
    }


def main(argv=None):
    ap = argparse.ArgumentParser(description="Generate exact platform export allowlists for robigo-rtapi and robigo-libr.")
    ap.add_argument("--check", action="store_true", help="verify checked-in files match generated output without writing")
    a = ap.parse_args(argv)

    files = expected_files(ROOT)
    if a.check:
        stale = []
        for rel, want in files.items():
            full = os.path.join(ROOT, rel)
            if not os.path.exists(full):
                print(f"gen-exports: missing {rel}", file=sys.stderr)
                stale.append(rel)
                continue
            with open(full, encoding="utf-8", newline="") as f:
                got = f.read()
            if got != want:
                print(f"gen-exports: {rel} is out of date (run `python3 scripts/gen-exports.py`)", file=sys.stderr)
                diff = list(difflib.unified_diff(got.splitlines(), want.splitlines(), fromfile=rel, tofile=f"{rel} (generated)", lineterm=""))
                for line in diff[:40]:
                    print(line, file=sys.stderr)
                if len(diff) > 40:
                    print(f"... ({len(diff) - 40} more diff lines)", file=sys.stderr)
                stale.append(rel)
        if stale:
            return 1
        print(f"gen-exports: all {len(files)} export allowlists are up to date")
        return 0

    for rel, content in files.items():
        full = os.path.join(ROOT, rel)
        with open(full, "w", encoding="utf-8", newline="\n") as f:
            f.write(content)
    exports = collect_exports(ROOT)
    print(
        f"gen-exports: wrote {len(files)} files "
        f"(rtapi: {len(exports['rtapi']['all'])} symbols [{len(exports['rtapi']['funcs'])} funcs, {len(exports['rtapi']['data'])} data]; "
        f"libr: {len(exports['libr']['all'])} symbols [{len(exports['libr']['funcs'])} funcs, {len(exports['libr']['data'])} data])"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
