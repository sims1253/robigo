## 2026-12-19: G6 start image: audit of untraced heap-address words (#1235)

Audit of every heap object kind and out-of-line runtime cache across
`robigo-heap`, `robigo-rtcore`, `robigo-rt`, `robigo-rtbuiltins`, and
`robigo-rtapi` ahead of G6 stage 2 (#1221), together with a diagnostic
image-body and live-heap scanner (`crates/robigo-heap/src/gc/audit.rs`)
verified on all three canonical `--vanilla` starts
(`crates/robigo-rtapi/tests/image_audit.rs`).

### Summary

- **Two genuine untraced-word / stale-tail bugs found and fixed in `robigo-heap`:**
  1. **`BUILTINSXP` and `SPECIALSXP` missing from `Sexp::trace_fields`**
     (`crates/robigo-heap/src/trace.rs`). `Core::init_node` initializes `OFF_CDR`,
     `OFF_TAG`, and `OFF_AUX` of every `BUILTINSXP` and `SPECIALSXP` node to
     `R_NilValue` (a shared-constant address) and documents that only `CAR` is
     non-object (the primitive table offset). However, `Sexp::trace_fields` let
     both types fall through to `_ => {}`, leaving 3 untraced `R_NilValue`
     words on every primitive (~400 primitives × 3 = ~1,200 dangling
     writer-process shared-constant addresses per booted heap) and causing
     `graph_digest` to hash raw process pointers for them. Fixed by tracing
     `OFF_CDR`, `OFF_TAG`, and `OFF_AUX` alongside `EXTPTRSXP` and adding
     `BUILTINSXP`/`SPECIALSXP` rows to
     `crates/robigo-heap/tests/heap.rs::each_type_traces_exactly_its_pointer_words`.
  2. **Slot-frame and node tail padding copied by `defined_bytes`**
     (`crates/robigo-heap/src/gc/image.rs`). `defined_bytes(x, slot)` returned
     the full allocator size class `slot` for `ENVSXP` slot frames
     (`flags::SLOTS`) and non-vector/ALTREP nodes. A slot frame whose
     `frame_bytes(capacity) = 64 + 32 * capacity` is smaller than its size
     class (e.g. `capacity = 7` -> 288 bytes in the 320-byte class) never
     initializes bytes `[frame_bytes(cap), slot)`, so copying `slot` bytes
     copied uninitialized or stale freelist tail words (potentially stale heap
     addresses from previously freed objects in the same size class) into the
     image body. Fixed to return `crate::slots::frame_bytes(cap).min(slot)` for
     slot frames and `node::size(t).min(slot)` for nodes and ALTREP instances.
- **Zero untraced heap-address words in all three canonical `--vanilla` starts**
  after the fixes, verified by both live-heap auditing (`Core::audit_heap`) and
  full written-body pointer-bitmap scanning (`Core::audit_written_body` /
  `scan_body`): 0 unexplained in-range words, 0 stale writer-heap words, and 0
  atomic payload collisions across up to 300,943 objects and 1,608,752 scanned
  words.
- **Stage-2 refusal inventory measured:** even `R_DEFAULT_PACKAGES=NULL`
  contains `rdynload` weak references and heap-boxed C external pointers from
  `base`'s built-in DLL registration (`17` external pointers, `37` weak
  references; `399`/`1,125` for `utils,stats`; `400`/`1,177` for default-6).
  Zero `EXTDATA`, zero package ALTREP, and zero `WEAK_CACHE` objects exist in
  any canonical start.

### Audit by heap object kind (`SEXPTYPE`)

Every `SEXPTYPE` in `crates/robigo-heap/src/types.rs` and every layout variant
in `crates/robigo-heap/src/layout/defs.rs`:

