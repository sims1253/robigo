# robigo: profiling, fuzzing and dynamic analysis

How to find out what robigo (or GNU R) actually does when it runs:
valgrind's full suite, sampling profiles, the fuzzers, and the compiler's
own output. The instruction-count gate and its CI role live in
`docs/verification.md` (Performance, fuzzing); everything here runs
locally, on real workloads, where the iteration is fast.

robigo is the G3 runtime (`robigo-heap`, `robigo-rtcore`,
`robigo-rtbuiltins`, `robigo-rt`, `robigo-rtapi`), gated on GNU R 4.6.2.
Some tools below were written for the old runtime (deleted in M7) and have
not been ported; each says so where it applies.

## Which tool answers which question

| question | tool | notes |
|---|---|---|
| how many instructions did this benchmark take | `scripts/perf.py run --metric instr` | the gate; exact, repeatable |
| why do caches or the branch predictor hate this loop | `scripts/perf.py run --metric cache` | callgrind with cache and branch simulation: counters beside `instr`, estimated cycles; diagnostic, never a gate |
| which function got the instructions | `scripts/callgrind-diff.py WORK.R BASE.R UNITS` | subtracts a workload-sized base; startup cancels |
| what is a benchmark's cost made of | `scripts/callgrind-diff.py --bench NAME --causes` | instructions by cause; its map still names the old runtime's modules (below) |
| how far is an idiom from the best possible | `scripts/idiom-vs-r.py --idioms` | per iteration: robigo, GNU R and a plain-C floor; below |
| what does a start cost, and what grows during it | `scripts/rt-startup.py --robigo-rt BIN --trees [--reallocs]` | the gate's start measurement (`perf.py rt-starts`); `--reallocs` names the buffers to pre-size |
| how many allocator calls | `scripts/alloc-count.py` | `__rust_alloc`/`__rust_realloc` per benchmark |
| what does wall time really spend | `scripts/samply.sh SCRIPT.R` | perf sampling, opens the Firefox Profiler |
| where does the heap peak and grow | `scripts/valgrind.py massif` | `ms_print` graph; sees robigo-heap's chunks, not R objects |
| does robigo touch bad memory or leak outside the R heap | `scripts/valgrind.py memcheck` | below |
| what is a program's peak RSS against GNU R | `scripts/rss.py FILE.R ...` | `docs/verification.md`, Performance |
| does this input crash the parser / `readRDS` / the translation cache reader | `scripts/fuzz.py`, `fuzz/` (cargo-fuzz) | CI runs `fuzz.py parse` and `rds`; cargo-fuzz is the local, coverage-guided one |
| does robigo *behave* like GNU R on inputs nobody wrote yet | `scripts/fuzz-eval.py` | not ported to G3 yet: its oracle check requires GNU R 4.5.0 (below) |
| does code that never runs change what robigo prints | `scripts/fuzz-eval.py --emi` | equivalence modulo inputs, no oracle needed |
| why did this loop or closure (not) become native code | `ROBIGO_JIT_OPT=trace` / `report` | each decision on stderr; counts at exit |
| where in a package's C code did this error or crash come from | `ROBIGO_NATIVE_TRACE=1` | native frames to a file of their own; below |
| what is the smallest script that still fails this way | `scripts/reduce.py FILE.R` | delta debugging on GNU R's parse tree; `--corpus NAME --case ID` for a corpus case |
| what did LLVM make of this kernel | `llvm-mca`, `cargo asm`, `-C remarks` | PGO: `scripts/pgo-build.sh` |

Compare robigo and GNU R under the same tool (`--runtime gnur` in
`scripts/valgrind.py`, or the same script twice in samply): a gap in
instruction counts is an answer, a gap in cache misses or branch misses is
the next hypothesis.

## Local prerequisites

**robigo and its home.** `scripts/build.sh` builds the release `robigo`
into `.robigo/bin/robigo`. It boots from its own `R_HOME` tree, base's
lazy-load database, which `scripts/rt-home-db.sh` writes from GNU R
4.6.2's sources (`scripts/r-src.sh` fetches them):

```sh
scripts/build.sh
scripts/rt-home-db.sh --robigo-rt .robigo/bin/robigo   # -> .robigo/rt-home-db (+ -cache)
```

