# robigo-core and robigo-capi (goalpost G2)

> **Historical status:** `docs/core.md` is the G2 specification for
> `robigo-core` and `robigo-capi` (GNU R 4.5.0). Both crates and the old
> bridge were deleted in M7 cleanup (`#1188`); the object model and
> source-compatible C API specified here were realized directly — without a
> bridge — in the completed G3 rewrite (`robigo-heap` + `robigo-rtapi`,
> targeting GNU R 4.6.2; see `docs/g3.md`, `docs/architecture.md`, and
> `docs/ledger/g3/2026-12-07-m8-exit.md`). §10 (fork-safety, multi-isolate
> design, frozen segments) remains a forward reference for G4 and G8; §13
> (`methods` S4 hooks) landed in G3 (`crates/robigo-rtapi/src/pkgs/methods`,
> `crates/robigo-rt/src/s4.rs`).

The new object model, its memory manager, and GNU R 4.5's C API exported
over it as a `libR.so`. Spec: `docs/design.md` §3.1, §5.3 (F1–F6), §5.5
and G2 in §5.6; `docs/architecture.md` "The core object model". The
memory manager was decided by the bake-off (`experiments/memory`,
`docs/ledger/memory.md`): a non-moving mark-region heap with
conservative stack scanning and reference counts kept only for
copy-on-modify. This document fixes the concrete layout and the
boundaries; the ledger (`docs/ledger/core.md`) records what was measured.

**The contract (lead's decision, 2026-10-28): source compatibility.**
Max's existing R scripts must run on robigo unchanged, and robigo must be
the fastest R; recompiling packages from source for robigo is acceptable.
So robigo does *not* load GNU R's pre-compiled binaries (neither GNU R's
own base-package `.so`s nor installed CRAN binaries). It is compatible
with GNU R's C API at the *source* level: `R.h`, `Rinternals.h`,
`Rinlinedfuns.h`, the `R_ext/` headers, and the `Defn.h`/`USE_RINTERNALS`
level that GNU R's own base-package sources use. Packages are reinstalled
for robigo from source, the way users reinstall after an R major-version
upgrade, through GNU R's own install code (§8).

**Exit gate (G2):** inside robigo, `install.packages("fastmap", repos =
<CRAN or a local source repository>)` builds `fastmap` from source against
robigo and its tests pass; then `digest`, a small cpp11 package and a small
Rcpp package (C++ exceptions and `R_UnwindProtect`); and GNU R's
base-package natives built from the R 4.5.0 sources against robigo's
headers, `stats` first (it unblocks `deriv`, splines, `cov`/`cor`, `optim`
and most dataset examples). Binary repositories (PPM, r-universe) are out
of scope; a robigo binary cache can come later.
**Metrics, in order:** (a) `capi` corpus cases passing
(`scripts/corpus.py run capi`, its cases compiled against robigo's
headers); (b) weighted coverage of `tests/capi/symbols.tsv` by
*implemented* exports (stubs that raise "not implemented" do not count;
`crates/robigo-capi/coverage.py`); (c) the gate.

## 1. What the C API fixes, and what is ours

Package sources reach R objects through the API's functions, macros and
inline functions and a few global variables:

- **functions** (`INTEGER`, `STRING_ELT`, `Rf_allocVector`, `ATTRIB`,
  `TYPEOF`, `LENGTH`, ...), exported by `libR.so`;
- **data symbols**: `SEXP` variables (`R_NilValue`, `R_GlobalEnv`,
  `R_NamesSymbol`, `R_NaString`, `R_BlankString`, ...), numbers
  (`R_NaInt`, `R_NaReal`, `R_NaN`, `R_PosInf`, `R_NegInf`), and a few
  whose type is fixed by the headers: `R_PPStack`/`R_PPStackTop`/
  `R_PPStackSize` (`SEXP*`, `int`, `int`: the protect stack is a C array
  of `SEXP`, as in GNU R), `R_interrupts_pending`, `R_Interactive`,
  `R_CStackLimit`, `R_isForkedChild`, `R_TempDir`, ...;
- **struct layouts in headers**: `R_CallMethodDef` & co (registration),
  `Rcomplex` (`{double r, i}`), `R_altrep_class_t` (`{SEXP ptr}`),
  `R_outpstream_st` (serialization), `DevDesc`, and for base-package
  sources `RCNTXT` — all sized by robigo's headers.

**The layout behind a `SEXP` is robigo's**, chosen for speed (§2), and
robigo's headers map the macros onto it.

*Audit (2026-10-28), why the headers matter:* `Defn.h` defines
`USE_RINTERNALS` (Defn.h:49-51), and 39 C files of GNU R's base packages
include it — stats (cov, deriv, model, optim, optimize, splines), graphics
(base, graphics, par, plot, plot3d), grDevices (13 files: devices, colors,
devPS, ...), methods (methods_list_dispatch, utils,
do_substitute_direct), utils (io, size, stubs), tools (install, Rmd5,
Rsha256, gramRd, ...), parallel (fork), tcltk. Those compile the
accessors as direct field accesses: counted over their sources, `CDR` 579,
`REAL` 578, `INTEGER` 482, `CHAR` 210, `CADR` 198, `LENGTH` 153, `TYPEOF`
121, `CADDR` 94, `LOGICAL` 48, `XLENGTH` 21, `TAG` 16, `RAW` 15,
`COMPLEX` 10, `PRINTNAME` 8, and single uses of `CLOENV`, `FORMALS`,
`BODY`, `ATTRIB`, `ENCLOS`, `SYMVALUE`, `INTERNAL`, `DDVAL`, `ENC_KNOWN`,
`IS_CACHED`, `ENSURE_NAMEDMAX`, `RTRACE`/`SET_RTRACE`, `SET_OBJECT`,
`SET_TYPEOF`, `EXTPTR_TAG`/`EXTPTR_PROT`. The installed `stats.so` imports
`TYPEOF`, `CAR`, `INTEGER`, ... as functions only from its other files.
Loading GNU R's own binaries would have pinned GNU R's `SEXPREC` (a
32-byte header with two generation-list words); under source
compatibility robigo instead builds those sources against its own
`Defn.h`, whose macros address robigo's layout. CRAN packages cannot
define `USE_RINTERNALS` since R 4.3 (the census confirms they import the
accessors as functions), so they need nothing beyond the public headers.

## 2. Object layout

All objects are 16-byte aligned, 16-byte granules, allocated by the heap
(§3). Every object starts with a 16-byte header:

```text
+0  u8   type     GNU R's SEXPTYPE number (NILSXP 0 ... OBJSXP 25)
+1  u8   flags    OBJECT 0x01 · ALTREP 0x02 · EXTDATA 0x04 · IMMORTAL 0x08
                  · BARRIER 0x10 · spare 0x20 · HOST 0x40 · NO_TRACKREFS 0x80
                  (GNU R's `spare`: TRACKREFS is `!spare`; BARRIER: the
                  store barrier's state bit, §3; marks are in side
                  bitmaps, §10)
+2  u16  gp       GNU R's sxpinfo.gp, bit for bit (LEVELS): encodings
                  BYTES 1<<1, LATIN1 1<<2, UTF8 1<<3, S4 1<<4, CACHED 1<<5,
                  ASCII 1<<6; MISSING 0..3, DDVAL 0, ACTIVE_BINDING 1<<15,
                  BINDING_LOCK 1<<14, GROWABLE 1<<5, ...
+4  u16  refcnt   copy-on-modify count (GNU R's REFCNT; saturates)
+6  u16  extra    debug/trace/step bits, NOJIT; spare
+8  SEXP attrib   pairlist of attributes, R_NilValue when none
                  (CHARSXP: u32 hash + u32 spare instead)
```

`OBJECT` is GNU R's `obj` bit (has a class attribute), kept in sync by
`setAttrib`/`classgets` like GNU R. `S4` lives in `gp` exactly where GNU R
keeps it, so `LEVELS`/`SETLEVELS` round-trip.

| kind | types | body after the header |
|---|---|---|
| vector | LGL INT REAL CPLX STR VEC EXPR RAW (and WEAKREF) | +16 `length` i64 · +24 `truelength` i64 · +32 payload |
| CHARSXP | CHAR | as a vector of bytes: +16 length · +24 truelength (package scratch, e.g. data.table) · +32 bytes, NUL-terminated |
| node | LIST LANG DOT PROM CLO SYM EXTPTR BCODE OBJ(S4) | 48 bytes: +16 car · +24 cdr · +32 tag (GNU R's three node fields under its accessor names: `PRINTNAME/SYMVALUE/INTERNAL`, `FORMALS/BODY/CLOENV`, `PRVALUE/PRCODE/PRENV`, `EXTPTR_PTR/PROT/TAG`) · +40 aux, the 4th word (below) |
| environment | ENV | a node whose only fixed field is ENCLOS at +24; +16, +32 and +40 are the frame's (below) |
| ALTREP | any vector type with flag ALTREP | +16 data1 · +24 data2 · +32 class (a RAWSXP holding the method table, as GNU R) · +40 aux (R_NilValue) |
| external data | vector with flag EXTDATA | +16 length · +24 truelength · +32 data pointer · +40 owner word · +48 release fn |
| host proxy | ENV CLO PROM BUILTIN SPECIAL EXTPTR ... with flag HOST | +16/+24/+32 node fields (R_NilValue; the API asks the host) · +40 host handle · +48 release fn (§6) |

- **The 4th node word** (council item 20). The 48-byte class holds a
  16-byte header and four words, so a node has a 4th word at no cost
  (with three it was 40 bytes in the 48 class). It is an object field:
  R_NilValue when the node is made, traced by every collection, written
  through the store (§3). No C API reaches it (GNU R has no such field):
  it is reserved for the runtime after G3, for an environment's slot
  frame, a closure's compiled-code cache (the JIT's, which GNU R keeps in
  BODY as a BCODESXP) and a call's call-site cache (resolved function and
  dispatch). Why an object and not a raw word: the collector can trace
  it, so no cache needs a side table of roots, and no conservative scan
  has to keep a cache's target alive.
