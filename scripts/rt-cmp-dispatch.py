#!/usr/bin/env python3
"""cmp.R's S3 dispatches against their table, tests/rt/cmp-dispatch.txt.

robigo-rt's JIT routing (crates/robigo-rt/src/purity.rs) keeps a compile for
its own compiler only when GNU R's compiler (cmp.R) would run nothing of the
user's in it. cmp.R dispatches S3 methods on what it walks (`as.list` on a
call's arguments, `unique` on names, `$` on its own contexts, ...); the
routing watches the method names those dispatches may find
(`WATCHED_METHODS`, the table's `watch` rows) and hands every compile off
once one is defined. This script keeps the table closed: robigo-rt's
`ROBIGO_DISPATCH_LOG` writes a line per dispatch made while cmp.R is on the
stack, and every line cmp.R made itself must be one the table lists.

    scripts/rt-cmp-dispatch.py --robigo-rt BIN       # compile every closure of
                                                     # base and the compiler, check
    scripts/rt-cmp-dispatch.py --check LOG [LOG...]  # check logs made elsewhere
                                                     # (rt-ci's always step's)

A log line (dispatch_log.rs) is: kind, generic, the classes tried (`NA`
for an NA entry, each escaped: unescape(); a NextMethod's `skipped;tried`),
`explicit` or `implicit`, `cmp` or `user`, the cmp.R function. A `user`
line was made by code cmp.R ran (a method, a handler, a promise's code):
the compile handed off before it could (`Reason::Dispatch`, `Force`,
`Run`, ...), so it is not cmp.R's. A `cmp` line's keys are each method
name its search looks up: for each class tried, its generic's (and for a
group dispatch or NextMethod the group's or base generic's too, the second
name of its `generic|group` field), then `default` after usemethod's and
NextMethod's classes; or for an explicit class not cmp.R's own a category
(by the line's operator or generic, the first name): `<condition>` (a class
vector ending in `condition`),
`<restart>`, or `<object>` (a class the code, an option or a value cmp.R
reads from an environment gave it). Each key must be a table row, and an
`<object>` key a row of its cmp.R function (the line's last field): the
table names each site at which a hand-off covers an object, so an object
at another (a value no reader of the routing hands off on) fails.
"""
import argparse
import os
import re
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TABLE = os.path.join(ROOT, "tests", "rt", "cmp-dispatch.txt")
SCRIPT = os.path.join(ROOT, "scripts", "rt-cmp-dispatch.R")
STATUSES = ("watch", "signal", "object", "force", "not-compile")
# the classes cmp.R gives the lists it makes, and GNU R's srcref class,
# which the table lists class by class (an explicit class of another is a
# category's)
OWN_CLASSES = {"compiler_context", "compiler_environment", "srcref"}
# the kinds a line can be, dispatch_log.rs's SearchKind (a unit test there
# holds this line to it)
KINDS = ("UseMethod", "internal", "group", "NextMethod", "bind")
# the searches that try the generic's `default` after the classes:
# usemethod's (objects.c:usemethod) and NextMethod's (do_nextmethod's
# `generic.default` after its class loop); a group dispatch's
# (eval.c:findmethod) and cbind/rbind's (bind.c) do not
DEFAULT_KINDS = ("UseMethod", "internal", "NextMethod")
# the fewest lines the compile of every closure writes: 828,203 when the
# table was made, so a floor of 100,000 catches a log that stopped writing,
# not noise
FLOOR = 100000