Without the tree a start exits 2 naming that command. robigo ignores an
`R_HOME` from the environment (GNU R's own, say), with GNU R's warning, so
a host R cannot leak its package databases into a run. Run scripts with
`R_DEFAULT_PACKAGES=NULL` (as `scripts/regen-expected.sh` and the perf
tools do) so a local `R_LIBS_USER` cannot leak the host's library tree into
the run either.

**GNU R 4.6.2.** For everything that compares against GNU R, use the
pinned oracle: the host's `R` is another version and disagrees in the last
bits.

```sh
scripts/build-oracle.sh --image 4.6.2   # docker image + ~/.cache/robigo-oracle/4.6.2/bin/{R,Rscript}
scripts/build-oracle.sh 4.6.2           # host source build -> ~/.cache/robigo-research/R-4.6.2
```

`scripts/build-oracle.sh` without a version still builds 4.5.0, the old
runtime's oracle; pass the version.

**valgrind.** Arch's valgrind 3.25.1 cannot start on current glibc: the
`ld-linux-x86-64.so.2` `memcmp` redirect it requires is gone from the
stripped dynamic loader ("Fatal error at startup"), which breaks the perf
gate, `callgrind-diff.py`, `alloc-count.py`, everything. Two fixes:

- Ask for a newer valgrind if the distribution ships one that handles the
  stripped loader (3.27.1 still does not); or
- build a private one — `scripts/perf.py` and `scripts/valgrind.py` pick
  up `~/.cache/rr-tools/bin/valgrind` automatically (`$VALGRIND`
  overrides):

  ```sh
  curl -fsSLO https://sourceware.org/pub/valgrind/valgrind-3.27.1.tar.bz2
  tar xjf valgrind-3.27.1.tar.bz2 && cd valgrind-3.27.1
  ./configure --prefix=$HOME/.cache/rr-tools
  # make the ld.so redirects advisory (Arch strips ld.so; the fatal check
  # otherwise aborts every tool): in config.h, comment out the
  # GLIBC_MANDATORY_STRLEN_REDIRECT define.
  make -j && make install
  ```

**What valgrind's heap tools see.** G3 links no mimalloc: Rust's
allocations go through glibc's malloc, which memcheck, massif and DHAT
intercept directly. R objects do not: `robigo-heap` takes chunks from the
global allocator and places objects inside them itself, so the tools see
each chunk, never an object, and a leaked R object is the collector's
business, not memcheck's. `scripts/build-vg.sh` (mimalloc with
`MI_TRACK_VALGRIND`) is the old runtime's and has nothing to track any
more; `scripts/valgrind.py` still prefers its `.robigo/bin/robigo-vg` for
memcheck, massif and dhat when one exists, so delete a stale one or pass
`ROBIGO=.robigo/bin/robigo`.

**perf / samply.** `scripts/samply.sh` needs `perf` (`pacman -S perf`) and
working perf events — a WSL2 or paravirt kernel may not have them; it
fails fast with a message when `perf stat` cannot read events.

## scripts/valgrind.py

```sh
ROBIGO=.robigo/bin/robigo scripts/valgrind.py memcheck tests/r/memory/auto-cycles.R   # invalid access
scripts/valgrind.py cachegrind benchmarks/suite/fib.R      # Ir, cache and branch events
scripts/valgrind.py cachegrind --bench rbench/shootout/fib  # gate environment, gate naming
scripts/valgrind.py cachegrind --bench rbench/shootout/fib --runtime gnur   # GNU R, same tool
scripts/valgrind.py dhat        --bench robigo/binarytrees  # + viewer: xdg-open /usr/lib/valgrind/dh_view.html
scripts/valgrind.py massif      benchmarks/rt/mem/listgrow.R
scripts/valgrind.py callgrind   SCRIPT.R --source           # cg-style source attribution
```

`--bench NAME` runs a `scripts/perf.py` benchmark with the gate's
environment (`R_DEFAULT_PACKAGES`, C.UTF-8, TZ=UTC), so numbers line up
with `perf.json`; `--runtime gnur` profiles GNU R's own binary the way
`perf.py` does under callgrind. Outputs and captured stderr land in
`.robigo/valgrind/`. `scripts/valgrind.supp` silences the stripped
loader's wide loads.

