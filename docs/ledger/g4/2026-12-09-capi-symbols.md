# g4-packages A2: libR's entries, as a table, with stubs for what is not ported

- Why: an entry robigo does not export is an undefined symbol at
  `dyn.load`, so a package that names it once, on any path, fails to
  install (`Rf_match` stopped 43 packages until #1207). The fix is a table
  of every entry GNU R offers packages, a "not implemented yet" stub for
  each function in it that robigo has not ported, and ports in the order
  the 436 sweep packages use them.

## The table: `tests/capi/libr-4.6.tsv`

`scripts/capi-census.py libr`, run in the 4.6.2 oracle (Colab g4-s's
chroot, 2026-12-09), writes one row per symbol that the oracle's `libR.so`
defines (`nm -D --defined-only`) and that either `tools:::funAPI()` lists
or an installed header (`R.home("include")`) declares. A header's
`F77_NAME(x)` counts as `x_`, and `#define x Rf_x` counts as `Rf_x`.

There are 1,027 entries: 921 functions and 106 data symbols. Each row has
two use counts:

- `src_pkgs`: how many of the 474 package source tarballs in S's sweep
  cache name the symbol in `src/` or `inst/` C, C++ or Fortran.
- `imports`: how many of the 107 packages with shared libraries in GNU R's
  own build of the 221-package suite import it (`nm -D --undefined-only`).

The `owner` column marks the five entries R3 ports
(`origin/track/g4-r3-altrep-serialize`): `R_tryEvalSilent`,
`R_getAttributes`, `R_InitInPStream`, `R_Unserialize` and `R_Serialize`.

On this branch the 921 functions fall into four groups:

- 736 are ported.
- 175 are stubs.
- 4 are left undefined because R3 owns them. (`R_Serialize` is exported
  already.)
- 6 are left undefined because no header declares them: `Rf_CleanEd`,
  `dblepr1_`, `intpr1_`, `labelpr_`, `realpr1_` and `xerbla_`.

Of the 106 data symbols, 15 are defined and 91 are not:

- 48 are covered by robigo's header macros, so a package built against
  robigo's headers never imports them: every
  `R_*Symbol`, `R_GlobalEnv`, `R_BaseEnv`, `R_EmptyEnv`, `R_NaString`,
  `R_BlankString`, `R_MissingArg` and `R_UnboundValue`.
- 43 need real definitions. A data symbol cannot be stubbed: a package
  that imports one fails when it loads, not when it calls. This PR ports
  the three of them that a package uses and that are plain globals in
  GNU R (`R_NamespaceRegistry`, `R_CStackLimit`, `R_CStackStart`), plus
  `R_CStackDir`, which no installed header declares but rJava declares
  itself. The other 40 are listed under "Left" below, with the reason
  each one stays undefined.

## Stubs

`crates/robigo-rtapi/build.rs` generates `libr_stubs.c` from the table.
Each function row that an installed header declares and that has no owner
becomes a stub:

```c
void robigo_libr_stub_NAME(void) { robigo_rtapi_not_yet("NAME"); }
void NAME(void) __attribute__((weak, alias("robigo_libr_stub_NAME")));
```

The stub is a weak alias, so a real export of the same name overrides it
at link time, whether it comes from Rust or from `api.c`.
`robigo_libr_stubs[]` lists every stub as `{name, stub}`. That keeps the
stubs alive through `--gc-sections`, and the tests read it through
`robigo_rtapi::libr_stubs()`.

When a package calls a stub, it gets the error at the call:
`robigo: 'NAME' is not implemented yet`. Before, `dyn.load` failed with an
undefined symbol.

Two tests check this, both in `crates/robigo-rtapi/tests/capi.rs`:

- `libr_table_exports_and_stubs_agree`: every eligible row is a dynamic
  symbol that resolves either to its `EXPORTS` entry or to its stub. The
  set of stubs is exactly the eligible rows, and nothing else is stubbed.
  The first run found four graphics engine functions that were exported
  but missing from `EXPORTS`: `GEExpressionMetric`, `GEStrMetric`,
  `GEGlyph` and `GEdeviceDirty`. They are listed now.
- `a_libr_stub_raises_not_implemented_yet`: a stub called through `.Call`
  raises robigo's error.

### Configure link probes

Before any stub went in, the 474 sources' `configure`, `configure.ac` and
`configure.in` were searched for link tests. Of the 61 `AC_CHECK_FUNC`,
`AC_CHECK_LIB`, `AC_SEARCH_LIBS` and `AC_LINK_IFELSE` lines, none tests a
libR symbol. All of them probe system libraries: cairo, libxml2, ICU, GL,
proj, gmp, jags, udunits, and the C library.

Two packages come closer:

- XML builds and runs a finalizer probe with `R CMD SHLIB`, but inside
  `if test -n ""`, so it never runs.
- XML and Cairo compile header checks: `cetype_t`, and the existence of
  `R_ext/RConn.h`.

A link probe could not see robigo's exports anyway: Makeconf's `LIBR` is
empty and the API lives in the executable. So every symbol is stubbed and
none is held back.

## Ported here, with capi cases

Each port follows GNU R's source:

- **`tests/corpora/capi/cases/region.R`:**
  - `INTEGER_GET_REGION`, `REAL_GET_REGION`, `LOGICAL_GET_REGION`,
    `RAW_GET_REGION` and `COMPLEX_GET_REGION` (wk, readxl, vroom).
  - `INTEGER/REAL/STRING_IS_SORTED` and `INTEGER/REAL/LOGICAL/STRING_NO_NA`
    (checkmate). `LOGICAL_IS_SORTED` is `attribute_hidden` in libR and is
    not exported.
  - `R_altrep_class_name` and `R_altrep_class_package` (vroom), and
    `DATAPTR_RW`.

  `api.c` copies a standard vector's region itself, as `altrep.c` does.
  For an ALTREP vector it calls `robigo_rtapi_alt_get_region`
  (`altregion.rs`). Robigo's own compact sequences answer as
  `compact_*_Get_region` does. A package's class answers through its
  `Get_region` method, or else through the default copy via `Elt`
  (`Cx::altvec_get_region`).

  The count is GNU R's `min(n, length - i)`, which is negative past the
  end. `INTEGER_GET_REGION` moved from Rust to the same C, because the
  Rust version returned 0 past the end. The case covers plain vectors,
  `3:9`, `as.double(1:6)` and the decreasing sequences before and after
  expansion, package classes for every atomic type with only `Elt`, and a
  class with its own `Get_region` and hints.
- **`tests/corpora/capi/cases/libr_misc.R`:**
  - `Rf_GetOptionWidth` (readr, readxl, vroom), `Rf_setVar` (survival),
    `Rf_copyMatrix` (Matrix; by row with the source index running on
    across rows, as `FILL_MATRIX_BYROW_ITERATE` does), `R_forceAndCall`
    (purrr), `R_atof` (foreign) and `R_strtod`.
  - `R_RunWeakRefFinalizer` (igraph): `robigo_rt::fin`'s port, now public,
    behind GNU R's "not a weak reference" check.
  - `IS_SCALAR`.
  - `Rf_logspace_add`, `Rf_logspace_sub` (Matrix), `Rf_log1mexp`,
    `Rf_pow1p`, `Rf_dpois_raw`, `Rtanpi` and `Rf_dpsifn`.
  - `R_NamespaceRegistry` (named by cpp11, Rcpp, rlang and QuickJSR's copy
    of cpp11, behind `R_VERSION` guards; GNU R 4.6 declares it only under
    `ENABLE_LEGACY_NONAPI_VARS`). It is a field of the isolate's C globals
    block, with a macro in robigo's `Rinternals.h`, like `R_BaseNamespace`.
  - `R_CStackLimit`, `R_CStackStart` and `R_CStackDir` (rJava's `init.c`).
    rJava declares them `extern` itself, without `Rinterface.h`, so a
    header macro cannot reach them: they are process data symbols
    (`robigo-rtcore`'s `limits.rs`). rJava measures the stack from all
    three and lowers `R_CStackLimit` after the JVM adds guard pages, so a
    limit that C sets has to be the one that `Cstack_info()` reports and
    the check enforces. The words belong to the first isolate made while no
    other holds them, which in a session is the main one. Any later isolate
    keeps bounds of its own, which C cannot see.

    The words are C-boundary state. The check reads the isolate's own
    fields, as it did before the words existed. The holder writes its
    fields to the words when it takes them over and whenever it changes its
    limit (the raise in `R_SignalCStackOverflow` and the restore in
    `R_jumpctxt`), so native code that reads them, as rJava's `init.c`
    does, sees GNU R's values. It reads `R_CStackStart` and `R_CStackLimit`
    back where native code can have written them. Both are read when a
    native call returns (the end of `Cx::call_out`, the way foreign code
    runs) and after `dyn.load`'s `dlopen` and `dyn.unload`'s `dlclose`,
    whose library initializers and finalizers are native code that runs
    outside it (`Cx::read_c_stack_words`). The other `dlopen`s, of system
    libraries (curl, the compressors), run no code that knows R. `R_CStackLimit` alone is read when a C export enters the
    isolate (`enter_raw`, the only way an export gets a capability), through
    a pointer to the isolate's limit word, so every export pays one load and
    no branch. `R_CStackDir` is fixed at 1.
    The only writers in the 474 sources are rJava's: inside a `.Call` on
    the R thread (init.c), and at embedding start in JRI (`Rinit.c`, whose
    hooks robigo leaves undefined). None writes from another thread while R
    runs.

    **Gap: `R_CStackStart` written before a call back in.** A start that
    native code writes and that is followed by a call into the isolate
    without a native return in between is not seen until that return. The
    case is an embedder that sets `R_CStackStart` at top level and then
    calls in. The known instance is JRI (rJava's `jri/src/Rinit.c`), whose
    two `initR` variants set `R_CStackLimit = (uintptr_t) -1` after
    `Rf_initialize_R`; that is the limit, which is read, and no package in
    the 474 writes the start. JRI cannot link today (its hooks are left
    undefined above), so take this up with embedding.

    **Gap: `R_CStackDir` written by native code.** The words' direction
    is fixed at 1, the direction robigo's stacks grow on every target it
    builds for. GNU R sets it once, at startup (`R_CStackDir` in
    `unix/system.c`); a package that writes it would change GNU R's check
    and not robigo's. No package in the 474 writes it (rJava reads it).

    **Gap: a GNU IFUNC resolver run by `dlsym`.** On ELF, `dlsym` for an
    indirect function runs its resolver, which is a package's code; R's
    symbol lookup (`R_dlsym`, dynamic lookup only) does not read the words
    back after it. A resolver that sets `R_CStackLimit` would be seen at the
    next point the words are read back instead: the native call's return,
    or a C API entry before it (`enter_raw` reads the limit).

    **Not covered: package code of two isolates at once.** The words are
    the process's: C code of a second isolate, on its own thread, that
    stores to `R_CStackLimit` while the holder reads it is a data race in
    C's model, as it would be with two threads in one GNU R. GNU R runs
    package code on one thread; robigo's second isolates are not yet given
    packages that touch the words. This is part of the multi-isolate
    follow-up named in the PR.

    The capi case `cstack_sync` lowers the limit from C and recurses to
    GNU R's C stack error after each way native code reaches R: a `.Call`'s
    return, `Rf_eval`, `R_ToplevelExec`, an ALTREP method's return, and a
    shared object's initializer and finalizer (`dyn.load`, `dyn.unload`).
    Case (a) also checks that the error's raise of the limit is undone
    when it unwinds, in `Cstack_info()` and in the word C reads, and the
    case prints the same lines when the stack has no limit (a stack over
    100 MB, as GNU R treats it). Its `Rf_eval` row also shows the depth: the same recursion through
    `Rf_eval` stops at fewer frames after the write than before it. Without
    the read in `enter_raw`, its `Rf_eval` and `R_ToplevelExec` rows fail.

    When the holder ends, its claim is released, and the next isolate made
    holds the words. An isolate that was already alive keeps its own
    bounds. C code that runs in an isolate other than the holder reads and
    writes the holder's words, so a write there changes only the holder's
    limit (as of the holder's next native boundary).
    `robigo-rtcore`'s `tests/cstack_words.rs` checks this. A second
    isolate, on a thread with its own stack while the first lives, gets
    GNU R's "C stack usage … is too close to the limit" from its own
    bounds, and a write to `R_CStackLimit` leaves its limit alone. The
    holder reads a write after the native call returns and inside a call
    back into it, the overflow error's raise is in the word, and the next
    isolate made after the holder ends holds the words.

## Left, by use

- **`Rf_copyMatrix` from a package's ALTREP source:** robigo raises
  `robigo: 'copyVector from package ALTREP' is not implemented yet`, an
  error it shares with `Rf_copyVector`. GNU R copies through the typed
  accessors (`INTEGER(s)` and the others), which call the class's
  `Dataptr`. A Dataptr-only integer class fills the matrix in GNU R.

None of these is imported by a package that installs today. The packages
that import them sit behind other failures.

- **Graphics engine (A2b):**
  - `GEaddDevice2`: imported by 4 packages, named by 5 sources.
  - `Rf_ndevNumber`, `Rf_desc2GEDesc`, `GEdeviceNumber`,
    `GEplayDisplayList`, `GEcreateSnapshot`, `GEfromDeviceWidth`: imported
    by 1 each (Cairo, systemfonts).
  - The rest of the 45 stubs from `GraphicsEngine.h` and 8 from
    `GraphicsDevice.h`.
- **Event loop:** `addInputHandler`, `removeInputHandler` and the data
  symbol `R_InputHandlers` (Cairo: imported by 2, named by 5). The data
  symbol needs a real definition, `&BasicInputHandler`, together with
  eventloop.c's handlers.
- **Non-API accessors that sources name, mostly behind `R_VERSION`
  guards:** `Rf_elt` (28), `Rf_allocSExp` (12), `BODY`, `FORMALS` (11),
  `Rf_findVarInFrame3`, `CLOENV` (9), `STRING_PTR` (7), `NAMED`, `PRENV`
  (5), `R_PromiseExpr`, `R_BytecodeExpr` (4), `Rf_pmatch`, `REFCNT` (3).
  These are stubs now. Each will be ported when a package's install shows
  it on a path that runs.
- **Embedding API (`Rembedded.h`, `Rinterface.h`, `RStartup.h`):** stubs.
  Robigo is not embeddable through them.
- **Data symbols without definitions (40).** Uses are given as (sources
  that name it, GNU-R-built libraries that import it). None is imported by
  a library built against robigo's headers.
  - Console and front-end globals: `ptr_R_*` (15; 11 named once, all by
    rJava's JRI), `R_Interactive` (3, 0), `R_Home`, `R_HistoryFile`,
    `R_HistorySize`, `R_Consolefile`, `R_DirtyImage`, `SaveAction`,
    `RestoreAction`, `R_SignalHandlers` (1, 0 each, all JRI),
    `R_Outputfile` (2, 0), `R_TempDir`, `R_RestoreHistory`, `R_NoEcho`,
    `R_GUIType`, `R_running_as_main_program` (0, 0).

    The named uses come from rJava's JRI (`src/jri`), which embeds R into
    Java: it sets these hooks before it starts R, and robigo's front end
    reads none of them. Defining them would let JRI build and then ignore
    what it sets. Robigo is not embeddable through `Rembedded.h`, whose
    functions are stubs. The other hits are comments: pak's and yaml's
    `R_Interactive`, and geometry's `R_Outputfile`.
  - Event loop: `R_InputHandlers` (5, 2: Cairo, later, rJava, reticulate,
    rgl), `R_PolledEvents`, `R_wait_usec`, `R_timeout_handler`,
    `R_timeout_val` (0, 0). These go to A2b with `addInputHandler` and
    `removeInputHandler`: the symbol's value is `&BasicInputHandler`, a
    list that eventloop.c's handlers walk, so a bare definition would
    register handlers that never run.
  - `R_GlobalContext` (1, 0: later declares it as `void *` itself). It
    points to GNU R's `RCNTXT`, whose layout robigo's contexts do not have.
  - `R_Srcref` (0, 0). It is evaluator state (the current srcref, which
    robigo keeps per context), not a plain value.
  - Math threads: `R_num_math_threads`, `R_max_num_math_threads` (0, 0).
  - RNG: `N01_kind` (0, 0).
- **Fortran and printing helpers no header declares:** `xerbla_` (named
  by 4 sources) and `dblepr1_`, `intpr1_`, `realpr1_`, `labelpr_`. These
  are undefined, as the foreman's rule says.
- **Headers:** the oracle has 42 files under `/usr/share/R/include`, and
  robigo's tree has 61. Robigo's tree has GNU R's headers under `gnur/`,
  with robigo's own `Rinternals.h`, `Rconfig.h`, `Rmath.h` and
  `Rversion.h` at the top. The top level lacks `R.h` and `R_ext/`, which
  is A3's cause 4 (Matrix's `R_ext/Print.h`) and the "R include directory
  is empty" warning. R2's `track/g4-r2-rcpp` adds `include/R.h`.
