"""Records tests/data/collate-locales.tsv and collate-order.txt (tests/collate-locales.rs)
with ICU 76.1's development files installed (libicu-dev of Debian trixie):

    python3 collate-locales.py [N]

N strings of each collation (default 200)."""

import itertools
import pathlib
import string
import subprocess
import sys
import tempfile

here = pathlib.Path(__file__).parent
data = here.parent / "tests" / "data"
count = sys.argv[1] if len(sys.argv) > 1 else "200"
if not count.isdecimal() or int(count) == 0:
    sys.exit(f"collate-locales.py: N must be a positive number, not {count!r}")
# names no list has: a codeset where ICU then finds no region, scripts, modifiers
EXTRA = """en_US_POSIX.UTF-8 fr_CA.UTF-8 fr_CA.utf8 fr_CA@euro fr_CA fa_AF fa_AF.UTF-8 sv.UTF-8 sr_RS@latin
sr_Latn_RS.UTF-8 bs_Cyrl_BA.UTF-8 ff_Adlm_GN.UTF-8 zh_MO.UTF-8 zh_Hans_HK.UTF-8 zh_Hant_CN.UTF-8 zh_Hant.UTF-8
sh_YU.UTF-8 sh_RS yue_CN.UTF-8 yue_CN yue_Hans_CN.UTF-8 es-ES sv-SE es-ES.UTF-8 ES_es.UTF-8 es_ES@euro mo_MD
no_NO.UTF-8 nor_NO.UTF-8 de_DE.UTF-8 en_US.utf8 C.UTF-8""".split()

with tempfile.TemporaryDirectory() as tmp:
    tool = f"{tmp}/icu-collate"
    subprocess.run(["cc", "-Wno-deprecated-declarations", here / "icu-collate.c", "-o", tool, "-licui18n", "-licuuc"], check=True)

    def icu(names, *mode):
        r = subprocess.run([tool, *mode], input="".join(f"{n}\n" for n in names), stdout=subprocess.PIPE, text=True, check=True)
        return r.stdout

    codes = ["".join(p) for n in (2, 3) for p in itertools.product(string.ascii_lowercase, repeat=n)]
    own = [l.split("\t")[0] for l in icu(codes, "locales").splitlines() if l.split("\t")[1] != "root"]
    glibc = set()
    for line in open("/usr/share/i18n/SUPPORTED"):
        if line.strip().endswith(" UTF-8"):
            name, _, modifier = line.split()[0].partition("@")
            glibc.add(name.removesuffix(".UTF-8") + ".UTF-8" + (f"@{modifier}" if modifier else ""))
    names = sorted({*own, *EXTRA, *glibc, *icu([], "available").split()})
    table = icu(names, "locales")
    (data / "collate-locales.tsv").write_text(table)
    first = {}
    for line in table.splitlines():
        name, actual, _ = line.split("\t")
        first.setdefault(actual, name)
    (data / "collate-order.txt").write_text(icu(first.values(), "order", count))
