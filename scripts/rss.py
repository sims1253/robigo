#!/usr/bin/env python3
"""Peak resident set size of R programs: robigo against GNU R.

    scripts/rss.py [--runs K] [--robigo BIN] [--robigo-env K=V ...] [--no-r | --no-robigo] [--json OUT] FILE.R ...

Runs each FILE as `BIN --vanilla FILE` and as GNU R's `exec/R --vanilla
--no-echo -f FILE`, K times each (default 5), with R_DEFAULT_PACKAGES=NULL
and the oracle locale, and reports the median peak RSS in KiB with the
range. Both programs must exit 0 and print the same output; a difference
is reported as `wrong`.

The peak is the program's `VmHWM`, read at its exit stop under ptrace, as
scripts/rt-startup.py reads a start's (its memory(), without the system-call
stops), with address randomization off for the program (setarch -R). It is
not `ru_maxrss`: on Linux a child's `ru_maxrss` starts at its parent's RSS at
the fork and keeps it across the exec, so every program that peaked below
this script's own RSS (Python, corpus and perf imported: 16-26 MiB) read as
that floor (2026-12-02, docs/ledger/g3/2026-12-02-h6-premise2-amendment.md).
`VmHWM` is the exec'd program's own memory's high-water mark.

Its file pages depend on the page cache: the same binary read 23,936 KiB
with its pages evicted, 24,000 after `cat` and 24,400 after a sha256 in
64 KiB reads, and the same trees 644 KiB apart freshly copied or dropped
(binarytrees, 2026-12-02; docs/ledger/g3/2026-12-02-h6-premise2-closed.md).
So each program's runs start from one state, whatever left the cache
(prepare()): a first run lists the files the program maps; its own ones
(the executable, and files under its own root: robigo's `.robigo`, GNU
R's R_HOME) are dropped from the cache and checked with cachestat(2) and
mincore(2) to hold no page, the drop tried again within a bounded wait
per program (settle(), DropBudget), else the measurement is refused,
naming the processes that map them. A file on an overlayfs is refused
before the drop: cachestat cannot see its pages there, so its empty cache
cannot be shown. A second run, discarded, faults them back in. Every
measured run then starts after one run of itself from a dropped cache.
Shared system libraries stay as the system caches them. A cold
measurement is #1105.

To show that the reading is the program's,
`/bin/true` is measured the same way first, and a program whose peak is not
well above it (FLOOR_RATIO) is refused: the reading would be the floor's.

The G3 memory benchmarks (docs/ledger/g3.md, E2 and E4) are
benchmarks/suite/binarytrees.R and benchmarks/rt/mem/*.R.

Environment as scripts/idiom-vs-r.py: ROBIGO (or --robigo), RSCRIPT_BIN
(GNU R's exec/R), R_HOME_DIR.
"""
import argparse
import ctypes
import json
import mmap
import os
import statistics
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from corpus import robigo_path  # noqa: E402
from perf import RSS_METHOD, RSS_METHOD_COLD, BASE_ENV, binary_identity, crate_of, env_pair, report_identity, rt_startup  # noqa: E402


# A program's peak must be at least this many times /bin/true's, measured
# the same way, or the measurement is refused (floor_check()).
FLOOR_RATIO = 4
# the program measured for the floor: it allocates nothing of its own
FLOOR_PROGRAM = ["/bin/true"]
# a run longer than this is killed and the measurement refused
TIMEOUT = 600
# a drop of a program's own files (settle()): DROP_TRIES drops DROP_PAUSE
# seconds apart; then, while pages stay, more drops with the pause doubled
# each time (at most DROP_PAUSE_MAX), out of a budget of DROP_WAIT seconds
# for all the drops of one measured program (DropBudget: a row, whatever its
# number of cold runs); then the measurement is refused. CI's perf-rt kept 4,
# 10 and 25 pages of main's binary through the first ten drops with no
# process mapping it (#1111, and 2026-12-08: #1203, #1206), a holder not
# reproduced outside CI (docs/ledger/g3/2026-12-02-h6-rss-prepare-flake.md,
# docs/ledger/g4/2026-12-09-rss-settle.md). DROP_WAIT is not from data: no
# slow drop has yet been seen to empty (the three were refused after the
# first ten, about 1 s), so it is a bound, and the row's note (with the
# slowest drop's trail) is the data that will set it
DROP_TRIES = 10
DROP_PAUSE = 0.1
DROP_PAUSE_MAX = 2.0
DROP_WAIT = 30.0


