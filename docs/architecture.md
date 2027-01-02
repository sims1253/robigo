# robigo: architecture

The current G3 runtime architecture and the boundaries along which work is
split. `docs/design.md` records how we got here (lessons from other R
implementations, the council review, and the G0–G8 roadmap); `docs/g3.md`
and `docs/ledger/g3/2026-12-07-m8-exit.md` record the completed G3
specification and exit measurements; `docs/verification.md` how everything
is checked; `docs/workstreams.md` who works on what.

## Principles

1. **GNU R 4.6.2 is the oracle.** Same output, errors, warnings and
   numbers, byte for byte. Its C sources are the spec.
2. **Anything that can be verified is solved.** Every part of the system
   has a metric that a machine checks (`docs/verification.md`). Work
   without a metric starts by building one.
3. **Performance wins; effort is free.** Effort, churn and backwards
   compatibility are never arguments. If a design is faster for more work,
   it wins. When two designs are close, build both and measure.
4. **One owner per area.** Crates and directories have owners
   (`docs/workstreams.md`), so parallel work does not collide.

## The shape of the system

```text
                       robigo-cli (the `robigo` binary)
                                     │
                 robigo-rtapi (GNU R 4.6.2 C API, `-rdynamic`,
                  pure-Rust base-pkg natives, `robigo-rt`, CLI)
                                     │
                   robigo-rt (evaluator, `Eval`/`Bc` bytecode VM,
                    Tier 1 Cranelift JIT, compiler, serializer,
                           connections, S3/S4 dispatch)
                                     │
              robigo-rtbuiltins (`.Primitive`/`.Internal` kernels)
                                     │
              robigo-rtcore (OwnedIsolate, Cx, scopes/roots, object
                     API, slot frames, contexts, C API state)
                                     │
             robigo-heap (+ robigo-heap-derive `#[derive(Trace)]`)
             (32B/48B SEXP heap, sticky-mark generational GC, symbols)
                                     │
   ┌──────────────────┬──────────────┴──────────────┬───────────────────┐
   ▼                  ▼                             ▼                   ▼
robigo-syntax    robigo-numerics               robigo-text      robigo-collate-data
(lexer, parser)  (nmath, x87 long double,      (formatting,     (ICU4X root
                  NumericPolicy, `%%`/`%/%`)    regex, collate)  collator data)