| `SEXPTYPE` / variant | Body shape | Traced / bitmap-relocated words | Untraced words & disposition |
|---|---|---|---|
| `0` `NILSXP` | Shared constant node | `SHARED_WORDS[0]`: `ATTRIB`, `CAR`, `CDR`, `TAG`, `AUX` | Header word 0 only. |
| `1` `SYMSXP` | Shared arena node | `ATTRIB`, `PRINTNAME`, `SYMVALUE`, `INTERNAL` (`SYM_WORDS` + `OFF_PRINTNAME`) | `sym::OFF_ID` (+40): `(sym_hash << 32) \| id` (deterministic hash + dense `u32` id, never an address). |
| `2` `LISTSXP` | Node (48 B) | `ATTRIB`, `CAR`, `CDR`, `TAG`, `AUX` | None. |
| `3` `CLOSXP` | Node (48 B) | `ATTRIB`, `FORMALS`, `BODY`, `CLOENV`, `AUX` (compiled `Code` `VECSXP` or `R_NilValue`) | None. JIT flags (`NOJIT`, `MAYBEJIT`, `BYTECODE`, `JIT_CHECK`, `NO_INLINE`, `NO_NATIVE`, `NO_INTRINSIC`) are header bits only. |
| `4` `ENVSXP` (hashed / standard) | Node (48 B) | `ATTRIB`, `FRAME`, `ENCLOS`, `HASHTAB` (`VECSXP` of `LISTSXP` chains), `OFF_VERSION` (`INTSXP(1)` box or `R_NilValue`) | None. `HASHTAB`'s `TRUELENGTH` is `HASHPRI` (integer fill count). |
| `4` `ENVSXP` (`flags::SLOTS`, slot frame & overflow block) | `64 + 32*cap` B | `ATTRIB`, `OVERFLOW`, `ENCLOS`, `SHAPE`, `VERSION`, `CALLER`; per slot: `SLOT_KEY` (symbol address `\| kind`, relocated via `slot_keys` + `KIND_MASK`), `SLOT_VAL` when `val_traced(kind)` (`VALUE`, `DELAYED`, `FORCED`, `ACTIVE`, `CELL`, `ALIAS`), `SLOT_AUX` when `aux_traced(kind)` (`DELAYED`, `FORCED`) | `OFF_META` (+56: `counter << 32 \| cap`), `SLOT_META` (+24: `flags << 32 \| stamp`), `SLOT_VAL` for `REAL`/`INT`/`LGL` (unboxed scalar bits) or `UNBOUND` (cleared to 0 on every transition in `env/frame/mod.rs`, `env/slotapi.rs`, `env/promise.rs`, `env/alias.rs`, `env/mod.rs`), `SLOT_AUX` for `ALIAS` (slot index `u64`) or non-`DELAYED`/`FORCED` (cleared to 0). Tail padding past `frame_bytes(cap)` zeroed by fixed `defined_bytes`. |
| `5` `PROMSXP` (`promise_tag == 0`) | Node (48 B) | `ATTRIB`, `PRVALUE`, `PRCODE`, `PRENV`, `AUX` | None. |
| `5` `PROMSXP` (`promise_tag != 0`) | Node (48 B) | `ATTRIB`, `PRCODE`, `PRENV`, `AUX` | `PRVALUE` (+16): unboxed scalar bits (`f64::to_bits`, `i32`, `Lgl`). |
| `6` `LANGSXP` | Node (48 B) | `ATTRIB`, `CAR`, `CDR`, `TAG`, `AUX` (compiled `Code` `VECSXP` or `R_NilValue`) | None. |
| `7` `SPECIALSXP` | Node (48 B) | **Fixed:** `ATTRIB`, `CDR`, `TAG`, `AUX` | `CAR` (+16): primitive table offset (`usize`, small integer). |
| `8` `BUILTINSXP` | Node (48 B) | **Fixed:** `ATTRIB`, `CDR`, `TAG`, `AUX` | `CAR` (+16): primitive table offset (`usize`, small integer). |
| `9` `CHARSXP` | `32 + len + 1` B | None | `OFF_HASH` (`u32` deterministic hash), `OFF_LEN`, `OFF_TRUELEN` (`HASHASH` / scratch), UTF-8/native/latin1/bytes payload + NUL. |
| `10` `LGLSXP`, `13` `INTSXP`, `14` `REALSXP`, `15` `CPLXSXP` (standard) | Vector | `ATTRIB` | `OFF_LEN`, `OFF_TRUELEN`, plain numeric/logical payload. |
| `16` `STRSXP`, `19` `VECSXP`, `20` `EXPRSXP` (standard) | Vector | `ATTRIB`, `elt[0..std_len]` | `OFF_LEN`, `OFF_TRUELEN`. Growable spare capacity `[std_len..truelen]` excluded by `defined_bytes` (zeroed in image). `VECSXP` with `extra::code::WEAK_CACHE` is refused (`Refusal::WeakCache`; nothing sets it yet). |
| `17` `DOTSXP` | Node (48 B) | `ATTRIB`, `CAR`, `CDR`, `TAG`, `AUX` | None. |
| `18` `ANYSXP` | Never allocated | — | — |
| `21` `BCODESXP` | Node (48 B) | `ATTRIB`, `CAR` (opcode `INTSXP`), `CDR` (constants `VECSXP`), `TAG` (source expr), `AUX` (compiled `Code` `VECSXP`, `tcache::Stub` `RAWSXP`, or `R_NilValue`) | None. Unlike GNU R's threaded code, `CAR` contains plain integer opcodes, never label addresses. |
| `22` `EXTPTRSXP` | Node (48 B) | `ATTRIB`, `PROT` (`CDR`), `TAG`, `AUX` | `OFF_ADDR` (+16): null, `extra::extptr::EPOCH_TAG` odd move-epoch integer (`R_hashtab`), or binary address (recorded in `binary` table and relocated by `binary_base()`). Any other non-null address (e.g. `rdynload` `Box<DllInfo>`/`Box<Found>`, connection id, restart context address) is refused by `write_image` (`Refusal::ExternalPointer`). |
| `23` `WEAKREFSXP` | Vector(4) | `ATTRIB` (the 4 elements `key`/`value`/`finalizer`/`next` are traced by the GC weak-reference pass) | Refused by `write_image` (`Refusal::WeakReference`). Audited via weak-pass edges in `audit_heap`/`audit_written_body`. |
| `24` `RAWSXP` (standard) | Vector | `ATTRIB` | `OFF_LEN`, `OFF_TRUELEN`, raw byte payload. Every internal runtime `RAWSXP` payload audited below holds plain data only (zero heap addresses). |
| `25` `OBJSXP` | Node (48 B) | `ATTRIB`, `CAR`, `CDR`, `TAG`, `AUX` | None. |
| Any vector with `flags::ALTREP` | Node (48 B) | `ATTRIB`, `DATA1`, `DATA2`, `CLASS`, `AUX` | Own classes (`CompactIntseq`, `CompactRealseq`, `DeferredString`) use a 24-byte `RAWSXP` class descriptor (`MAGIC` + class index, no pointers) and traced `DATA1`/`DATA2`. Package ALTREP classes (`OWN_ALTREP == 0`) store C function pointers in their `RAWSXP` method table and are refused (`Refusal::PackageAltrep`). |
| Any vector with `flags::EXTDATA` | `extdata::SIZE` (56 B) | `ATTRIB` | `OFF_PTR`, `OFF_OWNER`, `OFF_RELEASE` (external payload outside R heap); refused (`Refusal::ExternalData`). |

