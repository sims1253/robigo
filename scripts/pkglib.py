"""A pinned package library built from source for one engine.

    lib = pkglib.Library(pkglib.robigo(binary), pins, cache)
    lib.build()                     # R CMD INSTALL / robigo CMD INSTALL, in dependency order
    lib.path                        # R_LIBS for the runs
    lib.outcomes()                  # {package: {"state", "cause", "seconds"}}
    lib.load(names)                 # loadNamespace, each in a process of its own
    pkglib.rank(lib.triage(loads))  # causes, by the packages each blocks

`pins` are `Pin`s: a package name, its version, where its source tarball is
and the tarball's sha256. GNU R's library and robigo's are built from the
same pins with the same command (`CMD INSTALL --library=LIB TARBALL`, the
default install: staged, byte-compiled, test-loaded), so a difference
between them is the engine's.

Every package is built once per engine and kept in the engine's store,
`<cache>/store/<engine>/`, under its entry key: the install recipe
(`RECIPE`), the format versions the executable reports (`VERSIONS`), what
an install depends on besides the runtime's behaviour (for GNU R the
oracle's definition, for robigo the R_HOME tree's headers, `Makeconf` and
the install tooling: `Engine.inputs`), the package's pin, and the entries
it was built on (each dependency's key and generation). robigo's export
list is checked per entry (`Library._valid`). An entry holds generations,
each written whole and never changed, and `current` names the one it holds
(`Store`). A library, `<cache>/lib/<engine>-<key>` (the key hashes the
engine's and the pins'), is a view of the store: each package's installed
directory hard-linked from its entry's current generation. A build links
what the store has, relinks what it has replaced since, and installs only
what it lacks, each install against a library of its dependencies alone, so
a pin bump rebuilds that package and its dependents and nothing else, and
two libraries share every package they pin alike. An installed package's
directory is relocatable (GNU R's and robigo's: no RPATH; the build path
survives only in debug information and srcref metadata). Every outcome is
final for its entry while the exports hold it: an install that failed is
not retried (the same inputs fail the same way), except a failed download,
which says nothing about the package and is never stored. A fresh build
(`fresh=True`, the nightly's) uses nothing from the store: it installs
every package again, replaces every entry with a new generation, and
records where its outcome differs from the entry the night before built
(`Library.cold`), so a cache cannot hide a change of what an install
writes for longer than a night.

Outcomes (`.pkglib/outcomes.json` in the library, written after every
package, so an interrupted build resumes):
  installed          CMD INSTALL exited 0
  install-failed     it did not; `cause` is the log's first error, normalized
  timeout            killed after the install time limit
  dependency-failed  not tried: a hard dependency (Depends, Imports,
                     LinkingTo) did not install; `cause` names it
`load()` adds, per package that installed: loaded, load-error, crash, load-timeout.
"""
import concurrent.futures
import contextlib
import fcntl
import functools
import hashlib
import http.client
import json
import os
import re
import signal
import subprocess
import tarfile
import tempfile
import threading
import time
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
HARD = ("Depends", "Imports", "LinkingTo")
INSTALL_LIMIT = int(os.environ.get("ROBIGO_PKGLIB_INSTALL_TIMEOUT", 3600))
LOAD_LIMIT = int(os.environ.get("ROBIGO_PKGLIB_LOAD_TIMEOUT", 120))
# The environment of every install and load, GNU R's and robigo's alike.
# No user or site library: R's Renviron replaces an empty R_LIBS_USER or
# R_LIBS_SITE with the default paths, a directory that does not exist
# (`NULL`) drops them.
ENV = {"LANGUAGE": "en", "LC_ALL": "C.UTF-8", "TZ": "UTC", "R_LIBS_USER": "NULL", "R_LIBS_SITE": "NULL",
       "NOT_CRAN": "true"}
FAILED = ("install-failed", "timeout", "dependency-failed")
# The install recipe: the command, ENV and the order Library.build runs
# installs in. Part of every library's key; bump it when any of them changes
# (an edit elsewhere in this file, such as the cause normalizer, rebuilds
# nothing).
RECIPE = 3  # (3: generations, dependency generations in the key, installs see their dependencies alone)


def link_tree(src, dst):
    """`dst`, a copy of the directory `src` made of hard links (a copy where
    the two are on different file systems); symlinks stay symlinks."""
    for d, subdirs, names in os.walk(src):
        rel = os.path.relpath(d, src)
        os.makedirs(os.path.join(dst, rel), exist_ok=True)
        for n in subdirs + names:
            a, b = os.path.join(d, n), os.path.join(dst, rel, n)
            if os.path.islink(a):
                os.symlink(os.readlink(a), b)
                if n in subdirs:
                    subdirs.remove(n)
            elif n in names:
                try:
                    os.link(a, b)
                except OSError:
                    import shutil
                    shutil.copy2(a, b)


