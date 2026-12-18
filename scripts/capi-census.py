#!/usr/bin/env python3
"""The C API census: which libR symbols do R packages actually import?

    scripts/capi-census.py scan             # write the census of the R on PATH
    scripts/capi-census.py coverage [--census 4.5|4.6] [--top N]
    scripts/capi-census.py symbols [--census 4.5|4.6] PATTERN...   # grep a census
    scripts/capi-census.py libr [--sources GLOB] [--lib DIR]  # write crates/robigo-rtapi/libr-4.6.tsv

One census per R version: `tests/capi/symbols.tsv` is R 4.5's (the frozen
old runtime's, read by `crates/robigo-capi`), `tests/capi/symbols-4.6.tsv`
R 4.6's (G3's, `docs/g3.md` §8). `--census` picks one; the default is 4.5.

`scan` reads the shared library of every installed package on the
`.libPaths()` of the R on PATH (`$(R RHOME)/library`, `R_LIBS`,
`R_LIBS_USER`, `R_LIBS_SITE`; the first copy of a package wins, as for
`library()`), collects the symbols they import from
`$(R RHOME)/lib/libR.so` (`nm -D`, the undefined symbols a dynamic loader
would resolve against libR), and writes the census of that R's version:
symbol, function or data, how many packages import it, GNU R's own packages
(priority base or recommended) that do, the header that declares it, and
its API status in that R (`api`/`eapi`/`emb` from `tools:::funAPI()`, the
lists of "Writing R Extensions"; empty: not documented API).

`coverage` builds the `capi` corpus (its build hook, GNU R's toolchain),
reads from every case the shared libraries it `dyn.load`s, and reports how
much of the census they exercise, weighted by the number of packages that
import each symbol:

    coverage = (sum of n_pkgs over symbols a corpus case imports)
             / (sum of n_pkgs over all census symbols)

That is the metric of the `capi` track: G2 (`robigo-capi`) hill-climbs it
by making cases pass, new cases can only raise the total they cover.
"""
import argparse
import collections
import glob
import os
import re
import shutil
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CENSUS_DIR = os.path.join(ROOT, "tests", "capi")
CENSUSES = ("4.5", "4.6")


def tsv_path(version):
    """The census file of R `version` (major.minor)."""
    name = "symbols.tsv" if version == "4.5" else f"symbols-{version}.tsv"
    return os.path.join(CENSUS_DIR, name)

CORPUS = os.path.join(ROOT, "tests", "corpora", "capi")

# The oracle's environment (scripts/corpus.py).
BASE_ENV = {"LANGUAGE": "en", "LC_ALL": "C.UTF-8", "R_ENVIRON_USER": "", "R_PROFILE_USER": ""}

NM_LINE = re.compile(r"^\s*[0-9a-fA-F]*\s+(\S+)\s+(\S+)$")

FUNCTION_LETTERS = set("TtWwIi")


def r(args, **kw):
    env = dict(os.environ, **BASE_ENV)
    return subprocess.run(args, capture_output=True, text=True, check=True, env=env, **kw)


def r_home():
    return r(["R", "RHOME"]).stdout.strip()


def rscript(expr):
    return r(["Rscript", "--vanilla", "-e", expr]).stdout


def nm(path, mode):
    """`nm -D` output as {symbol: letter}."""
    out = r(["nm", "--dynamic"] + mode + [path]).stdout
    syms = {}
    for line in out.splitlines():
        m = NM_LINE.match(line)
        if m:
            syms[m.group(2).split("@")[0]] = m.group(1)
    return syms


# ------------------------------------------------------------------ scan

def r_version():
    """The R on PATH: (major.minor, full version)."""
    out = rscript("cat(R.version$major, R.version$minor)").split()
    return f"{out[0]}.{out[1].split('.')[0]}", f"{out[0]}.{out[1]}"


def package_libs():
    """[(package, "gnur"|"cran", so_path)] for every installed package .so.

    A package is GNU R's own when its priority is base or recommended. The
    first copy on .libPaths() wins, as for library()."""
    out = rscript("ip <- installed.packages(); "
                  "cat(paste(ip[, 'Package'], ip[, 'LibPath'], ip[, 'Priority'], sep='\\t'), "
                  "sep='\\n')")
    libs, seen = [], set()
    for line in out.splitlines():
        pkg, lib, prio = line.split("\t")
        if pkg in seen:
            continue
        seen.add(pkg)
        kind = "gnur" if prio in ("base", "recommended") else "cran"
        for so in sorted(glob.glob(os.path.join(lib, pkg, "libs", "*.so"))):
            libs.append((pkg, kind, so))
    return sorted(libs, key=lambda l: (l[1] != "gnur", l[0], l[2]))