### Audit of internal `RAWSXP` payloads and runtime structures

#### 1. Bytecode, code objects, match plans, feedback, translation cache (`robigo-rt`)

- **Code object (`code.rs`, `VECSXP` with `NO_TRACKREFS`):**
  - Element `0`: instruction blob `RAWSXP` = `ir::Header` (32 bytes: `magic`, `profile`, `inline`, `inline_formals`, `marks`, `nregs`, `nins`, `max_depth`, `nsites`, `stamp: u64`) followed by `[ir::Ins; nins]` (16 bytes each: `op`, `fl`, `d`, `a`, `b`, `c`, `e`, `f`, `g` — register and constant-pool indices only, **zero heap addresses**).
  - Elements `1` (`source`), `2` (`FORMALS`), `3` (`SHAPE`), `5` (`OTHER`), `6` (`IXSHAPE`), `8..` (constant pool): all traced `VECSXP` elements.
  - Element `4` (`PLANS`): `RAWSXP` of 64-byte `args::Plan` records (`stamp: u64`, counts, `u8` index arrays, `no_early: u16`, zeroed padding — **zero heap addresses**).
  - Element `7` (`PPK`): `RAWSXP` of `i32` protect offsets (`Eval` profile) or `R_NilValue` — **zero heap addresses**.
- **Translation-cache stub (`tcache.rs`, `BCODESXP::aux` `RAWSXP` with `NO_FREEZE`):** 24 bytes (`STUB_MAGIC: u16`, `db: u16`, `ordinal: u32`, `offset: u64`, `source: u64`). **Zero heap addresses.**
  - *Stage-2 note:* `db: u16` indexes the process-global `tcache::registry()` table of opened `.rdb` paths. Stage 2 must either clear/strip stubs before writing or persist/remap the `tcache` db registry; otherwise a loaded stub could consult the wrong database slot in a new process.
- **Loop feedback (`feedback.rs`, `FeedbackVector` on `RtState`):** per-isolate Rust `HashMap`s keyed by monotonic `(code_stamp: u64, pc: u32)` — never mutates `Code` blobs, holds no `Sexp`.
- **JIT cache (`jitcache.rs`, `RtState::jit_cache`):** single rooted `Global` `VECSXP` (`JIT_CACHE_SIZE = 1024`) plus `Vec<u64>` hashes computed by structure and symbol id (never address). Rebuilt or persisted via `Global` root in stage 2.