- **Environments fix only ENCLOS** (council item 20). C reaches an
  environment's bindings through `Rf_findVarInFrame`, `Rf_defineVar` and
  `R_lsInternal3`; no package imports FRAME or HASHTAB
  (`tests/capi/symbols.tsv`). So `FRAME()`/`HASHTAB()` are shims
  (`robigo_core::env`) that materialize the pairlist of bindings, or the
  hashed frame, from whatever the frame words (+16, +32, +40) hold, and
  only ENCLOS (+24) is a fixed offset (`OFF_ENCLOS`). Until G3 the frame
  words hold GNU R's representation (+16 the frame pairlist, +32 the hash
  table, +40 nil), and materializing is reading it; a runtime
  environment (HOST) has the host build the pairlist (`bridge.rs`). When
  G3 changes the representation, `CAR`/`SETCAR` (and `TAG`) on an ENVSXP,
  which GNU R aliases to FRAME (and HASHTAB), go through the same shims.
- **Sizes reported to R are GNU R's.** `object.size()` and
  `.Internal(inspect)` count GNU R's cells and VECRECs (`heapsize.rs`,
  utils' `size.c`), never robigo's slot sizes, so the 4th word changes
  no number R code sees.
- **Payload access** (`DATAPTR`, `INTEGER`, `REAL`, ...): flags clear →
  `x + 32`; EXTDATA → the stored pointer; ALTREP → the class's `Dataptr`
  method (materializing when writable access needs it). One header-byte
  test on the fast path, the same shape as GNU R's `ALTREP(x) ? ALTVEC_DATAPTR(x) : STDVEC_DATAPTR(x)`.
  EXTDATA is not ALTREP: `ALTREP(x)` is false, so packages that branch on
  it see an ordinary vector.