class Store:
    """One engine's built packages, each kept once under its entry key.

    `<root>/<key[:2]>/<key>/` holds the entry's generations, `g/<gen>/`,
    each made whole in a temporary directory and renamed into place, and
    never changed after: `entry.json` (the outcome, with the dependency
    generations it was built on, `deps`), the installed package directory
    (`pkg/<name>`) when it installed, and the install log (`log`) when it
    did not. `current`, a symlink swapped atomically, names the generation
    the key holds. A reader resolves `current` once and reads that
    generation, so it never sees half of one, whatever is published
    meanwhile. Publishing takes the key's lock (`lock`), so two builds of
    one key agree on which generation holds; builds hold the store's lock
    shared (`using`) and `prune`, which deletes generations, exclusive."""

    def __init__(self, root):
        self.root = root

    def path(self, key):
        return os.path.join(self.root, key[:2], key)

    def generation(self, key, gen):
        return os.path.join(self.path(key), "g", gen)

    def package(self, key, gen, name):
        return os.path.join(self.generation(key, gen), "pkg", name)

    def log(self, key, gen):
        return os.path.join(self.generation(key, gen), "log")

    @contextlib.contextmanager
    def _flock(self, path, how):
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "a") as f:
            fcntl.flock(f, how)
            yield

    def using(self):
        """Held (shared) while a build reads or publishes: `prune` waits."""
        return self._flock(os.path.join(self.root, ".lock"), fcntl.LOCK_SH)

    def get(self, key):
        """The outcome the key's current generation holds, with its `gen`,
        or None."""
        try:
            gen = os.path.basename(os.readlink(os.path.join(self.path(key), "current")))
            with open(os.path.join(self.generation(key, gen), "entry.json")) as f:
                return dict(json.load(f), gen=gen)
        except (FileNotFoundError, ValueError):
            return None

    def touch(self, key, gen):
        """Mark the generation used now (`prune` drops what no build used)."""
        with contextlib.suppress(FileNotFoundError):
            os.utime(os.path.join(self.generation(key, gen), "entry.json"))

    def entries(self):
        """{key: outcome} of every entry's current generation."""
        out = {}
        for d in sorted(os.listdir(self.root)) if os.path.isdir(self.root) else []:
            if len(d) != 2:
                continue
            for k in sorted(os.listdir(os.path.join(self.root, d))):
                e = self.get(k)
                if e is not None:
                    out[k] = e
        return out

    def manifest(self):
        """A hash of which entries the store holds and their outcomes: what a
        cache compares to decide that the store changed."""
        return hashlib.sha256(json.dumps(self.entries(), sort_keys=True).encode()).hexdigest()

    def prune(self, days):
        """Keep the current generation of each entry a build used in the last
        `days` days and nothing else: other generations (replaced ones), the
        entries built on a dependency generation that is no longer current
        (no build computes their key again: a key names its dependencies'
        generations), staging directories (a build killed mid-install) and
        the entries no build used for `days` days (old pins'). Returns how
        many entries went. Waits for running builds."""
        import shutil
        with self._flock(os.path.join(self.root, ".lock"), fcntl.LOCK_EX):
            entries = self.entries()
            cutoff = time.time() - days * 86400
            drop = {k for k, e in entries.items()
                    if os.path.getmtime(os.path.join(self.generation(k, e["gen"]), "entry.json")) < cutoff}
            grew = True
            while grew:
                grew = False
                for k, e in entries.items():
                    if k not in drop and any(dk in drop or entries.get(dk, {}).get("gen") != dg
                                             for dk, dg in (e.get("deps") or {}).items()):
                        drop.add(k)
                        grew = True
            for d in os.listdir(self.root) if os.path.isdir(self.root) else []:
                if len(d) != 2:
                    continue
                for k in os.listdir(os.path.join(self.root, d)):
                    if k in drop or k not in entries:
                        shutil.rmtree(self.path(k))
                        continue
                    for g in os.listdir(os.path.join(self.path(k), "g")):
                        if g != entries[k]["gen"]:
                            shutil.rmtree(self.generation(k, g))
                    for f in os.listdir(self.path(k)):
                        if f.startswith("current."):  # (a publisher killed before its swap)
                            os.remove(os.path.join(self.path(k), f))
            shutil.rmtree(os.path.join(self.root, ".tmp"), ignore_errors=True)
            return len(drop)

    def staging(self, key):
        """A new generation of `key` to make (`publish` takes it)."""
        os.makedirs(os.path.join(self.root, ".tmp"), exist_ok=True)
        d = tempfile.mkdtemp(dir=os.path.join(self.root, ".tmp"), prefix=key[:16] + "-")
        os.makedirs(os.path.join(d, "pkg"))
        return d

    def publish(self, key, staged, outcome, log=None, replace=lambda held: False):
        """Make `staged` (from `staging`) a generation of `key`, and the
        current one unless the key holds one that `replace(held)` keeps (a
        generation another build published first; one the engine still
        holds). Returns (the outcome the key now holds, the one it held
        before or None)."""
        import shutil
        with open(os.path.join(staged, "entry.json"), "w") as f:
            json.dump(outcome, f, indent=1, sort_keys=True)
        if log is not None:
            with open(os.path.join(staged, "log"), "w", encoding="utf8") as f:
                f.write(log[-20000:])
        with self._flock(os.path.join(self.path(key), "lock"), fcntl.LOCK_EX):
            held = self.get(key)
            if held is not None and not replace(held):
                shutil.rmtree(staged)
                return held, held
            gen = os.path.basename(staged)
            os.makedirs(os.path.join(self.path(key), "g"), exist_ok=True)
            os.rename(staged, self.generation(key, gen))
            link = os.path.join(self.path(key), f"current.{gen}")
            os.symlink(os.path.join("g", gen), link)
            os.replace(link, os.path.join(self.path(key), "current"))
            return dict(outcome, gen=gen), held