#### 2. Closures and Tier 1 native JIT (`robigo-rt/src/native_jit/`, `intrinsic.rs`)

- **Closure `CLOSXP::aux`:** holds a traced `Code` `VECSXP` or `R_NilValue` (never a raw machine-code pointer).
- **Tier 1 Cranelift `Engine` (`native_jit/engine.rs`):** lazily installed via `Cx::ext` only when a loop or closure hits threshold 16 (never created during canonical starts). Compiled entries live in `EngineInner::{loops, closures}` keyed by `(code_stamp, ...)`. `CompiledClosure`/`CompiledLoop` store only immortal `SYMSXP` guards (`self_sym`, `guard_syms`, `base_guards`, `VarSpec::sym`) and Cranelift `FuncId`/function pointers; none are inside R heap objects. Rebuilt empty on image load in stage 2.
  - *Stage-2 note:* if native JIT ever ran before a snapshot boundary, `ir::Header::marks` bit `MARK_NATIVE_READY` would expect a compiled entry in `Engine::closures`; stage 2 should verify `Engine` is absent at boundary capture (already required by `docs/namespace-snapshot.md`).
- **Base closure intrinsics (`intrinsic.rs::Cache`):** 5 `Option<Global>` slots keyed by `Cx::search_epoch()`; rebuilt empty on load.

#### 3. Environments, symbol cells, promises, C API, and isolate state (`robigo-rtcore`)

- **`Roots` (`isolate.rs`, `#[derive(Trace)]`):**
  - `ValueStack`: traces every `Tag::Object` slot.
  - `Globals`: traces every live `Global` slot.
  - `PendingExits`: traces every object field; skipped fields are kind/mask/context address (`usize`, stack/heap `Context` record, not an R heap object).
  - `Contexts`: traces `handler_stack`, `restart_stack`, `srcref`, `bc_expr`, `early_frame`, and every active/detached `Context` record's object fields (`trace_edges`).
  - `EnvState`: traces fixed environments, `global_untraced`, `SymCells` (`value`, `cache`, `internals`), `PendingForces`, `Residues` (including `reserve`), `FramePool::quarantine`, and `lazy_frames`. `FramePool::lists` is weak and cleared on every collection (and on `freeze_boot_heap`). Skipped fields are counters/flags/slot indices only.
  - `Warnings`: traces warning message/call objects; skipped field is a count.
  - `CApi`: traces all `CGlobals` constants/symbols/logicals, live `R_PPStack[..pptop]`, and `R_VStack`.
- **Transient address-keyed caches on `Isolate` (not in R heap objects; rebuilt empty on load in stage 2):**
  - `Isolate::index_cache` (`index_cache.rs`): `NameSlot` (`sexp: usize`) and `AttrSlot` (`owner`/`head`/`tail`/`cells` raw `Sexp`s), strictly invalidated whenever `gc_gen` changes or across C calls (`call_out`).
  - `Isolate::traced_syms` (`Vec<usize>`): per-isolate `tracemem` marks for process-shared immutable `SYMSXP` addresses; empty at canonical starts (and stage 2 must translate or require empty at boundary).
  - `Isolate::rsyms` / `nil` / `na_string` / `blank_string` / `unbound` / `missing_arg` / `restart_token`: cached copies of shared constants and pre-installed symbols; rebuilt from the loaded heap's constants/symbols in stage 2.
- **Own ALTREP (`altrep/own.rs`):** `OwnClasses([Option<Global>; 3])` holds `Global` roots to the three 24-byte `RAWSXP` class objects.

#### 4. S3/S4 dispatch caches and other `Cx::ext` extensions (`robigo-rt`, `robigo-rtbuiltins`, `robigo-rtapi`)

Every `Cx::set_ext(...)` across all runtime crates was audited:
- **S3 dispatch (`CondState` in `conditions.rs` / `dispatch.rs` / `args.rs`):**
  - `MethodMemo`, `DispatchMemo`, `GroupMemo`, `ImplicitClasses`, `topenv_shapes`, `MethodShapes`: hold heap objects strictly via `Global` roots (or immortal `SYMSXP`s in `methods: Vec<Option<Sexp>>`, `SigMemo`, `S3Syms`), keyed by symbol id or content hash (never by address). `MethodPlans` caches up to 16 recent S3 method match plans holding `tags: [Sexp; 16]` (immortal symbols or `R_NilValue`). All dispatch memos are rebuildable caches cleared on image load in stage 2.