```

Core runtime dependency direction is strictly downward:
`robigo-heap → robigo-rtcore → robigo-rtbuiltins → robigo-rt → robigo-session → robigo-rtapi → {robigo-cli, robigo-libr}`
(with `robigo-stdpkgs` compiling in parallel with `robigo-rt`).
`robigo-syntax`, `robigo-numerics`, `robigo-text`, and `robigo-collate-data`
know nothing about R objects: they work on `f64`, `&[u8]`, `&str`, and plain
Rust types, so they can be developed, tested, and optimized on their own.
`robigo-conformance` is a workspace dev-dependency crate providing the
conformance test runner.

| crate | safety | contents |
|---|---|---|
| `robigo-syntax` | `#![forbid(unsafe_code)]` | lexer and parser reproducing `gram.y`; checked against GNU R 4.6.2's `parse()` |
| `robigo-numerics` | `#![deny(unsafe_code)]` | nmath (d/p/q/r, special functions, RNG), x87 long double, `NumericPolicy`, `%%`/`%/%` |
| `robigo-text` | `#![forbid(unsafe_code)]` | number formatting (`formatReal`/`formatInteger`/`formatLogical`), `printutils`, encodings, regex, ICU4X collation |
| `robigo-collate-data` | `#![deny(unsafe_code)]` | baked ICU 76.1 collator data (every language's) for `robigo-text` |
| `robigo-heap` | unsafe heap | G3 header'd SEXP heap, sticky-mark generational mark-sweep GC + debug moving collector, symbol arena, boot-heap freeze |
| `robigo-heap-derive` | `#![forbid(unsafe_code)]` | `#[derive(Trace)]` proc-macro for `robigo_heap::Trace` |
| `robigo-rtcore` | `#![deny(unsafe_code)]` | audited safe facade over `robigo-heap`: `OwnedIsolate`, `Cx`, `Ref<'g>`/`Root<'s>`, slot frames, contexts (`RCNTXT`), C API state |
| `robigo-rtbuiltins` | `#![forbid(unsafe_code)]` | `.Primitive`/`.Internal` builtin kernels in safe Rust over `robigo-rtcore` |
| `robigo-stdpkgs` | `#![forbid(unsafe_code)]` | pure-Rust ports of GNU R's standard packages (`stats`, `graphics`, `grid`, `grDevices`, `tools`, `splines`, `parallel`, `appl`, `linpack`) |
| `robigo-rt` | `#![deny(unsafe_code)]` | evaluator, `Eval`/`Bc` bytecode VM, Tier 1 Cranelift JIT (`loops.rs`, `closures.rs`), compiler, serializer, connections, S3/S4 dispatch |
| `robigo-session` | `#![deny(unsafe_code)]` | typed `SessionBuilder`/`SessionConfig`, `SessionHooks` assembly, Renviron/env preparation, C-stack/SIGINT helpers, shared CLI metadata |
| `robigo-rtapi` | `#![allow(unsafe_code)]` | GNU R 4.6.2 source-compatible C API (`-rdynamic`, exact generated allowlists), `robigo-rt` binary, CLI driver |
| `robigo-libr` | `#![allow(unsafe_code)]` | Cargo `cdylib` (`libR.so` / `libR.dylib`) with GNU R's embedding API (`Rembedded.h`, `Rinterface.h`) |
| `robigo-cli` | `#![deny(unsafe_code)]` | the `robigo` binary (thin wrapper over `robigo-rtapi` and `robigo-session`) and CLI/conformance integration tests |
| `robigo-conformance` | dev-only | conformance test harness shared by integration tests |

## Native code: source-compatible C API

robigo implements **source-level compatibility** with GNU R 4.6.2's C API
(`docs/design.md` §5.6, `docs/g3.md` §11), rather than loading pre-compiled
GNU R binaries:

- **Direct executable exports (`-rdynamic`):** `robigo` links `robigo-rtapi`
  and exports 1,293 C API symbols directly from its main executable (no
  `libR.so` indirection, 53× smaller `.rela.dyn` than GNU R's `libR.so`).
  Cold subsystems (Cranelift, `pkgs`, `stats_kernels`, C API, ICU4X,
  `robigo-numerics`) are grouped into `.text.cold` via
  `crates/robigo-rtapi/rtapi-cold-text.ld` to keep startup pages hot.
- **Per-isolate TLS (`robigo_cg`):** mutable C globals (`R_NilValue`,
  `R_PPStack`, `R_GlobalEnv`, ...) live in the isolate's `capi.rs` block and
  are reached through a single thread-local pointer (`robigo_cg`) mapped by
  robigo's `include/Rinternals.h` and `include/robigo_capi.h`. Multiple
  isolates can coexist in one process (`docs/g3.md` L6).
- **CRAN packages built from source:** packages compile against robigo's
  headers and `Makeconf` via `robigo CMD INSTALL` / `R CMD SHLIB` and load
  via `dyn.load` (`R_init_*`, registered `.Call`/`.External`/`.C`/`.Fortran`
  routines, ALTREP classes). `fastmap` and `digest` are gated in CI; `glue`
  and `rlang` are verified from source; broader CRAN suites are G4.
- **Zero GNU R base-package `.so`s:** all 9 native base packages (`tools`,
  `utils`, `methods`, `graphics`, `grDevices`, `grid`, `splines`, `parallel`,
  and `stats` including all 15 Fortran files) are pure Rust registered
  statically via `BUILTIN_PKGS` in `crates/robigo-rtapi/src/pkgs/mod.rs`. All
  13 base packages boot from `.robigo/rt-home-db` with no GNU R installation
  needed at runtime (only an optional external `grDevices/libs/cairo.so` when
  system Cairo/Pango headers are present).

Because compatibility is at the source level, the object layout behind a
`SEXP` pointer is robigo's own, chosen for speed, with robigo's headers
mapping GNU R's macros onto it.

## The G3 object model and heap (`robigo-heap`, `robigo-rtcore`)

Every R value is a 16-byte-aligned heap object starting with a 16-byte common
header; a raw `robigo_heap::Sexp` is an 8-byte non-null pointer to it — the
same value C code sees as `SEXP` (`crates/robigo-heap/src/layout/mod.rs`,
layout `h32-n48`):

```text
common header (16B) type u8 (GNU R SEXPTYPE) · flags u8 (OBJECT, ALTREP,
                    EXTDATA, IMMORTAL, BARRIER, ...) · gp u16 (GNU R LEVELS:
                    encodings, S4, CACHED, ASCII, MISSING, active/locked)
                    · refcnt u16 · extra u16 · attrib Sexp (CHARSXP: u32 hash)
vectors (32B hdr)   + len (8B) · truelength (8B) · inline payload at +32B,
                    16-byte aligned; or EXTDATA / ALTREP descriptor
nodes (48B)         + car · cdr · tag · aux (SYMSXP, LISTSXP, LANGSXP,
                    CLOSXP, ENVSXP, PROMSXP, DOTSXP, EXTPTRSXP, BCODESXP, OBJSXP)
CHARSXP             interned (bytes, encoding) in a weak cache; NUL-terminated;
                    cached u32 hash; UTF-8 / Latin-1 / bytes / ASCII bits
SYMSXP              interned in the shared symbol arena, immortal; pointer eq
ENVSXP              slot frames (inline fixed-slot arrays with stamps and
                    overflow hash tables) + pairlist/hashed frames, enclosure,
                    binding flags
```

- **Storage variants** for vectors: owned inline payload, compact sequences
  (`1:n` in O(1) memory), external/foreign buffers (`EXTDATA`), and ALTREP
  classes. `DATAPTR` materializes when required; element and region access
  does not have to.
- **Copy-on-modify (`REFCNT`):** reference counts are maintained exclusively
  for copy-on-modify semantics (heap-to-heap edges and bindings, matching GNU
  R 4.x `REFCNT`), not for deallocation.
- **Garbage collection:** a sticky-mark-bits generational mark-sweep
  collector (adopted in M8, `#1164`, default on) with minor collections over
  young allocations, precise roots in the isolate's value stack, conservative
  scanning restricted to active C segments (`R_PPStack` holds C's
  `PROTECT`s only), GNU R's collection trigger (`R_NSize`/`R_VSize`), and
  finalizers/weak references. A debug moving collector (`ROBIGO_GC_MOVE=1`)
  verifies rooting discipline in CI.
- **Boot-heap freeze:** after base R boots, immutable boot objects are frozen
  into a read-only segment skipped by minor and major GC traces, cutting
  startup and steady-state GC pause time.
- **Three-layer safe object API (`robigo-rtcore`):**
  1. *Raw* (`robigo_heap::Sexp`) — heap, `robigo-rtapi`, and the evaluator
     core under audited `unsafe`.
  2. *Branded* (`Ref<'g>`, `View<'g>`, typed views, `FreshVec`, `Unique`) —
     8-byte `Copy` pointers branded by `&'g Cx`; any operation that can
     collect, run R/C code, or mutate takes `&mut Cx` and ends `'g`.
  3. *Rooted* (`Root<'s>`, `Out<'s>`, `Args<'a>`, `Global`) — precise roots
     in the isolate's value stack, valid across safepoints.
- **Isolate state (`OwnedIsolate`, `Cx`):** mutable runtime state (heap,
  string cache, environments, contexts, connections, C API globals) belongs
  to `OwnedIsolate`, accessed through the `!Send + !Sync` `Cx` capability.
  Values are single-threaded; multiple isolates can live in one process.

## On-disk formats

robigo reads and writes three kinds of files. Each has a different
standard of trust.

- **GNU R's own formats.** These are serialization (`saveRDS`,
  `serialize`, `load`) and lazy-load databases (`.rdb`/`.rdx`). They are
  byte-compatible with GNU R 4.6.2 both ways (`robigo-rt`'s `serialize/`).
  They are untrusted input: a damaged file is an R error, never a crash
  (`scripts/fuzz.py rds`).
- **The translation cache** (`<R_HOME>-cache/<pkg>.rtc`,
  `crates/robigo-rt/src/tcache.rs`). Translations of the tree's byte code,
  written when the tree is built and never by a start. The binary's build
  ID and the tree's stamp key the whole file. Each entry carries a keyed
  checksum and is decoded field by field. A damaged entry is a miss
  (`scripts/rt-tcache-mutate.py`).
- **Heap images** (`crates/robigo-heap/src/image`, G6). This is a heap
  after the boot freeze, for one fixed 64 KiB-aligned address range per
  build. Stage 1 has the format, the writer and the loader, with no start
  using them yet. The layout table and the decisions are in
  `docs/ledger/g6/2026-12-09-heap-image.md`; the design is in
  `docs/namespace-snapshot.md`. A file is:
  - a 256-byte header: magic, format version, the heap layout's version
    (a hash of every size and offset it copies), a build ID, the link
    range, and the offsets;
  - tables in u64 words: segments, symbols by name, a pointer bitmap,
    binary-relative words, the heap's lists and state, the roots;
  - the body: the range's bytes, block-aligned.

  A keyed checksum covers the header and the tables. Damage there, a
  foreign build or layout, or a wrong length is a typed miss before
  anything is mapped (`scripts/heap-image-mutate.py`). The body is not
  checksummed: like the tree's `base.rdb`, it is trusted as the file the
  user's own build wrote. A load maps it private and file-backed, at the
  link address if that range is free; otherwise it maps it elsewhere and
  rewrites the words the bitmap names. The writer refuses what a file
  cannot hold, naming the kind: external pointers to memory outside the
  binary, external data, weak references, package ALTREP classes. The
  moving collector refuses a loaded heap.

## Unsafe code

`unsafe` is limited to where the language has no other way to say it:

- **Forbid (`#![forbid(unsafe_code)]`):** `robigo-syntax`, `robigo-text`,
  `robigo-heap-derive`, `robigo-rtbuiltins`, and `robigo-rtapi::stats_kernels`
  (including all 15 ported Fortran files from `stats`) contain zero `unsafe`.
- **Deny (`#![deny(unsafe_code)]`):** `robigo-numerics`, `robigo-collate-data`,
  `robigo-conformance`, `robigo-rtcore`, `robigo-rt`, and `robigo-cli` deny
  `unsafe_code` at the crate root, so every use must name itself with
  `#[allow(unsafe_code)]` on a module or statement and state the reason
  (`rg -n 'allow\([^)]*unsafe_code' crates` is the complete inventory):
  - `robigo-numerics`: x87 assembly (`ldouble.rs`, `ldmath.rs`) and `libm.so.6`
    `dlsym` lookups of glibc C23 `*pi` functions (`sinpi`, `cospi`, `tanpi`,
    `atanpi`) from a closed symbol set.
  - `robigo-collate-data`: ICU4X generated data payloads built over
    datagen-validated bytes (`ZeroVec::from_bytes_unchecked`, ...), confined
    to one module, with `icu_*` and `zerovec` pinned to their minor versions
    and `data/SHA256SUMS` checked by unit tests.
  - `robigo-conformance`: POSIX `pre_exec` (`SIG_DFL` for `SIGINT` in child
    processes) and `libc::getuid()` when checking slot-pool directory ownership.
  - `robigo-rtcore`: the audited safe facade over `robigo-heap` so that
    `robigo-rtbuiltins` can forbid `unsafe`. Includes `RCNTXT` records
    (`context.rs`, `native.rs`, chunked arena in `records.rs`), per-isolate C
    API state (`capi.rs`, `src/capi.c`, `include/robigo_capi.h`), slot-frame
    layout and value-stack rooting (`env/`, `vstack.rs`, `root.rs`,
    `handle.rs`), POSIX/C-library wrappers (`sys.rs`, `clib.rs`), PCRE2
    (`pcre2.rs`), and dynamically loaded LAPACK/ICU (`lapack.rs`, `icu.rs`).
    The isolate's rebuilt PCRE2 cache owns its compiled patterns and lazy
    JIT stack. Each matcher borrows its context and owns separate capture
    data. Only a validated string at a character boundary skips UTF checks.
    Conservative stack loads happen in the C shim (`robigo_heap_scan_words`),
    never directly in Rust.
  - `robigo-rt`: the evaluator/VM hot loop (`vm.rs`, `eval.rs`, `call.rs`,
    `apply.rs`, `compile/`), Cranelift native-code emission and entry
    (`native_jit/`), raw-socket/compression/libcurl I/O (`connections/`), and
    fixed-width binary serialization (`serialize/`).
  - `robigo-cli`: minimal entrypoint wiring into `robigo-rtapi::cli`.
- **Unsafe by nature:**
  - `robigo-heap`: owns the raw SEXP memory layout, allocator, generational
    mark-sweep GC, C shims, and heap images (`image/`, `gc/image.rs`): the
    body's `mmap`, the writer's copies of objects into heap blocks, and the
    loader's relocation of the words its bitmap names. Rust's aliasing model does not describe memory
    shared with C, so the heap follows the rules in `docs/g3.md` §3.
  - `robigo-rtapi`: `extern "C"` C API exports over raw SEXPs (except
    `#[forbid(unsafe_code)] pub mod stats_kernels`). Exports that may collect
    or exit enter through naked machine-entry stubs (`entry.rs`'s `entry!`,
    per argument-count class) that hand the Rust body the C segment's exact
    low end; hot accessors, variadic functions, and `R_UnwindProtect` live in
    C (`src/api.c`) over robigo's generated layout header (`robigo_layout.h`),
    so no Rust frame is ever in a C segment.

**Supported targets:** `x86_64-unknown-linux-gnu` is the primary CI-gated
target (x87 `long double`, Cranelift Tier 1 JIT, naked C-API entry stubs,
glibc `dlsym`). `aarch64` (Linux and macOS) and `wasm32` (WASI, VM-only) are
supported and CI-gated (G5 closed); target-specific `unsafe` blocks are gated
behind `#[cfg(...)]` with portable fallbacks.

Every `unsafe` block has a `// SAFETY:` comment giving the reason, not a
restatement (`clippy::undocumented_unsafe_blocks`), and every `unsafe fn` a
`# Safety` section giving its contract, so a block's reason can be "the
caller's contract". A safe function must be safe to call from any safe code:
if a caller has to know something for it to be sound, it is an `unsafe fn`.

The raw object handle, `robigo_heap::Sexp`, has a private field: safe code
gets one only from the heap or a `Ref`. Two `unsafe` constructors make one
from a word: `Sexp::from_ptr` for an object's address (read through only
while the object is live), and `Sexp::from_word` for a word that is only
compared, kept or stored where nothing reads it as an object (a primitive's
or an external pointer's car). No safe public function of the runtime crates
takes a raw `Sexp` (`scripts/check-sexp-safety.py`, run by `scripts/lint.sh`):
each is an `unsafe fn`, or takes a `Ref`/`Root`.

Miri runs `robigo-rtcore`'s tests (with the heap's allocation) and
`robigo-heap`'s layout, bitmap, arena, freeze and heap-image tests in CI
(the image tests through `image::load_bytes`, which copies the body into
allocated memory in place of `mmap`). It cannot run the rest: FFI,
assembly, and the conservative stack scan.

## Execution

- **Single bytecode VM (`robigo-rt`, default):** one register/stack-hybrid
  bytecode VM executes both uncompiled expressions (`Eval` profile, matching
  GNU R's AST evaluator's exact semantics, reflection, and stack-balance
  observables) and compiled closures/loops (`Bc` profile, matching GNU R's
  `compiler` package and `BCODESXP` translation). A naive AST reference
  evaluator (`ROBIGO_REF_EVAL=1`, `ref_eval.rs`) exists solely for
  differential verification.
- **Tier 1 Cranelift JIT (`crates/robigo-rt/src/native_jit/`):** compiles hot
  scalar/vector loops (`loops.rs`) and hot closure call trees (`closures.rs`,
  specialized on argument types) to native machine code once their counters
  trip. Native code deoptimizes back to the VM on any slow path (overflow,
  NA condition, out-of-range index, guard failure, reflection), so results,
  warnings, and errors are always the VM's. `ROBIGO_JIT=0` disables native
  code. The tier is robigo-rt's `jit` cargo feature (default on; robigo-rtapi
  and robigo-cli forward it), which owns the Cranelift dependencies: the VM
  calls the tier only through `native_jit::Tier` (`native_jit/mod.rs`, the
  one place that names the feature), whose build without it (`off.rs`)
  declines every entry, so that build runs as `ROBIGO_JIT=0` does. On
  `wasm32` (G5) the feature is off and the VM is the top tier; rt-ci's
  feature-builds shard runs the conformance on the x86_64 build without it.