class Pin:
    """One package's pinned source: a tarball by URL and sha256, or a
    source directory (`path`; `sha256` then hashes the whole tree)."""

    def __init__(self, name, version, url, sha256, path=None):
        self.name, self.version, self.url, self.sha256, self.path = name, version, url, sha256, path

    @classmethod
    def local(cls, path):
        """A package source tree of this checkout (the canary)."""
        fields = parse_description(open(os.path.join(path, "DESCRIPTION"), encoding="utf8").read())
        h = hashlib.sha256()
        for f in _files(path):
            h.update(os.path.relpath(f, path).encode() + b"\0")
            with open(f, "rb") as fh:
                h.update(fh.read() + b"\0")
        return cls(fields["Package"], fields["Version"], None, h.hexdigest(), path=path)

    def ident(self):
        return f"{self.name}\t{self.version}\t{self.sha256}"


class Engine:
    """How one R builds and loads packages: `r` is its command (`R`, or the
    robigo binary), `env` what its processes need on top of ENV, and
    `inputs` the files (or directories) an install's result depends on
    besides the pins, hashed into the library's key, with the symbols the
    executable `exports` (if given) defines for packages to link against,
    and the format versions the executable reports (`versions`)."""

    def __init__(self, name, r, inputs, env=None, exports=None):
        self.name, self.r, self.inputs, self.env = name, r, list(inputs), dict(env or {})
        self.exports = exports

    def key(self):
        """Everything an install depends on besides the pins and the
        runtime's behaviour: the inputs and, if any, the export list."""
        h = hashlib.sha256(self.base_key().encode())
        if self.exports:
            h.update(b"exports\0" + exported(self.exports) + b"\0")
        return h.hexdigest()

    def base_key(self):
        """The inputs without the export list: a store entry's part of the
        engine (the exports are checked per entry, `symbols`)."""
        h = hashlib.sha256(f"{self.name}\0{RECIPE}\0{self.versions}\0".encode())
        for path in self.inputs:
            for f in _files(path):
                h.update(os.path.relpath(f, ROOT).encode() + b"\0")
                with open(f, "rb") as fh:
                    h.update(hashlib.sha256(fh.read()).digest())
        return h.hexdigest()

    @functools.cached_property
    def versions(self):
        """What the executable says of the formats an install writes (R's
        version string, the byte-code version its compiler stamps, the
        serialization header it writes), part of every key: a runtime
        that bumps one rebuilds every package against itself. A change of
        what an install writes without a version bump is not in a key; the
        nightly's fresh build replaces every entry, which bounds it to a
        night."""
        env = dict(os.environ, **ENV, **self.env)
        env.pop("R_HOME", None)
        p = subprocess.run([self.r, "--vanilla", "--quiet", "--no-echo", "-e", VERSIONS],
                           capture_output=True, text=True, env=env, timeout=120)
        if p.returncode != 0 or not p.stdout.strip():
            raise RuntimeError(f"pkglib: {self.r} cannot report its format versions "
                               f"(status {p.returncode}): {(p.stdout + p.stderr).strip()[-2000:]}")
        return p.stdout.strip()

    @functools.cached_property
    def symbols(self):
        """The set of symbols the executable exports (None: no export list,
        GNU R's case, whose library is part of its image)."""
        if not self.exports:
            return None
        return set(exported(self.exports).split(b"\n"))

    def store_key(self):
        """What names the engine's store in a cache: entries made with other
        engine inputs are never hits, so a store is kept per input set. The
        exports are not part of it: a new export keeps the store and
        rebuilds only the entries it concerns."""
        return hashlib.sha256(f"{RECIPE}\0{self.base_key()}".encode()).hexdigest()[:16]


# What `Engine.versions` asks the executable: R's version string, the
# byte-code version (eval.c's R_bcVersion, which the compiler stamps on
# what it compiles) and the header `serialize` writes (format, its version,
# the writer's R version and the oldest that reads it).
VERSIONS = ('cat(R.version.string, .Internal(bcVersion()), '
            'paste(serialize(NULL, NULL)[1:14], collapse = ""), sep = "\\n")')


def imported(path):
    """The dynamic symbols the shared objects under `path` (an installed
    package) leave undefined, as bytes: what they need from the runtime,
    among others. Every ELF shared object counts, whatever its name (a
    bundled `libdep.so.1`). None when one cannot be read: what it needs is
    unknown."""
    out = set()
    for f in _files(path):
        if os.path.islink(f) or not _shared_object(f):
            continue
        p = subprocess.run(["nm", "-D", "--undefined-only", "--format=just-symbols", f], capture_output=True)
        if p.returncode != 0:
            return None
        out |= set(p.stdout.split())
    return out


def _shared_object(path):
    """Whether `path` is an ELF shared object (`e_type` ET_DYN)."""
    with open(path, "rb") as f:
        head = f.read(18)
    if len(head) < 18 or head[:4] != b"\x7fELF":
        return False
    return int.from_bytes(head[16:18], "little" if head[5] == 1 else "big") == 3


def gnur(image=()):
    """GNU R on PATH (the oracle's environment). `image`: the files that
    define that environment (the image's definition)."""
    return Engine("gnur", "R", list(image))


# robigo's install inputs: the headers and Makeconf its R_HOME tree is made
# with (scripts/rt-home.sh writes both, from these headers, scripts/rhome and
# GNU R's pinned sources) and the tools that make the tree and run the
# install (GNU R's R CMD scripts among the sources; robigo's from scripts/rhome). The symbols
# its executable exports to packages come from the binary itself (the
# version script exports everything not Rust-mangled).
ROBIGO_INPUTS = ("crates/robigo-rtapi/include", "crates/robigo-rtcore/include",
                 "scripts/rt-home.sh", "scripts/rhome", "scripts/rt-home-db.sh", "scripts/r-tarballs.sha256")