- **S4 (`S4State` in `robigo-rt/src/s4.rs`, `MethodsState` in `robigo-rtapi/src/pkgs/methods.rs`):** hold heap objects strictly via `Global` roots and immortal `S4Syms`/`MethodsSyms` (plus Rust/C dispatch function pointers).
- **Primitive tables (`RtState` in `prims.rs`):** `objs: Vec<Global>`, `names: Vec<Sexp>` (immortal symbols), `by_sym: BySym` (indexed by `SymId`, never address), `assign_fns: HashMap<SymId, Sexp>` (immortal symbols).
- **Transient compile/inline scratch (`RtState::{inline_writes, folds, tcache}`):** empty outside an active inline run / compile / tcache write.
- **Address-keyed maps (`scripts/check-address-keys.py`):** every `// address-key:` annotation in the workspace is strictly scoped to a non-allocating or single-pass interval:
  - `robigo-rtcore/src/isolate.rs:352` (`trace_search_path`: stop-the-world non-moving walk)
  - `robigo-rt/src/serialize/write.rs:79,93,215,236,285,1035` (cleared/rebuilt on every `WErr::Restart`)
  - `robigo-rt/src/witness.rs:397` (non-allocating diagnostic walk)
  - `robigo-rt/src/native_jit/loops.rs:469,954` (immortal `SYMSXP` keys in non-allocating `analyze_loop`)
  - `robigo-rtapi/src/s4.rs:229` (`PrimNameCache`: keyed by `&'static str` pointer in binary `.rodata`, never an R heap address; rebuilt empty on load)
- **`R_hashtab` (`robigo-rtapi/src/hashtab.rs`):** hashes reference-typed keys by address and stamps `EXTPTRSXP::OFF_ADDR` with `extra::extptr::EPOCH_TAG`; every image load advances `Core::move_epoch_base` by 1 so any persisted `R_hashtab` rehashes on first use.
- **Other `Cx::ext` extensions:** `Connections` (fd/id table + `Global` pins), `RdbCache` (compressed file bytes), `TextDomains` (gettext catalogs), `RngState`, `CommandArgs`, `Interactive`, `SoftVersions`, `MathThreads`, `BaseCalls` (`Global`), `PcreCache`, `TaskCallbacks` (`Global`), `TypeRstrs` (`Global`), `BaseNsName` (`Global`), `GraphicsSlot`, `GrDevicesSlot`, `GridSlot` (`Global`), `ParallelState`, `UtilsState`, `SupportSlot`, `PrintDataCell`, `ExpandBuf`, `EncodeCharBuf`, `SockExt`, `PprExtState`. None store untraced heap addresses inside R heap objects.

### Diagnostic scanner (`crates/robigo-heap/src/gc/audit.rs`)

Added a self-contained diagnostic module (re-exported from `robigo_heap::image`,
with safe `Cx` wrappers in `crates/robigo-rtcore/src/raw.rs`):

- `scan_body(bytes, spec) -> Result<BodyAudit, Miss>`: pure byte-level scan of
  every segment (`Shared`, `Symbols`, `Names`, `ArenaSymTab`, `Frozen`,
  `Ordinary`, `Large`, `HeapTables`) and every 8-byte-aligned word in a written
  v3 heap image body (plus unused block/table tails) against the verified
  trailing `reloc` pointer bitmap for values (or `word & !KIND_MASK` for tagged
  slot keys) falling in `[link_base, link_base + body_len)`. Excludes header
  word 0 and known non-pointer metadata fields (`SYMSXP::OFF_ID`, `CHARSXP`
  header, vector `OFF_LEN`/`OFF_TRUELEN`, slot `OFF_META`/`SLOT_META`),
  separates atomic numeric/string payloads from structured/`RAWSXP`/tail-padding
  words, checks in-body `ArenaSymTab` and `HeapTables` active slices for stale
  writer addresses and their gaps/padding for stray words, and reports exact
  `(segment, obj_off, field_off, sexptype, flags, extra, word, kind)`.
- `Core::audit_image(roots, spec)`: writes a real image via `Core::write_image`
  and runs `scan_body` plus a stale-writer-address check against the live
  heap's chunks, shared segment, and installed symbols.
- `Core::audit_heap(roots)`: walks every reachable object in a live heap
  (admitting stage-2 refusal kinds and tallying `HeapRefusalCounts`) and checks
  every untraced 8-byte word against the live heap, shared segment, and symbol
  arena.
