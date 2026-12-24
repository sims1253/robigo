# Caching compiled code across runs (#377)

Status: decided 2026-12-08, on measurements of main a1652ca9b
(`docs/ledger/g6/2026-12-08-code-cache-measurements.md`).

## Decision

**Do not build a persistent cache of native (Cranelift) code now.** Keep
the design below, so that building it later is implementation work and
needs no new design. Build it when a trigger in "When to revisit" fires.

The numbers behind it:

- **Startup, typical scripts and package loads compile no native code.**
  Measured cases:
  - `--vanilla -e 1` with the default packages (79 ms, 220.7M
    instructions);
  - five more `library()` starts;
  - four short `Rscript`-style scripts (data frames and `lm`, a
    simulation, text processing, functional code);
  - loading and using two installed CRAN packages (R6, and glue with C
    code).

  None of these ran a single Tier 1 compile. The JIT engine is never even
  created during startup. A native code cache saves **0** on all of them.
- **On the 93 benchmarks the prize is real but narrow:**
  - 36 programs compile, 74 compiles in all;
  - a perfect cache would give a suite geomean of **1.020×**;
  - 6 programs spend more than 10% of their instructions compiling: nbody
    41% (37.7 ms of 128 ms wall), fannkuch 19%, mandelbrot 15%,
    spectralnorm_naive 13%, spectralnorm 12%, nbody_naive 10%;
  - the win exists only on a warm second run of the same short,
    loop-heavy program.
- **The technical risk is small:**
  - the generated code embeds no heap address, no data object and no
    libcall. Its relocations are absolute calls to the 8 runtime helpers
    and PC-relative calls to other functions of the module;
  - cranelift-jit already installs bytes plus relocations
    (`Module::define_function_bytes`);
  - a load costs about 10 µs, against a median compile of 1.7 ms.

  The difficulty was never relocation. The difficulty is that the workloads
  users run do not compile yet.
- **No other planned work removes this cost:**
  - background compilation (#375) hides only compile × (native speed / VM
    speed) of a hot loop. That is about 0.2 ms of nbody's 37.7 ms (see
    the ledger);
  - faster Cranelift settings (`regalloc_algorithm=single_pass`,
    `opt_level=none`) cut compile time by 7–60% but slow the code by up
    to 19%, with no net wall gain.

  So when compile cost does start to matter, the cache below is the
  design that removes it.

The per-run work that *does* repeat on every start and package load is
not compilation:
- lazy-load fetch and unserialize: 23% of startup, 47% of
  `library(glue)` and of `library(stats4)`, 40% of the S4 benchmarks;
- byte-code translation that the `.rtc` cache does not cover: 0.3–7.4%.

Those are follow-ups 2 and 3 below, and they are where G6's start time
gets faster.

## Answers to the issue's questions

### 1. Is it worth doing?

Per workload, with the upper bound a perfect cache could save:

| workload | native compiles | perfect native cache saves | what else repeats |
|---|---:|---:|---|
| startup (`-e 1`, utils+stats) | 0 | 0 | lazy-load 51.2M (23.2%) |
| `library(stats4)` | 0 | 0 | lazy-load 342.5M (47.3%); fresh translation 28.6M (3.95%) |
| `library(glue)` / use | 0 | 0 | lazy-load 250.1M (47.2%); fresh translation 5.9M |
| `library(R6)` / use | 0 | 0 | fresh translation 1.7–3.7M |
| 4 short scripts | 0 | 0 | fresh translation up to 18.0M (4.8%, `rscript-data`) |
| 93 benchmarks | 74 in 36 programs | geomean 1.020×; nbody 37.6 ms (29% of wall), fannkuch 15.1 ms (14%), spectralnorm_naive 14.1 ms (15%), mandelbrot 9.0 ms (10%) | S4 benchmarks: fresh translation 4.9–7.4% |

- **Compiles:** a median of 2,280 bytes of code, at most 33 KB. A median
  of 1.74 ms wall, at most 14.8 ms. 83% of a compile is Cranelift codegen
  (`define_function`) and 0.6% is robigo's analysis (nbody).