def robigo(binary, image=()):
    """The robigo binary at `binary`, with its R_HOME tree beside its
    checkout (`.robigo/rt-home-db`, scripts/rt-home-db.sh), in the
    environment `image` defines (the files of its definition)."""
    binary = os.path.abspath(binary)
    return Engine("robigo", binary, [os.path.join(ROOT, p) for p in ROBIGO_INPUTS] + list(image),
                  env={"ROBIGO": binary, "ROBIGO_RT_BIN": binary}, exports=binary)


def exported(binary):
    """The sorted names of the dynamic symbols `binary` defines (an ELF
    executable); for anything else, such as a script standing in for one,
    its bytes."""
    p = subprocess.run(["nm", "-D", "--defined-only", "--format=just-symbols", binary],
                       capture_output=True)
    if p.returncode == 0:
        return b"\n".join(sorted(set(p.stdout.split())))
    if b"file format not recognized" in p.stderr:
        return _sha(binary).encode()
    raise RuntimeError(f"pkglib: nm cannot read {binary}: {p.stderr.decode(errors='replace').strip()}")


def _files(path):
    if os.path.isdir(path):
        for d, subdirs, names in sorted(os.walk(path)):
            subdirs.sort()
            for n in sorted(names):
                yield os.path.join(d, n)
    elif os.path.exists(path):
        yield path
    else:
        raise FileNotFoundError(f"pkglib: library input {path} does not exist")


def parse_description(text):
    f, key = {}, None
    for line in text.split("\n"):
        if line[:1] in (" ", "\t") and key:
            f[key] += " " + line.strip()
        elif ":" in line:
            key, v = line.split(":", 1)
            f[key] = v.strip()
    return f


def depends(fields, which=HARD):
    """Package names a DESCRIPTION's fields name (no R, no versions)."""
    out = set()
    for field in which:
        for item in fields.get(field, "").split(","):
            m = re.match(r"\s*([A-Za-z][A-Za-z0-9.]*)", item)
            if m and m[1] != "R":
                out.add(m[1])
    return out


def normalize(text):
    """A message without what differs from run to run or machine to machine."""
    m = re.sub(r"0x[0-9a-fA-F]+", "0x", text or "")
    m = re.sub(r"/[\w./+-]*/(Rtmp\w+|tmp\w*|file\w+|00LOCK-[\w.]+|pkgsuite-\w+)\S*", "<tmp>", m)
    m = re.sub(r"/\S*/(?=[\w.+-]+\.(so|o|c|cc|cpp|h|hpp|R)\b)", "", m)
    m = re.sub(r"[‘’'\"]", "'", m)
    return re.sub(r"\s+", " ", m).strip()[:300]


def first_error(log, pkg=None):
    """The cause a failed install or load log shows first, normalized so
    that the same cause in two packages reads the same."""
    text = log or ""
    for pattern, fmt in ((r"undefined symbol: (\S+)", "undefined symbol: {}"),
                         (r"(robigo: .*? is not implemented yet)", "{}"),
                         (r"panicked at [^\n]*:\n([^\n]+)", "panic: {}")):
        m = re.search(pattern, text)
        if m:
            return normalize(fmt.format(m[1]))
    lines = text.splitlines()
    # a crash of the engine (the install's test-load, its lazy loading):
    # what it was doing is the ERROR: line after it
    for i, line in enumerate(lines):
        m = re.match(r"(Segmentation fault|Aborted|Bus error|Illegal instruction|Floating point exception)", line)
        if m:
            after = next((ln for ln in lines[i + 1:] if ln.startswith("ERROR:")), "")
            return _mask_pkg(normalize(f"crash: {m[1]}" + (f" ({after})" if after else "")), pkg)
    for i, line in enumerate(lines):
        if re.match(r"Error\b", line):
            msg = line
            if re.match(r"Error in .* :\s*$", line) or line.rstrip().endswith(":"):
                msg += " " + (lines[i + 1].strip() if i + 1 < len(lines) else "")
            # the call is the package's own: the message is the cause
            msg = re.sub(r"^Error in .*? : ", "", msg)
            msg = re.sub(r"^Error ?: ", "", msg)
            return _mask_pkg(normalize(msg), pkg)
    for i, line in enumerate(lines):
        m = re.search(r"\bconfigure: error: (.*)", line)
        if m:
            msg = m[1].strip()
            # a terse error ("absent") with the reason on the next line: up to its sentence end
            if len(msg.split()) < 3 and i + 1 < len(lines) and not lines[i + 1].startswith("ERROR:"):
                msg += ": " + re.match(r"[^.?!]*[.?!]?", lines[i + 1].strip())[0]
            return _mask_pkg(normalize("configure error: " + msg), pkg)
    for line in lines:
        m = re.search(r"\berror: (.*)", line)
        if m:
            return _mask_pkg(normalize("compile error: " + m[1]), pkg)
    for line in lines:
        # a source file that no rule compiles: the object's name differs, the cause does not
        m = re.match(r"make(?:\[\d+\])?: \*\*\* (No rule to make target .*?)\.?\s+Stop\.", line)
        if m:
            msg = re.sub(r"target [‘'][^‘'’]*\.o[’']", "target '<file>.o'", m[1])
            msg = re.sub(r"needed by [‘'][^‘'’]*\.so[’']", "needed by '<pkg>.so'", msg)
            return normalize("make: " + msg)
    for line in lines:
        if line.startswith("ERROR:"):
            return _mask_pkg(normalize(line), pkg)
    tail = [ln for ln in lines if ln.strip()]
    return _mask_pkg(normalize(tail[-1] if tail else "no output"), pkg)