def read_table(path=TABLE):
    """{(generic, class, function): status} from the table: `#` starts a
    comment line, and each row is generic, class, cmp.R function (`*` for
    any), status, sites (tab-separated). An `object` row names its
    function; the others are any function's."""
    rows = {}
    with open(path, encoding="utf-8", errors="replace") as f:
        for n, line in enumerate(f, 1):
            line = line.rstrip("\n")
            # (a byte that is no UTF-8 would read as U+FFFD, which a log's
            # own replaced byte would then match)
            if "\ufffd" in line:
                raise ValueError(f"{path}:{n}: not UTF-8: {line!r}")
            if not line.strip() or line.startswith("#"):
                continue
            parts = line.split("\t")
            if len(parts) != 5 or not all(parts):
                raise ValueError(f"{path}:{n}: not a row of five fields: {line}")
            generic, klass, fun, status, _ = parts
            if status not in STATUSES:
                raise ValueError(f"{path}:{n}: status {status!r} is none of {', '.join(STATUSES)}")
            if (status == "object") != (fun != "*"):
                raise ValueError(f"{path}:{n}: an object row names its cmp.R function, and only an object row does")
            if (generic, klass, fun) in rows:
                raise ValueError(f"{path}:{n}: {generic}.{klass} in {fun} is listed twice")
            rows[(generic, klass, fun)] = status
    return rows


def listed(table, key, who):
    """Whether the table lists the key (generic, class) of a line made in
    cmp.R's function `who`: a row of any function, or of `who`."""
    return (*key, "*") in table or (*key, who) in table


def unescape(c):
    """A class name of the log, as dispatch_log.rs's `escape` wrote it:
    `%XX` the byte XX, a bare `%` the empty name."""
    if c == "%":
        return ""
    return re.sub(r"%([0-9A-F]{2})", lambda m: chr(int(m.group(1), 16)), c)


def names(kind, generic):
    """The method names a line's search looks up class by class: a group
    dispatch's operator and its group (`op|Group`: eval.c:findmethod tries
    both, the group a name without `|`), NextMethod's generic and its
    group or base generic (`generic|base`, the generic twice outside a
    group: do_nextmethod tries both), any other kind's one generic (which
    may contain `|`: `%|%`)."""
    if kind == "group":
        op, _, group = generic.rpartition("|")
        return [op, group]
    if kind == "NextMethod":
        half = len(generic) // 2
        if len(generic) % 2 == 1 and generic[half] == "|" and generic[:half] == generic[half + 1:]:
            return [generic[:half]]
        op, _, base = generic.rpartition("|")
        return [op, base]
    return [generic]


def keys(kind, generic, classes, explicit, skipped=()):
    """A `cmp` line's table keys: (name, class) for each method name its
    search looks up (names(), class by class, then the first name's
    `default` for usemethod and NextMethod), or the one (first name,
    category) of an explicit class not cmp.R's own. `skipped` are a
    NextMethod's classes before the ones its search tries (`classes`): the
    object's class vector is both, and decides its category."""
    ns = names(kind, generic)
    whole = list(skipped) + list(classes)
    if explicit and not set(whole) <= OWN_CLASSES:
        if whole and whole[-1] == "condition":
            return [(ns[0], "<condition>")]
        if whole == ["restart"]:
            return [(ns[0], "<restart>")]
        return [(ns[0], "<object>")]
    tried = [(n, c) for c in classes for n in ns]
    return tried + ([(ns[0], "default")] if kind in DEFAULT_KINDS else [])