def resolve(name, env):
    """The executable `name` runs as in a process with environment `env`: a
    name with a slash as it is, a bare name looked up on `env`'s PATH (the
    measured process's), never this process's. The lookup is Popen's
    (os.get_exec_path(env)): no PATH means os.defpath, and an empty entry,
    or an empty PATH, means the current directory. A name not found there
    is refused."""
    if os.sep in name:
        return name
    for d in os.get_exec_path(env):
        p = os.path.join(d, name)
        if os.path.isfile(p) and os.access(p, os.X_OK):
            return os.path.abspath(p)
    raise SystemExit(f"rss.py: {name} is not on the measured process's PATH ({env.get('PATH', os.defpath)!r})")


def peak(cmd, env, at_exit=None):
    """(peak RSS in KiB, exit status, stdout) of one run: the program's
    VmHWM at its exit stop (perf.rt_startup().memory(), no system-call
    stops). `at_exit(pid)`: memory()'s."""
    if not sys.platform.startswith("linux"):
        raise SystemExit("rss.py: peak RSS is read from /proc under ptrace, on Linux only")
    exe = resolve(cmd[0], env)
    _, kib, status, out, _ = rt_startup().memory([exe, *cmd[1:]], env, syscalls=False, timeout=TIMEOUT,
                                                 at_exit=at_exit)
    return kib, status, out.decode("utf-8", "replace")


def mapped_files(pid):
    """The regular files process `pid` maps (/proc/PID/maps), by real path."""
    out = set()
    with open(f"/proc/{pid}/maps", "rb") as f:
        for ln in f:
            parts = ln.split(maxsplit=5)
            if len(parts) == 6 and parts[5].startswith(b"/") and not parts[5].rstrip().endswith(b"(deleted)"):
                path = os.path.realpath(os.fsdecode(parts[5].rstrip(b"\n")))
                if os.path.isfile(path):
                    out.add(path)
    return out


# GNU R's own shared libraries under R_HOME/lib (#1105): evicted and verified
# alongside exec/R even when R_HOME/lib or the library entry is a symlink
# pointing outside R_HOME; system libraries (e.g. libc.so.6) stay ambient.
R_OWN_LIB_PREFIXES = ("libR.so", "libRblas.so", "libRlapack.so")


def _r_shared_libs(roots):
    """Resolved paths of GNU R's own shared libraries (`libR.so*`,
    `libRblas.so*`, `libRlapack.so*`) found in `<root>/lib/` (following a
    symlinked `lib` directory or library symlink, while never pulling in
    system libraries such as `libc.so.6`)."""
    libs = set()
    for r in roots:
        if not r:
            continue
        lib_dir = os.path.join(os.path.realpath(r), "lib")
        if not os.path.isdir(lib_dir):
            continue
        try:
            names = os.listdir(lib_dir)
        except OSError as e:
            raise SystemExit(f"rss.py: cannot scan {lib_dir} for shared libraries: {e.strerror}")
        for name in names:
            if any(name == p or name.startswith(p + ".") for p in R_OWN_LIB_PREFIXES):
                p = os.path.realpath(os.path.join(lib_dir, name))
                if os.path.isfile(p):
                    libs.add(p)
    return libs


def own_files(exe, mapped, roots):
    """Of the files a run mapped, the program's own: its executable, the
    files under one of `roots` (its trees, its R_HOME), and GNU R's own shared
    libraries under `<root>/lib/` (`libR.so*`, `libRblas.so*`,
    `libRlapack.so*`, even when symlinked outside `R_HOME`)."""
    real_roots = [os.path.realpath(r) for r in roots]
    prefixes = [r + os.sep for r in real_roots]
    r_libs = _r_shared_libs(roots)
    return {os.path.realpath(exe)} | {
        p for p in mapped if any(p.startswith(pref) for pref in prefixes) or p in r_libs
    }