def _mask_pkg(msg, pkg):
    return re.sub(rf"(?<![\w.]){re.escape(pkg)}(?![\w.])", "<pkg>", msg) if pkg else msg


def run_limited(cmd, env, cwd, log, limit):
    """`cmd` as a process group, killed whole after `limit` seconds;
    (returncode or None on timeout, seconds)."""
    start = time.time()
    with open(log, "wb") as out:
        p = subprocess.Popen(cmd, env=env, cwd=cwd, stdout=out, stderr=subprocess.STDOUT,
                             stdin=subprocess.DEVNULL, start_new_session=True)
        try:
            rc = p.wait(timeout=limit)
        except subprocess.TimeoutExpired:
            rc = None
        with contextlib.suppress(ProcessLookupError):
            os.killpg(p.pid, signal.SIGKILL)  # the timeout, or what the step left behind
        p.wait()
    return rc, time.time() - start


# in a library: its full build returned with every package settled for good
# (no download left to retry). .github/actions/package-cache saves only a
# library that has it, so a build that died is never cached as a hit.
COMPLETE = os.path.join(".pkglib", "complete")

# what a download that failed raises: the mirror (OSError, a transfer cut
# mid-body), or a tarball that is not the pinned one (ValueError)
FETCH_ERRORS = (OSError, ValueError, http.client.HTTPException)


def download(url, agent="robigo-pkglib", tries=3):
    """The bytes at `url`; mirrors drop connections now and then, so a failed
    or cut transfer (http.client.IncompleteRead) is tried again. The one
    retry loop of the package scripts (package-suite.py's fetch uses it)."""
    for attempt in range(1, tries + 1):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": agent})
            with urllib.request.urlopen(req, timeout=120) as r:
                return r.read()
        except (OSError, http.client.HTTPException):
            if attempt == tries:
                raise
            time.sleep(5 * attempt)


def fetch(url, dest, sha256):
    """The tarball at `url`, checked against `sha256`, cached at `dest`."""
    if os.path.exists(dest) and _sha(dest) == sha256:
        return dest
    os.makedirs(os.path.dirname(dest), exist_ok=True)
    data = download(url)
    tmp = f"{dest}.tmp.{os.getpid()}.{threading.get_ident()}"
    with open(tmp, "wb") as f:
        f.write(data)
    got = _sha(tmp)
    if sha256 and got != sha256:
        os.remove(tmp)
        raise ValueError(f"pkglib: {url} has sha256 {got}, pinned {sha256}")
    os.replace(tmp, dest)
    return dest


def _read(path):
    with open(path, encoding="utf8", errors="replace") as f:
        return f.read()


