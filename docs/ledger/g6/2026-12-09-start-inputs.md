## 2026-12-09: a start's inputs, recorded and compared (G6 stage 0, #1219)

Stage 0 of the start image (`docs/namespace-snapshot.md`, "Staged plan"):
`ROBIGO_START_INPUTS=FILE` writes every outside input a start reads, at
both boundaries, and `ROBIGO_START_INPUTS_COMPARE=FILE` recomputes a
record's inputs and compares them. No image is written or loaded.

### What changed

- **`crates/robigo-inputs`**, a new crate (dependency: `libc`), is the one
  way the runtime reads the process's outside world: the environment, the
  file system, the clock, the pid, randomness, terminals, the C library's
  locales, `dlopen`, `uname`, the password and group databases, `glob`.
  `record.rs` is the record (`Record`, `Entry`, `Comparison`, `Now`), its
  text format and its recomputation; `sys.rs` the unrecorded observations
  that both a recording read and a recomputation make; `lib.rs` the
  recorder and the gateway functions. Off, a gateway read costs one
  relaxed atomic load more than the call it wraps.
- **The gate is the type system's, through clippy.** Each crate a start
  runs (robigo-heap, -rtcore, -rtbuiltins, -rt, -rtapi, -syntax,
  -numerics, -text) has a `clippy.toml` whose `disallowed-methods` lists
  the 89 `std` and `libc` functions that read process state. Clippy
  resolves each call's path by type, so `Path::exists` on any path, a
  `use`d `File::open` or a re-export are all caught, and CI's clippy runs
  with warnings as errors. A site that keeps a direct call says why on
  its `#[allow(clippy::disallowed_methods)] // inputs: REASON` (a write, a
  file read after the last boundary, a read recorded by a `note_*` call
  beside it). Tests, examples and build scripts allow it file-wide; crate
  roots allow it for `cfg(test)` only.
- **`scripts/check-start-inputs.py`** (run by `scripts/lint.sh`, its test
  `scripts/test-check-start-inputs.py` by `scripts/lint-job.sh`) keeps
  that gate whole: every gated crate's `clippy.toml` lists every
  function of the inventory, every workspace crate is gated or exempt
  with a reason, every allow has a reason, no C source calls a C library
  read without an `/* inputs: */` note, and no Rust source declares a C
  library read itself in an `extern "C"` block (`libc::tzset`,
  `getlogin_r`, `secure_getenv`, `random` and `clock` are not bound by the
  libc crate for linux-gnu, so clippy's list cannot name them; the rule
  found three such declarations: `tzset` and `getlogin_r` in rtcore's
  clib.rs, `dlopen` in numerics).
- **Why clippy and not a script that greps calls, or a single module
  boundary alone.** A grep misses `use` forms, method calls on `Path`
  and re-exports; the first clippy run after the mechanical rewrite found
  about 40 sites a grep had missed (`File::open` after `use std::fs::File`,
  `Instant::now` after `use std::time::Instant`, `set_current_dir`, a
  `ReadDir` type). A module boundary alone (only robigo-inputs links
  `libc`) is impossible: the runtime needs `libc` for everything else.
  The clippy list makes "not routed and not allowed with a reason" a
  compile-time error in the crates' own CI job, and the script makes
  removing the list or an unexplained allow a lint error.
- **The two boundaries** call `robigo_inputs::boundary`: after
  `.OptRequireMethods` (`crates/robigo-rt/src/base.rs`) and after
  `R_init_jit_enabled`, the end of `setup_Rmainloop`
  (`crates/robigo-rtapi/src/boot.rs`). Each writes the record so far as a
  section, atomically (a temporary file renamed).
- **The compare point** is in the front end (`cli.rs` `run`), after the
  options, the Renviron files and the locale are settled and before the
  isolate is made: where stage 2 will look for an image. The front end's
  settled values are `given` entries (`build`, `front`, `boot`, `R_HOME`,
  `opt.environ`, `opt.site-file`, `opt.init-file`, `opt.restore`,
  `opt.quiet`, `opt.echo`, `opt.interactive`, `opt.r-mode`), compared as
  given. The whole command line is `given argv` only in a start that calls
  `commandArgs()` before a boundary (a profile may): another `-e` or
  script is otherwise no different start.
- **Child processes are a gated read.** `std::process::Command::new`,
  `popen`, `system`, `exec*` and `posix_spawn*` are on the list;
  `robigo_inputs::command(program, why)` makes a `Command` and records a
  `volatile child` entry. `system(cmd, intern=)`, which the default start
  runs (`utils:::.osVersion()`: `Sys.which("uname")`, then
  `system("uname -a", intern = TRUE)`), is a compared input instead: the
  `cmd` entry keeps the command, its exit status and the digest of what
  it printed, and a comparison runs it again.

### The record

Version 1, one entry per line, fields separated by spaces, each field
escaped (`%HH` for a byte at or below a space, above `~`, `%` and `"`;
`""` for empty). Sections are `boundary NAME` ... `end NAME COUNT`, each
cumulative. Entry kinds:

| line | input |
|---|---|
| `env NAME VALUE`, `env-unset NAME` | a variable read (first read; one the start set itself is no input after) |
| `env-all COUNT DIGEST` | the whole environment as the process received it (`Sys.getenv()`) |
| `file`/`lfile PATH KIND MODE SIZE MTIME_NS INO`, `file-absent`/`lfile-absent PATH ERRNO` | a file read or looked for (`lfile`: without following a link) |
| `test KIND PATH 0/1` | a yes-or-no question about a path and the answer the start got: `access:MODE` (`file.access()`), `writeable-dir` (`R_isWriteableDir`), `exists` (`file.exists()`, `R_FileExists`), `is-file`, `is-dir` (`dir.exists()`, `list.dirs()`) |
| `info PATH KIND MODE SIZE MTIME_NS INO CTIME_NS UID GID ATIME_NS`, `info-absent` | a file `file.info()` reported (and so `file.mtime`, `file.size`, `file.mode`): every `stat` field it returns |
| `owner PATH KIND MODE SIZE MTIME_NS INO CTIME_NS UID GID` | `info` without the access time: `file.info()` of a file the start had read before (below) |
| `dir PATH COUNT DIGEST`, `dir-absent` | a directory listed (its names) |
| `glob PATTERN FLAGS COUNT DIGEST`, `glob-error` | a `glob(3)` (`Sys.glob`, `.libPaths()`) |
| `lib PATH ...`, `lib-absent` | each shared object loaded, at each boundary |
| `dlopen NAME FILE`, `dlopen-absent NAME` | the dynamic linker's search for a name |
| `cwd PATH` | the working directory, before the first relative path |
| `exe PATH`, `realpath`, `readlink` | the binary, resolved paths |
| `tty FD 0/1` | `isatty` |
| `fact KEY VALUE` | uid, euid, gid, groups, umask, `sysconf`, `uname`, the login name, password/group database entries |
| `locale MASK NAME RESULT`, `locale-absent` | a locale made with `newlocale` (for `""`, the variables it read are `env` entries) |
| `given KEY VALUE` | a value the front end settled |
| `cmd COMMAND INTERN STATUS LEN DIGEST` | a `system()` command (`sh -c`): its status and output |
| `volatile KIND WHAT SITE DISPOSITION` | an input that cannot be compared |

Each consumer records what R code can see through it, and no more and
no less. A read sees the content, recorded as the type, size, mode and
mtime (`file`). A question with a yes-or-no answer records the answer
(`test`), and a comparison asks the question again. `access(2)` answers
from more than any `stat` holds: a read-only mount, ACLs, capabilities,
immutable flags. An earlier version recorded the inputs (the `stat`, the
owner and group, the change time, and the process's ids as `fact uid`,
`gid`, `groups`), and a file system remounted read-only compared `same`
while `file.access(F, 2)` went from 0 to −1 (transcript below). An
existence test does not see a file's size or times, so a record of them
was stricter than what R saw. `file.info()` hands R code the atime,
ctime, uid and gid too (`info`). The narrow entries leave out the atime
on purpose: the start's own reads move it, so a record holding it would
differ from itself.

The `test` entry has its own key, so a file that is tested and then read
gets both entries. Before, the read's `file` entry was dropped as a
second observation of the test's.

The atime `file.info()` returns is compared, with one exception. The
recorder keeps the inodes the start has read (opened for reading,
listed, loaded with `dlopen`, and the binary and its libraries from exec).
If `file.info()` asks about one of those, the atime it saw may come from
the start's own read. A comparison made before the start cannot predict
that, so the entry is written as `owner` and a `volatile clock ... blocks`
names the atime. `data/start-inputs/a2.sh` checks this on tmpfs mounts
(three comparisons after one record, each comparing start writing the
record the next one compares with):

| profile | `strictatime` | `relatime` | `noatime` |
|---|---|---|---|
| `file.info(F)` | same, same, same | same, same, same | same, same, same |
| `file.info(F); readLines(F)` | differ, differ, differ | differ, same, same | same, same, same |
| `readLines(F); file.info(F)` | blocks ×3 | blocks ×3 | blocks ×3 |

(F was touched two days back first, so `relatime` moves its atime on the
first read and then not within a day.) A miss is safe; a `same` is
claimed only where the start cannot have moved the atime before it
looked.

A `volatile` entry's disposition is `blocks` (the start gets no image),
`process:NOTE` (process-local, such as a duration or a pid used only as a
unique name, which never reaches the persisted state) or `rebuilt:NOTE`
(persisted state that stage 2 must make again, and how).

### The three records

Release build of `1860662e0` (`scripts/build.sh`), on a Colab VM (2 cores,
Ubuntu 24.04, glibc 2.39, running as root), started by `data/start-inputs/r1.sh`:
`env -i PATH=... HOME=/root/h LANG=C.UTF-8 [R_DEFAULT_PACKAGES=P]
ROBIGO_START_INPUTS=FILE robigo --vanilla -e 1`, in an empty working
directory. The records are in `data/start-inputs/` (`none.rec`,
`us.rec`, `default.rec`).

| start | `methods` inputs | `start` inputs | the `start` section, by kind |
|---|---|---|---|
| `R_DEFAULT_PACKAGES=NULL` | 168 | 188 | 104 env-unset, 3 env, 24 file, 6 file-absent, 4 realpath, 13 volatile, 12 given, 8 locale, 6 fact, 5 lib, 1 glob, 1 exe, 1 dir |
| `utils,stats` | 168 | 257 | 108 env-unset, 3 env, 1 env-all, 65 file, 19 file-absent, 12 realpath, 13 volatile, 12 given, 8 locale, 6 fact, 5 lib, 2 cmd, 1 glob, 1 exe, 1 dir |
| default six | 186 | 285 | 110 env-unset, 2 env, 1 env-all, 81 file, 26 file-absent, 15 realpath, 14 volatile, 12 given, 8 locale, 6 fact, 5 lib, 2 cmd, 1 glob, 1 exe, 1 dir |

What they read, in short:

- **Environment.** About 110 variables, almost all found unset: the
  `R_*` and `_R_*` switches base and the profiles test, `LANGUAGE`,
  `TZ`, `TMPDIR`, `R_LIBS*`. `env-all` appears once `utils` loads
  (its `.onLoad` calls `Sys.getenv()`).
- **Files.** The tree's lazy-load databases and `.rdx`/`.rdb` pairs, the
  packages' `DESCRIPTION`/`Meta` files, `etc/Renviron`,
  `library/base/R/Rprofile`, the site files looked for and not found,
  `/etc/os-release` (`utils:::.osVersion()`), `/usr/lib/locale`.
- **Facts.** uid, euid, the page size, `uname()` (`Sys.info()`, which
  `.expand_R_libs_env_var` calls), the login name (none: no terminal),
  `pw-name:0` (`Sys.info()`'s `user`).
- **`glob`.** `.libPaths()`'s `Sys.glob` of the user library (no match).
- **`cmd`.** `utils:::.osVersion()` runs `Sys.which("uname")`
  (`/usr/bin/which 'uname' 2>/dev/null`) and `system("uname -a",
  intern = TRUE)`.
- **`cwd`.** None: a `--vanilla -e 1` start uses no relative path. The
  non-vanilla start in the CLI test does (`.Rprofile`, `.RData`) and
  records it.

A second start with the record as `ROBIGO_START_INPUTS_COMPARE` said
`same` at both boundaries for all three (`data/start-inputs/*.compare.txt`:
`methods: same (168 inputs)`, `start: same (188 inputs)`, and so on), and
its own record was byte-identical to the first (`cmp`).

### The gate, item by item

1. **Zero blocking inputs.** No `volatile ... blocks` entry in any of the
   three records (each `volatile` entry is listed below with its
   disposition). The CLI test `the_canonical_starts_compare_equal`
   asserts this for all three starts at both boundaries.
2. **A second start compares equal; each change differs**
   (`crates/robigo-rtapi/tests/start_inputs.rs`, quick profile):
   - `the_canonical_starts_compare_equal`: all three, `same` at both
     boundaries, identical records.
   - `a_changed_variable_or_locale_differs`: an `R_` variable the start
     found unset, set to `x`, differs at `start`; another `HOME` differs;
     `LC_ALL=C` differs at `methods`, with the `locale` entry named.
   - `a_start_up_file_created_or_touched_or_another_directory_differs`
     (a non-vanilla `--no-echo --restore -e 1` start): `work/.Rprofile`,
     `home/.Rprofile`, `home/.Renviron` and `work/.RData` created, each
     differs; another working directory differs (`cwd`); a `.Renviron`
     the start read, touched, differs.
   - `the_command_line_is_an_input_once_commandargs_reads_it`: `-e 2`
     against a `-e 1` record is `same`, until a `.Rprofile` calls
     `commandArgs()`; then `given argv` differs.
   - `file_info_sees_the_access_time_and_the_mode`: a `.Rprofile` that
     calls `file.info(F)` compares `same` twice. `touch -a F` makes it
     differ, and so does `chmod 600 F` after a fresh record.
     `readLines(F)` before `file.info(F)` cannot be snapshotted (`!
     volatile clock` naming F).
3. **Independent completeness evidence**: strace and an `LD_PRELOAD`
   getenv logger, below.
4. **Instructions with the recorder off**: +0.08% and +0.06%, below.
5. **Tests**: the record type's unit tests (`robigo-inputs`, 7), the CLI
   test above (5), and `scripts/test-check-start-inputs.py` (46 cases).

### Inputs that cannot be snapshotted, and their dispositions

Every `volatile` entry in the three records. None blocks.

| kind | what | site | disposition |
|---|---|---|---|
| clock | the session's start time (`proc.time()`'s origin) | rtcore `limits.rs:38` | rebuilt: set again when an isolate is made |
| clock, pid | `srand(TimeToSeed())` at startup | rtbuiltins `sysutils.rs:739` | process: the C library's `rand` state, outside the heap; a draw is recorded where it is made |
| tempdir | `InitTempDir`, the session's `tempdir()` | rtbuiltins `sysutils.rs:779` | rebuilt: made by the front end on every start, with `R_SESSION_TMPDIR` |
| pid | the temporary directory's owner | rtcore `isolate.rs:1038` | process: a fork check |
| pid | a text-domain name nothing binds | rtcore `clib.rs:1940` | process: a lookup key, never kept |
| extptr | a connection's id | rt `connections.rs:5067` | rebuilt: a count, made again with the connection table |
| weakref | a connection's finalizer | rtapi `connections.rs:45` | rebuilt: with the connection table |
| extptr | a code address in the binary | rtapi `memory.rs:273` | rebuilt: relocated by the load address |
| extptr, weakref | the DLL table (`getLoadedDLLs()`, `NativeSymbolInfo`) | rtapi `rdynload.rs:784`, `:969`, `:1139`, `memory.rs:295` | rebuilt: made again by loading the same DLLs (`dlopen`, `R_init_<pkg>`) |
| clock | a collection's start (default six only) | heap `gc.rs:3730` | process: a duration for `ROBIGO_GC_STATS` |

Sites that would block, which no canonical start reaches: a weak
reference or finalizer made by C code (`R_MakeWeakRef`,
`R_RegisterCFinalizer`), `reg.finalizer`, an unserialized `WEAKREFSXP`, a
custom connection's external pointer, a child process other than
`system()` (`pipe()`, `file.show`, `edit`, a timed `system()`, the
PostScript device's and AFM reader's children, `R_system`/`R_popen`), a
`mkdtemp` in a test.