- **What #375 hides:** about 0 where compile time matters, as above.
- **What #376 hides:** earlier tier-up is a separate win. With threshold
  0, nbody_naive runs −45% and profiler-rsa −26%. The same setting costs
  7.6× on fannkuch, so it is a threshold policy question. A cache only
  makes each compile that the policy decides on cheaper.
- **What the existing translation cache already took:** 857 of the 927
  lookups at startup hit. Fresh translation is 0.64M (0.29%), and the hit
  path still costs 5.5M. The earlier ledger
  (`g3/2026-11-22-c1-translation-cache.md`) recorded a cut of −10.8M
  (−11.6%) at the time.

### 2. Relocation

What the code embeds, from all 370 logged compiles:

| embedded | how | count |
|---|---|---:|
| calls to the 8 runtime helpers | `Abs8` (movabs + call; `Linkage::Import`, not colocated) | 865 |
| calls to other compiled functions (pure callees, self-recursion) | `X86CallPCRel4` (`Linkage::Local`, colocated) | 75 |
| constants | immediates, or the function's own constant pool (PC-relative inside the buffer, no relocation) | — |
| heap objects, symbols, guard cells | **none**: reached through `JitCtx` and the descriptor arrays passed as arguments | 0 |
| libcalls, data objects | none | 0 |

The ways the issue lists to make code persistable:

- **`cranelift-object` relocatable objects patched at load.** Not needed.
  `JITModule::define_function_bytes(id, align, bytes, &[ModuleReloc])`
  takes the stored bytes and relocations. `finalize_definitions` then
  patches them, as it already does for every fresh compile. The measured
  in-process cost of mmap + copy + patch + mprotect is 7.9–23.6 µs per
  function (median 9.7 µs). Cranelift's own finalize is 8.5 µs. The
  median compile it replaces is 1.74 ms.
- **Indirection through a per-run table** (a load per helper call). Not
  needed. The only absolute targets are 8 helper addresses, patched once
  per load. The calls sit off the hot path (pow, fmod, math1, polls), so
  even an indirect call would cost nothing measurable, but there is no
  reason to pay it.
- **Pinning addresses through the frozen boot heap.** Not needed. The
  code holds no heap address. The *metadata* next to it (`CompiledLoop`:
  symbols, guard lists, callee guards, deopt maps) holds `Sexp`s. It is
  rebuilt each run by the analysis that has to run anyway to form the
  key: `analyze_loop` is 1.44M of nbody's 223M. The cache never stores a
  `Sexp`, a `Sym` id, a code stamp or an epoch.

### 3. Key and invalidation

The issue's key (body hash, guard set, type variant, numeric mode,
version, CPU) is right in spirit. The council noted that it is wrong if it
uses runtime identities. The key is the hash of everything that
determines the bytes, and of nothing that is per-run:

- **The function as built.**
  - *Stage 1:* the canonical CLIF text of `cl_ctx.func` before
    `define_function`. External names are canonicalized: helpers by name,
    callees by their own cache key, never by `FuncId`. Equal CLIF + equal
    flags + equal Cranelift gives equal bytes. Building CLIF costs about
    17% of a compile (37M of nbody's 223M), so a CLIF-keyed hit saves
    about 83%.
  - *Stage 2:* the canonical plan instead (`LoopPlan`/the closure plan):
    the op range with operands, constants by value, `JType`s of variables
    and arguments, guard symbols by name, and callee plans recursively. A
    hit then skips CLIF building too, so it saves about 99%. Stage 2
    needs the verify mode below to prove that equal plans give equal CLIF.
- **The build.** The binary's GNU build ID. It covers the `JitCtx`/
  descriptor offsets, the helper set and its signatures, the emitter, and
  the Cranelift version.
- **The target.** The ISA flags string from `cranelift_native` (CPU
  features, e.g. SSE4.1, AVX2, BMI) and the shared flags (`opt_level`,
  `preserve_frame_pointers`). A machine with fewer features misses; it
  never runs code for features it does not have.
- **The numeric policy** (G5's `NumericPolicy`), once it reaches the JIT.
  Until then the build ID covers it.

What invalidates an entry:
- **Nothing is invalidated in the file.** Validity at *use* is what the
  runtime checks already for fresh code:
  - `closure_guards_ok`, `base_guard_ok` and `cx.watched_changes()` run
    on every entry against the metadata that this run's analysis rebuilt;
  - guard epochs, `fn_version` and `search_epoch` stay per-run and are
    never stored. The council's objection (epoch values are not
    persistent identities) does not arise.
- **A changed package version or base binding** changes the code object's
  ops or constants, and so the key. Or it fails a guard at entry, exactly
  as for fresh code.
- **A new build** uses a new directory. The old one is deleted when its
  build ID is not the running one and it is older than 30 days.

### 4. Where code comes from

- **Lazily, only.** Native code is specialized on the types seen at run
  time and compiled only past the thresholds. Install time cannot know
  either. Precompiling a package's closures would compile code that no
  run enters: the measured package loads and uses made 0 compiles.
  `R CMD INSTALL`'s analogue in robigo is the translation cache
  (follow-up 3), not native code.
- **Where it lives:** `${XDG_CACHE_HOME:-~/.cache}/robigo/jit/<build-id>/`.
  It never lives in `lib/robigo-cache` of the standalone tarball:
  - that directory belongs to the tree, written once by the tree's
    builder, and is read-only to users;
  - native code depends on the user's CPU, not the build machine's.

  `ROBIGO_JIT_CODE_CACHE=0|1|verify|<dir>` turns it off or on, verifies,
  or moves it.
- **Entries:** one file per key (`<hex key>.rjc`), median 2.3 KB. Each
  holds a header (magic, format version, build ID, ISA flags hash), the
  bytes, the relocations with symbolic targets, and a keyed checksum.

### 5. Trust

Cache files are executable code:

- **Location and ownership.** The cache is used only if its directory is
  owned by the user, mode 0700, and not group- or world-writable.
  Otherwise the cache is off for the run, with no message.
- **Never from elsewhere.** Nothing in `R_HOME`, a package library or a
  tarball is ever read as native code. `install.packages()` and
  `R CMD INSTALL` never write the cache.
- **Integrity.** Each entry carries a keyed hash (BLAKE3 or SipHash-2-4)
  of header + bytes + relocations. The key is a random per-user secret in
  the cache directory (0600). Any mismatch is a miss.
  - This stops corruption, truncation, and entries copied in from another
    user or machine.
  - It does not stop someone who can write the user's cache directory. That
    person can already edit `~/.Rprofile`, so the cache grants nothing new.
    The `.rtc` reasoning is the same.
  - The measured hash cost is 0.03–9.4 µs per entry.
- **Unwritable directory:** no cache, silently. A read-only cache (only
  hits, no writes) is allowed.
- **Corrupt entry:** a miss, then a fresh compile, and the entry is
  rewritten.
- **Racing processes:** an entry is written to a temporary file in the
  same directory, fsync-free, then `rename`d into place. Readers see a
  whole file or none, and two writers of one key write the same bytes.
  `mclapply` children inherit compiled code over `fork()` and may write
  entries too.
- **Mapping:** an entry is read with `read`, not mapped, so a file
  truncated under a reader is a miss, never a SIGBUS (the `.rtc`
  lesson). At 2.3 KB the read costs nothing.
- **The verifier.** `ROBIGO_JIT_CODE_CACHE=verify` compiles every hit
  fresh, compares bytes and relocations, and runs the fresh code. rt-ci
  runs the JIT conformance slice in this mode. A difference fails it.

## The design, for when it is built

1. **Load path:**
   - `compile_loop`/`compile_closure` run the analysis as today;
   - build the key (stage 1: after CLIF building; stage 2: from the plan);
   - look up `<dir>/<key>.rjc`;
   - on a hit, `declare_function` a fresh local name, remap the stored
     relocations (helper name → this module's helper `FuncId`; callee key
     → the callee's `FuncId` in this module, compiled or loaded first, as
     the callee order is today), then `define_function_bytes` and
     `finalize_definitions`;
   - on a miss, compile as today, then write the entry.
2. **The engine is not created any earlier.** Startup stays free of the
   cache: the directory is opened on the first compile only.
3. **Counters.** `ROBIGO_JIT_OPT=report` gains `cache hits=… misses=…
   writes=… bytes=…`.

## When to revisit

Build the cache as soon as any one of these holds. Each is measured with
`scripts/code-cache-census.py` (in git history: `git show 0bdfb148a:scripts/code-cache-census.py`).

1. **Real workloads compile.** On a corpus of real workloads (the G4
   package suite's test runs, the dogfooding scripts), the median workload
   that compiles at all spends **≥ 3% of its instructions or ≥ 10 ms** in
   native compiles. Today it is 0: none of them compiles.
2. **The JIT gets broader.** Lower thresholds, compile-ahead (#376) or G8's
   optimizing tier raise the benchmark suite's compile share to **≥ 5%
   geomean**. It is 2.0% today. A tier that compiles more code and slower
   code makes this likely; G8 should re-run the census at each milestone.
3. **Repeated runs matter.** A user-visible case of repeated short runs is
   filed: Rscript jobs in a loop, or a test runner that starts a process
   per file.

## Staged plan, if a trigger fires

Every stage keeps cold-run numbers: `scripts/perf.py --metric instr` and
`scripts/rt-startup.py` run with the cache off, and the 0.5% gate holds.
Warm numbers are reported beside them, never in place of them.

| stage | content | metric and gate |
|---|---|---|
| 0 | Permanent counters: code bytes and compile ns in `ROBIGO_JIT_OPT=report` (follow-up 1). | `code-cache-census.py` reproduces this ledger's per-compile table within noise. |
| 1 | CLIF-keyed cache: entry format, directory checks, atomic writes, `define_function_bytes` load, `verify` mode, `report` counters. | Warm second run: native-compile instructions on the 36 compiling benchmarks fall by ≥ 80% (nbody 223M → ≤ 45M). Cold run ≤ +0.5% instructions on all 93. `rt-startup.py` unchanged (no file opened). JIT conformance slice green under `verify`. A mutation script (as `rt-tcache-mutate.py`) on the entries: every damaged file is a miss, never a crash. |
| 2 | Plan-keyed lookup, before CLIF building. | Warm native-compile instructions ≤ 2% of cold (nbody ≤ 5M). `verify`: 0 differing over the benchmark suite and the JIT slice. |
| 3 | Eviction and limits: a size cap (default 64 MB), pruning of other build IDs, and an `R CMD`-style `robigo CMD jitcache --clear`. | Cache size bounded under a 10,000-entry fuzz; pruning tested. |

## Follow-ups

1. **Permanent JIT compile counters** (tiny). Make the probe's data
   permanent in `native_jit::Stats` and the report line: code bytes, and
   compile wall ns split into analysis, CLIF building and codegen. Today
   only counts exist.
2. **Measure and design a namespace snapshot for startup and `library()`.**
   Lazy-load fetch and unserialize is the largest repeated per-run cost
   measured: 51.2M of 220.7M at startup, 250–343M (47%) of `library(glue)`
   and `library(stats4)`, 278–288M (32–40%) in the S4 benchmarks. This is
   the "startup snapshot" the spare-cores council folded #377 into. It
   belongs to G6.
3. **Extend the translation cache:**
   - to every lazy-load database of the tree (parallel, splines and
     stats4 have none: `library(stats4)` translates 28.6M fresh, 3.95%);
   - to installed packages, written by `robigo CMD INSTALL` beside the
     package's `.rdb`, by the `.rtc` design's own install hook;
   - optionally, to runtime-made byte code keyed by content (methods'
     generics: 42–53M in the S4 benchmarks).

   The measured bound is small (geomean 1.009× on the benchmarks; 1–4% of
   package loads), but it reuses an existing format and trust model, so it
   adds no new risk.

   Done in #1211 (`docs/ledger/g6/2026-12-18-tcache-all-dbs.md`): every
   database of the tree and installed packages, with the promise codes
   their frames force. `library(stats4)` and `library(glue)` now translate
   nothing fresh. The S4 benchmarks are left with 3.3–4.5M (0.4–0.7%), too
   little for the content-keyed cache, which is not built.

The earlier analyses this supersedes for the G3 runtime:
- `docs/ledger/spare-cores.md`, Q2: the old runtime, compile ≈ 0 on
  short programs;
- `docs/spare-cores-council.md`, on #377: "fold into G6's startup
  snapshot". That ruling holds in substance: the repeated cost is the
  start, not compilation.
