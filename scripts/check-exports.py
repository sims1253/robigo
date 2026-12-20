#!/usr/bin/env python3
"""Export allowlist freshness, structural validity, and `nm -D` hygiene gate
(Part of #1275, Stage 2b).

    scripts/check-exports.py                                  # check allowlists in tree
    scripts/check-exports.py --binary BIN --target rtapi      # gate robigo / robigo-rt via nm -D
    scripts/check-exports.py --binary LIB --target libr       # gate libR.so via nm -D
    scripts/check-exports.py --binary BIN --target rtapi --stats

Checks enforced on the generated allowlists (run in scripts/lint.sh):
  1. All 6 checked-in allowlists (`rtapi-exports.{ver,exp,def}`,
     `libr-exports.{ver,exp,def}`) match `scripts/gen-exports.py` byte-for-byte.
  2. Structural validity:
       - `.ver`: no `global: *;` wildcard, `global:` precedes `local: *;`,
         sorted valid C identifiers, no duplicates.
       - `.exp`: every non-comment line starts with `_`, matches `.ver` 1:1.
       - `.def`: valid `EXPORTS` section (`LIBRARY R.dll` for libr), exact
         `DATA` tagging on data/TLS symbols and none on functions, matches `.ver` 1:1.
  3. Zero unintended symbol leaks:
       - zero Rust-mangled / runtime symbols (`_ZN*`, `_R*`, `__rustc*`,
         `__rdl_*`, `__rg_*`, `rust_*`),
       - zero `robigo_libr_stub_*` or `libdeflate_*` symbols,
       - every `robigo_*` symbol in the allowlist is explicitly declared in
         robigo's C headers (`robigo_capi.h` or `crates/robigo-rtapi/internal/*.h`),
       - `INTERNAL_ENTRIES` in `robigo-rtapi/src/lib.rs` is disjoint from the
         exported allowlists.

Checks enforced on a built binary/DSO (`--binary` + `--target`):
  4. Runs `nm -D --defined-only` (ELF) or `nm -gU` (macOS Mach-O, stripping the
     Darwin C ABI leading `_`) and verifies:
       - zero Rust-mangled / runtime internal leaks,
       - zero unintended `robigo_*` leaks (only the header-declared C ABI
         bridge symbols are allowed),
       - every defined dynamic symbol is either in the generated allowlist or
         a standard platform CRT/glibc/Mach-O symbol,
       - every symbol in the generated allowlist is present in the export table.
"""

import argparse
import importlib.util
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)

_spec = importlib.util.spec_from_file_location("gen_exports", os.path.join(HERE, "gen-exports.py"))
gen = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(gen)

RUST_INTERNAL_PREFIXES = ("_ZN", "_R", "__rustc", "__rdl_", "__rg_", "rust_")
FORBIDDEN_PREFIXES = ("robigo_libr_stub_", "libdeflate_")

# Standard CRT / glibc / ELF / Mach-O linker-synthesized dynamic symbols that
# toolchains may emit even with `local: *;` or `-exported_symbols_list`.
CRT_SYMBOLS = frozenset({
    "_edata",
    "_end",
    "__bss_start",
    "_init",
    "_fini",
    "__data_start",
    "data_start",
    "_IO_stdin_used",
    "_start",
    "main",
    "__libc_start_main",
    "__libc_csu_init",
    "__libc_csu_fini",
    "__gmon_start__",
    # Darwin Mach-O linker-synthesized header symbols (with or without leading `_`)
    "_mh_execute_header",
    "mh_execute_header",
    "_mh_dylib_header",
    "mh_dylib_header",
})


def is_rust_internal(sym):
    return sym.startswith(RUST_INTERNAL_PREFIXES)


def is_forbidden(sym):
    return sym.startswith(FORBIDDEN_PREFIXES)