def drop(paths):
    """Drop each file's pages from the page cache: written back first
    (fsync: unsynced pages stay on some file systems, overlayfs among
    them), then POSIX_FADV_DONTNEED. A page another process maps stays:
    cached_pages() is the check."""
    for p in paths:
        fd = os.open(p, os.O_RDONLY)
        try:
            try:
                os.fsync(fd)
            except OSError:
                pass  # a read-only file system: nothing to write back
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
        finally:
            os.close(fd)


class _CachestatRange(ctypes.Structure):
    _fields_ = [("off", ctypes.c_uint64), ("len", ctypes.c_uint64)]


class _Cachestat(ctypes.Structure):
    _fields_ = [(n, ctypes.c_uint64) for n in ("nr_cache", "nr_dirty", "nr_writeback", "nr_evicted",
                                               "nr_recently_evicted")]


# cachestat(2)'s number on x86-64 and aarch64 (Linux 6.5)
SYS_CACHESTAT = 451
# statfs(2)'s f_type of an overlayfs (linux/magic.h)
OVERLAYFS_SUPER_MAGIC = 0x794C7630
_libc = ctypes.CDLL(None, use_errno=True)
_libc.mmap.restype = ctypes.c_void_p
_libc.mmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_long]
_libc.munmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
_libc.mincore.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_char_p]
_libc.statfs.argtypes = [ctypes.c_char_p, ctypes.c_void_p]


def cached_pages(path):
    """How many of `path`'s pages the page cache holds: the larger of
    cachestat(2)'s count and mincore(2)'s. cachestat counts every page in
    the cache, also one whose read is still in flight, which mincore misses
    (a 2 MiB POSIX_FADV_WILLNEED at 1 MB/s in perf-rt's image: mincore 0,
    cachestat 512 pages; docs/ledger/g3/2026-12-02-h6-rss-prepare-flake.md).
    But on overlayfs cachestat reads the overlay's inode, whose cache is
    empty, while mincore sees the pages through a mapping (Sol, H6-4 round
    1): so neither count alone. A failed cachestat (ENOSYS before Linux
    6.5, EPERM under a seccomp filter or on a file this user neither owns
    nor may write) raises: no count is a guess."""
    fd = os.open(path, os.O_RDONLY)
    try:
        return max(_cachestat_fd(fd, path, 0, 0).nr_cache, _mincore_pages(fd, path))
    finally:
        os.close(fd)


def _cachestat(path, off, length):
    """cachestat(2) of `length` bytes of `path` from `off` (0: to its end)."""
    fd = os.open(path, os.O_RDONLY)
    try:
        return _cachestat_fd(fd, path, off, length)
    finally:
        os.close(fd)


def _cachestat_fd(fd, path, off, length):
    rng, got = _CachestatRange(off, length), _Cachestat()
    if _libc.syscall(SYS_CACHESTAT, fd, ctypes.byref(rng), ctypes.byref(got), 0):
        err = ctypes.get_errno()
        # (EPERM also when this user neither owns nor may write the file:
        # Linux's cachestat checks that, as for a root-owned system R)
        raise OSError(err, f"cachestat {path}: {os.strerror(err)} (it needs Linux 6.5 or later, no seccomp "
                           f"filter that blocks it, and a file this user owns or may write: measure a "
                           f"user-owned GNU R build, scripts/gnur-stock.sh)")
    return got