def check(paths, table, floor=0):
    """The errors of the logs `paths` against `table`, and their counts
    ({"lines", "cmp", "user"}): a log that does not exist, a malformed
    line, a `cmp` line with a key the table does not list, and logs with
    fewer than `floor` lines. The logs are UTF-8 (dispatch_log.rs writes
    each field through from_utf8_lossy), whatever the locale."""
    errors, counts, missing = [], {"lines": 0, "cmp": 0, "user": 0}, {}
    for path in paths:
        try:
            f = open(path, encoding="utf-8", errors="replace")
        except FileNotFoundError:
            errors.append(f"{path}: no such dispatch log (a wrong path, or the run that was to write it failed)")
            continue
        with f:
            for line in f:
                line = line.rstrip("\n")
                if not line:
                    continue
                parts = line.split("\t")
                if (len(parts) != 6 or parts[0] not in KINDS or parts[3] not in ("explicit", "implicit")
                        or parts[4] not in ("cmp", "user")):
                    errors.append(f"{path}: a line of no kind the dispatch log writes: {line[:300]}")
                    continue
                counts["lines"] += 1
                kind, generic, classes, explicit, caller, who = parts
                counts[caller] += 1
                if caller == "user":
                    continue
                # (a NextMethod's `skipped;tried`)
                skipped, sep, tried = classes.partition(";")
                if kind != "NextMethod" or not sep:
                    skipped, tried = "", classes
                tried, skipped = ([unescape(c) for c in part.split(",")] if part else [] for part in (tried, skipped))
                for key in keys(kind, generic, tried, explicit == "explicit", skipped):
                    if not listed(table, key, who):
                        at = (*key, who if key[1] == "<object>" else "*")
                        missing.setdefault(at, (kind, classes, who, 0))
                        k, c, w, n = missing[at]
                        missing[at] = (k, c, w, n + 1)
    for (generic, klass, _), (kind, classes, who, n) in sorted(missing.items()):
        fix = ("an object at a site no hand-off covers: make the routing hand off where it reads the value "
               "(crate::cenv's readers, purity's scan), then add the row for this function"
               if klass == "<object>" else
               "add the row (and, for a class cmp.R makes itself, the name to purity::WATCHED_METHODS)")
        errors.append(f"cmp.R dispatches {generic} on {klass} ({kind}, classes {classes or '(none)'}, in {who}; "
                      f"{n} time(s)), which {os.path.relpath(TABLE, ROOT)} does not list: {fix}")
    if counts["lines"] < floor:
        errors.append(f"the dispatch log has {counts['lines']} line(s), fewer than {floor}: "
                      "ROBIGO_DISPATCH_LOG wrote nothing, or cmp.R did not run")
    return errors, counts


def compile_all(binary, log):
    """Every closure of base and the compiler compiled by cmp.R, logged
    into `log`: robigo-rt's output's problems (an ERR line, a namespace not
    compiled, a failed start)."""
    sys.path.insert(0, os.path.join(ROOT, "scripts"))
    import rt_trees
    rt_trees.ensure(binary, ROOT)
    env = {k: v for k, v in os.environ.items() if k != "R_HOME"}
    env.update(R_DEFAULT_PACKAGES="NULL", LANGUAGE="en", LC_ALL="C.UTF-8", ROBIGO_RT_COMPILER="always",
               ROBIGO_DISPATCH_LOG=log)
    p = subprocess.run([binary, "--vanilla", "-f", SCRIPT], cwd=tempfile.gettempdir(), env=env,
                       capture_output=True, text=True)
    problems = [] if p.returncode == 0 else [f"robigo-rt exited {p.returncode}: {p.stderr[-2000:]}"]
    problems += [line for line in p.stdout.splitlines() if line.startswith("ERR ")]
    for ns in ("base", "compiler"):
        if not any(line.startswith(f"{ns} ") and line.endswith(" closures") for line in p.stdout.splitlines()):
            problems.append(f"no closures of {ns} were compiled:\n{p.stdout[-2000:]}")
    return problems


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--robigo-rt", help="compile every closure of base and the compiler with this binary")
    ap.add_argument("--check", nargs="+", metavar="LOG", help="check these logs")
    a = ap.parse_args(argv)
    if bool(a.robigo_rt) == bool(a.check):
        ap.error("one of --robigo-rt and --check")
    table = read_table()
    if a.check:
        errors, counts = check(a.check, table)
    else:
        fd, log = tempfile.mkstemp(prefix="robigo-cmp-dispatch-", suffix=".txt")
        os.close(fd)
        try:
            errors = compile_all(os.path.abspath(a.robigo_rt), log)
            more, counts = check([log], table, FLOOR)
            errors += more
        finally:
            os.remove(log)
    for e in errors:
        print(f"::error::rt-cmp-dispatch: {e}")
    print(f"rt-cmp-dispatch: {counts['lines']} dispatch(es) logged, {counts['cmp']} cmp.R's, {counts['user']} "
          f"made by code it ran; {len(table)} table row(s); {len(errors)} problem(s)")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