- **Storage variants** (F2): *owned* (inline payload), *external*
  (EXTDATA: a writable buffer owned by someone else, released by the
  sweeper — the bridge's zero-copy arguments, §6), *compact* and other
  *ALTREP* classes (compact intseq/realseq, wrappers, deferred strings and
  foreign buffers are built-in classes; packages define their own with
  `R_make_alt*_class`).
- **Foreign buffers are ALTREP, never EXTDATA.** `INTEGER()` and `REAL()`
  are `DATAPTR` with `writable = TRUE` (`Defn.h`, `altrep.c`), and EXTDATA
  returns its stored pointer with no hook, so a C write would corrupt a
  shared immutable Arrow buffer, or fault on a read-only mmap. An ALTREP
  class sees the writable request. The rule for Arrow is below; NumPy and
  mmap follow the same shape.
- **Scalars and small vectors** need no special case: a length-1 INTSXP
  is 48 bytes (GNU R: 56). Immortal shared constants: `R_NilValue`,
  `R_TrueValue`/`R_FalseValue`/`R_LogicalNAValue`, `NA_STRING`,
  `R_BlankString`, `R_BlankScalarString`, `R_MissingArg`,
  `R_UnboundValue`, `R_RestartToken`, every symbol.
- **Long vectors**: `length` is `R_xlen_t` from the start.

**Header-level inlining.** robigo's `Rinternals.h` may define the hot
accessors inline (`TYPEOF` is one byte load; `INTEGER`/`REAL`/`DATAPTR`
test the ALTREP|EXTDATA byte and otherwise return `x + 32`; `LENGTH`
reads `+16` under the same test) where that is measured faster and stays
correct; the exported functions remain for code that takes their
address. `Defn.h` for base-package sources defines the `USE_RINTERNALS`
macros (`CAR`, `CDR`, `TAG`, `PRINTNAME`, `ENC_KNOWN`, `RTRACE`,
`SET_TYPEOF`, ...) against the same layout.

### Arrow buffers

The reasoning is from the two formats' specifications; none of this is
prototyped. Decided in #203 (Claude Opus, GPT Sol, Gemini, Muse).

| Arrow array | R vector | read-only `Dataptr` |
|---|---|---|
| Float64, no nulls | REALSXP | the buffer |
| Int32, no nulls | INTSXP, scanned at import | the buffer |
| UInt8, no nulls | RAWSXP | the buffer |
| any array with nulls, multi-chunk, misaligned, or not native-endian | by type | materializes |
| Boolean | LGLSXP | materializes: bit-packed, R logicals are `i32` |
| Int64 | not INTSXP: R integers are 32-bit | materializes |
| Utf8 | STRSXP | materializes: `STRSXP` holds pointers to interned `CHARSXP`s |

"The buffer" means base + offset × width of one contiguous chunk. `Length`
is the slice's, never the buffer's capacity, and `TRUELENGTH` is 0, as for
every ALTREP vector (`altrep.c`). "No nulls" means in the slice; `null_count == -1` is unknown, so count it.
Date32 and dictionary indices are Int32 buffers but do not qualify: their
R values are not the stored ones. Pointer-eligible or not, `Elt` and
`Get_region` convert lazily, writing `NA` into null slots: value slots
under a null are unspecified, and R would read them as data.

- **Writable `Dataptr`** materializes once into owned storage held in
  `data2`, and every later access uses that. So code reading through
  `REAL()` copies once, the price of being safe; `DATAPTR_OR_NULL`,
  `REAL_RO` and robigo's kernels read the buffer directly. In-place
  replacement goes through writable `Dataptr` too: `refcnt == 1` says
  nothing about Arrow's other owners.
- **`i32::MIN`** is a valid Arrow value and is `NA_integer_` in R, and no
  INTSXP can hold it otherwise. Import scans once, eagerly: at `DATAPTR`
  a warning could longjmp through arbitrary C. A hit stays INTSXP, reads
  as `NA`, warns "NAs introduced by coercion to integer range" and answers
  `No_NA` false, as `as.integer(-2147483648)` does; `readBin` gives the
  same `NA`. It does not widen to REALSXP, which would make `typeof()`
  depend on the data. The bytes do not change, so the buffer stays
  shareable. Trusted min/max statistics may skip the scan.
- **A NaN whose low word is 1954** is `NA_real_` by `R_IsNA`'s definition,
  in any REALSXP: `readBin` of those bytes is `identical()` to `NA_real_`.
  So Float64 is not scanned and a copy could not do better: it is exact in
  bits, not in the Arrow value, where that NaN is not null. `No_NA` cannot
  claim true for Float64 without a scan.
- **Export** computes validity from R's sentinels: null is
  `x == NA_INTEGER` or `R_IsNA(x)`, never `isnan`, so `NaN` stays valid
  with its bits; no bitmap when nothing is missing. The value buffer is
  shared only while the object is pinned against in-place modification
  (release at a safe point, §12 row 16); otherwise it is copied. LGLSXP and
  STRSXP always convert.
- **`Serialized_state`** returns NULL, so `serialize()` writes the bytes of
  an ordinary vector. `SETLENGTH` errors on ALTREP in GNU R (`memory.c`),
  which an EXTDATA vector would not.

## 3. Memory: the mark-region heap

The `mm-gc` prototype becomes `robigo_core::heap`, unchanged in policy:
64 KiB blocks in 1 MiB chunks, 44 size classes up to 2 KiB, a dedicated
chunk per larger object, free lists extended by the sweeper, fully empty
blocks pooled, dead chunks returned to the OS, alternating mark colors
and skip-clean sweeps with per-block immortal counts. A collection comes
when GNU R's would (`heapsize.rs`, ported from memory.c): when the
objects in use reach `R_NSize` (350,000 nodes) or a vector's data does not
fit in what is left of `R_VSize` (64 MB, counted in 8-byte VECRECs rounded
to the small-vector classes), and both sizes then move towards 30-70%
occupancy (`AdjustHeapSize`); `R_NSIZE`, `R_VSIZE` and `R_GC_MEM_GROW` and
its siblings set them as in GNU R. (The bake-off's 2 MiB floor collected
the C heap after every 2 MiB: once weak references reach proxies, each
collection walks the runtime's object graph, which made it the cost of
package tests.) Every slot is carved at its size
class (the bake-off's allocator cut bump-allocated slots to the request
size, so reusing a dead slot for a larger request of the same class
overran its neighbour; fixed and tested over every request-size pair).
Objects never move, so `REAL(x)`
held by C stays valid across collections.

**Roots** (marked precisely, then traced):

1. the protect stack `R_PPStack[0 .. R_PPStackTop]` (GNU R's own layout,
   exported; `PROTECT`/`UNPROTECT`/`PROTECT_WITH_INDEX`/`REPROTECT`
   index it exactly as memory.c does, including the
   "protect(): protection stack overflow" and `R_signal_reprotect_error`
   errors);
2. the precious list (`R_PreserveObject`/`R_ReleaseObject`,
   `R_PreserveInMSet`), a counted hash set;
3. the global `SEXP` variables of the API and the host-proxy table (§6);
4. **the machine stack, conservatively**: every aligned word from the
   current stack pointer up to the top of the thread's stack
   (`pthread_getattr_np`), after spilling callee-saved registers into a
   `jmp_buf` on the stack. Interior pointers resolve to their object in
   O(1) via the per-block start bitmap, so `double *p = REAL(x) + i`
   alone keeps `x` alive. This is what makes unprotected-but-live C
   locals (common package bugs that GNU R tolerates by luck) safe.
   With the runtime as the embedder (before G3) only the frames of C
   code are scanned: each entry from the runtime into C opens a
   segment, and each hand-over from libR back to the runtime
   (`with_interp`) closes it, after spilling the callee-saved
   registers into the closing frame (`Core::close_scan_segment`). The
   runtime's own frames hold core objects only through precise roots;
   scanned, their stale words kept dead objects alive at random, so a
   finalizer ran one `gc()` late (R6's finalizer tests under rlang's
   `eval_bare`). For the same reason a package routine's segment
   (`.Call`, `.External`, `.C`: `robigo_try_call65`) ends just above
   the routine's stack-passed parameters, not at the bridge's entry
   (the arguments are on the protect stack), and the 1 KiB below, where
   the routine's first frames go, is zeroed first. On x86-64 a naked
   stub makes the call so that the boundary is the ABI's, whatever the
   C compiler: the words the frames above never write (a `jmp_buf`'s
   signal mask, alignment slots, an inlined caller's spill slots) would
   otherwise show the evaluator's stale pointers to the scan for the
   whole call. Elsewhere only the zeroing is done (safe, leakier).

**The rooting rule.** A `Sexp` survives a collection only if it is (1) in
a local or register of the R thread's machine stack (conservative scan;
interior pointers count, and a pointer one past the end of a vector's
allocation, `REAL(x) + n`; one past the end of another object's slot is
the next object's pointer, not its), (2) on the protect stack
or the precious set, (3) reachable from a traced object, or (4) in a
container registered as a root (`Core::root_fns`). A `Sexp` stored
anywhere else — a Rust `Vec`, a `HashMap`, a VM register file or JIT
cache in heap memory, a C global — is invisible and will be freed.
Every off-stack container of `Sexp`s is therefore either a traced R
object (a VECSXP), protected for its lifetime, or registered with a root
callback. gctorture collects on every allocation and poisons freed
slots, so a violation fails at once instead of rarely; CI runs the core
and capi tests (and later the capi corpus) under it. It is GNU R's
(memory.c `gc_force_wait`/`gc_force_gap`, `Core::gc_torture`):
`gctorture(TRUE)` and `gctorture2(step, wait)` set it from R, and
`R_GCTORTURE=step` (or `ROBIGO_GCTORTURE`) with `R_GCTORTURE_WAIT` from
the environment; `gctorture2`'s `inhibit_release` acts only in GNU R's
PROTECTCHECK builds, so it is checked and ignored.

Symbols and the immortal constants are never marked (block immortal
counts), but their fields can change (a symbol's value, attributes put
on a shared constant), so every collection traces the children of the
non-CHARSXP immortals. The CHARSXP cache is weak: it is pruned after marking, before
any memory is reused. Finalizers (`R_RegisterCFinalizer[Ex]`,
`R_RegisterFinalizer[Ex]`) and weak references follow memory.c's
`WEAKREFSXP` protocol: values and finalizers of references with live
keys are marked to a fixed point; then (CheckFinalizers) every reference
whose key died is ready to finalize, with or without a finalizer, and
every reference keeps key, value and finalizer alive for this round.
Finalizers run after the collection, at safe points (after a native call
returns, `gc()`), outside the collector; R finalizers' errors are
reported, not propagated. `onexit = TRUE`
finalizers run at exit.

**The store** (council item 8). Every store of an object into a traced
field of a heap object, from outside robigo-core, goes through one inline
setter, `Sexp::store` (`set_car`, `set_cdr`, `set_tag`, `set_attrib`,
`set_aux`, `set_elt` name its fields): GNU R's `SETCAR` shape (memory.c:
`CHECK_OLD_TO_NEW`, `FIX_REFCNT`, the write). The raw setters are private
to the crate (construction, the collector), so G3 cannot bypass it. Its
fast path is one test of the header's BARRIER bit; the slow path logs the
object in its heap's remembered set and clears the bit, so an object is
logged once. The set is found through the object's block header (every
block and large chunk points at it), so the store needs no `Core`
argument and works for any isolate. Today BARRIER is set on every
immortal object (logged objects are traced on every collection: a
symbol's value, attributes on a shared constant). A generational or
incremental collector (sticky marks, §11) sets it on the objects it
promotes and adds its old-to-young check to the slow path; the fast path
and every caller stay as they are. What still bypasses the store is C
writing through a payload pointer (`STRING_PTR`, `VECTOR_PTR`, `DATAPTR`
of a STRSXP or VECSXP), as in GNU R; such an object must count as always
dirty (Ruby's write-barrier-unprotected objects, §11), and the header's
spare bit 0x20 is kept for that. An external pointer's address is not an
object and has its own setter (`set_extptr_addr`).

**Copy-on-modify counts** (`refcnt`) are GNU R's `REFCNT` protocol since
4.0: `SETCAR`/`SET_VECTOR_ELT`/`SET_ATTRIB`/`SET_STRING_ELT`/`defineVar`
increment the new value and decrement the old; locals and the protect
stack do not count. `NAMED(x)` is `REFCNT(x)`, `MAYBE_SHARED(x)` is
`REFCNT(x) > 1`, `MARK_NOT_MUTABLE` saturates. When the sweeper frees an
object it does not decrement its children (GNU R does not either: a dead
parent's count contribution only makes a survivor look more shared,
which is conservative).

**Allocation fast path:** size-class index, free-list pop or bump,
header store (two 8-byte writes), start bit; the collection check is one
compare. `allocVector` of a fresh vector does not zero numeric payloads
(GNU R does not), `STRSXP` is filled with `R_BlankString` and `VECSXP`/
`EXPRSXP` with `R_NilValue` as GNU R does. Instruction counts per
allocation and per collection are recorded in the ledger
(`cargo bench`-free: callgrind on the unit-test workloads).

## 4. Strings: the CHARSXP cache and encodings

`mkCharLenCE(bytes, len, enc)` interns `(bytes, encoding)`:

- the cache is an open-addressing table of weak `SEXP`s keyed by a 32-bit
  hash of the bytes (stored in the CHARSXP's header word +8), compared by
  length, bytes and the encoding bits, so `mkCharCE("é", CE_UTF8)` and a
  Latin-1 `"é"` are different objects, as in GNU R;
- the encoding bits are GNU R's: ASCII is set for all-ASCII strings (and
  then no other encoding bit is kept: `mkCharLenCE` drops UTF8/LATIN1 for
  ASCII input), `CE_BYTES` sets BYTES, embedded NULs are the error
  "embedded nul in string: '...'" verbatim;
- `NA_STRING` is a distinct immortal CHARSXP `"NA"` (not in the cache);
  `R_BlankString` is the cached `""`, immortal;
- `CE_NATIVE` is its own encoding: a non-ASCII native string has no
  mark (`getCharCE` 0, `Encoding()` "unknown") and is a different
  object from the same bytes marked UTF-8. ASCII text is native and
  marked ASCII in every encoding (CE_BYTES too). Non-ASCII `CE_SYMBOL`
  and `CE_ANY` text finds only a cached native string, else
  "unknown encoding mask: %d", as GNU R;
- the rules on the marks (`getCharCE`, `charIsUTF8`/`charIsLatin1`,
  `needsTranslation`/`needsTranslationUTF8`, `mkCharLenCE`'s checks) are
  `robigo_core::chars`, plain functions of the gp bits and a `Locale`,
  so G3's runtime uses the same ones;
- the conversions are sysutils.c's, through iconv, in the locale
  platform.c's `R_check_locale` last read (at startup and after every
  `Sys.setlocale`): latin1 is read as CP1252 (GNU R's
  HAVE_ICONV_CP1252), what does not convert is escaped (`<U+xxxx>`,
  `<xx>`), and translating a "bytes" string is the error
  `translating strings with "bytes" encoding is not allowed`.
  `mbcslocale`, `utf8locale`, `latin1locale`, `known_to_be_utf8`,
  `known_to_be_latin1`, `R_MB_CUR_MAX` and `R_nativeEncoding()` hold
  what `R_check_locale` found;
- pointer equality of CHARSXPs means equal strings with equal encodings,
  and `TRUELENGTH` is free scratch for packages (data.table relies on
  both).

Symbols are an immortal interned table keyed by the PRINTNAME's CHARSXP
pointer; `install(name)` is one hash probe after `mkChar`.

### 4.1 Encodings in the runtime (proposal; decision 2026-11-10)

**Decision (item 14, 2026-11-10):** no further runtime work. Most of
the proposal below landed before G2 closed: the runtime's `RString`
keeps the mark (`Native`, `Utf8`, `Latin1`, `Bytes`, and the invalid
native/UTF-8 cases) and the original bytes, and the bridge maps the
marks both ways (`char_sexp`, `rstr_of`). G3 replaces `RString` with
CHARSXPs, so the core and the C API carry the encoding semantics
(§4, tested on their own) and the runtime's string type is not
extended further. The text below is the proposal as written.

The runtime's strings are `RStr = Option<Rc<str>>`: valid UTF-8, no
encoding mark. GNU R's CHARSXPs carry `LATIN1`/`UTF8`/`BYTES`/`ASCII`
and may hold bytes that are not UTF-8. This blocks fastmap's encoding
tests, 17 iconv cases (conformance-strings ledger) and `Encoding<-`.
The proposal:

- **Representation**: a newtype `RString(Rc<str>)` whose first byte is
  a structural mark (native-valid, UTF-8, latin1, bytes,
  native-invalid), and whose content is valid UTF-8 always. Latin-1
  text is stored decoded; bytes and invalid native strings are mapped
  byte to U+0000..U+00FF. The original bytes are therefore a function
  of (mark, content), and `Deref<Target = str>` gives the content to
  the existing text code. The value stays 16 bytes (fat pointer); no
  side table.
- **Encoding-aware operations** read the mark:
  - `Encoding`/`Encoding<-`, `enc2utf8`/`enc2native`, `iconv`,
    `charToRaw`, `nchar(type = "bytes")`;
  - printing of bytes (`\xe7`), `useBytes`, `validUTF8`;
  - serialize (GNU R's LATIN1/BYTES levels with the original bytes)
    and readLines/scan `encoding=`;
  - the bridge: CHARSXP marks map both ways; `translateCharUTF8` is the
    content.

  Everything else keeps seeing UTF-8 text, as GNU R in a UTF-8 locale
  translates first.
- **Change plan**: about 120 construction sites (`Some(Rc::from(..))`,
  `rstr(..)`) across 46 runtime/capi files become `RString`
  constructors, mechanically, in one PR coordinated with the tracks
  editing those files.

## 5. Non-local exits across C and Rust

GNU R unwinds with `longjmp`; package code is compiled for that and does
not run destructors (Rcpp and cpp11 convert C++ exceptions themselves
and use `R_UnwindProtect` to get control back). robigo keeps GNU R's
model at the C boundary:

- A **context stack** of `jmp_buf`s lives in a tiny C shim
  (`robigo-core/src/shim.c`; Rust cannot call `setjmp`). Every entry from
  robigo into C code (the bridge's `.Call`), every `R_ToplevelExec`,
  `R_tryCatch`, `R_UnwindProtect`, `R_ExecWithCleanup` pushes one.
- **Rust code never jumps.** Every exit the API can take (an R error, a
  warning turned error, `return`/`break`, a restart, an interrupt) is an
  `errors::Unwind`, the host's flow token, and capi's Rust functions
  return `errors::Res<T>` and propagate it with `?`. Only the thin
  `extern "C"` wrapper that C calls turns an `Err` into GNU R's `longjmp`
  to the innermost context (`errors::ret`/`errors::throw`, the only
  callers of `robigo_core::unwind::jump`), from its own frame, which
  holds nothing to drop. `Rf_error`/`Rf_errorcall` (C-variadic, defined
  in Rust) format into a fixed buffer, get the token from the host and
  throw. Rust code that needs an API function calls the `Res` function
  its export wraps (`protect`, `alloc_vector`, `get_attrib`, ...), never
  the export; an export's own body may call another export, as GNU R's
  inline functions do (both frames are wrappers'). Hot exports check
  their common case first and leave the `Res` path for the rest
  (`INTEGER` on a standard vector, `Rf_protect`, `Rf_allocVector` of a
  small vector), so the wrappers cost what the old exports did.
  `tests/no_inner_jumps.rs` reads the crate's sources and fails on a
  `ret`/`throw` outside an export's body (closures included), on Rust
  code calling an export that jumps (directly or through other exports),
  on `unwind::jump` outside `throw`, and on a C function pointer called
  directly through `transmute`.
- **C code that may jump is called through a C trampoline**
  (`errors::call_*`, over `shim.c`'s `robigo_try_*`): a package's
  `.Call`/`.External`/`.C` routine, `R_init_`/`R_unload_`, finalizers,
  a package's ALTREP methods, connection methods, serialization
  callbacks, TRE, `cend` cleanups. robigo's own ALTREP classes (the
  compact sequences, `Methods::own`) are Rust: their hot methods are
  called as Rust functions returning `Res`. The trampoline turns
  the jump back into an `Err`. `errors::in_context` makes a context of
  it: on `Err` it restores what GNU R's `R_restore_globals` would (the
  protect stack, the R_alloc stack, the host's handler and restart
  stacks, ...), whether the exit came from C's jump or a Rust `Err`.
  With no interpreter published (the runtime's own work, such as
  writing a forced value back to a promise node C made, with no native
  call on the stack) there are no host stacks to save.
  Where the exit is passed on instead (an ALTREP method under
  `INTEGER()`), the trampoline restores nothing: the context that
  finally catches it does. The only Rust frames a `longjmp` crosses are
  export wrappers: `R_UnwindProtect` calls `cleanfun` from its own frame
  (cpp11 and Rcpp leave it by `longjmp`), and `R_WriteConnection` and
  friends call a package connection's method from theirs.
- **Callbacks into robigo** (`Rf_eval`, `R_forceAndCall`, `findFun`
  through active bindings, ...) return `Result<Sexp, Flow>` from the host;
  an `Err` is stored as the pending condition and jumped with exactly as
  `Rf_error` would, so an R error inside `Rf_eval` called from C unwinds
  the C frames like GNU R and reappears as the same `Flow` (error,
  `return`/`break`/restart, interrupt) at the `.Call` boundary.
- `R_UnwindProtect(fun, data, cleanfun, cleandata, cont)` runs `fun` in a
  context; on a jump it stores the pending exit in `cont`, pops the
  context, calls `cleanfun(cleandata, TRUE)` directly (cpp11 and Rcpp
  leave it by longjmp to their own setjmp and call `R_ContinueUnwind`
  later) and otherwise continues the unwind itself: like GNU R's, it
  never returns after a jump. A context also saves the host's handler and
  restart stacks and restores them when a jump reaches it
  (`R_restore_globals`).
- The bridge's conversions between `Value`s and core objects return
  `Res` too, so a package ALTREP method raising, or a full protect stack,
  in the middle of one comes back as the runtime's `Flow` (`impl
  From<Unwind> for Flow`) with nothing leaked. `bridge::converting` runs
  one as a context only when a package instantiated an ALTREP class or
  the stack is over half full; otherwise a failure restores just the
  protect stack. Host callbacks (`h_eval`, `h_error`, ...) return the
  token of a failed conversion like any other exit. A C promise node
  whose runtime promise is forced while its value cannot be converted
  (a full protect stack: forcing raises nothing) is converted again when
  C next reads it (`bridge::sync_stale_promise`), where the error can be
  raised. What C code replaces in a runtime object (a buffer after
  `SETLENGTH`, attributes, a closure's body and code) stays alive until R
  is back at top level (`bridge::retire`), since the frames reading it
  can be above the outermost native call.
- Warnings can exit too (`options(warn = 2)`, a calling handler that
  invokes a restart): the warning callback returns a token, which the
  helpers return as an `Unwind` like errors (`errors::warning_str`).
- *C++ exceptions*: an exception escaping a package's callback is fatal in
  GNU R too (it unwinds into C frames without unwind tables and
  terminates). Declaring robigo's callback types `extern "C"` does not give
  that by itself: a `catch` further up would let the unwinder through. The
  shim is compiled without unwind tables for this, so the unwinder's search
  phase ends at the innermost shim frame, finds no handler, and `__cxa_throw`
  calls `std::terminate` before any frame is unwound. Every entry into
  package code has a shim frame below it, so the abort is deterministic on
  Linux with GCC and Clang (tested with a real `throw` under a `catch`; on
  macOS the flags are applied if accepted, unmeasured). A `catch` between the
  `throw` and that shim frame, with Rust API frames between them (C++ calling
  `INTEGER()` on an ALTREP class whose method throws), is outside this. Rcpp
  and cpp11 catch their exceptions and convert them through
  `R_UnwindProtect`, which is the path that must work (gate).
- Rust panics never cross into C. Every host callback runs under
  `catch_unwind` (`bridge::guarded*`) when it returns a token: the panic
  becomes an R error ("robigo: internal error in a C API callback"). One
  with no token to return (console writes, context saves) is `extern
  "C"`, which aborts on a panic with its message. An export that panics aborts (`extern "C"`). C++
  exceptions never cross into robigo: packages catch their own, the shim
  terminates them otherwise (above), and the callbacks Rust calls
  directly from an export's frame (`R_UnwindProtect`'s `cleanfun`) are
  `extern "C-unwind"`, so an exception from one reaches that export's
  `extern "C"` boundary and aborts there, defined behaviour, instead of
  unwinding through Rust declared not to unwind.
- Warnings (`Rf_warning`, `Rf_warningcall`) go to the host's warning
  machinery directly; `R_CheckUserInterrupt` polls the host's interrupt
  flag and exits with an interrupt condition.

## 6. The bridge: the current runtime calls compiled code (before G3)

Until G3 rebuilds the evaluator on the core, robigo's `Value`
(`Rc`-based, `crates/robigo-runtime/src/value.rs`) and core `SEXP`s live
side by side; the bridge converts at the `.Call`/`.External`/`.C`
boundary.

**Loading.** The `robigo` executable links `robigo-capi` statically and
exports exactly the C API (`crates/robigo-capi/exports.list`, generated
by `gen-stubs.py`, passed as `--dynamic-list` by
`crates/robigo-cli/build.rs`) and nothing else. Package objects link
`-lR` from robigo's Makeconf against a `libR.so` that only carries the
soname (`scripts/robigo-home.sh`), so their `DT_NEEDED libR.so` names
it; before the first `dyn.load()` the bridge loads the same soname-only
stub from an anonymous memory file (`bridge.rs` `load_stub`), and the
objects' API references bind to the executable's exports. GNU R's base
packages built for robigo (`scripts/build-natives.sh`) bind the same
way. Package objects are opened with `RTLD_NOW` unless `dyn.load(now =
FALSE)` asks otherwise, as Rdynload.c does. `R_init_<pkg>` runs for
routine registration (`R_registerRoutines`, `R_useDynamicSymbols`,
`R_forceSymbols`, `R_RegisterCCallable`/`R_GetCCallable`); unregistered
symbols are found with `dlsym`, as Rdynload.c does. GNU R's own base
packages keep their Rust ports until their sources are built against
robigo (§8), one by one, measured against the corpora.

Council item 15 asked for GNU R's shape instead: the runtime inside a
real `libR.so` behind a thin `robigo` executable. It was built and
measured on 2026-11-10 and is not used, because it makes robigo slower
(§12 row 15, `docs/ledger/core.md`): Rust code in a shared library reads
its `thread_local!`s through `__tls_get_addr` (stable Rust cannot choose
initial-exec), and the allocator shim stays out of line. Revisit once
the runtime's per-instance state lives in the isolate record (G3,
"Instance state" in `docs/architecture.md`) and the shim is inlined.

The runtime and `robigo-capi` share one heap and one set of API globals
in the process; the runtime calls the API through the bridge
(`robigo_capi::bridge`, installed by `main`), and `robigo-capi` gets a
table of host callbacks (`robigo_capi_init`) for what lives in the
runtime: evaluation, environments, conditions, printing, options,
parsing, coercion and printing helpers it has not ported yet.

**Value → SEXP** (arguments):

| robigo value | core object |
|---|---|
| `NULL` | `R_NilValue` |
| logical/integer/double/complex/raw vector | **zero-copy**: an EXTDATA vector whose data pointer is the `Vec`'s buffer and whose owner word holds an `Rc` clone (released by the sweeper; `ALTREP(x)` stays false). C writes through `INTEGER(x)` are visible to the caller, as in GNU R. Attributes are converted. |
| character vector | a STRSXP of cached CHARSXPs (`Rc<str>` is UTF-8; non-ASCII strings are marked UTF-8) |
| list / expression | converted element-wise |
| symbol | the interned core symbol |
| call / pairlist | cons cells, tags as symbols |
| environment, closure, promise, builtin | a HOST proxy holding the `Value`; one proxy per robigo object (identity: `rho == R_GlobalEnv` works), kept in an identity table that the collector treats as weak |
| external pointer created by C | the original core object (robigo's `ExtPtr` wraps it, §below) |

**SEXP → Value** (results, `Rf_eval` arguments): the inverse. HOST
proxies and EXTDATA vectors return the robigo object they wrap (identity
kept); other core vectors are copied into `Vector`s; EXTPTRSXP,
WEAKREFSXP, S4 objects and anything without a robigo equivalent become a
robigo `ExtPtr` whose payload keeps the core object preserved (released
when robigo drops it), so passing it back to C yields the same `SEXP`
(`fastmap` keeps its hash map in such a pointer).

Environments are always robigo environments in the bridge: `R_NewEnv`,
`defineVar`, `findVar`, `R_existsVarInFrame`, active bindings, locking,
`R_lsInternal` call the host. Closures created in C (`R_mkClosure`) are
created by the host.

**Scalar variables.** As in GNU R, a variable's binding owns its
object, and an unboxed scalar is boxed into it the first time something
reads the variable as an object (`R_expand_binding_value`). The VM keeps
scalars unboxed in its slots and binds them as they are, a small integer
as one of the shared scalars, the way GNU R's byte code keeps an unboxed
binding cell. Every read that needs the object goes through
`Env::binding_value` (and `Promise::value` for a promise's value): it
boxes a shared small integer into an object of its own and stores it
back into the binding, so that reader and every later one (`get`,
`as.list(env)`, an interpreted `list(i)`, a promise of the variable, C's
`findVar`) see the same object. Only the VM's unboxed reads
(`vm::plain_lookup`) leave the binding as it is. The VM hands a variable
to native code through that accessor (`vm::escaping_read`: arguments of
`.Call` & co, and of callees that can reach native code), a computed
scalar as an object of its own, and a `.Call` returning bumps the epoch
so cached slots read the binding again. So what C writes into a
variable's value is what R reads through the variable, after the call
and during its callbacks (a dirty twin is written back before R code
runs: **Twins** below), which purrr's map needs: it writes its index
`i` before each callback. An integer literal is an object of its own, as GNU R's parser
makes it (gram.y `mkInt`), and so is a computed value handed to C
(`native::invoke`): C's write changes that object only, never every
other `0L`. A logical literal is the shared `TRUE`/`FALSE`, which C gets
as a read-only twin whose write is not carried back (the bridge skips
`Value::is_shared_scalar` when it writes back).

Known differences (scalar variables): GNU R disagrees with itself where
C writes into a *reassigned* scalar (`i <- i + 1L`, a `for` variable)
passed straight to `.Call`. Its interpreter keeps the write; its byte
code loses it, since such a scalar lives in an unboxed binding cell that
`GETVAR` pushes as a fresh box (eval.c `SETVAR`, `DO_GETVAR`). robigo
keeps the write in every tier
(`tests/corpora/capi/cases/identity-unboxed.R` records GNU R's byte-code
output, not ratcheted). Logical variables stay bound to the shared
`TRUE`/`FALSE`/`NA` (as `ScalarLogical` gives them), so C's write into
one is lost where GNU R's parsed `TRUE` is an object of its own.

**Twins** (#167, council round 5 in #364). C keeps objects across
calls without protecting them when something in R holds them (rlang's
`rlang_zap = rlang_ns_get("zap!")`), compares them by address, and
writes through their cells (`node_poke_car(node_cddr(e), x)`). So a
runtime value C looked up (`findVar`, `findVarInFrame`, `R_getVar`) or
bound (`defineVar`, `setVar`), and every call and pairlist C receives,
gets one long-lived core copy, its *twin*, kept while the value is
referenced from anywhere but the bridge's table:

- `to_sexp` of the value is the twin and `from_sexp` of the twin is the
  value (the same `Rc`), in any call; what a twin contains is the twin of
  what the value contains.
- The twin's header, spine cells and attribute cells carry the header bit
  `extra::TWIN` (`robigo_core`), so `SETCAR`/`SETCDR`/`SET_TAG`,
  `SET_VECTOR_ELT`, `SET_STRING_ELT`, `SET_ATTRIB`, `SET_TYPEOF`,
  `SETLENGTH`, the S4/OBJECT setters and a writable `DATAPTR` report
  C's writes (`memory.rs` `watch_write`); a dirty twin is written back
  into the runtime value in place before R code runs (host callbacks)
  and before a native call's result is converted.
- A spine cell inside a twin that C hands back (`CDR(x)`) becomes the
  twin of a new runtime tail on the same cells; a write through a cell is
  written back into every twin that has it.
- Shared scalar constants get a read-only twin; the twin's `REFCNT`
  follows the value's sharing on every use; the table's reference is
  ignored by the runtime's reachability graphs, as `PROXIED`'s is.

**Identity across calls** (#278, council round 8). GNU R passes the
caller's own objects to C (dotcode.c) and never moves them, so an object's
address is the same in every call while R holds it (data.table's `.onLoad`
checks it with `address()`). Twins carry it:

- *Crossing*: `to_sexp` of a vector that is shared in R (owned twice, the
  bridge's own references aside) returns its twin, creating it, in a
  `.Call`/`.External` argument, a value a host callback hands over, or an
  attribute. Unshared temporaries stay per-call (`SEEN`); the interned
  shared scalars have no identity; `.C` copies.
- *Escapes*: a result that is an argument's object (`original_cell`)
  becomes a twin at once. A result C created, and the conversion of a
  temporary R still holds when the outermost call returns, are *watched*
  (`Core::watch`, unrooted): a collection that marks one (C preserved it,
  or keeps it in a kept object) makes it a hold and so a twin; one that
  does not frees it. `to_sexp` of such a value before a collection decided
  it makes it a twin at once.
- Atomic twins hold their value strongly (#458's EXTDATA owner); the others
  weakly, so copy-on-modify keeps its in-place path: `Rc::make_mut` moves a
  weakly referenced value, which gives it a new identity.
- Twins are holds (below): roots in the collections the allocator
  triggers, marked through the runtime graph in `gc()`; a traced value
  marks its twin; dead ones are dropped before finalizers run.
- `REFCNT` counts the value's owners in R, the bridge's aside, and never
  reads an aliased object as unshared.

**One mark over both heaps** (#344, council round 6). A cycle can cross
the heaps: a runtime frame holds an `ExtPtr` whose core object's
protected field holds the proxy of a closure of that frame (curl's
handles and their callbacks). GNU R's one heap frees it in one `gc()`.
So does robigo:

- The core objects runtime values wrap (`CoreRef`) and the proxies
  pinned for C (`PINNED`) are *held* (`Core::hold`), a set apart from
  the precious list. In collections the allocator triggers, held objects
  are roots.
- In a `gc()` they are not, also with C frames active below it (R code
  that rlang's C code evaluates, as in every testthat expectation): the
  conservative stack scan still covers those frames, so what a C local
  holds is marked, and what C keeps in a static is a pin, which the
  runtime graph keeps while its runtime object lives. The bridge marks the held objects it
  still reaches, through the runtime graph (`mark_proxies`: a wrapper
  the graph does not show dead; `trace_proxy`: what a traced proxy's
  runtime object reaches). The core queues the holds it found dead
  between its mark and its sweep, without calling the bridge. The bridge
  drains that queue after the collection and before any finalizer runs,
  making those `CoreRef`s inert and dropping their `WRAPPED` entries, so
  a reused slot is never handed out as the old object. One
  `reclaim_host_cycles` then frees the runtime half.
- The invariant this needs: **every runtime reference that the cycle
  graph ignores must be an edge from a core object that marks its target
  when the core traces it.** `PROXIED`'s clones are (a traced proxy
  marks its runtime object through `trace_proxy`), and so are the
  twins' table's: a twin is a hold as well (`Held::Twin`), marked in
  `gc()` when the runtime graph shows its value live (`mark_proxies`) or
  a traced proxy's runtime side reaches the value (`trace_proxy`); a twin
  nothing reached dies with the collection, and the reclamation roots
  every twin that survived, as it roots every proxy. `STORED` is precious
  until it has that property too.
- `PINNED` and the holds of a twin are roots in collections the
  allocator triggers, as before.

**Package ALTREP vectors** (#422, council round 7). An integer, logical
or double instance of a class a package made (cli's `progress_along`
and `cli_timer_t`; not robigo's own `base` classes) reaches R as a copy
of its data (`Dataptr_or_null`, then a read-only `Dataptr`). The
original is kept as a twin of kind "original": `to_sexp` of the copy
is the original SEXP, `from_sexp` of the original is the copy, and a
writable `DATAPTR` marks it dirty so that the copy is refreshed in place.
The runtime registers the copy (`robigo_runtime::altrep`, weak entries
keyed by allocation, like the compact sequences) with a handle on the
original. Where GNU R reads such an object through its class, robigo
calls the class's method on the original:

- `Elt`: in `for` (interpreter and VM), `[[` (including the VM's fast
  paths), lapply/vapply's `X[[i]]`, `[` (after `Extract_subset`), and the
  scalar read of `if`/`while`;
- `Sum`/`Min`/`Max` for one-argument `sum`/`min`/`max` (summary.c's
  rule), `Is_sorted` in `is.unsorted`, `No_NA` in `anyNA`;
- `Serialized_state` in `serialize(version = 3)`, and `Inspect` in
  `.Internal(inspect)`.

Every call runs behind a protected boundary that returns its error,
warning or interrupt as an `RResult`, with no runtime borrow held. Each
site checks the registry once (a global "any package ALTREP" flag, then
the value's weak count): an ordinary vector pays one load. Native JIT
kernels never take a registered value. A modified copy is an ordinary
vector, as GNU R's is, so R modifying it in place breaks the link
(`Set_elt` and `Duplicate` are not called). Out of scope: true laziness
for numeric classes (vroom, arrow: the data are read once at conversion).

**Deferred package ALTREP strings and lists** (#468, council round 8). A
package's string or list instance whose class has not handed out its
data (`Dataptr_or_null` is NULL: vctrs' lazy character, vroom's columns)
reaches R unread, as a wrapped core object whose payload is the original
(`DeferredCore`): `to_sexp` gives back the original and `from_sexp` the
same wrapper, so it goes through lists, attributes, closures and `.Call`
without a `Length`, `Elt` or `Dataptr` call, as in GNU R (dplyr's #6525
row names). It is *forced*, into the eager copy above, made then and
behind `altrep_call`'s boundary (the class can raise or run R code), where
R reads its contents:

- before a builtin body runs (`Interp::invoke_builtin`, which the
  interpreter, the VM and `.Internal` all go through), except for the
  operands GNU R's implementation never reads: `list`, `.Call`/
  `.External` transit, `typeof`, `is.character`, `is.list`, `class`,
  `oldClass`, `inherits`, `attributes`, `identical(x, x)`, and `attr<-`'s
  value for attributes `setAttrib` does not check
  (`robigo_runtime::altrep::may_stay_deferred`, each cited from GNU R);
- where the specials that read their operands evaluate them: `if`,
  `while`, `for` (interpreter and VM), `switch`, `&&`, `||`, `[`, `[[`,
  `$`, `rep`, `round`, `signif`, `log`, and the assignment forms, whose
  stored value stays unread where GNU R stores it as it is (`[[<-` and
  `$<-` into a list);
- where robigo reads an attribute's or element's contents itself
  (printing, `.row_names_info(x, 1:2)`).

Known gap: forcing reads every element where GNU R's `length()` calls
only `Length`; exact per-operation method calls come with G3.
`ROBIGO_DEFER_TORTURE=1` defers every string or list vector a native
routine returns, so that a missed forcing site shows as a difference in
the capi corpus and the package suite.

**`.Internal(inspect)`** prints GNU R's format line for line: the type,
flags, `(len=, tl=)`, the preview, the recursion and the attributes,
and an ALTREP class's `Inspect` (with `inspect_subtree`), or a compact
sequence's `n1 : n2 (compact)`. Its heap fields are true of robigo, never
invented: the address of the object's allocation (0 for `NULL` and
`NA_character_`, which have none), generation 0, the node class by
memory.c's `NodeClassSize` rule (0 for ALTREP and non-vector objects),
no `MARK`, and `REF(n)` from the object's reference count. Environments
print no `FRAME` or `HASHTAB`: robigo's frames are neither.

Known differences until G3 (documented, measured by the corpus):
`SET_STRING_ELT`/`SET_VECTOR_ELT` on an *argument* that is not a twin
reach the caller's object only when the call returns; `NAMED`/
`MAYBE_SHARED` on arguments report "shared" (always safe for C code: it
copies).

**Constant formal defaults.** GNU R binds every missing argument with a
default to a promise of it (eval.c:applyClosure), a constant one
included. robigo binds a constant default as the constant itself, flagged
`BIND_MISSING_DEFAULT`, because a real promise per call cost 1% of startup
and 12% of the `closures` benchmark. R cannot tell the two apart: forcing
gives the constant, `missing()` reads the flag, `substitute()` the
expression. C can, so the bridge's `findVar`, `findVarInFrame`, `getVar`
and frame walk turn such a binding into the unforced default promise in
place, the first time C looks (`interp::materialize_default`). The
remaining gap: when R has read the default before C looks, GNU R's promise
is already forced (`PRVALUE` bound), while robigo's is made then and is
unforced. The capi case `default_args` records that difference, and is not
ratcheted for it.

## 7. Crates and boundaries

- `crates/robigo-core` (rlib): `heap` (blocks, size classes), `gc`
  (allocation, mark, sweep, conservative scan, symbols, weak refs and
  finalizers), `chars` (CHARSXP cache), `unwind` (non-local exits) and, in
  `lib.rs`, the object header and its `unsafe` accessors. Anything that
  takes a raw `Sexp` and dereferences it, or roots it, is an `unsafe fn`.
  No R semantics beyond memory.c/`Rinlinedfuns.h`-level constructors and
  accessors.
- `crates/robigo-capi` (an `rlib`, linked into the `robigo` executable): one module
  per GNU R source file whose API it exports (`memory.rs`, `attrib.rs`,
  `envir.rs`, `errors.rs`, `rdynload.rs`, `altrep.rs`, `arithmetic.rs`
  for `R_NaReal` & co., `nmath.rs` re-exporting `robigo-numerics`, ...),
  `shim.c` for `setjmp`, and `host.rs` (the callback table). Unimplemented
  census symbols are exported as stubs that raise
  "robigo: C API function 'X' is not implemented yet" (porting contract
  §6), never as guesses.
- `crates/robigo-runtime/src/builtins/dotcode.rs` + `native/` (bridge
  side): `dlopen`, registration tables, conversion, host callbacks.

## 8. Headers and the package build path

No new package manager: GNU R's install path is R code robigo runs —
`install.packages()` → `R CMD INSTALL` = `tools:::.install_packages()` →
`R CMD SHLIB` → `make` with `R_HOME/etc/Makeconf` (pak, renv and remotes
all end there). robigo provides what that path expects:

- **`R_HOME` layout**: `bin/` (the `robigo` binary, an `R` front end),
  `lib/libR.so`, `include/` (robigo's headers), `etc/Makeconf`
  (`R_INCLUDE_DIR` → robigo's headers, `LIBR = -L$(R_HOME)/lib -lR`,
  compilers and flags as GNU R 4.5.0's), `library/` (base packages; their
  R code and, once built, their `libs/*.so`), `share/make/shlib.mk` and
  friends from GNU R. `R.home()`/`R_HOME` point there.
- **`robigo CMD INSTALL|SHLIB|...`**, mirroring GNU R's `bin/R` dispatch:
  `CMD SHLIB` and `CMD INSTALL` run `tools:::.SHLIB()` /
  `tools:::.install_packages()` in robigo.
- **Headers**: GNU R 4.5.0's public headers (GPL, vendored) with the
  layout-dependent parts replaced: `Rinternals.h`'s inline accessors (if
  any, §2), `Rinlinedfuns.h`, and a `Defn.h` subset for base-package
  sources (`USE_RINTERNALS` macros, `RCNTXT`, internal entry points those
  sources call). A package binary built against GNU R's stock public
  headers still works against `libR.so` (functions only); the capi corpus
  is built against robigo's headers.
- **Base packages' natives from GNU R's sources, by default** (lead,
  2026-10-28). `scripts/build-natives.sh [PKG...]`:
  - configures the R 4.5.0 sources once (`.robigo/natives/build`; the
    sources are downloaded and checked against their SHA-256 when
    missing);
  - compiles a package's `SOURCES_C`/`SOURCES_F` (from its
    `Makefile.in`) with GNU R's Makeconf flags (`portsrc.f` with
    `SAFE_FFLAGS`, as GNU R) and `-DTESTING_WRITE_BARRIER`, so GNU R's own
    Defn.h calls the exported accessor functions instead of reading
    fields;
  - links `.robigo/natives/<pkg>/<pkg>.so` with a `robigo_base_native`
    marker symbol.

  `dyn.load` of a base package (one GNU R's build registers routines
  for) loads that build when it exists: `$ROBIGO_NATIVES`, else
  `natives/` beside the binary's directory. It keeps GNU R's path, so
  `getLoadedDLLs()`, `R.home()` and tracebacks look as in GNU R. Without
  one, the Rust ports serve the package. Measured for stats (ledger):
  - fastr 30,576 vs 30,311 cases and gnur-examples 571 vs 545, with 0
    regressions;
  - vectorised d/p/q functions ~7% slower than the ports (the vector
    copies of the bridge; GNU R is in between);
  - the ports stay until G3 removes that copy, then go, measured.
- The remaining base packages follow stats: `utils`, `tools`,
  `grDevices`, `graphics`, `grid`, `splines`, `parallel`. `methods` is
  G6's (§13).

## 9. Order of work and parallel tracks

1. Core heap + objects + strings + symbols, unit-tested (allocation, GC
   under PROTECT and conservative roots, CHARSXP interning and encodings,
   unwind through C), with instruction counts per operation. *Done.*
2. `libR.so` with the top of `symbols.tsv` (registration, allocation,
   accessors, attributes, errors), the bridge, `.Call`/`.External`/`.C`;
   hill-climb the `capi` corpus case by case.
3. The `R_HOME` layout, headers, Makeconf and `robigo CMD SHLIB|INSTALL`;
   switch the capi corpus build to robigo's headers. *Done*
   (`scripts/robigo-home.sh`; the capi corpus builds with `robigo CMD
   SHLIB`).
4. The gate: `install.packages("fastmap")` from source inside robigo and
   its tests; `digest`; a small cpp11 and a small Rcpp package; then
   `stats` from source, the other base packages after it. *Measured
   (ledger 2026-10-28):*
   - installed from CRAN sources inside robigo, with their own tests:
     fastmap 302/341 expectations (the rest is latin1), digest 325/325,
     timechange (cpp11) 967/967;
   - Rcpp compiles but cannot load: it imports methods, whose natives
     need the evaluator's S4 hooks (`R_set_standardGeneric_ptr`,
     `R_set_quick_method_check`, `do_set_prim_method`, `R_execMethod`,
     ...: G6);
   - `tools.so` from source runs `R CMD INSTALL`; `stats.so` from
     source loads; `src/appl` is next.

Once the API exists, the work splits along `symbols.tsv`'s areas, each a
track with the capi corpus slice and the census coverage as its metric:
**capi-objects** (attributes, coercion, duplication, `Rf_*` predicates),
**capi-envs-eval** (environments, evaluation, conditions, `R_tryCatch`),
**capi-altrep** (ALTREP classes, compact sequences, external storage),
**capi-nmath-appl** (Rmath, LINPACK/`appl`, BLAS/LAPACK re-exports),
**capi-graphics** (`GE*`/`DevDesc`, grDevices.so/graphics.so/grid.so), and
**base-natives** (switching `stats.so`, `utils.so`, `tools.so`,
`grDevices.so` from Rust ports to GNU R's own shared objects, corpus by
corpus). G3 (the runtime on the core) then removes the bridge.

## 10. Parallelism and isolates (lead's requirement, 2026-10-28)

robigo must have at least GNU R's parallel story and should beat it.
GNU R's frontier is process-based: `parallel` (fork/`mclapply`, PSOCK),
`future`, `mirai` (persistent daemons over nanonext/NNG) and `mori`
(shared-memory R objects: POSIX shm + ALTREP, lazy access in other
processes, ALTREP serialization hooks so a shared object serializes as a
reference).

**Parity.** `nanonext`, `mirai`, `mori` and `future` build from source and
pass their tests on robigo; they join the G4 package ratchet after
fastmap/digest/cpp11/Rcpp. That needs ALTREP class registration with the
serialization hooks (robigo has no ALTREP serialization today:
`docs/ledger/startup.md`) and fork safety.

**Decision A.1, fork-safe collection: side mark bitmaps** (implemented:
a collection in a forked child copies 17 MB of a 229 MB heap instead of
226 MB; ledger). `mclapply`
forks a live heap; a collector that writes mark bits into object headers
dirties every copy-on-write page of the live set in every child. Marks
therefore move out of the header into per-block side bitmaps (next to
the start bitmap in the 576-byte block header area; a bit in the chunk
header for large objects), and the collector writes no other header
state of old objects (immortal and host bits are written once, at
creation; the sweep writes only dead slots' free-list links). The
header's MARK_A/MARK_B bits are retired (nothing read them once marks
moved out; 0x10 is the store barrier's state bit, 0x20 is spare: §2,
§3); skip-clean sweeps keep working by comparing
per-block mark counts, and a block's bitmap is cleared only when it is
walked. Mutator refcount writes remain (they are GNU R's too).

**Decision A.2, isolates: no process-global heap or interpreter.** One
*isolate* = one heap (`Core`), one interpreter, one set of API globals,
bound to one OS thread; R semantics (no shared mutable state between
workers) hold. A later track runs mirai-style workers as threads in one
process, each an isolate, sharing immutable data zero-copy without
serialization. So:

- all mutable state lives in an isolate record reached through one
  thread-local pointer; `libR.so` must not add process-global mutable
  state (the current `STATE` static becomes that record);
- exported data that differ per isolate (`R_GlobalEnv`, `R_BaseEnv`,
  `R_EmptyEnv`, `R_BaseNamespace`, `R_NamespaceRegistry`, `R_PPStack*`,
  `R_Visible`, `R_interrupts_*`, `R_CStack*`, `R_Srcref`, ...) are, in
  robigo's headers, macros over the isolate accessor (packages are
  recompiled, so this is allowed);
- truly immutable singletons (`R_NilValue`, `R_NaString`,
  `R_BlankString`, `R_TrueValue`/`R_FalseValue`/`R_LogicalNAValue`,
  `R_UnboundValue`, `R_MissingArg`, and the symbols) live in a shared,
  immortal, read-only segment created once per process; the symbol table
  is the one shared mutable structure (interning under a lock, symbols
  immutable once created; a symbol's value cell, used only by `base`,
  moves into the isolate);
- a *frozen* segment: objects made deeply immutable can be moved (copied
  once) into a shared read-only segment that every isolate may reference
  and that mori-style shm can map into other processes. A symbol's
  identity is the process's, but its PRINTNAME is each isolate's (H5): an
  isolate that attaches a segment, or takes any object from another
  isolate in a hand-over between workers, adopts every symbol in it first
  (`Cx::adopt_symbol`, fallible at that boundary). Reading the name of a
  symbol that was not adopted is refused. The segment's objects are
  `IMMORTAL` without the heap's `FROZEN` bit, and **every one of them**
  holds the maximum reference count: the counts skip only that count, so
  an object of any type below it would take an `incref` from a counted
  store in each isolate that holds it, and a copy-on-modify test could
  read 0 or 1 for it and write into it. A heap's frozen objects, by
  contrast, are counted (`docs/ledger/g3/2026-12-03-h-frozen-counts.md`);
- per isolate, the council's rule stands: one owning thread, enforced in
  `collect()`;
- packages with process-global C state (C statics holding `SEXP`s or
  mutable data) cannot run in two isolates at once. A package opts in to
  isolates (a DESCRIPTION field, e.g. `Robigo-Isolates: yes`, or a
  registry robigo ships for audited packages); a worker that loads a
  package without the opt-in falls back to a process worker. The audit
  looks for symbol caches (`static SEXP s = install("x")`): a second
  isolate would read another isolate's symbol through such a cache, so the
  package must adopt (or install) its symbols in each isolate. `R_init_`
  runs once per isolate that loads the package.

**Measurements** (§9, (d)): per-task overhead of `mirai_map`, `mclapply`
on a large live heap (RSS growth from copy-on-write after a collection
in the child), and sharing a 1 GB vector with workers — each vs GNU R.

## 11. GC lessons to evaluate by measurement (lead, 2026-10-28)

1. Sticky mark bits (JavaScriptCore's Riptide, Julia): non-moving
   generational and concurrent collection without copying — the upgrade
   path behind the store()/barrier hook ((e)).
2. Ruby RGenGC's write-barrier-unprotected objects: packages write
   pointers through `DATAPTR`/`STRING_PTR_RO`-cast/`VECTOR_PTR` without a
   barrier; objects whose raw pointer was handed out are marked
   unprotected and always rescanned, so a generational collector stays
   correct.
3. Parallel marking on spare cores (Go, ZGC) for big heaps (12 cores
   here).
4. MMTk (Immix, StickyImmix, GenImmix, LXR; ported to Julia, Ruby, V8):
   a build-vs-adopt measurement on the bake-off and GC-at-scale workloads;
   robigo keeps its own heap only if it is at least as fast.
5. PyPy's cpyext (two heaps and a translation layer) confirms one heap.

## 12. Council review, 2026-10-28

GPT-6 Astra, Opus 5.5 and Fable 5.1 reviewed this document @ e3eeac8;
the synthesis and the reviews are in `docs/core-council.md`. The
direction was endorsed unanimously; the base-natives layout problem
they found is resolved by the lead's source-compatibility decision (§1,
§8). The 25 items of the synthesis are requirements. Status (updated as
they land; evidence in `docs/ledger/core.md`):

| # | item | status |
|---|---|---|
| 1 | base-package natives rebuilt from R 4.5.0 sources against robigo's headers + `Defn.h`; ~25 non-API internals | planned (§8) |
| 2 | immortals traced (symbols, mutable constants) | done |
| 3 | full context record (PPStackTop, vmax, gc_inhibit, red zone, R_Visible, depth, handlers, interrupts) | done (`errors::Ctx`), including the host's handler and restart stacks (found by the caught-error benchmark, ledger) |
| 4 | R_UnwindProtect: pop before cleanfun, token owns the condition; cpp11 + Rcpp in the gate | done: continues the unwind after cleanfun as GNU R does; the continuation owns a pending exit (HOST proxy) when cleanfun leaves by longjmp; packages in the gate |
| 5 | every export may jump (warnings, allocation, PROTECT overflow) | done (every exit is an `errors::Unwind` the helpers return, warnings included; tested with warn=2 from inside coercion helpers) |
| 6 | rooting rule + gctorture mode in CI | done (rule in §3; `ROBIGO_GCTORTURE`; CI step) |
| 7 | core bound to the evaluator thread; R_CStack*; C stack check | done (collect aborts off-thread; R_CheckStack ported) |
| 8 | one barrier-capable store() for heap stores; reserved header state | done: raw setters crate-private; every store from outside robigo-core goes through `Sexp::store` (barrier, FIX_REFCNT, write; §3); header bit BARRIER (0x10) reserved and used for immortal roots; MARK_A/MARK_B retired; generational use planned |
| 9 | C microbenchmarks vs GNU R's libR; GC-at-scale workloads | done: microbenchmarks (`crates/robigo-capi/bench`) and GC at scale (`bench/scale.sh`), both in the ledger; peak memory is the open finding |
| 10 | flat open-addressing CHARSXP table; ATTRIB(CHARSXP) = R_NilValue | done |
| 11 | the bridge is a thin scaffold with listed limits | §6, bridge.rs header |
| 12 | allocation failure is an R error with GNU R's messages | done for vectors beyond the small classes (collect, retry, then "cannot allocate vector of size ..."); small-object exhaustion still aborts |
| 13 | medium-object pages, LARGE bit, consistent accounting | medium classes up to 64,960 bytes share blocks (ledger); accounting review open |
| 14 | CE_NATIVE distinct from UTF-8; translateCharUTF8 rejects bytes; locale exports | done: mark rules in `robigo_core::chars`; sysutils.c's translate/reEnc/ucstoutf8 and character.c's R_nchar ported onto iconv; R_check_locale sets the locale exports at startup and on `Sys.setlocale`; capi case `encodings` (ledger) |
| 15 | runtime inside libR.so behind a thin `robigo` executable; version script, -Bsymbolic-functions, RTLD_NOW | measured and rejected for now (2026-11-10, ledger): the libR.so shape (version script from exports.list, -Bsymbolic-functions, BIND_NOW) is slower on all 90 benchmarks (median +4.65%, startup +4.9%, C API calls up to +22%), +2.3% median even with initial-exec TLS (nightly only) and fat LTO. The executable keeps exporting exactly the API (dynamic list) with a soname-only libR.so; package objects open with RTLD_NOW. Revisit after G3 moves the runtime's thread-locals into the isolate record |
| 16 | weak refs: classify before retaining; queued refs rooted, drained at safe points; release callbacks outside collect | done |
| 17 | no longjmp across Rust frames: C trampolines, C-unwind, catch_unwind | done (§5): capi's Rust functions return `errors::Res` and only `extern "C"` wrappers jump (`ret`/`throw`); every call into C that may jump (package routines, ALTREP methods, connection and serialization callbacks, TRE, `cend`) goes through a C trampoline; the bridge's conversions return `Res` too (no leak on a failed conversion); `tests/no_inner_jumps.rs` enforces it; host callbacks that return a token catch panics into R errors, the others abort (`extern "C"`); `cleanfun` is `extern "C-unwind"` |
| 18 | allocator: slots at class size; request-pair test; re-measure the bake-off | done (re-measure: memory track) |
| 19 | conservative scan resolves w-1 at granule boundaries | done (+ resolve checks the slot end; w-1 only for a standard vector with inline data, w being its allocation's end, 2026-11-11) |
| 20 | 48-byte nodes with a 4th word; env body fixes only ENCLOS | done: `NODE_SIZE` 48, a traced 4th word (+40) reserved for G3's slot frames and caches; FRAME/HASHTAB shims over `robigo_core::env`, only `OFF_ENCLOS` fixed (§2) |
| 21 | port TRACKREFS exactly (no car refcount for BUILTIN/SPECIAL) | done |
| 22 | foreign/read-only buffers as an ALTREP class; atomic bridge args zero-copy EXTDATA (reversed by decision, #303/#364) | atomic vectors reach C as EXTDATA over the runtime buffer (`extra::HOST_OWNED`), the shared scalars as copies; ALTREP class planned |
| 23 | console output through C stdio; signal ownership | planned |
| 24 | G3-facing safe accessor layer spec (borrowed reads) | specified by `docs/g3.md` §2 (the object API: raw, branded and rooted layers) |
| 25 | start G3 once the accessor layer and the fastmap gate exist | G3 started 2026-11-13: design `docs/g3.md`, milestone M0 under way (`docs/g3.md` §14.2) |

## 13. What GNU R's methods.so needs from the core (handoff to G6)

GNU R's methods package natives (src/library/methods/src) build with
`scripts/build-natives.sh methods` and load. `.onLoad` then calls
`C_R_initMethodDispatch`, which installs methods' dispatch into the
evaluator. Its imports beyond robigo's implemented API are these 22
non-API entry points (all stubs in `crates/robigo-capi/src/stubs.rs`
today, raising "not implemented yet"). Each has GNU R's definition as
the spec:

| entry point | GNU R | what it does for methods |
|---|---|---|
| `R_set_standardGeneric_ptr` | objects.c | installs methods' `R_dispatchGeneric` as the evaluator's `standardGeneric` |
| `R_set_quick_method_check` | objects.c | installs `R_quick_method_check` (fast dispatch for primitives) |
| `R_primitive_methods`, `R_primitive_generic`, `R_set_prim_method`, `do_set_prim_method` | objects.c | the per-primitive method tables (`prim_methods`, `prim_generics`, `prim_mlist`): S4 methods on `[`, `+`, `length`, ... |
| `R_deferred_default_method` | objects.c | the marker for "call the internal default" |
| `R_execMethod` | eval.c | runs a method closure in a new frame that copies the generic's arguments (`.defined`, `.target`, `.Generic` bindings) |
| `R_do_slot`, `R_do_slot_assign`, `R_has_slot` | attrib.c | slots as attributes, `.Data`, `.S3Class`, the `\001NULL\001` pseudo-null |
| `R_do_new_object`, `R_do_MAKE_CLASS` | objects.c | `new()`'s C side (`prototype`, the S4 bit) and `getClass` |
| `R_data_class` | attrib.c | `class(x)` including implicit classes |
| `R_findVarLocInFrame`, `R_GetVarLocMISSING` | envir.c | binding cells: methods reads whether a formal is missing |
| `R_withCallingErrorHandler` | errors.c | a calling handler around a C callback |
| `R_subassign3_dflt` | subassign.c | the default of `$<-` |
| `DDVAL` | memory.c | `..1`-style symbols (a node bit) |
| `Rf_substitute`, `Rf_EncodeChar`, `getPRIMNAME` | coerce.c, printutils.c, names.c | helpers |

The evaluator side, beyond these functions:

- the **S4 bit**. robigo-core reserves GNU R's (`gp::S4`, bit 4) and the
  C API's `IS_S4_OBJECT`/`SET_S4_OBJECT` use it. The runtime's `Value`
  has none: `isS4()` is always FALSE and `setS4Object` is the identity,
  so the bridge drops the bit. A runtime flag (and OBJSXP values) is
  the first G6 change the core needs, carried across the bridge both
  ways.
- **dispatch hooks**. GNU R's `eval` calls `R_standardGeneric_ptr` for
  `standardGeneric()` and checks `R_has_methods(op)` before a
  primitive's internal code (`DispatchOrEval`, `DispatchGroup`,
  `DispatchAnyOrEval`). robigo's `try_dispatch`/`try_dispatch_group`
  are the places; the tables above are their data.

How the core answers G6: requests go in docs/ledger/core.md (a "G6
asks" entry). The C API functions above are robigo-capi's to implement
once the runtime has the S4 bit and the hooks; G6 owns the evaluator
side and the methods package.