def _mincore_pages(fd, path):
    """mincore(2)'s count of `fd`'s pages in the page cache, through a
    mapping of the whole file that faults none in."""
    size = os.fstat(fd).st_size
    if not size:
        return 0
    page = mmap.PAGESIZE
    addr = _libc.mmap(None, size, mmap.PROT_READ, mmap.MAP_SHARED, fd, 0)
    if addr in (None, ctypes.c_void_p(-1).value):
        raise OSError(ctypes.get_errno(), f"mmap {path}")
    try:
        vec = ctypes.create_string_buffer((size + page - 1) // page)
        if _libc.mincore(addr, size, vec):
            raise OSError(ctypes.get_errno(), f"mincore {path}")
        return sum(b & 1 for b in vec.raw)
    finally:
        _libc.munmap(addr, size)


def on_overlayfs(path):
    """Whether `path` is on an overlayfs (statfs(2)'s f_type: the first
    field of struct statfs on x86-64 and aarch64)."""
    buf = ctypes.create_string_buffer(256)  # struct statfs is 120 bytes
    if _libc.statfs(os.fsencode(path), buf):
        err = ctypes.get_errno()
        raise OSError(err, f"statfs {path}: {os.strerror(err)}")
    return ctypes.c_long.from_buffer(buf).value == OVERLAYFS_SUPER_MAGIC


def mappers(path):
    """The processes that map `path`, as "pid N (name)": every mapping in
    /proc/*/maps of its device and inode, so a hard link or another path to
    it counts too. A process whose maps cannot be read is left out."""
    st = os.stat(path)
    key = (b"%02x:%02x" % (os.major(st.st_dev), os.minor(st.st_dev)), str(st.st_ino).encode())
    found = []
    for d in sorted((d for d in os.listdir("/proc") if d.isdigit()), key=int):
        try:
            with open(f"/proc/{d}/maps", "rb") as f:
                if not any(tuple(ln.split(maxsplit=5)[3:5]) == key for ln in f):
                    continue
            with open(f"/proc/{d}/comm", "rb") as f:
                name = f.read().strip().decode("utf-8", "backslashreplace")
            found.append(f"pid {d} ({name})")
        except OSError:
            continue
    return found


def trail_text(trail):
    """settle()'s trail, one "at s: path n, ..." per check."""
    return "; ".join(f"{at:.2f} s: " + (", ".join(f"{os.path.basename(p)} {n}" for p, n in sorted(left.items()))
                                        or "none") for at, left in trail)


def held(path):
    """Who maps `path`, for a refusal: mappers(), or that none was found."""
    found = mappers(path)
    return "mapped by " + ", ".join(found) if found else "no visible mapping found"


def settle(paths, tries=None, pause=None, wait=None, trail=None):
    """Drop `paths` (drop()) until the page cache holds none of their pages
    (cached_pages()). POSIX_FADV_DONTNEED passes over a page that the kernel
    holds at that moment (a read in flight, reclaim or migration isolating
    it), and that page stays: in CI's perf-rt, 25 pages of a binary stayed
    after its runs had ended (#1111). So a drop that leaves pages is tried
    again: `tries` times `pause` seconds apart, then with the pause doubled
    each time (at most DROP_PAUSE_MAX, and never past the bound) until
    `wait` more seconds have passed after the `tries`-th check. Each check
    is appended to `trail` (a list) as (seconds since the first drop,
    {path: pages}), the last one empty when the cache was. Returns the
    pages each file still holds after the last: none, or the refusal's."""
    tries = DROP_TRIES if tries is None else tries
    pause = DROP_PAUSE if pause is None else pause
    wait = DROP_WAIT if wait is None else wait
    start = time.monotonic()
    n, fast_end = 0, None
    while True:
        drop(paths)
        n += 1
        left = {p: k for p in paths if (k := cached_pages(p))}
        at = time.monotonic() - start
        if trail is not None:
            trail.append((round(at, 3), left))
        if n == tries:
            fast_end = at
        if not left or (n >= tries and at - fast_end >= wait):
            return left
        if n < tries:
            time.sleep(pause)
        else:
            time.sleep(min(pause * 2 ** (n - tries + 1), DROP_PAUSE_MAX, wait - (at - fast_end)))


def cache_detail(path):
    """What the page cache holds of `path`, for a refusal or a slow drop:
    cachestat(2)'s dirty and writeback counts, and the 256 KiB ranges of the
    file that hold pages (by offset, the first 8)."""
    size = os.path.getsize(path)
    step = 256 << 10
    try:
        whole = _cachestat(path, 0, 0)
        ranges = [off >> 10 for off in range(0, size, step) if _cachestat(path, off, step).nr_cache]
    except OSError as e:
        return f"no cachestat detail: {e.strerror}"
    shown = ", ".join(f"{k} KiB" for k in ranges[:8]) + (f" and {len(ranges) - 8} more" if len(ranges) > 8 else "")
    return (f"dirty {whole.nr_dirty}, writeback {whole.nr_writeback}; pages in the 256 KiB ranges at "
            f"{shown or 'none'}, of {size >> 10} KiB")


def check_direct_gnur(r_bin, r_home=None):
    """Refuse a GNU R launcher (`Rscript`, a symlink chain through `Rscript`,
    a renamed copy of `Rscript`, or the `bin/R` shell wrapper): gated samples
    must start `R_HOME/bin/exec/R` directly so the executable whose page cache
    is dropped and verified is the process that runs (#1105)."""
    cur = r_bin
    seen = set()
    for _ in range(40):
        if os.path.basename(cur) in ("Rscript", "Rscript.exe"):
            raise SystemExit(
                f"rss.py: {r_bin} is a launcher, not GNU R's direct binary "
                "(point RSCRIPT_BIN at R_HOME/bin/exec/R)"
            )
        if not os.path.islink(cur) or cur in seen:
            break
        seen.add(cur)
        target = os.readlink(cur)
        cur = target if os.path.isabs(target) else os.path.join(os.path.dirname(cur), target)
    if os.path.basename(os.path.realpath(r_bin)) in ("Rscript", "Rscript.exe"):
        raise SystemExit(
            f"rss.py: {r_bin} is a launcher, not GNU R's direct binary "
            "(point RSCRIPT_BIN at R_HOME/bin/exec/R)"
        )
    if r_home is not None:
        expected = os.path.join(r_home, "bin", "exec", "R")
        if not os.path.exists(expected) or not os.path.samefile(r_bin, expected):
            raise SystemExit(
                f"rss.py: {r_bin} is not GNU R's direct binary {expected} "
                "(point RSCRIPT_BIN at R_HOME/bin/exec/R and R_HOME_DIR at R_HOME)"
            )
    try:
        with open(r_bin, "rb") as f:
            magic = f.read(2)
    except OSError as e:
        raise SystemExit(f"rss.py: cannot read {r_bin}: {e}")
    if magic == b"#!":
        raise SystemExit(
            f"rss.py: {r_bin} is a script launcher, not GNU R's direct binary "
            "(point RSCRIPT_BIN at R_HOME/bin/exec/R)"
        )


def cached_under_roots(roots):
    """Regular files under `roots` that currently hold pages in the page cache.
    Catches files transiently mapped or read during a run and unmapped before
    exit (e.g. a shared library loaded and unloaded with dyn.load/dyn.unload).
    Refuses if any directory under `roots` cannot be listed."""
    def on_walk_error(err):
        raise SystemExit(f"rss.py: cannot scan {err.filename} for cached files: {err.strerror}")

    found = set()
    for root in roots:
        if not root or not os.path.isdir(root):
            continue
        real_root = os.path.realpath(root)
        for dirpath, _, filenames in os.walk(real_root, onerror=on_walk_error):
            for name in filenames:
                p = os.path.join(dirpath, name)
                if os.path.islink(p):
                    p = os.path.realpath(p)
                    if not p.startswith(real_root + os.sep):
                        continue
                try:
                    st = os.stat(p)
                except FileNotFoundError:
                    continue
                if not os.path.isfile(p) or st.st_size == 0:
                    continue
                if cached_pages(p) > 0:
                    found.add(p)
    for p in _r_shared_libs(roots):
        try:
            st = os.stat(p)
        except FileNotFoundError:
            continue
        if st.st_size > 0 and cached_pages(p) > 0:
            found.add(p)
    return found


class DropBudget:
    """What the drops of one measured program (a row: rss.py's measure(),
    one start of rt-startup.py) may spend past their first DROP_TRIES:
    DROP_WAIT seconds in all, however many cold runs the row re-drops
    before. The caller holds it for the row and passes it to each drop: a
    module global would let one row's slow drop eat the next row's time
    (rt-startup.py runs many rows in one process). Used as a context manager
    around the row, it prints the row's one note on the way out, a refusal
    or a failed run included: the trails of the drops that emptied only
    during the longer wait are the data that will set DROP_WAIT."""

    def __init__(self, label=None, wait=None):
        self.label = label or "the program"
        self.total = DROP_WAIT if wait is None else wait
        self.used = 0.0
        self.slow_used = 0.0
        self.slow = []

    def remaining(self):
        return max(self.total - self.used, 0.0)

    def spend(self, trail, tries):
        """Count a drop's trail (settle()'s, called with `tries`): the time
        it spent past its `tries`-th check, and, if it emptied there, the
        trail and that time for the note."""
        if len(trail) > tries:
            spent = trail[-1][0] - trail[tries - 1][0]
            self.used += spent
            if not trail[-1][1]:
                self.slow_used += spent
                self.slow.append(trail)

    def note(self):
        """The row's one note, or None: how many drops emptied only during
        the longer wait and the time they spent in it, the time all the
        row's drops spent in it (a refused one's included) against the
        budget, and the slowest such drop's trail."""
        if not self.slow:
            return None
        worst = max(self.slow, key=lambda tr: tr[-1][0])
        return (f"rss.py: note: {self.label}: {len(self.slow)} drop(s) of its own files needed the longer wait, "
                f"{self.slow_used:.1f} s in it (the row's drops spent {self.used:.1f} s of its "
                f"{self.total:g} s); the slowest took {len(worst)} drops over "
                f"{worst[-1][0]:.1f} s, pages left after each: {trail_text(worst)}")

    def report(self):
        """Print the row's note, if any (stderr)."""
        if (n := self.note()) is not None:
            print(n, file=sys.stderr, flush=True)

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.report()
        return False


def drop_and_verify(own, budget=None):
    """Refuse files on overlayfs, then drop `own` from the page cache and
    verify with cachestat(2) and mincore(2) that none retain resident pages
    (settle(), within the row's DropBudget `budget`; without one, a budget
    of its own whose note it prints)."""
    overlay = [p for p in own if on_overlayfs(p)]
    if overlay:
        # cachestat sees no page of a file on overlayfs, so a read still in
        # flight there passes the check unseen: the empty cache cannot be
        # shown, and the runs are not measured (CI unpacks the trees under
        # the workspace's TMPDIR, ci.yml's perf-rt)
        raise SystemExit("rss.py: these files are on an overlayfs, where cachestat(2) cannot show their pages "
                         "gone from the page cache, so the runs cannot start from one known state (put them "
                         "on another file system: TMPDIR for unpacked trees, a GNU R built outside the image "
                         "(scripts/gnur-stock.sh) for its R_HOME): " + ", ".join(overlay))
    if budget is None:
        with DropBudget() as row:
            return drop_and_verify(own, row)
    trail, before = [], budget.used
    left = settle(own, tries=DROP_TRIES, wait=budget.remaining(), trail=trail)
    budget.spend(trail, DROP_TRIES)
    if left:
        # (named by the row: a binary's starts share its files, and a row
        # whose first drop is refused has no note)
        raise SystemExit(f"rss.py: {budget.label}: these files keep pages in the page cache after {len(trail)} "
                         f"drops over "
                         f"{trail[-1][0]:.1f} s ({DROP_TRIES} {DROP_PAUSE} s apart, then what was left of the "
                         f"row's {budget.total:g} s: earlier drops of the row had used {before:.1f} s), "
                         f"so the runs cannot start from one state: "
                         + "; ".join(f"{p} ({n} pages; {held(p)}; {cache_detail(p)})" for p, n in sorted(left.items()))
                         + f"; pages left after each drop: {trail_text(trail)}")


def prepare(cmd, env, roots, warmup=True, direct=False, budget=None):
    """Bring the program's own files to one cache state before its measured
    runs (the module's docstring): a run that lists what it maps, its own
    files dropped until they are empty (drop_and_verify()), and (when
    `warmup` is true) a discarded warm-up run. When `warmup` is false, the
    caller gets a verifiably cold page cache. When `direct` is true, refuses
    if the process exec'd a different binary than `cmd[0]`. The drop spends
    the row's DropBudget `budget` (without one: its own, whose note it
    prints). Returns the files dropped."""
    mapped = set()
    exit_exe = []

    def inspect_exit(pid):
        mapped.update(mapped_files(pid))
        if direct:
            try:
                exit_exe.append(os.path.realpath(f"/proc/{pid}/exe"))
            except OSError:
                pass

    _, status, _ = peak(cmd, env, at_exit=inspect_exit)
    if status:
        raise SystemExit(f"{' '.join(cmd)} exited {status}")
    exe = resolve(cmd[0], env)
    if direct and exit_exe and exit_exe[0] != os.path.realpath(exe):
        raise SystemExit(
            f"rss.py: {exe} exec'd {exit_exe[0]} instead of running directly "
            "(point RSCRIPT_BIN at the direct binary, e.g. R_HOME/bin/exec/R)"
        )
    own_set = own_files(exe, mapped, roots)
    if not warmup:
        own_set |= cached_under_roots(roots)
    own = sorted(own_set)
    if budget is None:
        with DropBudget(" ".join(cmd)) as row:
            drop_and_verify(own, row)
    else:
        drop_and_verify(own, budget)
    if warmup:
        _, status, _ = peak(cmd, env)  # the warm-up, discarded
        if status:
            raise SystemExit(f"{' '.join(cmd)} exited {status}")
    return own


def measure(cmd, env, runs, roots=(), cold=False, direct=False):
    """`runs` measured runs of `cmd`, after prepare() (`roots`: the
    program's own root directories). When `cold` is true, each measured run
    starts from a verifiably empty page cache (no warm-up run; re-dropped and
    verified before every run after the first)."""
    # the row's budget: every drop below spends it, and its note is printed
    # on the way out, a refusal or a failed run included
    with DropBudget(" ".join(cmd)) as budget:
        prepared = prepare(cmd, env, roots, warmup=not cold, direct=direct, budget=budget)
        kib, outs = [], set()
        for i in range(runs):
            if cold and i > 0:
                extra = cached_under_roots(roots)
                if extra:
                    prepared = sorted(set(prepared) | extra)
                drop_and_verify(prepared, budget)
            k, status, out = peak(cmd, env)
            if status:
                raise SystemExit(f"{' '.join(cmd)} exited {status}")
            kib.append(k)
            outs.add(out)
    return {"median_kib": round(statistics.median(kib)), "min_kib": min(kib), "max_kib": max(kib),
            "runs_kib": kib, "out": outs.pop() if len(outs) == 1 else None, "prepared": prepared,
            "method": RSS_METHOD_COLD if cold else RSS_METHOD}


def floor_kib(env):
    """/bin/true's peak RSS in KiB, measured as every program is."""
    k, status, _ = peak(FLOOR_PROGRAM, env)
    if status:
        raise SystemExit(f"rss.py: {FLOOR_PROGRAM[0]} exited {status}")
    return k


def floor_check(floor, label, m):
    """Refuse a measurement `m` (measure()'s) whose smallest run is not at
    least FLOOR_RATIO times the floor: it could be the floor's reading."""
    if m["min_kib"] < FLOOR_RATIO * floor:
        raise SystemExit(f"rss.py: {label} peaked at {m['min_kib']:,} KiB, not {FLOOR_RATIO}x above "
                         f"{FLOOR_PROGRAM[0]}'s {floor:,} KiB measured the same way: the reading may be "
                         f"the measurement's floor, not the program's")


def positive_int(s):
    n = int(s)
    if n < 1:
        raise argparse.ArgumentTypeError(f"must be at least 1, got {n}")
    return n


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("files", nargs="+")
    ap.add_argument("--runs", type=positive_int, default=5)
    ap.add_argument("--robigo", help="the robigo binary (default as scripts/corpus.py chooses it)")
    ap.add_argument("--robigo-env", action="append", default=[], metavar="K=V", type=env_pair,
                    help="environment for robigo's runs only, e.g. ROBIGO_JIT=0")
    ap.add_argument("--no-r", action="store_true", help="measure robigo only")
    ap.add_argument("--no-robigo", action="store_true", help="measure GNU R only")
    ap.add_argument("--cold", action="store_true",
                    help="measure each run cold: drop and verify the program's own files before every run")
    ap.add_argument("--json", help="write the results here")
    a = ap.parse_args()
    if a.no_r and a.no_robigo:
        ap.error("--no-r and --no-robigo leave nothing to measure")

    r_bin = os.environ.get("RSCRIPT_BIN", "/usr/lib/R/bin/exec/R")
    r_home = os.environ.get("R_HOME_DIR", "/usr/lib/R")
    base = dict(os.environ, **BASE_ENV, R_DEFAULT_PACKAGES="NULL")
    renv = dict(base, **dict(kv.split("=", 1) for kv in a.robigo_env))
    genv = dict(base, R_HOME=r_home, LD_LIBRARY_PATH=os.pathsep.join(
        [os.path.join(r_home, "lib"), os.environ.get("LD_LIBRARY_PATH", "")]).rstrip(os.pathsep))
    # each binary resolved once, against the PATH of the runs that start it
    # (a bare --robigo, ROBIGO or RSCRIPT_BIN is a command name, not a file
    # under the current directory), and named by that path in the report
    robigo = None
    if not a.no_robigo:
        robigo = resolve(a.robigo if a.robigo and os.sep not in a.robigo else robigo_path(a.robigo), renv)
    if not a.no_r:
        r_bin = resolve(r_bin, genv)
        check_direct_gnur(r_bin, r_home)

    # each runtime's own files (prepare()): robigo's trees, GNU R's R_HOME
    robigo_roots = [os.path.join(renv.get("ROBIGO_RT_CHECKOUT", os.path.dirname(HERE)), ".robigo")]

    floor = floor_kib(base)
    print(f"floor: {FLOOR_PROGRAM[0]} peaks at {floor:,} KiB measured this way", file=sys.stderr)
    results = {}
    print("| program | robigo KiB (range) | GNU R KiB (range) | robigo÷GNU R |")
    print("|---|---:|---:|---:|")
    method = RSS_METHOD_COLD if a.cold else RSS_METHOD
    for f in a.files:
        r = None if a.no_robigo else measure([robigo, "--vanilla", f], renv, a.runs, robigo_roots, cold=a.cold)
        g = None if a.no_r else measure([r_bin, "--vanilla", "--no-echo", "-f", f], genv, a.runs, [r_home],
                                        cold=a.cold, direct=True)
        for label, m in (("robigo", r), ("GNU R", g)):
            if m is not None:
                floor_check(floor, f"{label} on {f}", m)
        wrong = r is not None and g is not None and (r["out"] is None or r["out"] != g["out"])
        results[f] = {"robigo": r, "gnur": g, "wrong": wrong}

        def cell(m):
            return "-" if m is None else f"{m['median_kib']:,} ({m['min_kib']:,}-{m['max_kib']:,})"
        ratio = "-" if g is None or r is None else f"{r['median_kib'] / g['median_kib']:.2f}"
        print(f"| {os.path.relpath(f)} | {cell(r)} | {cell(g)} | {ratio}{' **wrong**' if wrong else ''} |",
              flush=True)
    # which binary this measured
    ident = None
    if robigo and os.path.exists(robigo):
        ident = binary_identity(robigo, crate_of(robigo))
        report_identity("robigo", ident)
    if a.json:
        meta = {"robigo": robigo, "robigo_identity": ident, "robigo_env": a.robigo_env,
                "gnur": None if a.no_r else r_bin, "runs": a.runs,
                "rss_method": method, "floor_kib": floor}
        with open(a.json, "w") as fh:
            json.dump({"meta": meta, "results": results}, fh, indent=1, sort_keys=True)
    return 1 if any(v["wrong"] for v in results.values()) else 0


if __name__ == "__main__":
    sys.exit(main())