The two `rebuilt` duties fall on stage 2: an image must make the
connection table and the DLL table again (and the extptrs and weak refs
in them) when it loads. Neither is a design change, but both are code
stage 2 must write (follow-up issue below).

Removed during this work rather than given a disposition: `uname`, the
login name, the password database and `Sys.glob` were blocking reads in
the first run and are now compared (`fact`, `glob`); the profile's two
child processes are compared `cmd` entries.

### Cross-check against strace and getenv

`data/start-inputs/r1.sh` ran each start a third time under `strace -f`
(`%file,%process,%clock`, the ids, `getrandom`, `uname`, `sysinfo`,
`prlimit64`) with `data/start-inputs/getenvlog.c` preloaded (it logs
every `getenv`, `secure_getenv`, `setenv` and `unsetenv`).
`data/start-inputs/xcheck.py` lists every path the process touched and
every variable it read before the record's last write that the record
does not name, and classifies each (`*.xcheck.txt`). Nothing is
unexplained. (The first line of each `*.xcheck.txt` counts the entries of
both boundary sections, and the second section repeats the first's, so
most entries count twice: the default record holds 285 distinct entries,
not 473. Nothing below uses that line.) For the default six:

| what strace saw, not in the record | count | why it is no input of its own |
|---|---|---|
| `readlink` of each component of a `realpath()` (EINVAL) | 8 | the result is a `realpath` entry |
| the two `cmd` children's own reads (loader, locale, `which`'s `PATH` search, `uname(2)`) | 37 | inside a `cmd`, which a comparison runs again |
| `statx` of an open descriptor | 1 | the file is recorded |
| `getrandom` | 2 | std's hash seeds, process-local |
| the locale files behind `newlocale` | 16 | `locale` entries; `/usr/lib/locale` and the archive are recorded |
| `/etc/ld.so.cache`, `/etc/ld.so.preload` | 2 | the loader; its results are `lib`/`dlopen` entries |
| `/proc/self/maps` | 1 | the main thread's stack bounds, process-local |
| `/etc/nsswitch.conf`, `/etc/passwd`, `/proc/self/loginuid`, `/` | 4 | the name service behind `getpwuid_r` and `getlogin_r`; their results are `fact` entries |
| `uname(2)` | 1 | `fact uname` |

getenv: 195 calls, 115 names, before the boundary; 112 `env`/`env-unset`
entries plus `env-all`. The other three are the recorder's two variables
and `_R_NS_LOAD_`, which `loadNamespace` sets before it reads it (a
value of the start's own). `NULL` and `utils,stats` are the same, minus
the children for `NULL`, which never runs `.osVersion()`.

The cross-check found two gaps in an earlier run, both closed before
these records: the profile's child processes (now `cmd`), and
`_R_NS_LOAD_` (the classifier now treats a write before the read as the
start's own).

### Measurements

Measured again after the review fixes (#1219: the `info`/`owner` entries,
the lazy `read_dir`, the recorder-only reads). The Colab VM had 8 cores
(Ubuntu 24.04). Release builds by `scripts/build.sh` of base `a1652ca9b`
and of the branch at its `fix(inputs)` commit, each with its own target
directory. `scripts/rt-startup.py --trees --starts rdb-jit,rdb-nojit
--runs 5` ran with the recorder off (15 layout shifts each; script
`data/start-inputs/m2.sh`):

| start | base instructions | branch, recorder off | change |
|---|---|---|---|
| `rdb-jit` | 66,326,937 | 66,374,426 | +0.072% |
| `rdb-nojit` | 40,541,881 | 40,584,988 | +0.106% |

The shift-to-shift spread is about 230k instructions (`rdb-jit`) and
190k (`rdb-nojit`), larger than either change, and both are well within
the 0.5% gate. Peak RSS: 18,336 → 18,668 KiB and 15,916 → 16,176 KiB,
from the bigger binary's text. The malloc peak is unchanged
(−11 and −14 bytes).

**System calls with the recorder off** (`strace -f -c`, base and branch,
two runs each, `env -i ... robigo --vanilla`; `data/start-inputs/s1.sh`). `data/start-inputs/s1.R`
makes a 20×20 directory tree with 1,000 files and runs `list.dirs()`
(recursive and not), `unlink(recursive = TRUE)`, 2,000 rounds of
`file.access()`, `file.exists()` and `Sys.getenv("HOME")`, and 200 rounds
of `Sys.getenv()`. The base made 18,414 and 18,413 calls; the branch made
18,414 and 18,414. Every system call's count is equal (statx 7,062,
openat 2,032, access 2,005, getdents64 1,688, ...), with no
`getuid`/`geteuid`. A plain `-e 1` start: base 1,440 and 1,435, branch
1,434 and 1,439.

What the review fixes removed with the recorder off (the audit of every
gateway function and every changed call site against base):

- `read_dir` read a whole directory into a buffer before returning it:
  `list.dirs()`'s preliminary open check scanned the directory twice, and
  `R_unlink` held whole entry lists down the tree. Now it returns std's
  lazy iterator (`robigo_inputs::ReadDir`) and collects only while
  recording.
- `read` and `read_to_string` opened the file and called `read_to_end`
  without std's size hint (an extra `lseek`, and a buffer grown in
  steps). Now they are `std::fs::read`/`read_to_string` themselves.
- `file.access()` and `R_isWriteableDir` called `getuid()` and
  `geteuid()` every time; `note_access` now reads them only while
  recording. (Since R2-1, below, there is no `note_access`, and the ids
  are not read at all.)
