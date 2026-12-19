#!/usr/bin/env python3
"""config.status for robigo's R_HOME: one of GNU R's `.in` templates with
its `@VAR@` tokens substituted.

    scripts/rhome/configure.py TEMPLATE OUT [--vars FILE]... [VAR=VALUE]...

`--vars FILE` reads `VAR<TAB>VALUE` lines (`#` starts a comment line; a
VALUE may be empty). A VALUE of the form `<FILE` is that file's contents
without its last newline (autoconf's AC_SUBST_FILE: Makeconf's
@r_cc_rules_frag@). A later VAR=VALUE replaces an earlier one. A token the
template has and the values do not, or a value nothing uses, is an error:
the output is the template's whole configuration or nothing.
"""
import os
import re
import sys

TOKEN = re.compile(r"@([A-Za-z_][A-Za-z0-9_]*)@")


def read_vars(path, out):
    base = os.path.dirname(os.path.abspath(path))
    with open(path, encoding="utf8") as f:
        for n, line in enumerate(f, 1):
            line = line.rstrip("\n")
            if not line or line.startswith("#"):
                continue
            if "\t" not in line:
                sys.exit(f"configure.py: {path}:{n}: no tab between the name and the value")
            k, v = line.split("\t", 1)
            if v.startswith("<"):
                with open(os.path.join(base, v[1:]), encoding="utf8") as g:
                    v = g.read()
                v = v[:-1] if v.endswith("\n") else v
            out[k] = v


def main(argv):
    if len(argv) < 2:
        sys.exit(__doc__)
    template, out, rest = argv[0], argv[1], argv[2:]
    values = {}
    i = 0
    while i < len(rest):
        if rest[i] == "--vars":
            if i + 1 == len(rest):
                sys.exit("configure.py: --vars needs a FILE")
            try:
                read_vars(rest[i + 1], values)
            except OSError as e:
                sys.exit(f"configure.py: {e}")
            i += 2
            continue
        k, sep, v = rest[i].partition("=")
        if not sep:
            sys.exit(f"configure.py: '{rest[i]}' is not VAR=VALUE")
        values[k] = v
        i += 1
    with open(template, encoding="utf8") as f:
        text = f.read()
    missing = sorted({m for m in TOKEN.findall(text) if m not in values})
    if missing:
        sys.exit(f"configure.py: {template}: no value for " + ", ".join(f"@{m}@" for m in missing))
    used = set(TOKEN.findall(text))
    unused = sorted(set(values) - used)
    if unused and any(a == "--vars" for a in rest):
        # (a vars file names one template's tokens: one it has not is a typo)
        sys.exit(f"configure.py: {template} has no " + ", ".join(f"@{m}@" for m in unused))
    result = TOKEN.sub(lambda m: values[m[1]], text)
    tmp = f"{out}.tmp"
    with open(tmp, "w", encoding="utf8") as f:
        f.write(result)
    os.chmod(tmp, os.stat(template).st_mode & 0o777)
    os.replace(tmp, out)


if __name__ == "__main__":
    main(sys.argv[1:])