def parse_ver(text):
    """Parse an ELF version script, returning (global_syms, errors)."""
    errors = []
    clean = gen.strip_comments(text)
    if re.search(r"\bglobal\s*:\s*\*\s*;", clean):
        errors.append("ELF .ver must not contain `global: *;` wildcard")
    m = re.search(r"\{\s*global\s*:(.*?)local\s*:(.*?)\}\s*;", clean, re.S)
    if not m:
        errors.append("ELF .ver must have `global:` followed by `local:` inside `{ ... };`")
        return [], errors
    g_body, l_body = m.group(1), m.group(2)
    l_entries = [x.strip() for x in l_body.split(";") if x.strip()]
    if l_entries != ["*"]:
        errors.append(f"ELF .ver `local:` must be exactly `*`, got {l_entries!r}")
    syms = [x.strip() for x in g_body.split(";") if x.strip()]
    for s in syms:
        if not gen.C_IDENT.match(s):
            errors.append(f"ELF .ver contains non-identifier global entry {s!r}")
    if len(syms) != len(set(syms)):
        errors.append("ELF .ver contains duplicate global entries")
    if syms != sorted(syms):
        errors.append("ELF .ver global entries are not sorted")
    return syms, errors


def parse_exp(text):
    """Parse a Mach-O `-exported_symbols_list`, returning (syms_without_underscore, errors)."""
    errors = []
    syms = []
    for lineno, raw in enumerate(text.splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if not line.startswith("_"):
            errors.append(f"Mach-O .exp line {lineno}: expected leading `_`, got {line!r}")
            continue
        name = line[1:]
        if not gen.C_IDENT.match(name):
            errors.append(f"Mach-O .exp line {lineno}: invalid C identifier {name!r}")
            continue
        syms.append(name)
    if len(syms) != len(set(syms)):
        errors.append("Mach-O .exp contains duplicate entries")
    if syms != sorted(syms):
        errors.append("Mach-O .exp entries are not sorted")
    return syms, errors


def parse_def(text, expect_library=None):
    """Parse a Windows `.def` file, returning (syms, data_syms, errors)."""
    errors = []
    syms = []
    data_syms = set()
    in_exports = False
    found_library = None
    for lineno, raw in enumerate(text.splitlines(), 1):
        line = raw.split(";", 1)[0].strip()
        if not line:
            continue
        if not in_exports:
            if line.startswith("LIBRARY "):
                found_library = line.split(None, 1)[1].strip()
                continue
            if line == "EXPORTS":
                in_exports = True
                continue
            errors.append(f"Windows .def line {lineno}: unexpected directive before EXPORTS: {line!r}")
            continue
        parts = line.split()
        if len(parts) == 1:
            name, is_data = parts[0], False
        elif len(parts) == 2 and parts[1] == "DATA":
            name, is_data = parts[0], True
        else:
            errors.append(f"Windows .def line {lineno}: unexpected export entry {line!r}")
            continue
        if not gen.C_IDENT.match(name):
            errors.append(f"Windows .def line {lineno}: invalid C identifier {name!r}")
            continue
        syms.append(name)
        if is_data:
            data_syms.add(name)
    if not in_exports:
        errors.append("Windows .def missing `EXPORTS` section")
    if expect_library is not None and found_library != expect_library:
        errors.append(f"Windows .def expected `LIBRARY {expect_library}`, got {found_library!r}")
    if len(syms) != len(set(syms)):
        errors.append("Windows .def contains duplicate entries")
    if syms != sorted(syms):
        errors.append("Windows .def entries are not sorted")
    return syms, data_syms, errors


def check_symbol_hygiene(syms, allowed_robigo, context):
    """Check a list/set of exported symbols for Rust internal or unintended robigo_* leaks."""
    errors = []
    rust_leaks = sorted(s for s in syms if is_rust_internal(s))
    if rust_leaks:
        errors.append(f"{context}: leaked {len(rust_leaks)} Rust internal symbol(s): {', '.join(rust_leaks[:10])}")
    forb = sorted(s for s in syms if is_forbidden(s))
    if forb:
        errors.append(f"{context}: leaked {len(forb)} forbidden internal symbol(s): {', '.join(forb[:10])}")
    bad_robigo = sorted(s for s in syms if s.startswith("robigo_") and s not in allowed_robigo)
    if bad_robigo:
        errors.append(
            f"{context}: leaked {len(bad_robigo)} un-allowlisted robigo_* symbol(s): {', '.join(bad_robigo[:10])}"
        )
    return errors


def check_tree(root=ROOT):
    """Validate all 6 checked-in export allowlists against their sources."""
    errors = []
    exports = gen.collect_exports(root)
    allowed_robigo = gen.header_declared_robigo_symbols(root)
    files = gen.expected_files(root)

    # 1. Freshness check
    for rel, want in files.items():
        full = os.path.join(root, rel)
        if not os.path.exists(full):
            errors.append(f"missing generated file {rel} (run `python3 scripts/gen-exports.py`)")
            continue
        with open(full, encoding="utf-8", newline="") as f:
            got = f.read()
        if got != want:
            errors.append(f"{rel} is out of date with its sources (run `python3 scripts/gen-exports.py`)")

    # 2. Structural validation & cross-format parity for each target
    tls_set = set(exports["tls"])
    for target, prefix, expect_lib in (
        ("rtapi", "crates/robigo-rtapi/rtapi-exports", None),
        ("libr", "crates/robigo-libr/libr-exports", "R.dll"),
    ):
        want_all = exports[target]["all"]
        want_data = set(exports[target]["data"])
        want_def = [s for s in want_all if s not in tls_set]
        want_def_data = want_data - tls_set

        ver_syms, ver_errs = parse_ver(files[f"{prefix}.ver"])
        exp_syms, exp_errs = parse_exp(files[f"{prefix}.exp"])
        def_syms, def_data, def_errs = parse_def(files[f"{prefix}.def"], expect_library=expect_lib)
        errors.extend(f"{prefix}.ver: {e}" for e in ver_errs)
        errors.extend(f"{prefix}.exp: {e}" for e in exp_errs)
        errors.extend(f"{prefix}.def: {e}" for e in def_errs)

        if ver_syms != want_all:
            errors.append(f"{prefix}.ver symbol list disagrees with source manifest")
        if exp_syms != ver_syms:
            errors.append(f"{prefix}.exp symbol list disagrees with {prefix}.ver")
        if def_syms != want_def:
            errors.append(f"{prefix}.def symbol list disagrees with non-TLS {prefix}.ver")
        if def_data != want_def_data:
            errors.append(f"{prefix}.def DATA tags disagree with non-TLS data manifest")

        # 3. Hygiene check on allowlist itself
        errors.extend(check_symbol_hygiene(ver_syms, allowed_robigo, f"{target} allowlist"))

    # 4. INTERNAL_ENTRIES must never appear in either exported allowlist
    internal_set = set(exports["internal_entries"])
    for target in ("rtapi", "libr"):
        leaked_internal = sorted(internal_set & set(exports[target]["all"]))
        if leaked_internal:
            errors.append(f"{target} allowlist contains INTERNAL_ENTRIES: {', '.join(leaked_internal[:10])}")

    return errors


def parse_nm_output(text, macho=False):
    """Parse `nm -D --defined-only` (ELF) or `nm -gU` (Mach-O) output into
    {symbol: type_letter}. On Mach-O, strips one leading `_` per the Darwin C
    ABI so C/Rust symbol names match the logical allowlist."""
    syms = {}
    for line in text.splitlines():
        parts = line.split()
        if len(parts) == 3:
            kind, raw_name = parts[1], parts[2]
        elif len(parts) == 2:
            kind, raw_name = parts[0], parts[1]
        else:
            continue
        name = raw_name.split("@", 1)[0]
        if macho and name.startswith("_"):
            name = name[1:]
        if name:
            syms[name] = kind
    return syms


def check_nm_symbols(nm_syms, allowlist, allowed_robigo, label, allow_missing=False):
    """Validate an `nm -D --defined-only` symbol map against `allowlist`."""
    errors = []
    defined = set(nm_syms.keys())
    allow = set(allowlist)

    errors.extend(check_symbol_hygiene(defined, allowed_robigo, label))

    unexpected = sorted(s for s in defined - allow if s not in CRT_SYMBOLS)
    if unexpected:
        errors.append(
            f"{label}: {len(unexpected)} dynamic symbol(s) not in generated allowlist: "
            f"{', '.join(unexpected[:15])}" + (" ..." if len(unexpected) > 15 else "")
        )

    if not allow_missing:
        missing = sorted(allow - defined)
        if missing:
            errors.append(
                f"{label}: {len(missing)} allowlisted symbol(s) missing from binary: "
                f"{', '.join(missing[:15])}" + (" ..." if len(missing) > 15 else "")
            )

    return errors


def parse_pe_objdump_output(text):
    """Parse `objdump -p <file.dll>` export table into {symbol: 'E'}."""
    syms = {}
    in_table = False
    for line in text.splitlines():
        s = line.strip()
        if s.startswith("[Ordinal/Name Pointer] Table"):
            in_table = True
            continue
        if in_table:
            if not s or not s.startswith("["):
                if syms:
                    break
                continue
            # Format: `[   0] R_NilValue` or `[   0] +base[   1]  1234 Rf_eval`
            m = re.match(r"^\[\s*\d+\]\s+(?:\+base\[\s*\d+\]\s+[0-9A-Fa-f]+\s+)?(\S+)$", s)
            if m:
                syms[m.group(1)] = "E"
    return syms


def read_nm_defined(binary_path, platform=None):
    """Run `objdump -p` (Windows PE/COFF `.dll`), `nm -gU` (Darwin Mach-O), or
    `nm -D --defined-only` (ELF) on `binary_path` and return {symbol: kind}."""
    plat = platform if platform is not None else sys.platform
    if binary_path.lower().endswith(".dll") or plat in ("win32", "msys", "cygwin"):
        cmd = ["objdump", "-p", binary_path]
        p = subprocess.run(cmd, capture_output=True, text=True, check=False)
        if p.returncode != 0:
            raise RuntimeError(f"{' '.join(cmd)} failed ({p.returncode}): {p.stderr.strip()}")
        return parse_pe_objdump_output(p.stdout)
    is_darwin = plat == "darwin"
    cmd = ["nm", "-gU", binary_path] if is_darwin else ["nm", "-D", "--defined-only", binary_path]
    p = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if p.returncode != 0:
        raise RuntimeError(f"{' '.join(cmd)} failed ({p.returncode}): {p.stderr.strip()}")
    return parse_nm_output(p.stdout, macho=is_darwin)


def main(argv=None):
    ap = argparse.ArgumentParser(description="Verify export allowlist hygiene and dynamic/PE export symbols.")
    ap.add_argument("--binary", help="ELF binary, Mach-O dylib, or Windows PE DLL to inspect")
    ap.add_argument("--target", choices=("rtapi", "libr"), default="rtapi", help="which allowlist target to check against")
    ap.add_argument("--allow-missing", action="store_true", help="allow dead-stripped allowlist symbols (e.g. test binaries)")
    ap.add_argument("--stats", action="store_true", help="print dynamic symbol counts")
    a = ap.parse_args(argv)

    try:
        errors = check_tree(ROOT)
        if a.binary:
            exports = gen.collect_exports(ROOT)
            allowed_robigo = gen.header_declared_robigo_symbols(ROOT)
            nm_syms = read_nm_defined(a.binary)
            allowlist = exports[a.target]["all"]
            if a.binary.lower().endswith(".dll") or sys.platform in ("win32", "msys", "cygwin"):
                tls = set(exports["tls"])
                allowlist = [s for s in allowlist if s not in tls]
            errors.extend(
                check_nm_symbols(
                    nm_syms,
                    allowlist,
                    allowed_robigo,
                    f"{a.binary} ({a.target})",
                    allow_missing=a.allow_missing,
                )
            )
            if a.stats:
                robigo_syms = sorted(s for s in nm_syms if s.startswith("robigo_"))
                rust_syms = sorted(s for s in nm_syms if is_rust_internal(s))
                unintended_robigo = sorted(s for s in robigo_syms if s not in allowed_robigo)
                print(
                    f"{a.binary} ({a.target}): total={len(nm_syms)}, "
                    f"robigo_abi={len(robigo_syms) - len(unintended_robigo)}, "
                    f"robigo_leaked={len(unintended_robigo)}, rust_leaked={len(rust_syms)}"
                )
    except (OSError, RuntimeError, ValueError) as e:
        print(f"check-exports: {e}", file=sys.stderr)
        return 1

    if errors:
        for e in errors:
            print(f"check-exports: {e}", file=sys.stderr)
        return 1
    if not a.binary:
        exports = gen.collect_exports(ROOT)
        allowed_robigo = gen.header_declared_robigo_symbols(ROOT)
        print(
            f"check-exports: OK (rtapi={len(exports['rtapi']['all'])}, "
            f"libr={len(exports['libr']['all'])}, "
            f"header_robigo_abi={len(allowed_robigo)}, leaked=0)"
        )
    return 0


if __name__ == "__main__":
    sys.exit(main())