def fun_api():
    """{symbol: apitype} from tools:::funAPI() (that R's API lists)."""
    out = rscript("a <- tools:::funAPI(); cat(paste(a$name, a$apitype, sep='\\t'), sep='\\n')")
    return dict(line.split("\t", 1) for line in out.splitlines() if "\t" in line)


def headers(rhome):
    """{header: text} for every header under R's include directory."""
    inc = rscript("cat(R.home('include'))").strip() or os.path.join(rhome, "include")
    out = {}
    for root, _, files in os.walk(inc):
        for fn in files:
            if fn.endswith(".h"):
                p = os.path.join(root, fn)
                with open(p, encoding="utf-8", errors="replace") as f:
                    out[os.path.relpath(p, inc)] = f.read()
    return out


def declaring_headers(sym, hdrs, cache):
    """Headers mentioning sym as a whole word (cached per sym)."""
    if sym not in cache:
        rx = re.compile(r"(?<![0-9A-Za-z_])" + re.escape(sym) + r"(?![0-9A-Za-z_])")
        cache[sym] = [h for h, text in sorted(hdrs.items()) if rx.search(text)]
    return cache[sym]


def cmd_scan(a):
    rhome = r_home()
    version, full = r_version()
    if version not in CENSUSES:
        sys.exit(f"R {full} on PATH: no census for {version} (have {', '.join(CENSUSES)})")
    tsv = tsv_path(version)
    libR = os.path.join(rhome, "lib", "libR.so")
    if not os.path.exists(libR):
        sys.exit(f"R {full} on PATH has no {libR}: scan needs an R configured --enable-R-shlib")
    exports = nm(libR, ["--defined-only"])
    libs = package_libs()
    api = fun_api()
    hdrs = headers(rhome)
    hdr_cache = {}

    # symbol -> {package: kind}; kind remembers whether an R-core package imports it
    imported = collections.defaultdict(dict)
    for pkg, kind, so in libs:
        for sym, letter in nm(so, ["--undefined-only"]).items():
            if sym in exports:
                imported[sym][pkg] = kind
    n_gnur = sum(1 for _, k, _ in libs if k == "gnur")
    n_cran = len(libs) - n_gnur

    os.makedirs(os.path.dirname(tsv), exist_ok=True)
    with open(tsv, "w", encoding="utf-8") as f:
        home = os.path.expanduser("~")
        shown = "~" + libR[len(home):] if libR.startswith(home + os.sep) else libR
        f.write(f"# R {full}: libR symbols imported by installed R packages from "
                f"{shown} (nm -D), {n_gnur} of GNU R's own + {n_cran} CRAN packages.\n")
        f.write("# api: api|eapi|emb per tools:::funAPI() (Writing R Extensions); "
                "empty: not documented. Regenerate: scripts/capi-census.py scan\n")
        f.write("symbol\tkind\tn_pkgs\tgnur_pkgs\theader\tapi\n")
        rows = sorted(imported.items(), key=lambda kv: (-len(kv[1]), kv[0]))
        for sym, pkgs in rows:
            letter = exports[sym]
            kind = "function" if letter in FUNCTION_LETTERS else "data"
            gnur = ",".join(sorted(p for p, k in pkgs.items() if k == "gnur"))
            hdr = ";".join(declaring_headers(sym, hdrs, hdr_cache))
            f.write(f"{sym}\t{kind}\t{len(pkgs)}\t{gnur}\t{hdr}\t{api.get(sym, '')}\n")
    total = sum(len(p) for p in imported.values())
    print(f"{tsv}: {len(imported)} symbols, total weight {total} "
          f"(from {n_gnur} GNU R + {n_cran} CRAN packages)")


# ------------------------------------------------------------------ libr

# robigo-rtapi's build.rs reads it (its stubs), so it lives in that crate:
# a published package carries it (docs/distribution.md)
LIBR_TSV = os.path.join(ROOT, "crates", "robigo-rtapi", "libr-4.6.tsv")

# Entries another track ports (G4, docs/ledger/g4/2026-12-08-capi-symbols.md):
# no stub for them here, so that their PR is what defines them.
LIBR_OWNERS = {
    "R_tryEvalSilent": "R3", "R_getAttributes": "R3", "R_InitInPStream": "R3",
    "R_Unserialize": "R3", "R_Serialize": "R3",
}