- `Core::audit_written_body(roots, spec)`: writes a temporary diagnostic image
  body (discarded before returning so it can never be loaded) admitting
  `WEAKREFSXP` (including entries reached via `Core::weak_refs`) and non-binary
  `EXTPTRSXP` while still refusing `EXTDATA`, and runs the full `scan_body` +
  stale-writer-address scan across all canonical starts. Both `audit_image` and
  `audit_written_body` return `Result<..., AuditFailure>` (`Refused(Refusal)` or
  `Corrupt(Miss)`).

Unit tests in `crates/robigo-heap/src/gc/audit.rs` verify both clean scans
across all object kinds (including `BUILTINSXP`, `SPECIALSXP`, and a
`capacity = 7` slot frame with tail padding) and negative injection tests
(planting an in-range address in a `RAWSXP` and resealing; planting a live heap
address in a `RAWSXP` before `audit_heap`/`audit_image`).

### Canonical `--vanilla` start scan results

Measured via `LC_ALL=C.UTF-8 cargo test --profile quick -p robigo-rtapi --test all image_audit -- --nocapture`
(each start runs in an isolated child process with `--no-echo --quiet --no-environ --no-site-file --no-init-file --no-restore`, followed by one post-boundary collection so the boot freeze completes):

#### Live heap audit (`Cx::audit_heap`)

| Canonical `--vanilla` start | Objects | Symbols | Words scanned | Traced words | Untraced words | Atomic payload hits | Refusals (`extptr` / `weakref` / `extdata` / `pkg_altrep` / `weak_cache`) |
|---|---:|---:|---:|---:|---:|---:|---|
| `R_DEFAULT_PACKAGES=NULL` | 45,144 | 2,544 | 245,914 | 192,238 | **0** | **0** | 17 / 37 / 0 / 0 / 0 |
| `R_DEFAULT_PACKAGES=utils,stats` | 105,972 | 5,113 | 591,328 | 473,458 | **0** | **0** | 399 / 1,125 / 0 / 0 / 0 |
| Default 6 (`datasets, utils, grDevices, graphics, stats, methods`) | 287,196 | 6,871 | 1,466,563 | 1,233,528 | **0** | **0** | 400 / 1,177 / 0 / 0 / 0 |

#### Written image body scan (`Cx::audit_written_body` / `scan_body` + stale-writer check)

| Canonical `--vanilla` start | Image bytes | Objects in body | Words scanned | Bitmap words | Binary words | In-range untraced | Atomic payload hits | Stale writer words |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `R_DEFAULT_PACKAGES=NULL` | 8,451,072 | 50,237 | 279,125 | 202,427 | 0 | **0** | **0** | **0** |
| `R_DEFAULT_PACKAGES=utils,stats` | 13,708,288 | 116,203 | 663,688 | 493,922 | 0 | **0** | **0** | **0** |
| Default 6 | 25,356,288 | 300,943 | 1,608,752 | 1,261,023 | 0 | **0** | **0** | **0** |

### Takeaways for stage 2 (#1221)

1. **No untraced heap-address words remain** in any heap object across all
   three canonical `--vanilla` starts.
2. **Built-in DLL `EXTPTRSXP`s and `WEAKREFSXP`s exist even on the `NULL` start.**
   `rdynload.rs` registers `base`'s 10 built-in routines (`3 .Call + 7 .Fortran`),
   which creates `DLLInfoReference` (`Box<DllInfo>`), `RegisteredNativeSymbol`
   (`Box<Found>`), `free_registered_symbol` C finalizer weak references, and
   `SymbolEptrs` weak references (`17` external pointers and `37` weak references
   on `NULL`; `399`/`1,125` on `utils,stats`; `400`/`1,177` on default-6). Stage 2
   will need a clean representation or rebuild path for built-in DLL routine
   descriptors (`DllInfo` / `Found` / `SymbolEptrs`) before `Core::write_image`
   can accept any canonical start.
3. **Non-address process-local indices to handle in stage 2:**
   - `tcache::Stub::db: u16` inside `BCODESXP::aux` `RAWSXP` stubs (indexes
     process-local `tcache::registry()`).
   - Transient isolate caches (`IndexCache`, `CondState` dispatch memos,
     `MethodPlans`, `intrinsic::Cache`, `FeedbackVector`, `native_jit::Engine`,
     `PrimNameCache`) should be rebuilt empty on image load.