- **Optimizing tier (G8):** whole-closure speculative optimizing JIT,
  contextual dispatch, LLVM where measured to pay, spare-core parallelism,
  and `ry` static type hints only if G8 JIT rejection data meets `#286`'s
  reopen condition (`docs/ry-integration.md`, `docs/design.md` §5.6 G8).
- **Non-local exits:** `RResult` (a zero-sized error token backed by the
  isolate's pending-exit stack) inside Rust; at the C boundary, trampolines
  translate between `RResult` and `Rf_error` / `R_ContinueUnwind` / C++
  exceptions (`docs/g3.md` §6.5).

## Numerics

One seam for every operation whose result depends on the numeric mode
(reductions, `cumsum`, `colSums`, `var`/`cov`, `%%`, `%*%`, formatting's
power-of-ten scaling, long-double nmath sites): *exact* (x87 long double
on x86_64, software 80-bit elsewhere; never a silent `f64` fallback) or
*fast* (`f64`, SIMD, reassociation). The mode is a runtime setting and
part of the compiled-code cache key.

`robigo_numerics::policy` holds `NumericPolicy` and `Accumulator`: generic
`LDouble` and 4-lane vectorizable `f64` reduction kernels (`sum`, `prod`,
`mean`, `cumsum`, `cumprod`, column/row sums and means,
covariance/correlation) with generated tolerance tests against exact
kernels and documented fast-mode error bounds. The isolate holds the policy
(`Cx::numeric_policy`), set at start-up from `ROBIGO_NUMERIC=exact|fast` or
the `--numeric=exact|fast` option of `robigo`/`robigo-rt` (the option wins
over the environment and the Renviron files and is exported as
`ROBIGO_NUMERIC`, so child processes inherit it; `R CMD` forwards it to the
sessions its tool runs (R_HOME's `bin/R`) as `ROBIGO_NUMERIC_OPTION`, which
each session takes as its option and removes; an unknown value exits 2);
R code cannot change it. Each routed kernel (summary.c's `rsum`, `risum`,
`csum`, `rprod`, `iprod`, `cprod` and the means, cum.c's `cumsum` and
`cumprod`, array.c's `do_colsum` and internal matrix products, stats'
cov.c) reads it once at entry and runs a loop monomorphized over the
`Accumulator`, the exact instantiation being GNU R's `LDOUBLE` code. The
byte-code JIT cache and the native JIT's loop and closure keys carry the
policy, since cmp.R folds `sum`/`prod` of constants into code. Sites left
exact under both policies, and why: `docs/ledger/g5/2026-12-08-numeric-policy.md`.

## Text

Number formatting (`formatReal`, `scientific`, `encodeReal`), `sprintf`,
`formatC`, regular expressions (POSIX ERE via a DFA, PCRE-compatible
engine for `perl = TRUE`), encodings (UTF-8, Latin-1, bytes) and
collation. Pure functions over bytes and numbers in `robigo-text`
(`#![forbid(unsafe_code)]`), verified against GNU R 4.6.2 on generated
inputs (`crates/robigo-text/oracle/record.sh`). Collation is ICU's, of
the locale GNU R opens (the root one in `C.UTF-8`), through ICU4X over the
oracle's ICU 76.1 data (`robigo_text::collate`, baked data in `robigo-collate-data`):
no `libicu`, no port of ICU. `robigo-text` takes the locale as a value
(`Locale`: UTF-8 or C) and the `CHARSXP`'s bytes and mark as a `Str`.

## Interop and embedding

- **C API:** source-compatible GNU R 4.6.2 C API exported by `robigo-rtapi`
  (`robigo CMD INSTALL`, `dyn.load`), and `libR.so` (`crates/robigo-libr`,
  `scripts/libr.sh`): the same runtime and exports as a shared library with
  GNU R's embedding API (`Rf_initEmbeddedR`, `Rinterface.h`), for hosts
  such as `rpy2` and `reticulate` (x86-64 Linux; docs/distribution.md, Run R).
- **Zero-copy buffers:** `EXTDATA` foreign vector storage and ALTREP classes
  for Arrow, NumPy, Polars.
- **Rust embedding:** `OwnedIsolate` and `Cx` in `robigo-rtcore` with
  explicit ownership and multiple isolates per process.
- **WebAssembly:** `wasm32` WASI build without Cranelift/x87 (CI-gated via
  Wasmtime).