F77_DECL = re.compile(r"F77_(?:NAME|SUB|CALL)\(\s*(\w+)\s*\)")


def header_names(hdrs):
    """{name: [headers]}: every identifier an installed header mentions, plus
    the Fortran names it maps to libR's (`F77_NAME(x)` is `x_`)."""
    names = collections.defaultdict(set)
    for h, text in sorted(hdrs.items()):
        for w in set(re.findall(r"[A-Za-z_]\w*", text)):
            names[w].add(h)
        for w in F77_DECL.findall(text):
            names[w + "_"].add(h)
    return {k: sorted(v) for k, v in names.items()}


def source_uses(pattern, symbols):
    """{symbol: packages whose src/ or inst/ C, C++ or Fortran sources name it}
    over the package source tarballs matching `pattern` (the first tarball of
    a package wins). A symbol `Rf_x` also counts as `x` (the headers' remap),
    a Fortran `x_` as `x`."""
    import tarfile
    keys = collections.defaultdict(set)
    for sym in symbols:
        keys[sym].add(sym)
        if sym.startswith("Rf_"):
            keys[sym[3:]].add(sym)
        if sym.endswith("_") and not sym.endswith("__"):
            keys[sym[:-1]].add(sym)
    rx = re.compile(r"\b(" + "|".join(sorted(keys, key=len, reverse=True)) + r")\b")
    tars = {}
    for t in sorted(glob.glob(pattern)):
        tars.setdefault(os.path.basename(t).split("_")[0], t)
    uses = collections.defaultdict(set)
    src = re.compile(r"\.(c|cc|cpp|cxx|h|hpp|f|f90|f95|for)$", re.I)
    for pkg, t in sorted(tars.items()):
        with tarfile.open(t) as tf:
            for m in tf.getmembers():
                parts = m.name.split("/")
                if not (m.isfile() and len(parts) > 2 and parts[1] in ("src", "inst") and src.search(parts[-1])):
                    continue
                text = tf.extractfile(m).read().decode("utf-8", "replace")
                for k in set(rx.findall(text)):
                    for sym in keys[k]:
                        uses[sym].add(pkg)
    return len(tars), uses


def lib_imports(lib, exports):
    """{symbol: packages whose shared libraries under `lib` import it}."""
    imports = collections.defaultdict(set)
    sos = sorted(glob.glob(os.path.join(lib, "*", "libs", "*.so")))
    for so in sos:
        pkg = so.split(os.sep)[-3]
        for sym in nm(so, ["--undefined-only"]):
            if sym in exports:
                imports[sym].add(pkg)
    return len({so.split(os.sep)[-3] for so in sos}), imports


def cmd_libr(a):
    """The entries GNU R's libR offers packages: every symbol libR.so defines
    that its tools:::funAPI() lists or an installed header declares. Rows
    whose `kind` is function and `owner` empty get a not-implemented stub in
    robigo when robigo exports nothing of that name (crates/robigo-rtapi's
    build.rs); data entries need real definitions."""
    rhome = r_home()
    version, full = r_version()
    if version != "4.6":
        sys.exit(f"R {full} on PATH: libr writes the 4.6 table")
    libR = os.path.join(rhome, "lib", "libR.so")
    if not os.path.exists(libR):
        sys.exit(f"R {full} on PATH has no {libR}: libr needs an R configured --enable-R-shlib")
    exports = nm(libR, ["--defined-only"])
    api = fun_api()
    names = header_names(headers(rhome))
    rows = {}
    for sym, letter in exports.items():
        kind = "function" if letter in FUNCTION_LETTERS else "data"
        listed = next((api[n] for n in (sym, sym[3:] if sym.startswith("Rf_") else None,
                                        sym[:-1] if sym.endswith("_") else None) if n and n in api), "")
        hdr = names.get(sym, [])
        if listed or hdr:
            rows[sym] = [sym, kind, ";".join(hdr), listed]
    n_src, uses = source_uses(a.sources, rows) if a.sources else (0, {})
    n_lib, imports = lib_imports(a.lib, exports) if a.lib else (0, {})
    with open(LIBR_TSV, "w", encoding="utf-8") as f:
        f.write(f"# R {full}: the entries libR.so offers packages: defined by libR (nm -D) and listed by\n"
                f"# tools:::funAPI() (api: api|eapi|emb|for) or declared by an installed header (header).\n"
                f"# src_pkgs: of {n_src} package sources, how many name it; imports: of {n_lib} packages\n"
                f"# built by GNU R, how many import it (- : not counted). owner: the track porting it.\n"
                f"# Regenerate: scripts/capi-census.py libr (in the oracle); robigo-rtapi's build.rs reads it.\n")
        f.write("symbol\tkind\theader\tapi\tsrc_pkgs\timports\towner\n")
        for sym in sorted(rows):
            s = str(len(uses.get(sym, ()))) if a.sources else "-"
            i = str(len(imports.get(sym, ()))) if a.lib else "-"
            f.write("\t".join(rows[sym] + [s, i, LIBR_OWNERS.get(sym, "")]) + "\n")
    print(f"{LIBR_TSV}: {len(rows)} entries "
          f"({sum(r[1] == 'function' for r in rows.values())} functions)")