def _sha(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


class Library:
    def __init__(self, engine, pins, cache, store=None):
        self.engine, self.pins, self.cache = engine, dict(pins), cache
        self.store = store or Store(os.path.join(cache, "store", engine.name))
        self._lock = threading.Lock()
        self._deps, self._unfetched = {}, {}
        # the last build's counts, {"built", "linked", "kept", "failed"},
        # and a fresh build's differences from the entries the build before
        # made ({package: [the entry's state, the fresh build's]}; `cold_same`
        # counts the rest)
        self.counts, self.cold, self.cold_same = {}, {}, 0

    @functools.cached_property
    def _engine_key(self):
        return self.engine.base_key()

    @functools.cached_property
    def _exports_id(self):
        syms = self.engine.symbols
        return None if syms is None else hashlib.sha256(b"\n".join(sorted(syms))).hexdigest()

    def _valid(self, entry):
        """Whether a store entry holds for this engine's exports: an
        installed package while every runtime symbol it imported is still
        exported; a failure, or an install whose imports could not be read,
        while the export list is the one it was built with (any new export
        may be what it lacked). A timeout holds for limits up to its own."""
        if entry["state"] == "timeout" and entry.get("limit", 0) < INSTALL_LIMIT:
            return False
        syms = self.engine.symbols
        if syms is None:
            return True
        if entry["state"] == "installed" and "imports" in entry:
            return all(s.encode() in syms for s in entry["imports"])
        return entry.get("exports") == self._exports_id

    def entry_key(self, name, deps):
        """The store key of `name` built on the dependency entries `deps`
        ({dependency: (key, generation)}): a dependency replaced by a new
        generation is a new key for each package built on it."""
        h = hashlib.sha256(f"{RECIPE}\0{self._engine_key}\0{self.pins[name].ident()}\0".encode())
        for d in sorted(deps):
            key, gen = deps[d]
            h.update(f"{d}\0{key}\0{gen}\n".encode())
        return h.hexdigest()

    # (on first use: reading the pins' dependencies needs no engine)
    @functools.cached_property
    def key(self):
        h = hashlib.sha256(self.engine.key().encode())
        for name in sorted(self.pins):
            h.update(self.pins[name].ident().encode() + b"\n")
        return h.hexdigest()[:16]

    @property
    def path(self):
        return os.path.join(self.cache, "lib", f"{self.engine.name}-{self.key}")

    @property
    def _meta(self):
        return os.path.join(self.path, ".pkglib")

    # ------------------------------------------------------------- sources

    def tarball(self, name):
        """The package's source: its tarball, fetched and checked, or its tree."""
        pin = self.pins[name]
        if pin.path:
            return pin.path
        # (by digest: two pins of one version with other bytes never share a file)
        digest = f"-{pin.sha256[:16]}" if pin.sha256 else ""
        return fetch(pin.url, os.path.join(self.cache, "src", f"{name}_{pin.version}{digest}.tar.gz"), pin.sha256)

    def description(self, name):
        if self.pins[name].path:
            with open(os.path.join(self.pins[name].path, "DESCRIPTION"), encoding="utf8") as f:
                return parse_description(f.read())
        with tarfile.open(self.tarball(name)) as t:
            member = t.extractfile(f"{name}/DESCRIPTION")
            return parse_description(member.read().decode("utf8", "replace"))

    def deps(self, name):
        """The pinned hard dependencies of `name` (base packages left out).
        A download that failed raises again without a second attempt: one
        try per pin and Library, the build's."""
        if name not in self._deps:
            if name in self._unfetched:
                raise self._unfetched[name]
            try:
                fields = self.description(name)
            except FETCH_ERRORS as e:
                self._unfetched[name] = e
                raise
            self._deps[name] = sorted(d for d in depends(fields) if d in self.pins)
        return self._deps[name]

    def closure(self, names=None, unfetched=None):
        """`names` (default every pin) and what they need to install, in
        dependency order. With `unfetched` (a dict), a package whose tarball
        cannot be fetched goes in it ({name: error}) with no dependencies,
        instead of raising."""
        order, seen = [], set()

        def visit(n, path=()):
            if n in seen:
                return
            if n in path:
                raise ValueError(f"pkglib: dependency cycle {' -> '.join(path + (n,))}")
            try:
                deps = self.deps(n)
            except FETCH_ERRORS as e:
                if unfetched is None:
                    raise
                unfetched[n], deps = e, []
            for d in deps:
                visit(d, path + (n,))
            seen.add(n)
            order.append(n)

        for n in sorted(names if names is not None else self.pins):
            if n not in self.pins:
                raise KeyError(f"pkglib: {n} is not pinned")
            visit(n)
        return order

    # ------------------------------------------------------------ outcomes

    def outcomes(self):
        try:
            with open(os.path.join(self._meta, "outcomes.json")) as f:
                return json.load(f)
        except FileNotFoundError:
            return {}

    def _record(self, name, outcome):
        with self._lock:
            all_ = self.outcomes()
            all_[name] = outcome
            os.makedirs(self._meta, exist_ok=True)
            tmp = os.path.join(self._meta, f"outcomes.json.{os.getpid()}")
            with open(tmp, "w") as f:
                json.dump(all_, f, indent=1, sort_keys=True)
            os.replace(tmp, os.path.join(self._meta, "outcomes.json"))

    def log(self, name):
        """The install log of a package that failed (`.pkglib/logs`)."""
        return os.path.join(self._meta, "logs", f"{name}.log")

    # --------------------------------------------------------------- build

    def env(self):
        env = dict(os.environ, **ENV, **self.engine.env, R_LIBS=self.path)
        env.setdefault("MAKEFLAGS", "-j1")
        env.pop("R_HOME", None)
        return env

    def build(self, names=None, jobs=1, fresh=False, progress=print):
        """Install `names` (default every pin) and their dependencies; returns
        {package: outcome} for the closure. Up to `jobs` installs at once,
        each as soon as its dependencies are in."""
        os.makedirs(os.path.dirname(self.path), exist_ok=True)
        # one build of a library at a time, across processes
        with open(self.path + ".lock", "w") as lock, self.store.using():
            fcntl.flock(lock, fcntl.LOCK_EX)
            return self._build(names, jobs, fresh, progress)

    def _build(self, names, jobs, fresh, progress):
        import shutil
        if fresh and os.path.isdir(self.path):
            shutil.rmtree(self.path)
        os.makedirs(self.path, exist_ok=True)
        # an install killed (timeout, a cancelled job) leaves its lock
        # directory, and R CMD INSTALL refuses the package while it is there
        for d in os.listdir(self.path):
            if d.startswith("00LOCK"):
                shutil.rmtree(os.path.join(self.path, d))
        # (and what a killed build was taking out of the view)
        shutil.rmtree(os.path.join(self._meta, "trash"), ignore_errors=True)
        stamp = os.path.join(self.path, COMPLETE)
        if names is None and os.path.exists(stamp):
            os.remove(stamp)
        # (each build tries every download again: the failures it finds
        # stand until the next build, for its report)
        self._unfetched.clear()
        unfetched = {}
        order = self.closure(names, unfetched)
        have = {} if fresh else self.outcomes()
        done, keys = {}, {}
        self.counts = {"built": 0, "linked": 0, "kept": 0, "failed": 0}
        self.cold, self.cold_same = {}, 0
        # (no tarball, no DESCRIPTION: its dependents derive from this outcome)
        for n, e in unfetched.items():
            done[n] = self._fetch_failed(n, e)
            progress(f"{n}: {done[n]['state']}: {done[n]['cause']}")
        todo = [n for n in order if n not in done]
        prior = self._prior(todo) if fresh else {}
        progress(f"{self.engine.name} library {self.key}: {len(todo)} package(s), "
                 f"{'fresh, nothing from the store' if fresh else 'from the store where it has them'}, "
                 f"{jobs} job(s)")
        running = {}
        with concurrent.futures.ThreadPoolExecutor(max(1, jobs)) as ex:
            while todo or running:
                for n in list(todo):
                    deps = self.deps(n)
                    if not all(d in done for d in deps):
                        continue
                    todo.remove(n)
                    # (every dependency settled: the causes do not depend on
                    # which failure finished first; dependency-failed is
                    # derived each build, never stored)
                    bad = [d for d in deps if done[d]["state"] in FAILED]
                    if bad:
                        out = {"state": "dependency-failed", "cause": f"dependency {bad[0]}", "seconds": 0,
                               "version": self.pins[n].version, "blocked_by": bad}
                        # (a copy a build before installed is no longer the library's)
                        self._unlink(n)
                        self._record(n, out)
                        done[n] = out
                        progress(f"{n}: dependency-failed ({', '.join(bad)})")
                        continue
                    keys[n] = self.entry_key(n, {d: (keys[d], done[d]["gen"]) for d in deps})
                    out = self._reuse(n, keys[n], have.get(n), fresh)
                    if out is not None:
                        done[n] = out
                        continue
                    running[ex.submit(self._install, n, keys[n], {keys[d]: done[d]["gen"] for d in deps},
                                      fresh)] = n
                if not running:
                    if todo:
                        raise RuntimeError(f"pkglib: nothing can start: {todo}")
                    break
                finished, _ = concurrent.futures.wait(running, return_when=concurrent.futures.FIRST_COMPLETED)
                for fut in finished:
                    n = running.pop(fut)
                    done[n] = fut.result()
                    o = done[n]
                    progress(f"{n}: {o['state']} ({o['seconds']:.0f}s)" + (f": {o['cause']}" if o.get("cause") else ""))
        c = self.counts
        progress(f"{self.engine.name} library {self.key}: built {c['built']}, linked {c['linked']} from the store, "
                 f"kept {c['kept']}, {c['failed']} failure(s) from the store")
        if fresh:
            for n in prior:
                if prior[n]["state"] == done[n]["state"]:
                    self.cold_same += 1
                else:
                    self.cold[n] = [prior[n]["state"], done[n]["state"]]
            progress(f"fresh build against the store: {self.cold_same} the same, {len(self.cold)} differ"
                     + "".join(f"\n  {n}: store {a or 'none'}, fresh {b}" for n, (a, b) in sorted(self.cold.items())))
            os.makedirs(self._meta, exist_ok=True)
            with open(os.path.join(self._meta, "cold.json"), "w") as f:
                json.dump({"same": self.cold_same, "differ": self.cold}, f, indent=1, sort_keys=True)
        if names is None and not any((done[n]["cause"] or "").startswith("fetch:") for n in order):
            os.makedirs(os.path.dirname(stamp), exist_ok=True)
            open(stamp, "w").close()
        return {n: done[n] for n in order}

    def _prior(self, order):
        """{package: outcome} the store held before a fresh build, read from
        one snapshot of it: each package under the key its dependencies'
        entries then gave it, `dependency-failed` where one of those had
        failed; a package the store held no entry for is left out."""
        snap, prior = self.store.entries(), {}
        for n in order:
            deps = self.deps(n)
            if any(d in prior and prior[d]["state"] in FAILED for d in deps):
                prior[n] = {"state": "dependency-failed"}
                continue
            if not all(d in prior for d in deps):
                continue
            pk = self.entry_key(n, {d: (prior[d]["key"], prior[d]["gen"]) for d in deps})
            if pk in snap:
                prior[n] = dict(snap[pk], key=pk)
        return prior

    def _reuse(self, name, key, had, fresh):
        """The outcome of `name` without installing it, or None: what the
        view already holds for `key` while that is the store's current
        generation, else the store's entry, linked into the view. (A view
        whose store lost the entry builds it again: an entry is published
        only on dependencies the store holds, for prune.)"""
        entry = None if fresh else self.store.get(key)
        view = os.path.join(self.path, name)
        if (had and entry is not None and had.get("key") == key and had.get("gen") == entry["gen"]
                and self._valid(had) and (had["state"] != "installed" or os.path.isdir(view))):
            self.store.touch(key, had["gen"])
            self.counts["kept"] += 1
            return had
        if entry is None or not self._valid(entry):
            return None
        self.store.touch(key, entry["gen"])
        out = self._link(name, key, entry, store=True)
        self.counts["linked" if entry["state"] == "installed" else "failed"] += 1
        return out

    def _link(self, name, key, entry, **extra):
        """Make the view's `name` the store generation `entry` (its package,
        or its failure's log) and record it."""
        import shutil
        view = os.path.join(self.path, name)
        self._unlink(name)
        if entry["state"] == "installed":
            # (linked aside and renamed in: a build killed midway leaves no
            # partial package under the name)
            part = os.path.join(self._meta, "partial", name)
            if os.path.lexists(part):
                shutil.rmtree(part)
            link_tree(self.store.package(key, entry["gen"], name), part)
            os.rename(part, view)
        else:
            os.makedirs(os.path.dirname(self.log(name)), exist_ok=True)
            shutil.copyfile(self.store.log(key, entry["gen"]), self.log(name))
        out = dict(entry, key=key, **extra)
        self._record(name, out)
        return out

    def _unlink(self, name):
        """Take `name` out of the view: renamed away first, then deleted, so
        a build killed midway leaves the name absent, never half a package."""
        import shutil
        view = os.path.join(self.path, name)
        if os.path.lexists(view):
            trash = os.path.join(self._meta, "trash")
            os.makedirs(trash, exist_ok=True)
            gone = tempfile.mkdtemp(dir=trash, prefix=name + "-")
            os.rename(view, os.path.join(gone, name))
            shutil.rmtree(gone)

    def _fetch_failed(self, name, error):
        """The outcome of a package whose tarball could not be fetched: not
        final, the next build tries the download again."""
        out = {"state": "install-failed", "cause": normalize(f"fetch: {error}"),
               "seconds": 0, "version": self.pins[name].version}
        self._record(name, out)
        return out

    def _install(self, name, key, deps, fresh):
        """Install `name` into a new store generation, against a library of
        its dependencies alone (`deps`, {key: generation} of the direct
        ones, is recorded for `Store.prune`), publish it and link it in.
        What the view holds besides (a package the configure script could
        probe for, say) is not in the key, so the install never sees it."""
        import shutil
        version = self.pins[name].version
        try:
            tar = self.tarball(name)
        except FETCH_ERRORS as e:
            return self._fetch_failed(name, e)
        staged = self.store.staging(key)
        with tempfile.TemporaryDirectory(prefix="pkglib-") as tmp:
            needs = os.path.join(tmp, "deps")
            os.makedirs(needs)
            for d in self.closure([name])[:-1]:
                os.symlink(os.path.join(self.path, d), os.path.join(needs, d))
            log = os.path.join(tmp, "log")
            env = dict(self.env(), R_LIBS=needs, TMPDIR=tmp)
            rc, secs = run_limited([self.engine.r, "CMD", "INSTALL", f"--library={os.path.join(staged, 'pkg')}", tar],
                                   env, tmp, log, INSTALL_LIMIT)
            text = _read(log)
        syms = self.engine.symbols
        if rc == 0:
            out = {"state": "installed", "cause": None, "seconds": round(secs, 1), "version": version}
            if syms is not None:
                # (what it takes from the runtime: an entry holds while each
                # is exported; if that cannot be read, while the export list
                # is this one)
                imp = imported(os.path.join(staged, "pkg", name))
                if imp is None:
                    out["exports"] = self._exports_id
                else:
                    out["imports"] = sorted(s.decode() for s in imp & syms)
        else:
            state = "timeout" if rc is None else "install-failed"
            cause = f"install timed out after {INSTALL_LIMIT}s" if rc is None else first_error(text, name)
            if rc is not None and rc < 0:
                cause = f"crash (signal {-rc}): {cause}"
            out = {"state": state, "cause": cause, "seconds": round(secs, 1), "version": version}
            if rc is None:
                out["limit"] = INSTALL_LIMIT
            if syms is not None:
                out["exports"] = self._exports_id
            # (an install that failed leaves its 00LOCK and partial files)
            for d in os.listdir(os.path.join(staged, "pkg")):
                shutil.rmtree(os.path.join(staged, "pkg", d), ignore_errors=True)
        out["deps"] = deps
        # A fresh build replaces every entry (a change of what an install
        # writes is in no key: this bounds how long the store can hide one);
        # otherwise a generation the exports no longer hold is replaced, and
        # one another build published first, which they hold, is the entry.
        entry, _ = self.store.publish(key, staged, out, log=None if rc == 0 else text,
                                         replace=lambda held: fresh or not self._valid(held))
        with self._lock:
            self.counts["built"] += 1
        return self._link(name, key, entry)

    # ---------------------------------------------------------------- load

    def load(self, names, jobs=1, limit=LOAD_LIMIT):
        """`loadNamespace(name)` for each installed package, each in a fresh
        process: {name: {"state": loaded|load-error|crash|load-timeout, "cause"}}."""
        def one(name):
            with tempfile.TemporaryDirectory(prefix="pkglib-load-") as tmp:
                log = os.path.join(tmp, "log")
                env = self.env()
                env.update(TMPDIR=tmp, HOME=tmp)
                code = f'invisible(loadNamespace("{name}"))'
                rc, _ = run_limited([self.engine.r, "--vanilla", "--quiet", "--no-echo", "-e", code],
                                    env, tmp, log, limit)
                text = _read(log)
            if rc == 0:
                return name, {"state": "loaded", "cause": None}
            if rc is None:
                return name, {"state": "load-timeout", "cause": f"load timed out after {limit}s"}
            if rc < 0 or rc > 128:
                return name, {"state": "crash", "cause": f"crash (status {rc}): {first_error(text, name)}"}
            return name, {"state": "load-error", "cause": first_error(text, name)}

        with concurrent.futures.ThreadPoolExecutor(max(1, jobs)) as ex:
            return dict(ex.map(one, names))

    def triage(self, loads=None, names=None):
        """{package: {"state", "cause", "deps"}} over the built closure (of
        `names`, default every pin): the install outcome, or for an
        installed package its load outcome. `deps` is None for a package
        whose tarball could not be fetched (no DESCRIPTION to read)."""
        unfetched = {}
        order = self.closure(names, unfetched)
        have, out = self.outcomes(), {}
        for n in order:
            if n not in have:
                continue
            row = dict(have[n])
            if row["state"] == "installed" and loads and n in loads:
                row.update(loads[n])
            row["deps"] = None if n in unfetched else self.deps(n)
            out[n] = row
        return out


def rank(triage):
    """Causes ranked by the packages each blocks, itself included and
    transitively through `dependency-failed`: [(cause, blocked count,
    [packages that fail with it themselves], [all packages blocked])]."""
    roots = {}

    def root_causes(n, seen=()):
        row = triage.get(n)
        if row is None or n in seen:
            return set()
        if row["state"] == "dependency-failed":
            out = set()
            for d in row.get("blocked_by") or row.get("deps") or []:
                out |= root_causes(d, seen + (n,))
            return out
        if row["state"] in ("installed", "loaded"):
            return set()
        return {row["cause"] or row["state"]}

    for n in triage:
        for c in root_causes(n):
            roots.setdefault(c, set()).add(n)
    out = []
    for cause, blocked in roots.items():
        own = sorted(n for n in blocked if triage[n]["state"] != "dependency-failed")
        out.append((cause, len(blocked), own, sorted(blocked)))
    return sorted(out, key=lambda c: (-c[1], c[0]))
