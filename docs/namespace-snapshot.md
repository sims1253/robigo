# A namespace snapshot for startup and `library()` (#1210)

Status: decided 2026-12-09, on measurements of main a1652ca9b
(`docs/ledger/g6/2026-12-09-namespace-snapshot-measurements.md`).

## Decision

**Build a start image: a snapshot of the whole session's heap and
isolate state at the end of a deterministic start, mapped at a fixed
address and keyed by every input that start read.** Do not build
per-package or per-record namespace images now. Keep their design below,
with the triggers that would make them worth building.

The issue asked whether skipping lazy-load fetch and unserialize would
make startup and `library()` fast. It would not be enough. Unserialize is
the largest single item, but most of the start is R code that runs again
on every start: base's and the packages' namespace setup. Only a snapshot
of the finished start removes that.

| workload (callgrind, main a1652ca9b) | instructions | wall | lazy-load fetch | per-record images would save (est.) | a start image would save (est.) |
|---|---:|---:|---:|---:|---:|
| `--vanilla -e 1`, `R_DEFAULT_PACKAGES=NULL` | 66.4M | 24.6 ms | 25.7M (38.7%) | 21.9M (33%) | ~60M (~90%) |
| `-e 1`, utils + stats (`scripts/perf.py`'s start) | 221.6M | 76.2 ms | 51.2M (23.1%) | 43.5M (19.6%) | ~215M (~97%) |
| `-e 1`, GNU R's six default packages (what `Rscript` loads) | 578.5M | 162.2 ms | 211.9M (36.6%) | 156.4M (27.0%) | ~570M (~98%) |
| `library(stats4)` after the utils + stats start | 724.8M | 206.6 ms | 342.6M (47.3%) | 229.1M (31.6%) | none (not in the image) |
| `library(glue)` after the default start, marginal | +254.2M | — | +35.5M (14%) | +19M (7.5%) | none |
| `library(rlang)` after the default start, marginal | +441.8M | — | +49.0M (11%) | +29M (6.6%) | none |

How these were obtained:
- Instructions are exact callgrind counts.
- Wall times are hyperfine, 30 runs, on one Google Colab L4 VM, σ 0.5–4.5 ms.
- "Per-record images would save" is the fetch's measured cost, less
  three things a record image does not remove:
  - the R code it runs inside it (envhook, nested promise forcing);
  - collections that happened inside it;
  - the measured cost of loading an image of the same objects
    (`snapload.c`, 24.4 instructions per pointer word, with string and
    symbol interning).
- "A start image would save" is estimated from:
  - the start's measured total;
  - the measured floor (front end and process: 3.2M instructions;
    `robigo --version` takes 1.3 ms);
  - the boot heap a start leaves: 276,320 objects in 15.9 MB after the
    default start. Mapped at a fixed address, it needs no relocation.

  A load that cannot get the fixed address and has to relocate costs
  22.4M instructions at the default start's size (measured with
  `snapload.c`), still a 96% saving.

The ledger's tables have every workload and the method.

What the numbers mean:

- **At the start, unserialize is 23–39% of the work and namespace setup
  is the rest.** The default start's 578.5M splits as:
  - lazy-load fetch: 211.9M;
  - `registerS3methods`: 91.4M outside its own fetches (40.4M in all at
    the utils + stats start, without methods);
  - `lazyLoadDBexec`'s promise making and map reading: 55.1M;
  - methods' load outside its fetch: 93.4M;
  - `assignNativeRoutines`: 35.0M;
  - `readRDS` of the packages' metadata: 18.4M;
  - `attachNamespace`, `checkConflicts`, translation and the rest.

  Per-record images remove at most the first item. A start image removes
  all of them.
- **After the start, `library()` is mostly not unserialize.** In a default
  session (methods attached), the fetch is 11–15% of the marginal cost of
  `library(R6)`, `library(glue)` and `library(rlang)`. The bulk of it is:
  - `methods::cacheMetaData`: 229M for glue, 276M for rlang;
  - `registerS3methods`;
  - the packages' `.onLoad`.

  No snapshot of records touches that. It is R code that runs on GNU R
  too, so it is a performance question of its own (follow-up 3).