- `readlink` (`Sys.readlink`) and the LAPACK library's path built a
  record entry on every call: two copies of the path and a clone of the
  result. Now they do so only while recording.
- `localeconv_for` (`Sys.localeconv()`) made and freed an extra
  `newlocale(LC_MONETARY)` on every call. The probe now runs only while
  recording.
- `R_fopen` and the `fopen` behind `R_fopen` in `sysutils.rs` measured
  both C strings (`strlen`) before checking the recorder. Now they check
  it first.
- `env_vars` copied the environment a second time; it no longer does.
- The `note_*` hooks (`note_time_zone`, `note_fopen`,
  `note_file_read`, `note_dir_listed`, `note_path_written`,
  `note_env_written`, `note_env_read`, `note_access`) were out-of-line
  calls. Each is now an inlined recorder check, with the recording work
  in a separate cold function.

Nothing else in the gateway does more than the call it wraps. That
includes `open`, `open_with`, `metadata`, `exists`, `is_file`,
`canonicalize`, `read_link`, `current_dir`, `current_exe`, `temp_dir`,
`var_os`, `vars_os`, `is_terminal`, `newlocale`, `glob`, `dlopen`,
`uname`, `passwd`, `sysconf`, `umask` and `pid`. `umask` reads
`/proc/self/status`, as base's `umask_get` did.

The numbers below were taken at `1860662e0`, before the review fixes, on
a 2-core VM (`data/start-inputs/m-base.json`, `m-new.json`).

**Recording on** (`rdb-inputs`: `rdb-jit` with `ROBIGO_START_INPUTS`
set): 70,354,279 instructions, +6.0% (+4.0 M) over the same start off;
peak RSS 18,776 KiB (+196 KiB). Where the instructions go was not
profiled.

Wall time, `hyperfine -N --warmup 3 --runs 30`, `--vanilla -e 1`
(median ms; the VM is noisy, so standard deviations are 2 to 49 ms):

| start | off | on | compare |
|---|---|---|---|
| `NULL` | 30.4 | 32.2 | 31.2 |
| `utils,stats` | 96.1 | 102.8 | 137.9 |
| default six | 194.9 | 210.7 | 200.3 |

A comparison runs the two recorded `cmd`s again, about two `fork`/`exec`s;
the `utils,stats` compare's 40 ms is mostly that plus noise (the default
six's compare, which runs the same two, came out within 6 ms).

### The answer, not the inputs to it (second review, R2-1)

`note_access` recorded the file's `stat`, owner, group and change time
(`owner`) and the process's ids (`fact uid`, `gid`, `groups`). That is
not what `access(2)` answers from. A mount's read-only flag, ACLs,
capabilities and immutable flags are not in a `stat`. So a profile that
kept `file.access(F, 2)` compared `same` after F's file system was
remounted read-only, although the answer went from 0 to −1. Now every
gateway entry whose caller sees a yes-or-no answer records that answer
(`test KIND PATH 0|1`), and a comparison asks the same question again
(`sys::test`, one function for both). `robigo_inputs::access` and
`robigo_inputs::writeable_dir` make the calls themselves, so the
`#[allow(clippy::disallowed_methods)]` sites in `clib.rs` are gone. The
recorded result is 0/−1 and not the errno: R code sees only 0 or −1, so
EACCES vs EROFS must not make a start differ. The `owner` line now
means only `file.info()` without the access time.

The audit of the gateway's entries, by what the caller sees:

| entry | caller sees | recorded before | now |
|---|---|---|---|
| `access` (`file.access()`) | 0/−1 | `owner` + uid/gid/groups facts | `test access:MODE` |
| `writeable_dir` (`R_isWriteableDir`: `InitTempDir`, `tempdir(check = TRUE)`) | yes/no | `file` (via `metadata`) + `owner` + facts | `test writeable-dir` |
| `exists` (`R_FileExists`, `file.exists()`, `R_tmpnam2`'s two, the grDevices data path, the cairo checks) | yes/no | `file` (the whole `stat`) | `test exists` |
| `is_file` (the `.Rprofile` lookup, `has_base`, the builtin DLL's `DESCRIPTION`) | yes/no | `file` | `test is-file` |
| `is_dir` (`dir.exists()`, `R_IsDirPath`, `list.dirs()`, connections' directory test) | yes/no | `file` | `test is-dir` |
| `metadata`, `symlink_metadata` where the caller uses a field or a three-way answer (`file.copy`'s source mode and type, `copyFileTime`'s mtime, `dir.create`'s walk, `file()` and `fifo()` opening, tools' install, `unlink`) | a field (mode, mtime, type) or absent/file/directory | `file`, `lfile` | unchanged: these see more than a yes or no. Stricter than R code where a caller looks at one field; never looser. `file.copy`'s two tests of the destination (`rtbuiltins/platform.rs:250`, `:307`) are yes-or-no answers kept as `file`: a path the call is about to write, which a start rarely reaches |
| `file_info` | every `stat` field | `info` | unchanged |
| `read`, `open`, `read_dir`, `glob`, `canonicalize`, `read_link`, `dlopen`, `newlocale` | content, names, a path, a locale | `file`, `dir`, `glob`, `realpath`, `readlink`, `dlopen`, `locale` | unchanged: what they record (a `stat` for content, digests for names) is what the result is made of |

Nothing was loosened. A `test` entry has its own key, so a file that is
tested and then read records both: before, the read's `file` entry was
dropped as a second observation of the same key. The call sites that
became `exists`/`is_dir` (`rt/platform.rs`'s `stat_ok`, `is_dir_path`
and `dir.exists`, `connections.rs`'s `is_dir`, `R_FileExists`,
`list.dirs()`, `R_tmpnam2`) make the same single `stat` as before.

This also fixes the known `TMPDIR` defect: the session directory the
start makes in `TMPDIR` moved its times, which `R_isWriteableDir`'s
`file` and `owner` entries held. No other entry reads that directory.
`data/start-inputs/e1.sh` (Colab, 8 cores, as root on a tmpfs), the
branch before this fix (`48d446c4d`) and after:

```text
######## prev (48d446c4d)
== file.access(F, 2), then the file system remounted read-only
file.access: 0
394:owner /mnt/e1/F f 644 2 1796803029616423648 5 1796803029616423648 0 0
-- compare, unchanged:
robigo: start inputs methods: same (192 inputs)
robigo: start inputs start: same (300 inputs)
file.access: -1                                  (mount -o remount,ro)
-- compare, read-only:
robigo: start inputs methods: same (192 inputs)
robigo: start inputs start: same (300 inputs)
== TMPDIR=/mnt/e1/tmp, a start against its own record
robigo: start inputs methods: differ (2 of 194)
robigo:   - file /mnt/e1/tmp d 755 40 1796803029616423648 4
robigo:   + file /mnt/e1/tmp d 755 40 1796803030723516880 4
robigo:   - owner /mnt/e1/tmp d 755 40 1796803029616423648 4 1796803029616423648 0 0
robigo:   + owner /mnt/e1/tmp d 755 40 1796803030723516880 4 1796803030723516880 0 0
robigo: start inputs start: differ (2 of 299)
######## new
== file.access(F, 2), then the file system remounted read-only
file.access: 0
418:test access:2 /mnt/e1/F 1
-- compare, unchanged:
robigo: start inputs methods: same (204 inputs)
robigo: start inputs start: same (359 inputs)
file.access: -1                                  (mount -o remount,ro)
-- compare, read-only:
robigo: start inputs methods: same (204 inputs)
robigo: start inputs start: differ (1 of 359)
robigo:   - test access:2 /mnt/e1/F 1
robigo:   + test access:2 /mnt/e1/F 0
== TMPDIR=/mnt/e1/tmp, a start against its own record
test writeable-dir /mnt/e1/tmp 1
robigo: start inputs methods: same (203 inputs)
robigo: start inputs start: same (357 inputs)
```

(The new record has more inputs: the paths that were only tested now
also have their read recorded, as above.)

Tests: `record::tests::a_test_is_compared_by_its_answer` (a file
rewritten and a file made in the directory leave every answer the same;
`chmod a-w` changes the two `access` answers; the file removed changes
four), `start_inputs::file_access_is_compared_by_its_answer` (a profile
calling `file.access(F, 2)`: same, same after F is rewritten, differ
after `chmod a-w`, same again) and
`start_inputs::a_start_with_tmpdir_compares_equal_with_its_own_record`
(same in both sections; the directory made `0555` differs). The `chmod`
steps are skipped as root. `data/start-inputs/t1.sh` ran both test
binaries as root (8/8 and 7/7) and again as an unprivileged user, where
the `chmod` steps run (8/8 and 7/7).

Recorder off, against base `a1652ca9b` on the same VM (release builds,
own target directories): `s1.sh` made 18,415 and 18,413 system calls on
base and 18,410 and 18,413 on the branch. In the second runs every
call's count is equal. In the first runs only `brk` (46 vs 44) and
`mmap` (119 vs 116) differ, and base's own two runs differ in `brk` the
same way. `rt-startup.py --trees --starts rdb-jit,rdb-nojit --runs 5`
(`m2.sh`): `rdb-jit` 66,328,068 → 66,377,920 (+0.075%), `rdb-nojit`
40,541,607 → 40,586,961 (+0.112%). The shift-to-shift spreads are
about 230k and 190k instructions. `cargo test --profile quick -p
robigo-inputs` 8/8 and `--test start_inputs` 7/7.
`env --default-signal=INT,HUP LANG=C.UTF-8 setsid scripts/lint-job.sh`
on the idle VM: all 13 checks passed (on the code commit; the ledger
commit adds only this text and the two scripts). The first run failed
in `test-prune-target.py` only because the VM's rustup had no default
toolchain.

### Rebased onto main `ac50d68fa` (13 commits after `a1652ca9b`)

The reviewed branch (`e8db9b084`) was squashed and rebased onto
`ac50d68fa`. Fixes on top of it:

- **Main's new code and the gate.** `scripts/check-start-inputs.py` and
  both clippy runs of `scripts/lint.sh` (default and `--all-features`) pass
  on the rebased tree. The only new direct read from main was
  `getrusage` (main moved it into `robigo-heap/src/os.rs:cpu_times`). It
  is allowed there as recorded volatile by `gc.rs:proc_times`.
- **A conflict resolution undid main's change.** In the branch's
  `set_extptr_addr`, the conflict resolution kept the old `Sexp(p)`.
  Main's #1231 had changed it to `Sexp::of(p)`, because `Sexp` has two
  fields on 32-bit targets. The x86_64 build compiled it; wasm32 did not.
  It is `Sexp::of(p)` again. No other added line builds a `Sexp` by hand.
- **robigo-inputs builds for wasm32-wasip1 and macOS.** At the rebased
  commit it did not. wasm32-wasip1 gave 81 errors. `aarch64-apple-darwin`
  gave 9: `dl_iterate_phdr`, `nl_langinfo_l` and the glibc-only `LC_*`
  categories. Since this branch, robigo-numerics and robigo-syntax depend
  on robigo-inputs, so the nightly's macOS release build would have
  failed. `sys.rs` now marks each observation with the platform that has
  it, as heap's `os.rs` does:
  - On unix, the file, id, account database, `uname`, `glob`, `dlopen`
    and child-process observations.
  - On glibc Linux only, what the record needs of glibc: locale names
    through `_NL_LOCALE_NAME`, loaded objects through `dl_iterate_phdr`,
    and a handle's link map.
  - On wasm, the portable ones: `access`, `stat` tests, listings, the
    working directory, `isatty`, `sysconf` and the environment.

  A start records and compares only on glibc Linux
  (`robigo_inputs::RECORDS`). Elsewhere `init_from_env` says the two
  variables are "not implemented on this platform yet" and turns nothing
  on. Each gateway function is then the call it wraps. The observations
  only a record or a comparison makes are `sys::unrecorded()`, a panic
  that no call reaches. On wasm, the gateway entries WASI has no
  counterpart for are absent: `uid`, `euid`, `dlopen`, `uname`,
  `login_name`, `passwd`, `group_name`, `glob`, `shell` and `newlocale`.
- **Clippy's list on wasm.** The libc crate binds 23 of the listed
  functions for linux-gnu but not for wasm32-wasip1 (`dlopen`, `glob`,
  `uname`, the id, account and process calls, `getrandom`, `mkdtemp`,
  `mkstemp`). Clippy for that target warned once for each entry. Those
  entries now say `allow-invalid = true`. `check-start-inputs.py`
  (`NOT_ON_WASI`) requires the flag on exactly those 23, so a misspelt
  path still warns on Linux. Its test has two new cases, 48 in all.
- **The integration test runs.** Main's #1229 merged robigo-rtapi's
  tests into one binary (`tests/all.rs`, `autotests = false`).
  `start_inputs.rs` was in neither `all.rs` nor a `[[test]]`, so it
  would never have run, and `scripts/test-rt-ci.py` refuses such a file.
  It is now a `#[path]` module of `all.rs`. It runs in rt-ci's "crates'
  tests (quick profile)" step and in the test job's `cargo test
  --workspace`.

Checks, on a Colab VM (8 cores, Ubuntu 24.04, rust 1.100.0 as rustup's
default, `LANG=C.UTF-8`, each checkout with its own `CARGO_TARGET_DIR`):

| check | main `ac50d68fa` | branch |
|---|---|---|
| `scripts/lint-job.sh` (`env --default-signal=INT,HUP setsid`) | | all 13 checks pass |
| `cargo test --profile quick -p robigo-inputs` | | 8 passed |
| `cargo test --no-fail-fast --profile quick -p robigo-heap -p robigo-rtcore -p robigo-rtbuiltins -p robigo-rtapi -p robigo-cli` | 693 passed, 5 failed | 700 passed, 5 failed (the same 5; `start_inputs` 7/7 in `all`) |
| `cargo check -p robigo-numerics -p robigo-syntax --all-targets --target {aarch64,x86_64}-apple-darwin` | clean | clean |

The five failing tests on both are the three time-zone `fork_tests` of
robigo-rtcore and the two conformance runners (robigo-cli's and
robigo-rtapi's). The runners fail on the same 19 scripts on both: the
18 above, plus `tests/r/graphics/cairo-devices.R`. On this VM
`capabilities()` reports no jpeg, png, tiff or cairo ("X11 is not
available"), so a fresh VM without those libraries fails it.

**wasm32-wasip1**, the build and test of the heap ledger
(`docs/ledger/g5/2026-12-09-heap.md`), with wasmtime 51.0.1 and each
test in its own process (`wasmtime run BIN --exact NAME`, the names from
`wasmtime run BIN --list --format terse`). Script:
`cargo clippy -p CRATE --target wasm32-wasip1 --all-targets [--features
test-support] -- -D warnings`, then `cargo test -p CRATE --target
wasm32-wasip1 [--features test-support] --no-run`:

| | main `ac50d68fa` | branch |
|---|---|---|
| clippy, robigo-heap (`--features test-support`) | clean | clean (no warnings) |
| robigo-heap's tests | lib 79/94, heap 84/87, trace 4/4, hold_env 1/1, freeze_check_env 0/1, symbol_rule 0/1 | the same, and the same 20 tests fail |
| clippy, robigo-inputs | (no crate) | clean |
| robigo-inputs' tests | (no crate) | 5/5. The record's own tests run; the two that observe files, and the recorder's, are for unix and glibc only |

The 20 failures are the heap ledger's list: threads and caught panics,
which WASI preview 1 lacks.

**Start cost with the recorder off**, release builds by `scripts/build.sh`
of `ac50d68fa` and of the branch, `scripts/rt-startup.py --robigo-rt BIN
--trees --runs 5`, on the same VM, idle:

| start | main instructions | branch, recorder off | change | peak RSS KiB (warm) | malloc peak |
|---|---|---|---|---|---|
| `rdb-jit` | 66,322,774 | 66,379,179 | +0.085% | 18,348 → 18,612 | −7 B |
| `rdb-nojit` | 40,522,896 | 40,579,153 | +0.139% | 15,916 → 16,124 | −6 B |
| `rdb-nocache` | 82,427,970 | 82,470,084 | +0.051% | 18,108 → 18,456 | −7 B |
| `rdb-late-off` | 66,331,709 | 66,383,356 | +0.078% | 18,336 → 18,612 | −7 B |

Every start is within the 0.5% gate. The spread between the 15 layout
shifts (about 230k instructions for `rdb-jit`) is larger than every
change. These numbers were measured with the cold page cache turned off.
Since main's #1225, rss.py refuses files on overlayfs: it cannot show
that their pages left the cache. This VM's every writable file system is
overlayfs or tmpfs, and it cannot mount a loop device. So `drop_and_verify`
was made a no-op in both checkouts, the same edit on each and not
committed. Callgrind's instruction counts and DHAT's malloc peak do not
depend on the page cache. The peak RSS does: these are warm-cache
numbers, and their +1.3 to +1.9% is the larger binary's text, as before.
CI's perf-rt measures cold.

### What is not proven, and what is left

- **The locale definitions themselves.** `newlocale` records
  `/usr/lib/locale/locale-archive`, the listing of `/usr/lib/locale` and
  `locale.alias`, but not the per-category files under
  `/usr/lib/locale/C.utf8/` that strace shows it opens. A locale package
  that changes a definition in place, under the same name, would compare
  equal. The fix is a `file` entry for each `LC_*` file glibc opens,
  which needs glibc's name normalization (`C.UTF-8` → `C.utf8`) ported.
- **A `cmd` runs again in the received environment.** A comparison
  runs `system()`'s command with the environment the process received,
  not the one R had when it ran it (after `etc/Renviron`). For the two
  commands the start runs (`which uname`, `uname -a`) that changes
  nothing: `etc/Renviron` sets no `PATH`. A profile that sets a variable
  and then calls `system()` would be compared in the wrong environment.
  Stage 2 can record the child's environment digest with the command.
- **The comparison's cost.** A comparison runs every recorded `cmd`
  again, two `fork`/`exec`s for the default start. In stage 2 that run
  replaces the start's own (an image hit skips the start), so it adds
  nothing there, but it is the most expensive input to recompute.
- **The tree's files are recorded one by one** with a full `stat`,
  although `rt-home-db.sh` stamps the tree. That is the honest record
  (a file edited in the tree is seen), and its likely largest cost
  when recording (not profiled). Stage 2 may compare the stamp plus a tree-wide `mtime`
  check instead; that is a design choice for `docs/namespace-snapshot.md`.
- **The three records above predate the `test` entry.** A fresh
  record has `test` lines where these have `file`/`file-absent` lines
  for paths that were only tested (the profiles looked for,
  `library/base/R/base`). The records were not made again.
- **Reads the recorder does not see do not move an atime it knows of.**
  C code that calls `fopen` itself (not `R_fopen`), a file mapped by a
  library, or another process reading the file: in all three cases the
  `info` atime is compared as if untouched by the start. Another
  process's read makes the comparison differ, which is safe. A start's
  own unseen read before `file.info()` would not block.
- **The boundaries assume one thread.** The recorder is a global behind
  a lock; a second isolate in the same process would mix records. Only
  the front end starts recording, and it runs one isolate.
- **The suites on Colab.** `cargo test --no-fail-fast --profile quick -p
  robigo-rtapi -p robigo-cli -p robigo-rtbuiltins -p robigo-rtcore -p
  robigo-inputs` passes except for cases that fail the same way with the
  base binary on that VM: 8 ratcheted conformance scripts (in both
  conformance runs: `cairo-devices` (no X11), `io/solve`, four `linalg`
  scripts, `pcre-lookbehind-lazy-star`, `env/large-frames`), each
  byte-identical between the base and branch release binaries;
  `rust_methods_utils` under the VM's uninstalled `de_DE.UTF-8` (passes
  with `LANG=C.UTF-8`); and two load-timing flakes that pass when re-run
  (`connections_unserialize_and_startup_sigint_match_gnu_r` 3 of 3,
  `vectors/alloc-too-large`). `scripts/lint-job.sh` passes but for
  `test-scratch.py`'s signal-timing tests under the parallel load; on an
  idle VM it passes twice on the base and twice on the branch (the
  branch does not touch `scripts/scratch.py`).
  After the review fixes, on the 8-core VM, with each checkout's own
  target directory and `LANG=C.UTF-8`, the same command (without
  `robigo-inputs` on base) fails the same tests on base and branch: the
  three time-zone `fork_tests`,
  `connections_unserialize_and_startup_sigint_match_gnu_r`, and in the
  conformance runs the same 18 scripts on both (`io/solve`, four
  `linalg`, `pcre-lookbehind-lazy-star`, and twelve `tests/rt` scripts in
  `alloc`, `bytecode`, `deparse`, `jit`, `serialize`, `srcref`). Every
  other test passes on both; `robigo-inputs` 7/7 and `start_inputs` 5/5.
- **Not run:** the full corpora, `scripts/perf.py`, Windows, and macOS
  beyond `cargo check` (below). Clippy's list is checked on linux-gnu and,
  for robigo-heap and what it links, on wasm32-wasip1.

Follow-up issues:

1. *G6 stage 2: an image must rebuild the connection and DLL tables.*
   The start's external pointers and weak references for the three
   standard connections and the loaded DLLs are `rebuilt` inputs
   (`connections.rs:5067`, `connections.rs:45`, `rdynload.rs:784`,
   `:969`, `:1139`, `memory.rs:295`, `memory.rs:273`). Loading an image
   must make them again, by running the same `dlopen`s and
   `R_init_<pkg>`s and recreating the connection table, before any R
   code runs.
2. *G6: record the locale definition files `newlocale` opens.* See
   above.
3. *G6: a `cmd` entry keeps the child's environment.* See above.