# -------------------------------------------------------------- coverage

def read_census(version):
    """{symbol: n_pkgs} from R `version`'s census."""
    tsv = tsv_path(version)
    if not os.path.exists(tsv):
        sys.exit(f"no census at {tsv}; run scripts/capi-census.py scan with R {version} on PATH")
    with open(tsv, encoding="utf-8") as f:
        rows = [l.split("\t") for l in f if not l.startswith("#") and l.strip()]
    if rows and rows[0][0] == "symbol":  # the column header
        rows = rows[1:]
    return {r[0]: int(r[2]) for r in rows}


def case_dynlibs(case_src):
    """Shared-library names a case dyn.loads, in order."""
    return re.findall(r"dyn\.load\(\s*[\"']([^\"']+)[\"']", case_src)


def build_corpus():
    hook = os.path.join(CORPUS, "build.sh")
    if not os.path.exists(hook):
        sys.exit(f"no build hook at {hook}")
    subprocess.run(["sh", hook], check=True)


def cmd_coverage(a):
    census = read_census(a.census)
    build_corpus()
    support = os.path.join(CORPUS, "support")
    cases_dir = os.path.join(CORPUS, "cases")

    # case -> imported census symbols, via the .so files it dyn.loads
    per_case = {}
    so_imports = {}
    for root, _, files in sorted(os.walk(cases_dir)):
        for fn in sorted(files):
            if not fn.endswith(".R"):
                continue
            cid = os.path.relpath(os.path.join(root, fn), cases_dir)[:-2]
            with open(os.path.join(root, fn), encoding="utf-8") as f:
                src = f.read()
            syms = set()
            for so in case_dynlibs(src):
                if so not in so_imports:
                    p = os.path.join(support, so)
                    if not os.path.exists(p):
                        sys.exit(f"case {cid} dyn.loads {so}, which build.sh did not build")
                    undefined = set(nm(p, ["--undefined-only"]))
                    so_imports[so] = {s for s in undefined if s in census}
                syms |= so_imports[so]
            per_case[cid] = syms

    covered = set().union(*per_case.values()) if per_case else set()
    got = sum(census[s] for s in covered)
    total = sum(census.values())
    for cid in sorted(per_case):
        w = sum(census[s] for s in per_case[cid])
        print(f"{cid:24} {len(per_case[cid]):4} symbols, weight {w}")
    print(f"\ncoverage: {len(covered)}/{len(census)} symbols, "
          f"weighted {got}/{total} = {100 * got / max(total, 1):.1f}%")
    if a.top:
        print(f"\ntop {a.top} uncovered symbols by weight:")
        for sym, n in sorted(census.items(), key=lambda kv: (-kv[1], kv[0])):
            if sym not in covered:
                print(f"  {n:4} {sym}")
                a.top -= 1
                if not a.top:
                    break


def cmd_symbols(a):
    census = read_census(a.census)
    for sym, n in sorted(census.items(), key=lambda kv: (-kv[1], kv[0])):
        if any(re.search(p, sym) for p in a.pattern):
            print(f"{n:4} {sym}")


def main():
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("scan")
    p = sub.add_parser("coverage")
    p.add_argument("--census", choices=CENSUSES, default="4.5", help="the R version's census")
    p.add_argument("--top", type=int, default=0, help="also list the N heaviest uncovered symbols")
    p = sub.add_parser("symbols")
    p.add_argument("--census", choices=CENSUSES, default="4.5", help="the R version's census")
    p.add_argument("pattern", nargs="+", help="regexes to search for")
    p = sub.add_parser("libr")
    p.add_argument("--sources", help="glob of package source tarballs to count uses in")
    p.add_argument("--lib", help="a library of packages built by that R, to count imports in")
    a = ap.parse_args()
    {"libr": cmd_libr, "scan": cmd_scan, "coverage": cmd_coverage, "symbols": cmd_symbols}[a.cmd](a)


if __name__ == "__main__":
    main()