- **`library()` after the utils + stats start is half unserialize only
  because it loads methods.** `library(glue)`, `library(rlang)` and
  `library(stats4)` each pull in methods there:
  - methods' records are 155–190k of the 220–272k objects they fetch;
  - glue's own records are 1.5k, rlang's 8.5k.

  In the default configuration, methods is part of the start, and so of
  the start image.
- **robigo already unserializes less than GNU R does.** On the same VM,
  GNU R 4.6.1's `R_Unserialize` is inclusive 106.5M at the utils + stats
  start, against robigo's 51.2M, and 385.6M at the default start, against
  211.9M. GNU R's whole starts are 296.5M and 718.1M. So the start image
  is not a fix for a robigo defect. It is how robigo starts faster than any
  R that runs its start's R code every time.

## Answers to the issue's questions

### 1. Where the instructions go

**Inside the fetch** (`serialize::do_lazyload_dbfetch`). A callgrind run
collects only inside the fetch, and each instruction is put in a bucket
by the function it ran in (`scripts/lazyload-census.py`):

| bucket | `-e 1` (51.2M) | default start (211.9M) | `library(stats4)` (342.6M) |
|---|---:|---:|---:|
| decompression (zlib: libdeflate's inflate, its table builds, adler32) | 10.4M (20%) | 26.7M (13%) | 38.0M (11%) |
| the reader (`serialize::read`, streams, lengths, pairlists, attributes) | 13.1M (26%) | 66.8M (32%) | 91.8M (27%) |
| byte code (`read_bc*`, `bc_encode`) | 11.1M (22%) | 33.6M (16%) | 41.9M (12%) |
| allocation (`alloc_node`, `alloc_vector`, the retry path) | 4.8M (9%) | 21.4M (10%) | 28.6M (8%) |
| CHARSXP interning (`mk_char`, the cache) | 3.2M (6%) | 15.8M (7%) | 21.3M (6%) |
| symbol install | 1.3M (2.5%) | 2.7M (1.3%) | 4.3M (1.3%) |
| libc (malloc, memcpy, memset, memcmp) | 3.9M (8%) | 11.1M (5%) | 30.4M (9%) |
| `.rtc` record key (checksum, stub numbering) | 1.3M (2.6%) | 1.5M (0.7%) | 1.5M (0.4%) |
| R code and the rest inside the fetch (the envhook's closures, promise records; `eval` + `other`) | 2.0M (4%) | 32.1M (15%) | 55.8M (16%) |
| a collection that ran inside it | 0 | 0.2M | 28.9M (8%) |

- **Compression:** every database is zlib (`compressed = TRUE`, type 1);
  none of the tree's or the installed packages' is LZMA or bzip2.
- **By SEXP type, of the bytes made at the default start** (the object
  census, which walks each fetched value):
  - pairlists: 4.9 MB of 12.1 MB;
  - integer vectors: 1.9 MB (mostly byte-code instruction streams);
  - character vectors: 1.8 MB;
  - calls (LANGSXP): 1.6 MB;
  - lists: 0.9 MB;
  - BCODESXPs: 0.4 MB.

  The fetched objects hold 4.2 pointer words each. Of those words:
  - 58% point at immortal objects (`R_NilValue` and the other shared
    constants);
  - 13% at symbols;
  - 0.4% at environments;
  - 4% at objects the same record already made (back references);
  - 24% at new objects of the same record.

**Around the fetch** (inclusive cost of R closures, from a throwaway
probe; the ledger describes it):

| phase | `-e 1` | default start | `library(stats4)` | `library(rlang)` |
|---|---:|---:|---:|---:|
| base's boot (`stage0`) | 37.4M | 37.4M | 37.4M | 37.4M |
| methods' load (`.OptRequireMethods`) | — | 197.0M (fetch 103.6M) | — | — |
| `registerS3methods` | 40.4M (fetch 1.6M) | 175.2M (fetch 83.8M) | 40.4M | 52.5M |
| `assignNativeRoutines` | 32.8M | 35.3M | 35.3M | 56.7M |
| `lazyLoadDBexec` (promises via `makeLazy`, map read) | 12.9M | 55.1M | 19.9M | 25.7M |
| `readRDS` (metadata: `.rdx`, `nsInfo.rds`, `package.rds`) | 13.5M | 18.5M | 17.7M | 22.9M |
| `runHook` (`.onLoad`, `.onAttach`) | 27.2M (fetch 15.3M) | 106.1M (fetch 93.5M) | 105.3M (fetch 92.9M) | 235.1M (fetch 109.8M) |
| `methods::cacheMetaData` | — | — | 325.5M (fetch 213.7M) | 170.1M (fetch 117.0M) |
| `attachNamespace` | 7.4M | 19.7M | 10.0M | 12.3M |

**What a snapshot can skip and what must run again.**
- **Pure data** can be skipped by either kind of snapshot:
  - decompression, the reader, allocation, interning, symbol install;
  - promise creation (`makeLazy`);
  - metadata `readRDS`;
  - byte-code translation and `.rtc` materialization: 5.5–6.4M a start,
    plus 11–43M of fresh translation.
- **Namespace setup has side effects outside the package**, and only a
  snapshot of the whole session can skip it:
  - `registerS3methods` writes into other namespaces' S3 tables;
  - `cacheMetaData` writes into methods' global tables;
  - `.onLoad` sets options and registers hooks;
  - `assignNativeRoutines` builds NativeSymbolInfo objects.
- **What must run again in every process:**
  - the front end: options, `Renviron`, `setlocale`, the temporary
    directory, signal handlers, the standard connections;
  - anything after the snapshot's boundary: site and user profiles,
    `.RData`, `.First`, the script;
  - the addresses of native routines: base's natives are Rust functions
    of a position-independent binary, relocated by their offset in it.
- **What makes a start impossible to snapshot:**
  - an input the start read that cannot be compared next time: the
    clock, the PID, a random draw;
  - external pointers to C memory;
  - weak references and finalizers made during the start.

  The design below records these. A start that has one gets no image.
  None of them is a concern for per-record images: a record's
  unserialized value is a pure function of its bytes and the references
  its hooks resolve.

### 2. How lazy it is

The share of each database that a run fetches, by records and by stored
(compressed) bytes, in KiB:

| run | base | methods | stats | utils | the package itself |
|---|---|---|---|---|---|
| `-e 1` (utils + stats) | 209 of 1,189 records; 218 of 1,085 KiB | — | 3 of 999; 1 of 1,777 KiB | 16 of 579; 22 of 1,000 KiB | — |
| default start | 214; 226 KiB | 283 of 1,240; 314 of 1,304 KiB | 120; 23 KiB | 32; 25 KiB | — |
| `library(stats4)` | 233; 237 KiB | 592; 494 KiB | 13; 3 KiB | 16; 22 KiB | stats4: 91 of 98; 111 of 117 KiB |
| `library(rlang)` (default session) | 244; 247 KiB | 460; 380 KiB | 120; 23 KiB | 35; 32 KiB | rlang: 89 of 1,318; 49 of 671 KiB |
| `library(glue)` (default session) | 229; 240 KiB | 460; 380 KiB | 120; 23 KiB | 32; 25 KiB | glue: 8 of 63; 6 of 39 KiB |

- **Packages without S4 load lazily:** 0–20% of their records.
- **S4 loads force most of theirs:** stats4 93%, methods 23–48%.
  `cacheMetaData` walks the class and generic tables.
- **Bytes:** a run reads 0.26 MB of `.rdb` at `-e 1` and inflates it to
  1.42 MB, which becomes 3.0 MB of objects. At the default start it reads
  0.62 MB, inflates 5.3 MB and makes 12.1 MB of objects.
- **What an image of every record costs:** the objects take 11.5× the
  stored bytes they come from, so all of base's records would be about
  13 MB of heap, from its 1.1 MB database.
  - An image mapped whole is a win only if mapping it costs per touched
    page, never per object.
  - An image relocated on load must be relocated per record, at fetch.
  - Relocating base's whole image at every start would cost more than the
    fetches it replaces (20% of its records).

### 3. Design options

#### (a) Per-package (per-record) heap images, written with the tree and at `robigo CMD INSTALL`

What the heap allows:
- **Pointers are absolute.** A `Sexp` is a 64-bit address. Objects are
  32-byte-header vectors and 48-byte nodes in 64 KiB blocks, whose header
  names the owning heap (`Sexp::heap_id`).
- **Symbols are process objects.** They live in an mmap'd arena with ids
  by install order, so their addresses and ids differ between processes.
  The shared constants are in a `OnceLock` segment.
- **CHARSXPs are unique per heap,** through its cache. Their hash is
  deterministic (`hash_bytes`, a fixed seed), so an image can carry it.
- **No 32-bit offsets.** A record image is relocated: internal words get a
  base added, string words get the interned CHARSXP, symbol words the
  installed symbol, constant words the shared segment, and environment
  words what the hook returned.
- **The objects can live outside the allocator.** They are born frozen
  (`IMMORTAL | BARRIER | FROZEN`), as the late freeze makes them now, in
  image blocks that are never swept. A store into one passes the barrier;
  the mover never moves them.

Measured:
- **Load cost:** 24.4 instructions per pointer word with interning
  (`snapload.c`), about 100 per object, against 960–1,260 instructions
  per object for today's fetch. At `-e 1` that is 5.3M against 51.2M; at
  the default start 22.4M against 211.9M.
- **Wall time:** 2.9 ms (copy-on-write mapping) to 4.6 ms (read into
  anonymous memory) for `-e 1`'s set of objects, 13–20 ms for the default
  start's. Most of it is page faults, which today's heap allocation pays
  as well.

Expected saving:
- 19.6% of the `-e 1` start, 27.0% of the default start, 31.6% of
  `library(stats4)`;
- 6.6–7.5% of a `library()` in a default session.

The rest:
- **RSS:** about neutral. The objects take the same bytes. The images'
  pages are private and dirty once relocated, so they are not shared
  between processes. The `.rdb` files read whole into anonymous memory
  (`RdbCache`, 4.7 MB at `-e 1`) would no longer be read on hits.
- **Disk:** about 12 MB of objects per MB of `.rdb`, plus 5–10% for
  relocation data (a bit per word, and typed targets for the 13% of words
  that name symbols and the strings they need).
- **Key:** build ID, heap layout version, the record's stored bytes'
  checksum, as `.rtc` keys entries now, and the native codeset (a record
  with native-encoded non-ASCII strings reads differently in another
  locale).
- **Trust:** as `.rtc`.
- **Semantics:** unchanged. The promises, the envhook, and the order of
  hook calls are replayed from a list in stream order. Records with weak
  references or package ALTREP classes are not imaged.
- **Verdict: not now.** It removes a fifth of the start that a start image
  removes whole, and a fifteenth of `library()` after it.

#### (b) A start image: the whole session after a deterministic start (chosen)

Like a startup snapshot in Emacs, SBCL or V8. The start runs once, the
heap and the isolate's state are written to a file, and later starts map
the file instead of running the start.

- **Saving:**
  - the whole start except the front end and what follows the boundary;
  - estimated 98% of the default start (578.5M → about 5–15M; 162 ms →
    an estimated 5–20 ms);
  - 97% of the utils + stats start;
  - about 90% of the NULL start.
- **RSS:** mapped at a fixed address, untouched and unwritten pages stay
  clean and shared through the page cache. Parallel PSOCK workers and
  repeated Rscript runs share them. Reference counts keep being written
  in frozen objects' headers (the freeze's rule since #1120), so the
  pages a run touches become private. The share that stays shared is
  estimated, not measured.
- **Disk:** about 16 MB of objects for the default start (the boot
  heap's 15.9 MB), plus tables. About 3 MB for the NULL start.
- **Invalidation and trust:** below. This is where it is harder than (a),
  and why the design records the start's inputs instead of guessing them.
- **GNU R semantics:**
  - the image is the state the same start would have left, so promises,
    locked and active bindings, `environmentName`, S4 tables and
    `loadedNamespaces()` are as GNU R's start leaves them;
  - the `.rdb` files are not touched;
  - what differs from the start's own run is only what the boundary
    rules exclude.

#### (c) Cheaper steps

- **An uncompressed or zstd sidecar of each `.rdb`:**
  - removes most of the 11–20% of the fetch spent inflating: 10.4M at
    `-e 1` (4.7%), 26.7M at the default start;
  - disk: about 5× the `.rdb` uncompressed, about 1.3× with zstd;
  - a start image subsumes it at startup, and it is 2–4% of a `library()`
    after it. **Not now.**
- **Pre-interned string and symbol tables per database:** CHARSXP and
  symbol work is 9% of the fetch. Not worth a format.
- **Eager versus lazy:**
  - packages without S4 fetch 0–20% of their records. Eager loading would
    cost 5–10× more than it saves;
  - S4 packages force 50–93% of theirs anyway;
  - so laziness stays as GNU R has it.
- **A faster reader:**
  - today's fetch is 960–1,260 instructions per object. The reader,
    byte code and libc parts look like 2× to win with work on
    `serialize::read`;
  - that is half of what record images give, and unneeded once a start
    image exists;
  - **not now**, unless the trigger for (a) fires and a faster reader is
    the cheaper way to meet it.

## The design

### What the image is

- **Frozen blocks:** the boot heap's blocks as they are after the boot
  freeze: every object frozen, the CHARSXP cache's table, the symbol
  arena's segments and its name table, and the shared constants' segment.
- **Ordinary objects:** the frozen boot heap is not the whole session.
  The freeze leaves out the global environment, objects seen by C, and
  what only the session's roots hold (`gc/freeze.rs`,
  `Roots::trace_freeze_roots`: the `Globals`, the C API's constants, a
  symbol's global cache). Every object reachable from the persisted state
  that is not frozen is written too, in a second segment of ordinary
  blocks. A load restores them as ordinary objects with their `SEEN_BY_C`
  and reference-count bits as written, young (unmarked, their barrier not
  armed): the first collection after a load is a full one, which marks
  them and arms each survivor's barrier, so the survivors are
  old-generation objects from then on (stage 1's ledger,
  docs/ledger/g6/2026-12-09-heap-image.md, "Generation on load", has the
  measurement and why). The freeze's exclusions stay as they are; the
  image does not freeze more than the boot freeze does.
- **The isolate's state:** every field of `OwnedIsolate`/`Cx` and its
  extensions that survives the start, written by a derived `Persist`.
  - The derive sits beside the existing `#[derive(Trace)]`, so a field
    without it is a compile error, as a field without `Trace` is now.
  - Fields that are per-process by nature (connections' file
    descriptors, the temporary directory, locale handles, the JIT engine,
    which does not exist yet at the end of a start) are
    `#[persist(rebuild = "...")]`. Their rebuild runs at load, as the
    front end runs it today.
  - **Stage-2 rebuild contract (connection and DLL tables):** open
    connections (standard `stdin`, `stdout`, `stderr`, plus any open
    connection's id external pointer and finalizer weak reference) and
    loaded DLLs (`getLoadedDLLs()`, `NativeSymbolInfo` external pointers,
    `DLLHandle` / `DLLInfoReference` handles, and their weak references)
    are process state rather than self-contained heap objects. Stage 0
    marks every such object as a `rebuilt` volatile entry
    (`connections.rs`, `rdynload.rs`, `memory.rs`). Stage 2 must rebuild
    both tables at image load before any R code runs: recreate the
    connection table and its finalizers, reload the recorded DLLs
    (`dlopen` and `R_init_<pkg>`), and relocate binary-relative external
    pointers by the binary's load address.
- **Addresses:** the image is written for a fixed address range: one
  64 KiB-aligned region, the same for every image of a build. A load maps
  it there with `MAP_FIXED_NOREPLACE`.
  - If the range is taken, the load relocates from a relocation bitmap.
    The measured cost is 22.4M instructions at the default start's
    size.
  - Words that point into the binary (NativeSymbolInfo's function
    addresses, any IR word that names a Rust function) are recorded
    separately. They are relocated by the binary's load address at every
    load, a few hundred words.

### The boundary and the key

A start is snapshotted at one of two boundaries:
1. **After `.OptRequireMethods`:** base, the system profile, and methods
   if it is among the default packages. This boundary holds with site and
   user profiles too, which GNU R runs after it.
2. **After `R_init_jit_enabled`:** the whole start, when there is no site
   profile, no user profile, no `.RData` and no `.First`. This is the case
   for `--vanilla`, for `Rscript` without a profile, and for parallel's
   workers on a machine with no `~/.Rprofile`.

At load, the same start is recognized by its inputs. The run that writes
an image records them:
- every environment variable read (name and value, unset included);
- every file read: path, size, mtime, inode, and for the tree's files its
  stamp;
- every file the start looked for and did not find: a failed open, an
  existence test (`file.exists`, the front end's `is_file()`, which is how
  `base::after_profile` picks the local or the home profile), a directory
  listing. Boundary 2's conditions (no site or user profile, no `.RData`)
  are such entries, so a `.Rprofile` made later is a miss;
- the working directory, for every relative path among those;
- the command-line options that the start reads;
- the locale categories;
- `R_HOME`;
- the build ID.

The record is a hook at each place the start's code reads the outside
world: `Sys.getenv`, `getenv` in the front end, file reads, `Sys.info`,
`interactive`, and the rest. These are found by an audit and kept honest
by a test (stage 0).

- **Inputs that cannot be compared** (the clock, the PID, a random draw,
  `tempdir()`'s name) make the start unsnapshottable. The record names
  them, and that start gets no image.
- **Unseen native reads limit:** `robigo-inputs`, the per-crate
  `clippy.toml` lists, and `scripts/check-start-inputs.py` close direct
  reads for robigo's own crates only. Native C/C++/Fortran code in a
  package calling `fopen` directly, or a third-party library mapping a
  file, is not visible to the gateway. Therefore an image boundary is
  taken before any package's native code runs, or the start is not
  snapshotted.
- **Locale definition files:** `newlocale` records each category's
  resolved locale name together with the `nl_langinfo`/`localeconv`
  values R code observes (`CODESET` for `LC_CTYPE`, the `localeconv`
  numeric and monetary items for `LC_NUMERIC`/`LC_MONETARY`, and the
  date/time strings for `LC_TIME`), alongside `/usr/lib/locale/locale-archive`,
  `/usr/lib/locale`, and `/usr/share/locale/locale.alias` (to catch
  system archive or collation-table rebuilds). It does not attempt to
  port glibc's internal locale-name normalization to `stat` individual
  files under `/usr/lib/locale/<dir>/`: comparing the returned
  `nl_langinfo`/`localeconv` values directly tracks what R code sees and
  works under custom `LOCPATH` and across distributions without coupling
  to glibc's private directory layout.
- **`robigo CMD ...` and replay safety:** `robigo CMD ...` replaces the
  process with GNU R's `bin/Rcmd` via `exec`; no R start runs and no
  start image is used. For `system()` commands (`cmd`) and dynamic
  library lookups (`dlopen`) recorded during a start, comparing an
  unauthenticated record file (`ROBIGO_START_INPUTS_COMPARE`) never
  re-runs recorded commands or re-loads recorded objects unless the
  caller explicitly opts in (`ROBIGO_START_INPUTS_COMPARE_EXEC=1`);
  otherwise those entries report as differing. Stage 2 will only replay
  such entries from HMAC-authenticated cache files.
- **The key** is a hash of the record.
- **A load** recomputes every recorded input (a few dozen `getenv` and
  `stat` calls) and compares. Any difference is a miss, and the start
  runs as today.

### Where images live, and trust

As `.rtc` and the native-code cache (`docs/code-cache.md`):
- **Location:**
  - `${XDG_CACHE_HOME:-~/.cache}/robigo/start/<build-id>/<key>.rsi`,
    used only if the directory is the user's, mode 0700, not group- or
    world-writable;
  - optionally also `<R_HOME>-cache/start/`, written by the tree's
    builder for its canonical configurations and read-only to users.
  - Never from a package library or a tarball. `ROBIGO_START_IMAGE=0|1|verify`
    turns it off or on, or verifies.
- **Writing:**
  - the state is captured at the boundary, not at the session's exit: by
    then the script has changed the heap (frozen objects are writable
    through the barrier) and the isolate's state;
  - a start that missed and is snapshottable `fork`s at the boundary. The
    child holds the boundary's state copy-on-write, writes and publishes
    the image, and `_exit`s. The parent goes on at once. The start has one
    thread at the boundary (the JIT engine does not exist yet); a process
    that has more (an embedding host) writes no image;
  - the capture's cost (the `fork`, and the parent's copy-on-write faults
    while the child lives) is part of every stage's cold-start gate, in
    wall time as well as instructions. It is not measured yet (stage 2);
  - into a temporary file in the same directory, then `rename`d. A file
    is never written in place, so a mapping never sees it change.
  - Two writers of one key write the same state.
- **Integrity:** the header and the tables are checksummed with a keyed
  hash: a per-user secret in the directory, as `.rjc`'s. That holds:
  - magic, format and heap layout version, build ID, key, address range;
  - the list of binary-relative words;
  - the `Persist` state.

  The body (the objects) is not hashed at load. Hashing 16 MB would cost
  10–30M instructions, the price of what the image saves. It is protected
  by the directory rules and the rename discipline, as a shared library is
  by ld.so's.
- **Damage:** a body damaged by a bad disk or a hostile user of the same
  account is not detected. That user can already edit `~/.Rprofile` and
  base.rdb's cache. `.rtc` reasons the same way.
- **A truncated file:** truncation under a live mapping cannot happen
  through robigo's writers. A `SIGBUS` handler for the image's range
  turns any other truncation into "robigo: the start image <file> was
  truncated while in use", not a silent crash.
- **Unwritable directory:** no image, silently.
- **Corrupt header or tables:** a miss, and the image is rewritten.

### Interaction with what exists

- **The boot freeze:**
  - the image's frozen blocks *are* the frozen boot heap (its ordinary
    segment is ordinary heap). Their objects are immortal and
    frozen, the barrier logs stores into them, and the frozen-reachability
    pass and the late freeze work on them as they do now;
  - the image's frozen blocks are never swept; its ordinary blocks are
    collected as any block is: the first collection after a load is full,
    and their survivors are old after it;
  - a thawed object in an image block stays allocated until the process
    ends: frozen garbage is rare (`freeze-garbage-detach.R`) and bounded
    by the image.
- **The moving collectors** (`ROBIGO_GC_MOVE`) are debug modes that are
  chosen before the boundary. With an image they are refused, as the
  freeze check is under a mover now. CI's mover jobs run with
  `ROBIGO_START_IMAGE=0`.
- **`.rtc` and #1211:** code objects already in the boot heap are in the
  image, so a start with an image translates and materializes nothing it
  translated before the boundary. #1211 still matters for `library()`
  after the start and for starts with no image.
- **The C API:** `R_NilValue` and the other exported globals are set from
  the image's shared segment before any package code runs, as they are
  set at `Core::new` now.

### Verification

- **`ROBIGO_START_IMAGE=verify`:** runs the start as today. It also maps
  the image in a second isolate and compares the two states:
  - the heap is compared as a graph, by structure from the same roots;
  - the `Persist` state field by field.

  A difference fails, and names the first differing path. rt-ci runs the
  rdb-boot conformance slice in this mode, and once more with images on
  and off, which must give identical output.
- **A mutation script** (as `rt-tcache-mutate.py`) damages header and
  tables. Every damaged image must be a miss.
- **An input-record test:** every `.Internal` and C entry that reads
  process state is either recorded or listed as unsnapshottable. The
  test fails on a new one that is neither, as
  `scripts/check-sexp-safety.py` fails on a new unsafe signature.

## Staged plan

Every stage keeps the cold numbers, in two measurements:
- `scripts/rt-startup.py` with images off holds the 0.5% gate;
- from stage 2 on, a cold start that misses with images on, so that it
  captures and writes one, is compared with the images-off start:
  instructions within the same 0.5%, and wall time (the `fork` and the
  copy-on-write faults are the kernel's, which callgrind does not count)
  within 1 ms at the median of 30 runs.

Warm numbers are reported beside them, never in place of them.

| stage | content | gate |
|---|---|---|
| 0 | The input record: `ROBIGO_START_INPUTS=FILE` writes every input the start reads, with its value and whether it can be compared, and the test that keeps the list complete. | For the three canonical starts (NULL, utils + stats, the default six), under `--vanilla`: the record lists 0 inputs that cannot be compared, or names each one and the change that removes it. |
| 1 | Heap image in `robigo-heap`: write the frozen boot heap, the ordinary objects the persisted state reaches, arena and shared segment; map at the fixed range, relocate on collision; the image's frozen blocks frozen and never swept, its ordinary blocks collected as any block, the first collection after a load a full one. Unit tests round-trip a heap through a file in-process. | Heap tests round-trip; a relocated load and a fixed one give identical heaps; mutation of headers and tables gives a miss. |
| 2 | `Persist` for the isolate state; start image at boundary 1 for `R_DEFAULT_PACKAGES=NULL`; `ROBIGO_START_IMAGE=verify`. | `rt-startup.py` NULL start, warm: 66.4M → ≤ 15M instructions. Cold: within 0.5%. rdb-boot conformance identical with images on, off and under `verify`. |
| 3 | Boundary 1 with methods, boundary 2 for starts with no profiles; images in the user cache, captured at the boundary by a forked writer; pruning of other build IDs. | Warm default start (six packages): 578.5M → ≤ 60M instructions, wall ≤ 30 ms on the ledger's VM (162.2 ms today). Warm utils + stats start: 221.6M → ≤ 30M. Peak RSS not above today's (46.1 MB and 32.5 MB). Conformance as in stage 2. |
| 4 | Tree-built images in `<R_HOME>-cache/start/` for the canonical configurations, the nightly tarball's included. | A fresh unpack runs its first default start from the tree's image when its path matches, else from the user cache's after one run. |

## When to revisit per-record images and the cheaper steps

Build per-record images (design (a) above, with `.rtc`'s file family and
key) when either of these holds. Each is measured with
`scripts/lazyload-census.py`.
1. **After stage 3,** the lazy-load fetch is **≥ 25%** of the median
   `library()` marginal cost over the G4 package suite's loads in a
   default session. Today it is 11–15% on R6, glue and rlang.
2. **Start images miss often:** at least a third of real starts miss
   (profiles that read changing inputs, unsnapshottable starts), measured
   on the dogfooding scripts, and the fetch is still ≥ 20% of those
   starts.

Build the zstd sidecar if (a) is built (as its first step) or if inflate
alone is ≥ 10% of a measured `library()` workload.

## Follow-ups

1. **Start image, stage 0 and 1:** the input record and the heap image
   format (issue text in the PR description).
2. **Start image, stages 2–4.**
3. **`library()` after the start is R-level namespace setup.**
   `methods::cacheMetaData` (229–326M), `registerS3methods` with methods
   attached (175M at the default start, of which 91M is not fetching),
   `assignNativeRoutines` (33–57M) and `lazyLoadDBexec` (13–55M).
   - Measure each against GNU R's same R code. The per-phase split above
     comes from a robigo-only probe, so it has no GNU R column yet.
   - Find where robigo's VM or builtins pay more.
   - This is G8's or G3 polish's, not G6's.
4. **#1211 stands as filed.** The start image takes the start's share of
   it. `library()` keeps the rest.