Reading cachegrind's columns: `Ir` instructions (what the gate counts),
`Bc/Bcm` conditional branches and their mispredictions, `Bi/Bim` indirect
jumps and theirs (the VM's dispatch lives here), `D1mr/DLmr`
data-cache misses (L1 / last level). Deterministic like callgrind, so a
redesign of a hot loop is judged on misprediction counts, not on wall
noise — but the *gate* stays instruction counts; cache misses are
diagnostic (they do not transfer across machines, and valgrind's predictor
is a simple model, not your CPU). The same counters are available per
benchmark as `scripts/perf.py run --metric cache` (stored in the result
JSON as a `cache` dict; `perf.py compare` refuses such files).

## Floors and causes

GNU R is a rival, not a target: a ratio against it says who is ahead, not
how far there is to go. Two tools measure against the work itself.

**The floor.** `scripts/idiom-vs-r.py --idioms [REGEX]` runs the idioms of
`benchmarks/idioms.toml` and reports instructions per iteration of robigo,
GNU R and the floor, with robigo÷GNU R and robigo÷floor. The floor is a
plain C version of the same work stored beside each idiom (`[idiom.c]`),
measured the same way (N and 2N iterations under callgrind) after `cc
-O2`, with its arithmetic stated (`arithmetic`): what an implementation
that knew the types and the class in advance would run. The rule this
borrows (blaze's rule 67) is to design within 10% of the floor and report
every measurement as a ratio to it. `--floors` compiles and measures the C
versions again beside the stored numbers; do that when adding an idiom
(it needs its C version and a measured floor) or changing compilers. The
set is one idiom per kind of per-iteration cost: scalar double and integer
arithmetic, a branch, a vector read and write, a whole-vector operation, a
closure call and an S3 dispatch. Floors for whole benchmark programs are
not kept: their C versions would be ports of the programs. GNU R's side is
`RSCRIPT_BIN` (GNU R's `exec/R`, default `/usr/lib/R/bin/exec/R`) with
`R_HOME_DIR` (default `/usr/lib/R`); for the 4.6.2 source build point them
at `~/.cache/robigo-research/R-4.6.2/lib64/R/bin/exec/R` and
`~/.cache/robigo-research/R-4.6.2/lib64/R`. A failed R run stops the
script. G3's per-row measurements (`--rows benchmarks/rt/calls-rows.toml`)
are described in `docs/verification.md`, Performance.

**Causes.** `scripts/callgrind-diff.py --bench NAME --causes` profiles a
`scripts/perf.py` benchmark as the gate runs it, minus an empty program in
the same environment (so startup cancels), and splits the instructions
into causes: dispatch and evaluation, allocation, reference counts and GC,
guards and type checks, attribute handling, values, JIT-generated code,
JIT and bytecode compilation, builtins and numerics, libc, startup and
lazy loading, printing. The map is data, `benchmarks/causes.toml`: regexes
over callgrind's `file:function [object]` lines, first match wins. Each
row names its largest function, and each row is a work item. It also takes
two scripts (`WORK.R BASE.R UNITS --causes`) like the per-function table,
and `--gnur WORK.R BASE.R N --causes` profiles a GNU R build by its source
file (`benchmarks/causes-gnur.toml`, with `RSCRIPT_BIN` and `R_HOME_DIR`
as above). Limits: a guard inlined into the VM loop counts as the VM; the
JIT's code is one anonymous row under callgrind.

**`causes.toml` is not ported to G3.** Its patterns name the old
runtime's modules (`robigo_runtime::vm`, `robigo_runtime::jit`,
`robigo_core::`, mimalloc's `mi_`) and none of G3's (`robigo_rt::`,
`robigo_rtbuiltins::`, `robigo_rtcore::`, `robigo_heap::`,
`robigo_rtapi::`), so a G3 profile lands almost entirely in the catch-all
row. `scripts/test-callgrind-diff.py` checks the patterns against the old
runtime's annotate lines. Remap the rows before using `--causes` on
robigo; the per-function table and `--gnur` are unaffected.

## Startup and binary layout

A start is gated like a benchmark: `perf.py rt-starts` measures each start
(`rdb-jit`, the default, `rdb-nojit`, `rdb-nocache`) at 15 heap layouts
(`scripts/rt-startup.py`; `docs/verification.md`, perf-rt). Locally:

```sh
scripts/rt-startup.py --robigo-rt .robigo/bin/robigo --trees --reallocs --starts rdb-jit,rdb-nojit
```

lists each start's top growth reallocs (callgrind `--separate-callers`,
realloc's inclusive cost by the function that grew the buffer): the tables
to pre-size.

The executable is laid out for the start. On Linux, both `robigo` and
`robigo-rt` link with `crates/robigo-rtapi/rtapi-cold-text.ld`
(`robigo-cli/build.rs`, `robigo-rtapi/build.rs`), a linker script that
moves code a start never runs into `.text.cold`: Cranelift and regalloc2,
the native JIT's loop and closure code generation, the built-in base
packages' natives and C API exports, nmath, ICU. The start's pages then
hold the evaluator, the VM and the hot builtins only (M8 ledger: 6.3 MiB
`.text` against 10.4 MiB `.text.cold`, `docs/ledger/g3/2026-12-07-m8-exit.md`).
They also link with `-rdynamic`, an anonymous version script
(`crates/robigo-rtapi/rtapi-exports.ver`) that keeps only the C API's
unmangled exports in `.dynsym`, and `-z pack-relative-relocs`. When a
change moves start instructions or RSS, check the layout first:

```sh
readelf -SW .robigo/bin/robigo | grep -E '\.text|\.dynsym|\.rela'
nm -D --defined-only .robigo/bin/robigo | wc -l
```

A new subsystem a start does not need goes into the linker script by its
mangled path prefix; `docs/ledger/g3/2026-12-07-m8-exit.md` has the measured
sizes to compare with.

## Sampling: scripts/samply.sh

```sh
scripts/samply.sh benchmarks/suite/fib.R      # -> .robigo/samply/fib.json
samply load .robigo/samply/fib.json           # opens the Firefox Profiler
scripts/samply.sh SCRIPT.R --env R_DEFAULT_PACKAGES=utils,stats
```

Sampling sees what deterministic counters never will: time in GNU R's
BLAS, in dlopen'd package code, in the JIT's machine code, and plain
waiting. samply needs `perf_event_paranoid <= 1` (the script tells you the
command). The profile is a flamegraph over the *whole process*, GNU R's
comparison runs included — profile the same script on both runtimes and
compare where the samples go.

**JIT frames are anonymous.** The old runtime wrote a perf map
(`/tmp/perf-<pid>.map`) and perf's jitdump under `ROBIGO_PERF_MAP`; G3's
native JIT (`crates/robigo-rt/src/native_jit/`) writes neither yet.
`scripts/samply.sh` still sets `ROBIGO_PERF_MAP=1`, which G3 ignores, so
samples in Cranelift's code show as unnamed addresses, in samply, perf and
callgrind alike. Porting the map is a small task: the engine knows each
compiled function's address, size and site.

**Call stacks through JIT code.** G3's JIT functions keep frame pointers
(Cranelift's `preserve_frame_pointers`, `native_jit/mod.rs`), so `perf
record --call-graph fp` walks them back to the first Rust frame that
called them. `--call-graph dwarf` does not work there: perf's DWARF
unwinder has no CFI for JIT code and records an empty stack. The walk
stops at that first Rust frame, because Rust omits frame pointers; for
whole stacks, profile a build with them:

```sh
CARGO_TARGET_DIR=~/.cache/cargo-target-fp RUSTFLAGS="-C force-frame-pointers=yes" \
  cargo build --profile quick -p robigo-cli    # never for measurements
```

**WSL2 and `perf_event_paranoid = 2`** (no root): `perf record` works for
user-space events (`-e cycles:u`), and call graphs need
`--user-callchains` (without it every event fails to open); samply needs
paranoid ≤ 1 and stops there.

## The JIT's switches

robigo's JIT has two parts, each with its own switches.

**Which compiler makes the byte code** (`crates/robigo-rt/src/jit.rs`).
GNU R's variables mean what they mean in GNU R: `R_ENABLE_JIT` (level,
default 3; 0 is off), `R_JIT_STRATEGY`, `R_MIN_JIT_SCORE`,
`R_DISABLE_BYTECODE`. robigo's own `ROBIGO_RT_COMPILER` picks the compiler
of a JIT compile: `auto` (the default: robigo-rt's Rust compiler for a
compile it proves pure, GNU R's `compiler` package otherwise), `v2`
(always the Rust compiler) or `always` (always `compiler:::tryCmpfun` /
`tryCompile`, whose byte code robigo then translates); another value
panics. `ROBIGO_JIT_STATS` counts the compiles of each kind and the
hand-offs by reason; `ROBIGO_JIT_HANDOFF_REPORT=FILE` writes each hand-off.

**Native code from the byte code** (`crates/robigo-rt/src/native_jit/config.rs`):
`ROBIGO_JIT=0` turns Cranelift off (the VM runs everything); `1` or unset
is on. Everything else is one comma-separated token list,
`ROBIGO_JIT_OPT`. An unknown token stops robigo with exit status 2, so a
misspelt switch never silently tests the default. No switch changes what an
R program prints.

| token | effect |
|---|---|
| `-loops`, `+loops` | no native hot loops (`for`, `while`, `repeat`); back on |
| `-closures`, `+closures` | no native hot closures; back on |
| `eager` | compile at the first opportunity (threshold 0) |
| `verify` | Cranelift's IR verifier and register-allocation checker on every compilation, in release builds too; a failure panics (debug builds run the IR verifier always) |
| `trace` | each compile, reject and deopt decision as it happens, on stderr |
| `report` | at exit, on stderr, one line of counts: loops and closures compiled, rejected, entered, and their deopts and bails |
| `dump` | the Cranelift IR of each compilation, on stderr |

```sh
ROBIGO_JIT_OPT=report .robigo/bin/robigo --vanilla script.R
# robigo: ROBIGO_JIT_OPT=report: loops compiled=2 rejected=1 entries=3 deopts=1; closures compiled=1 rejected=0 entries=1489 bails=0
```

The old runtime's per-site report, `-summary`, `-inline`, `sample=` and
`only=` have no G3 counterpart yet; use `trace` to see which site was
compiled or refused and why.

## Native backtraces: ROBIGO_NATIVE_TRACE

When an error or a crash comes from a package's compiled code, R's own
`traceback()` ends at the `.Call`. `ROBIGO_NATIVE_TRACE` adds the native
frames (issue #202; `crates/robigo-rtapi/src/native_trace`). It is off
unless set, and robigo's output stays GNU R's byte for byte: the frames go
to a stream of their own.

| value | where the records go |
|---|---|
| unset, empty, `0` | nowhere: nothing is installed |
| `1` | `robigo-native-trace.<pid>.log` in the working directory at start |
| `fd:N` | file descriptor N, already open (`fd:2` is stderr; `fd:3` with `3>t.log`) |
| anything else | that file, appended to |

The default is a file, not stderr, because stderr is GNU R's (tests and
scripts compare it). The working directory is where the script's other
output and a core file land. The pid keeps runs apart, and a forked
child's records go into its parent's file (each record names its pid). A
file is opened at the first record, so a run that records nothing leaves
none; at start robigo only checks that it could be created.

It writes a record when:

- **an exit leaves C code through the C API**: `Rf_error`, `Rf_errorcall`,
  `R_signal_protect_error`, an accessor's type error (`INTEGER()` of a
  `NULL`), or an R error from R code C called with `Rf_eval`. The head names
  the exit's kind (`error`, or `jump` for a `tryCatch` handler's jump, a
  restart, an interrupt) and an error's message. The frames start at the C
  code that called the API and go up to the `.Call` that ran it. Then
  comes the C code around each API call further out, for example the
  code that called `R_UnwindProtect` when the error came from its
  callback. A `..` line marks where robigo's own frames were left out. A
  record shows at most 64 frames; when it stops short, its last line says
  so: `..  (the trace stops here: not all frames shown)`.
- **the process crashes**: `SIGSEGV`, `SIGBUS`, `SIGILL` or `SIGABRT`. The
  frames start at the faulting instruction. That includes robigo's own
  frames when a package passed a bad object to the API; the package's
  frames follow. Then the signal does what it would have done without the
  trace (the default action, or Rust's stack-overflow report).

```
robigo native trace (pid 4242): error leaving C code through the C API: nt_inner: failing on purpose
  #0  0x000055d0c1a2b3c4 in Rf_error+0x8c (/path/robigo-rt+0x1b2b3c4)
  #1  0x00007f3e2a4011a2 in nt_inner+0x22 (/path/native_trace_test.so+0x11a2)
        nt_inner at /path/native_trace_test.c:12
  #2  0x00007f3e2a4011d9 in nt_call+0x19 (/path/native_trace_test.so+0x11d9)
        nt_call at /path/native_trace_test.c:26
```

Each frame shows its pc, the nearest dynamic symbol `dladdr` finds, and
the object with the pc's offset in it (`addr2line -e OBJ OFFSET` reads that
offset). Only exported symbols are in the dynamic table, so a `static`
function shows under the exported one before it, at a large offset. File,
line, the real function and the inlined calls come from the object's DWARF
when robigo is built with the `native-trace-dwarf` feature and the object
has debug information (R's default `-g`):

```sh
scripts/build.sh --features robigo-rtapi/native-trace-dwarf
```

Release binaries, CI and the nightly build without the feature, because it
adds a DWARF reader (`addr2line`, `gimli`, `object`) that the runtime does
not otherwise need. CI's lint job still compiles and lints it
(`--all-features`). With the feature, the tests check the lines:
`cargo test --features native-trace-dwarf -p robigo-rtapi --test all -- native_trace::`.
C++ names are
demangled only with the feature on; pipe the output through `c++filt`
otherwise.

How it works, and its limits:

- C API exports are entered through naked stubs that have no unwind tables
  (`entry.rs`). The unwinder therefore starts from the registers the stub
  saved, through a thunk whose unwind table describes the export's caller
  (`native_trace/capture.rs`). It runs before the export's `longjmp`, while
  the C frames still exist. The heap's trampoline into C has no tables
  either. The C code of each native call on the stack is therefore walked
  separately, from the registers of each export still running, which the
  isolate's chain of C segments records. `api.c` has unwind tables for this. Its four
  direct calls into package code (`R_UnwindProtect`'s `fun` and cleanup,
  `R_withCallingErrorHandler`'s body, `R_mapAttrib`'s `FUN`) go through
  `barrier.c`, which has no tables, so a C++ exception still stops there
  as before.
- The crash handler runs on a 1 MiB alternate signal stack, mapped for
  the R thread only: a crash on another thread (a library's worker) is
  reported from that thread's stack, so not if it overflowed. `backtrace` is
  safe there because libgcc_s was loaded at start. The exception is a
  fault fetching the instruction (a call through a bad function pointer):
  libgcc would read the code there and fault again, so the walk starts from
  the return address the call left. `dladdr` and the unwinder take the
  loader's lock, so a crash inside `dlopen` can hang the report. Source
  lines need allocation, so a child made with `_Fork` reads them, and if it
  takes more than 10 s, the record is written without them. The chain of C
  segments is read only inside the live part of the R thread's stack, and
  the walk stops at the first node that is out of place, so a chain a
  crash left half updated cuts the record short rather than faulting
  again. robigo installs
  no other handler of these signals. Its C stack check (`R_CStackLimit`) is
  made before a call deepens the stack, and the JIT uses no signals, so
  neither is affected. The four signals are blocked on the reporting
  thread while a report is written; a crash inside the report, or on
  another thread meanwhile, is not reported.
- A relative file name is made absolute at start, so `setwd()` does not
  move the log.
- The callers of `R_withCallingErrorHandler`, `R_mapAttrib`, and of an
  `R_UnwindProtect` cleanup are missing from an error raised in the body,
  `FUN` or cleanup: the walk stops at `barrier.c`'s frame, and no export
  sits between it and the caller. (`R_UnwindProtect`'s `fun` itself goes
  through an export and is complete.)
- With the variable unset, the only cost is one load of a flag when an
  export exits (never when it returns).

## Fuzzing

Two layers, one contract: a panic, failed allocation, stack overflow or
fatal signal is a finding, and reproducers are kept.

- `scripts/fuzz.py parse|rds` — mutation fuzzing through the real binary,
  one process per input. `parse` mutates the conformance scripts and runs
  them through `parse()`; `rds` mutates an uncompressed `saveRDS()` file
  and runs it through `readRDS()`. This is what CI's `fuzz` job runs
  against the release `robigo` (60 s each, seed 0 on pull requests, the run
  id on main); findings land in `.robigo/fuzz/<target>/`.
- `fuzz/` — in-process, coverage-guided (cargo-fuzz, its own workspace
  over `robigo-syntax` and `robigo-rt`): orders of magnitude more
  executions per minute, so it reaches the deep paths (nested raw
  strings, encodings, unserialize stream mutations) the mutation pass only
  samples. Local, nightly toolchain:

  ```sh
  cargo +nightly fuzz run parse -- -fork=16 -max_len=65536 -max_total_time=600
  ASAN_OPTIONS=detect_leaks=0 \
    cargo +nightly fuzz run rds -- -fork=16 -max_len=65536 -max_total_time=600
  cargo +nightly fuzz run rtc -- -fork=16 -max_len=65536 -max_total_time=600
  ```

  Crashes land in `fuzz/artifacts/*` (`-fork` keeps the run going and
  collects them). The harnesses are deliberately minimal: `parse` feeds
  bytes into `robigo-syntax`'s parser; `rds` feeds bytes into
  `robigo_rt::rds_fuzz_decode` (`serialize::fuzz_decode` on a bare
  isolate: unserialize resolves symbols lazily, and a malformed stream must
  end in an error, never a panic); `rtc` feeds them into
  `robigo_rt::translation_cache_fuzz_decode`, the `.rtc` translation-cache
  file format (`crates/robigo-rt/src/tcache/format.rs`; the runtime half,
  each entry checked against a real tree, is
  `scripts/rt-tcache-mutate.py`'s). LSan flags the runtime's exit-live
  heap; under `-fork` libFuzzer's own `-detect_leaks=0` does not silence
  it — set `ASAN_OPTIONS=detect_leaks=0`. On `rds`, a mutant demanding a
  terabyte-scale allocation makes ASan stop the worker (counted as oom; in
  the real binary it is the failed allocation `scripts/fuzz.py` hunts).

### Differential eval fuzzing: scripts/fuzz-eval.py

Generates R programs, runs each on robigo and on a reference, and compares
normalized stdout, stderr and exit status (`scripts/corpus.py`'s masking,
plus the random `R CMD SHLIB` tmpdirs), all `R_DEFAULT_PACKAGES=NULL`.
Differences are leads, not verdicts.

**Status: not ported to G3.** The script and its checker
(`scripts/rcheck.py`) still target the old runtime:

- The default check requires a GNU R **4.5.0** `Rscript`
  (`rcheck.require_oracle`: `--oracle`, `$ROBIGO_ORACLE_R`, else
  `~/.cache/robigo-research/R-4.5.0-build/bin/Rscript` or `/usr/bin/Rscript`)
  and refuses any other version. robigo is gated on 4.6.2 now, so a
  4.5.0 oracle reports every 4.5.0 → 4.6.2 change as a robigo bug. Do not
  run it until the pin moves to `scripts/oracle-versions`' `rt`.
- `--tiers` compares three tiers (`rcheck.TIERS`: `interp` via
  `ROBIGO_REF_EVAL=1 R_ENABLE_JIT=0 ROBIGO_JIT=0`, `vm` via `ROBIGO_JIT=0`,
  and `jit`; only `fuzz-eval.py`'s help text still mentions
  `ROBIGO_COMPILE=0`). However, its default variant matrix (`MATRIX`) contains
  obsolete `ROBIGO_JIT_OPT` tokens (`-summary`, `-inline`, `sample=`), which
  G3 rejects with exit status 2, so `--tiers` can fail whenever the sampler
  selects an obsolete token (pass `--variants 0` to skip the matrix).
- `--bisect` needs the old per-site report and `only=ID`, which G3 lacks.
- `--emi` (no oracle version check: the input with and without dead code
  inserted must print the same; needs any GNU R `Rscript` for `rast.Parser`
  regardless of `--gen`), `--tiers --variants 0`, and the generators work as
  they are. `--tiers --variants 0` runs without any GNU R `Rscript` when
  given a parser-free generator (`--gen template` or `--gen bytes`; `--gen mix`
  and `--gen ast` invoke `rast.Parser`).
- Seeds are `tests/r/**/*.R`, restricted to the historical
  `tests/r/passing/` markers; the active ratchet is `tests/r/passing-rt/`.

Porting means: the oracle from `scripts/oracle-versions`' `rt` pin
(the 4.6.2 image, or `~/.cache/robigo-research/R-4.6.2`), seeds from
`passing-rt/`, updating `fuzz-eval.py`'s help text (keeping `rcheck.TIERS`'s
three-tier `ROBIGO_REF_EVAL=1` / `ROBIGO_JIT=0` / `ROBIGO_JIT=1` map),
rebuilding `MATRIX` from G3's tokens (`-loops`, `-closures`, `eager`,
`verify`), and adding `ROBIGO_RT_COMPILER` (`auto`, `v2`, `always`) as a
second axis.

```sh
python3 scripts/fuzz-eval.py --emi --seconds 300 --jobs 16                         # dead-code invariance (needs any GNU R Rscript to parse)
python3 scripts/fuzz-eval.py --tiers --variants 0 --gen template --seconds 300     # 3-tier check without obsolete MATRIX or GNU R parser
```

Inputs (`--gen`, default `mix`):

- `ast`: a `tests/r` seed mutated on GNU R's own parse tree
  (`scripts/rast.py`): literals, operators, names and subexpressions
  replaced, statements dropped, duplicated or run in a hot loop. About 99%
  of mutants parse.
- `template`: programs built to break what the VM and the JIT assume
  (`scripts/fuzz_gen.py`, after Csmith): a hot loop or closure in which a
  variable's type, length or attributes change, `<<-`, `assign()`,
  `eval()`, `rm()` or `delayedAssign()` reach the loop's frame, an integer
  overflows to NA, a shared vector is modified, or an S3 method, a callee or
  a base function is defined after warm-up. Its warm-up lengths are the
  old JIT's thresholds, not G3's (`native_jit/mod.rs`); `eager` makes
  them moot.
- `bytes`: `scripts/fuzz.py`'s byte mutator. Only about 13% of its mutants
  parse, so it mostly tests the parser; 10% of `mix`.

A robigo crash is a finding and fails the run, as in `scripts/fuzz.py`.
Each bucket keeps one reproducer under `.robigo/fuzz/eval/` (`diff-`,
`tier-`, `emi-` with its `.orig.R`, `crash-`), keyed by what differs: each
differing stream with its first differing line on each side
(`scripts/rcheck.py`), independent of where in the script.

### Reducing a failure: scripts/reduce.py

```sh
python3 scripts/reduce.py case.R --mode crash --seconds 300
python3 scripts/reduce.py .robigo/fuzz/eval/emi-1234abcd.R    # mode from the name
python3 scripts/reduce.py --corpus fastr --case builtins/TestBuiltin_adist/a293491ce8a97832
```

Hierarchical delta debugging over GNU R's parse tree: the statements of
each block, the arguments of each call, comments, then each expression
replaced by one of its subexpressions, to a fixed point or `--seconds`.
Every candidate parses, kept source text stays byte for byte, candidates run
in parallel and are cached. A candidate is kept only if it fails the same
way: the same verdict key as the input (`--loose`: the same streams
differ). The modes are `scripts/rcheck.py`'s verdicts: `crash` and `emi`
work on G3; `oracle` and `tiers` share fuzz-eval's limits above (a
4.5.0 oracle, the old interpreter tier). A corpus case
(`scripts/triage.py` prints the command for each failing one) runs the way
`scripts/corpus.py` runs it, live against GNU R. The result is checked once
more with the reference run twice and lands next to the input as
`NAME.min.R`. Turn it into a `tests/r/<area>/<name>.R` or
`tests/rt/<area>/<name>.R` and record it with `scripts/oracle-run.sh 4.6.2
scripts/regen-expected.sh FILE.R`, no ratchet marker until it passes
(`docs/workstreams.md`, protocol rule 8). `scripts/test-reduce.py` (run by
CI's `fuzz` job) tests the reducer with a robigo stand-in that fails in a
known way; its oracle test runs only where a GNU R 4.5.0 `Rscript` is
found.

## Compiler output and sizes

- `llvm-mca` on a hot kernel's assembly: throughput, port pressure,
  register pressure. `cargo install cargo-show-asm` gives `cargo asm
  --rust robigo_numerics::policy::...`; or `cargo rustc --release -p
  robigo-numerics -- --emit asm`.
- Why a loop did not vectorize: `RUSTFLAGS="-C
  llvm-args=-pass-remarks-missed=loop-vectorize -C
  llvm-args=-pass-remarks-analysis=loop-vectorize" cargo build ...`.
- Monomorphization bloat (instruction-cache pressure): `cargo install
  cargo-llvm-lines`, then `cargo llvm-lines --release -p robigo-rt`,
  `-p robigo-rtbuiltins` or `-p robigo-rtapi` (`| head -30`).
- Section sizes and what is hot or cold: § Startup and binary layout.
- Type and padding sizes: `RUSTFLAGS="-Z print-type-sizes" cargo +nightly
  build -p robigo-heap` (grep the output for the heap's header and the
  VM's frame types).
- PGO stays in `scripts/pgo-build.sh` (`docs/ledger/pgo.md`):
  `scripts/pgo-build.sh -p robigo-rtapi profile` trains `robigo-rt` on
  perf-rt's rows, E1's programs, the boot and `tests/rt`
  (`.robigo/pgo-rt/robigo-rt.profdata`), and `use FILE` builds with it.

## CI vs local

| runs in CI | runs locally |
|---|---|
| `perf.py` instr gate, `perf-paired.py` confirmation; `perf.py rt-bars` and `rt-starts` (perf-rt) | `callgrind-diff.py` (causes too), `idiom-vs-r.py` (floors), `alloc-count.py`, `valgrind.py` (all tools), `rt-startup.py --reallocs` |
| `fuzz.py parse` and `rds`, 60 s each | cargo-fuzz long runs (`parse`, `rds`, `rtc`), `fuzz-eval.py --emi` |
| `test-reduce.py` (the reducer and its parse trees) | `reduce.py` on a lead |
| corpora with ratchets | filtered runs, `triage.py` on one case |
| Miri (`robigo-rtcore`, `robigo-heap`'s layout), clippy, gctorture and the other rt modes | the same commands, before pushing |

The gate compares instruction counts only; cachegrind, DHAT, massif,
samply and fuzz-eval are hypotheses-and-leads tools. Bring their findings
into the gate by fixing the code, not by adding them to CI.
