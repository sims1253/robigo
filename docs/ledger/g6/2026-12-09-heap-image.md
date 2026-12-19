## 2026-12-09: G6 start image, stage 1: the heap image format and loader (#1220)

Stage 1 of the start image (docs/namespace-snapshot.md): a file format
for a heap after the boot freeze, a writer and a loader in `robigo-heap`.
No start uses it yet. Isolate state, the start boundary, the cache
directory and a CLI switch are stage 2 (#1221).

Code: `crates/robigo-heap/src/image/` (the API, the file format, the
mapping) and `crates/robigo-heap/src/gc/image.rs` (the writer, the loader,
the graph digest). Tests: `crates/robigo-heap/tests/image.rs`, the
`gc::image` unit tests (Miri), `crates/robigo-rtcore/src/image_tests.rs`.
Tools: `crates/robigo-heap/examples/heap_image.rs`,
`scripts/heap-image-mutate.py`.

### API

```rust
// robigo_heap::image
pub struct Spec { pub base: usize, pub span: usize, pub build_id: [u8; 32], pub key: [u8; 16],
                  pub numeric: NumericPolicy }
pub enum Refusal { ExternalPointer, ExternalData, WeakReference, PackageAltrep, WeakCache,
                   ForeignObject, Mover, Collecting, PendingCollection, TooLarge { .. }, BadRange }
pub enum Miss { Io(i32), Truncated, Magic, Format(u32), Layout, Abi, NumericPolicy { image, this },
                Build, Header(&str),
                Checksum, Table(&str), Map(i32), PageSize(usize), Mover, FreezeOff, NoMappedImages }
pub struct Loaded { pub core: Box<Core>, pub roots: Vec<Sexp>, pub report: LoadReport }

unsafe fn Core::write_image<R: Trace + ?Sized>(&mut self, roots: &mut R, spec: &Spec) -> Result<Vec<u8>, Refusal>;
fn publish(path, bytes) -> io::Result<()>;          // temp file + rename, mode 0600
fn load(path, spec) -> Result<Loaded, Miss>;          // mmap; at the link address or relocated
                                                      // (WebAssembly: always Miss::NoMappedImages)
fn load_bytes(bytes, spec) -> Result<Loaded, Miss>;   // in memory, always relocated (tests, Miri)
fn check_bytes(bytes, spec) -> Result<(), Miss>;      // header, checksum and tables only
unsafe fn graph_digest(core, roots) -> GraphDigest;   // the round-trip oracle
```

The writer is a method of the heap (`Core`) because it reads every
private field the image holds. The loader returns a new `Core`; nothing
else in the process changes unless every check passed. A miss leaves
the process as it was.

### The file

| part   | offset                      | bytes        | contents |
|--------|-----------------------------|--------------|----------|
| header | 0                           | 256          | see below |
| tables | 256                         | `tables_len` | u64 little-endian words, below |
| body   | `body_off` (64 KiB-aligned) | `body_len`   | the bytes of `[link_base, link_base + body_len)` |

The header:

| offset | field | checked against |
|-------:|-------|-----------------|
| 0   | magic `RBGOHEAP` | `Miss::Magic` |
| 8   | format version, u32 (2) | `Miss::Format` |
| 12  | header length, u32 (256) | `Miss::Format` |
| 16  | layout version: a hash of every size, offset and bit the format copies (block header, size classes, the shared segment's objects, slot frames, flags, the ALTREP storage encoding, the extptr epoch tag) | `Miss::Layout` |
| 24  | build ID, 32 bytes | `Miss::Build` |
| 56  | link base | 64 KiB-aligned, user space |
| 64  | span | body fits it |
| 72  | tables offset | = 256 |
| 80  | tables length | multiple of 8, in the file |
| 88  | body offset | aligned, after the tables |
| 96  | body length | whole blocks |
| 104 | file length | = the file's length (`Miss::Truncated`) |
| 112 | ABI version: byte order, word size, C `char` signedness, and the name and string hashes the body stores, probed | `Miss::Abi` |
| 120 | numeric policy: 1 exact, 2 fast | `Miss::NumericPolicy`; another value `Miss::Header` |
| 160 | checksum, 16 bytes | keyed over header (this field zeroed) and tables |

The checksum is a keyed 128-bit multiply-rotate sum, about 4
instructions a byte. Its key is a `Spec` field; stage 2 decides where the
key lives. It catches damage. Against an attacker who can read the key
it proves nothing. The body is not hashed (the trust section of
docs/namespace-snapshot.md).

The tables, in order (`[n]` is a count word followed by its items):

| table | words | parse checks |
|-------|-------|--------------|
| segments | `[n]` × (kind, offset, length) | kinds known; ordered, block-aligned, inside the body, no overlap; Shared → Symbols → Names before any heap segment |
| shared offsets | 5 | = this build's `shared::OFFSETS` (derived from `shared::OBJECT_KINDS`) |
| symbols | `[n]` × (slot, id, marker, name bytes) | slot = `syms_off + sym_off(i)`; fits the segment; id < 2³²; marker 0/1 |
| pointer bitmap | `[n]` a bit per body word | n = ⌈body words / 64⌉ |
| binary words | `[n]` × (word index, offset from the binary's base) | index in the body |
| heap state | `[16]` | 16 words: freeze on, boundary done, store log on, log state, immortal CHARSXPs, arena nodes, heap objects, immortal objects, valloc, the six `HeapSizes` words, then the heap's move epoch |
| roots | `[n]` | each 0 or an object start (below) |
| frozen | `[n]` a bit per body granule (16 bytes) | n = body / 1024; each set bit in a heap-kind block, past its header |
| logged, precious | `[n]` each | object starts |
| pins | `[n]` × (object, count) | count < 2³² |
| late freeze: boundary, fetched | `[n]` each | object starts |
| search path | flag, then `[n]` if 1 | |
| CHARSXP cache | `[n]` slots, 0 = empty | n a power of two; CHARSXPs |
| installed symbols | `[n]` symbol indexes | < symbols |
| printnames | `[n]` × (symbol index, CHARSXP) | |

"Object start" means an address that is an object of the image: in a
heap block at an object's granule, a shared constant, or a symbol.
`Tables::target` checks it. Everything above is checked before the body
is mapped.

The body is the image's address range as the writer laid it out:

| segment | contents |
|---------|----------|
| Shared | one pseudo block with the five shared constants at `shared::OFFSETS` (R_NilValue, the two strings, the two symbols) |
| Symbols | the image's symbols, 48 bytes each, packed `SYMS_PER_BLOCK` to a block |
| Names | the symbols' name records (CHARSXP-shaped), packed |
| Frozen | heap blocks of immortal objects, by size class, in the heap's block format |
| Ordinary | heap blocks of ordinary objects, by size class |
| Large | one chunk per large object, pseudo header and all |

### Load

1. Read the header and tables; decode the header; verify the checksum;
   parse and check the tables. Any failure is a `Miss` with a reason.
2. Preflight: `Miss::Mover` if `ROBIGO_GC_MOVE` is on; `Miss::FreezeOff`
   if the image holds frozen objects and the freeze is off.
3. Map the body (`map.rs`, `os::map_file`): `mmap(link_base,
   MAP_PRIVATE | MAP_FIXED_NOREPLACE)` of the file on Linux, the link
   address as a hint elsewhere (see "Review fixes"). If the range is
   taken, map it anywhere (64 KiB-aligned) and relocate. A page size that
   does not divide 64 KiB is `Miss::PageSize`.
4. Check the body's process objects read-only: each symbol copy's type,
   each name record against the table's bytes and hash, the symbols' and
   shared constants' words, each heap block's header magic.
5. Adopt the process objects. If the process has no shared constants
   yet, it takes the image's (`shared::adopt`). Otherwise the image's
   words for them are translated to the process's. Symbols go to
   `arena::adopt`: a name the process already has keeps the process's
   symbol and its id. A new name takes the image's copy, and the image's id
   if the arena is pristine.
6. Relocate: the bitmap's words, each `+ delta` when every process
   object stayed where the image put it ("uniform"), otherwise through
   `translate` (a heap word `+ delta`, a shared or symbol word to its
   final object). A fixed load with uniform objects skips this
   entirely. Then the binary-relative words (external pointers to this
   binary's functions and data).
7. Make the heap: a new `Core`, the image's blocks added as chunks
   (`Chunk.image`: never deallocated or cached), each block header's
   `remembered` and `chunk_base` patched to this heap. Then the frozen
   list, logs, pins, late-freeze lists, path snapshot, precious list,
   the CHARSXP cache, the symbol table, printnames, sizes and triggers.
   The mapping is kept in `Core.image`.

After a load, the first collection is a major one (`next_major`).
Frozen and other immortal objects are kept by their flags and never
swept; a store into a frozen object goes through the barrier as before.
Ordinary objects are swept when unreachable. Their blocks stay in the
heap (image chunks are never returned) and are reused.

### Decisions and deviations

- **Process objects are adopted by name, not by address.** The issue
  asked for the symbol arena and shared constants in the image. They are
  in it, and an image loaded into a pristine process keeps them where
  they are, with their ids. A process that already has symbols (a test
  binary, a second load) keeps its own. The image's words are translated
  to them, and `LoadReport` says what happened (`symbols_existing`,
  `ids_changed`). Ids survive only into a pristine arena. Stage 2 loads
  into a pristine process, so this is the path it takes.
- **Block metadata is patched at load.** Block headers carry the heap's
  `remembered` pointer and the chunk base, and large chunks their
  `REMEMBERED` word. These words are per-process, so the loader writes
  them for each block (one word or two a block). They are not in the
  bitmap.
- **Ordinary objects load unmarked, with BARRIER cleared, and the first
  collection is major.** The issue said "restored as old-generation
  objects". Settled and measured in "Generation on load" below: young,
  and the first collection full, which leaves the survivors old.
  SEEN_BY_C, refcount and the other header bits are kept as written (the
  digest checks them).
- **Weak references are refused.** None of them can be written: a weak
  key's death and its finalizer belong to the session. The boot heap has
  none after the freeze (to confirm in stage 2: `Refusal::WeakReference`
  names it).
- **Frozen list order.** The frozen list is written as a granule
  bitmap, so after a load it is in address order, not freeze order.
  Nothing depends on the order (`Core::frozen` is only walked).
- **The body is not checksummed** (see above). A damaged body is a
  damaged heap, like a damaged `base.rdb`.
- **Large objects are copied with their whole chunk.** Their tail
  slack is in the file.
- **Symbol words.** A symbol's ATTRIB, value and internal words may
  name heap objects or shared constants. A word that names another
  symbol is a miss at load ("a symbol's copy is not its table row"): the
  writer has written none so far, and a symbol cycle would need a second
  pass over the adoption. When the process already has a symbol of that
  name, it keeps its own symbol and words, and the image copy's words
  are not used. Only into a pristine process (stage 2's case) are the
  image's symbol values guaranteed to arrive.
- **Untraced words holding heap addresses.** The bitmap holds the
  words the heap's tracer names, plus symbol and shared words. A field
  that holds a heap address but is not traced would not be relocated.
  None is known in `robigo-heap`. Stage 2 must audit `robigo-rtcore`'s
  and `robigo-rt`'s object kinds (environments' hash tables, byte code
  constant pools, closures' JIT state) before the first real image.
- **Refusals.** The writer walks the graph first and writes nothing on
  a refusal. It names the first object kind it cannot persist:
  external pointers outside the binary, external data, weak references,
  package ALTREP classes, code objects with weak cache words, objects of
  another heap. A heap that is collecting, has the mover on, or has a
  freeze or thaw pending is also refused.
- **No `MAP_POPULATE`.** The fixed path touches only the pages it
  reads (block headers, symbols, names). A relocated load writes every
  page that holds a pointer, which copies it on write.

### On 64-bit words and WebAssembly (rebased onto #1231)

#1231 (docs/ledger/g5/2026-12-09-heap.md) made robigo-heap build for
`wasm32-wasip1` and set D1: every pointer and length field is a 64-bit
word on every target. Rebased onto it, the image code follows D1 and
builds there:

- **One format on every target.** Every word an image holds is a
  little-endian `u64`, and the body is the heap's own bytes, whose layout
  D1 makes the same on all targets (`Block` gets its `_hi` pads on
  32-bit, lengths are `i64`). `layout_version` hashes the same numbers
  on both. An image still never crosses targets, because the build id
  differs (`Miss::Build`).
- **Pointer words are stored whole.** The loader's `put_word` now stores
  through `put_ptr_word`, so on 32-bit it writes the address with a zero
  high half. Before this it stored a `*mut u8`, which is 4 bytes there.
  On 64-bit it is the same single pointer store. A value that is no
  address of the target (only a damaged body has one, on 32-bit) is
  stored as its bits. `shared::adopt`'s `REMEMBERED` word also goes
  through `put_ptr_word`. Every `Sexp(p)` is now `Sexp::of(p)`. The
  writer's block headers set the `_hi` pads, and its range check is done
  in `u64`.
- **The OS calls are in `os.rs`.** `map_file` (the two `mmap`s), `unmap`
  and `object_base` (`dladdr`) have moved there from `image/map.rs`.
  The first two are native only. `object_base` returns `None` on wasm
  and under Miri, as before under Miri. So does `temp_tag`, which names
  `publish`'s temporary file: the pid natively, the wall clock's
  nanoseconds on WASI, where `std::process::id` panics.
- **WebAssembly loads no image file.** `image::load` is
  `Miss::NoMappedImages` there ("this target (WebAssembly) has no
  mapped heap images"); WASI has no `mmap`. Writing works. So does
  `load_bytes`, the in-memory seam, which always relocates. `publish`
  writes the file without mode 0600, because WASI has no permission
  bits. An external pointer is always refused on wasm: a function's
  "address" there is a table index in no binary. `DEFAULT_BASE`/`SPAN`
  are `0x8000_0000` / 1 GiB on 32-bit, a range a 32-bit word can name.
- `tests/image.rs` (mapped files at fixed 47-bit addresses, a child
  process) and the `heap_image` example are native-only. On wasm the
  example says why and exits 2.

wasm32-wasip1 on one Colab VM (8 vCPUs, high-RAM; rustc 1.100.0,
wasmtime 51.0.1), main ac50d68fa and this branch, same commands:

```
cargo clippy --locked -p robigo-heap --target wasm32-wasip1 --all-targets [--features test-support] -- -D warnings
cargo test --locked -p robigo-heap --features test-support --target wasm32-wasip1 --no-run
wasmtime run BIN --exact TEST --test-threads=1      # each listed test in its own process
```

| | main | this branch |
|---|---|---|
| clippy, without and with `test-support` | clean | clean |
| lib | 76 of 94 | 83 of 101 |
| `tests/heap.rs` | 78 of 87 | 78 of 87 |
| trace, hold_env | 4/4, 1/1 | 4/4, 1/1 |
| freeze_check_env, symbol_rule | 0/1, 0/1 | 0/1, 0/1 |
| `tests/image.rs` | — | 0 (native-only) |

Every test that passes on main passes on the branch. The branch's 7
more are the image tests that need no mapping: the 3 `gc::image` tests
(write, then `load_bytes`: round trip, damage, refusals), 3
`image::format` tests and `image::tests::a_file_load_is_a_miss_on_webassembly`.
The failures are the same set on both trees: threads, panics that
abort under wasm, and the C-segment test (#1231's list). On this VM
main's counts are below #1231's 79/94 and 84/87. Those were counted on
another machine, so this table compares the two trees on one machine
only.

### Gate results

All runs on a Colab CPU VM (2 vCPUs, the standard shape) unless noted.

**1. A round trip gives the same graph.** `GraphDigest` numbers every
object reached from the roots in breadth-first order and hashes each
object's type, flags (BARRIER masked), gp, refcount, extra word, length,
payload bytes, and its traced fields as numbers. It also covers a
CHARSXP's bytes, hash and cache membership, and a symbol's name, words
and printname. Equal digests mean equal graphs up to addresses.

- `cargo test -p robigo-heap --profile quick --lib`: 99 passed. These
  include `gc::image::tests::a_relocated_load_from_memory_is_the_same_graph`,
  which also checks CHARSXP cache identity (`mk_char` of a written
  string returns the image's) and one symbol per name.
- `cargo test -p robigo-rtcore --profile quick --lib -- image_tests`:
  `an_isolate_after_the_freeze_round_trips_through_an_image` passes. An
  isolate defines 50 environments and strings in base, runs
  `freeze_boot_heap` and two collections, then writes, loads, and
  compares digests, before and after 3 more collections. The image is
  720,896 bytes, with 356 objects, 91 symbols and 253 frozen.

**2. A relocated load equals a fixed load, and the GC runs over both.**
`cargo test -p robigo-heap --profile quick --test image`: 5 passed.

- `a_load_at_the_link_address_and_a_relocated_one_are_the_written_graph`:
  one image is loaded at its link address and, with that range occupied,
  relocated. Both digests equal the writer's. Then each heap runs 12
  rounds of churn under `gc_torture` (allocation, stores into frozen and
  ordinary objects, full collections), and its digest is checked after
  each round.
- `a_loaded_heap_frees_its_unreachable_ordinary_objects_and_keeps_its_frozen_ones`:
  - an unreachable ordinary CPLXSXP: census 1 → 0 after a full collection;
  - frozen objects: all still there;
  - a store into a frozen vector logged before the write: survives;
  - a new store into a frozen vector after the load: survives.
- `a_damaged_or_foreign_image_is_a_miss`: another build, key or layout,
  a cut file, and damaged tables are misses with reasons.
- `the_mover_refuses_a_loaded_heap`: `set_gc_move` on a loaded heap
  panics with "the moving collector cannot run on a heap loaded from an
  image". A load with the mover on is `Miss::Mover`.
- `a_fresh_process_loads_at_the_link_address_without_relocating`: a
  child process (a re-exec of the test) loads before making any symbol.
  The result is `fixed: true`, `shared_adopted: true`,
  `symbols_existing: 0` and `words_rewritten: 0`, and the digest
  matches.

**3. Damaged input is a miss.**
`python3 scripts/heap-image-mutate.py --runs 300 --rehash-runs 150 --seed 1`
(rt-ci's step):

```
heap-image-mutate: seed 1: forged accepted 80, forged miss 70, miss 300
  miss   173  the header or tables do not match their checksum
  miss    84  the image's length is not its header's
  miss    18  another build
  miss    12  the header is damaged
  miss     5  not a heap image
  miss     4  format version 1, not 1
  miss     3  another heap layout
  miss     1  format version 131073, not 1
```

All 300 damaged images were misses: flipped bits and bytes in the
header and tables, cuts, and appended bytes. The rehash mode re-seals
damaged tables with the key, as a forger who has the key could. Each of
those 150 is either a miss from the table checks or accepted by
`check_bytes` (80: damage to words that the checks cannot judge, such as
a size word). None panicked or crashed. "format version 1, not 1" was a
damaged header-length field reported as a format miss. It is now
`Miss::Header("the header's length")`. `scripts/test-heap-image-mutate.py`
(3 tests) runs in the lint job.

**4. Load cost.** See "Measurements".

**After the rebase onto #1231** (one Colab VM, 8 vCPUs, high-RAM):
`cargo test --locked --profile quick -p robigo-heap --features test-support`
passes all 234 tests (lib 99, heap 112, image 5, others 18). With
`ROBIGO_GC_MOVE=1`, `--test image` passes 5 (each returns early, as
the writer refuses the mover), and the lib's image tests pass too.
`cargo test --profile quick -p robigo-rtcore image` passes. Miri, CI's
filter plus `image::`, passes 52. The mutation run (seed 1) gives 300
misses and 150 forged (80 accepted, 70 missed). `scripts/lint-job.sh`
(under `setsid env --default-signal=INT,HUP`, `LANG=C.UTF-8`): "all 13
checks passed".

**5. No regression.**

- `cargo test -p robigo-heap -p robigo-heap-derive -p robigo-rtcore --profile quick`:
  all pass except 3 `robigo-rtcore` `fork_tests`, which hang
  (`a_conversion_during_another_isolates_session_is_in_the_process_zone`,
  `a_tz_write_during_another_isolates_session_waits_for_its_reset`,
  `two_isolates_converting_in_two_zones_at_once_each_keep_theirs`: "no
  end in 120 s"). They hang the same way on the base commit
  (a1652ca9b) on the same VM, so they are this VM's, not this change's.
- The freeze and GC tests are part of the 99 lib tests above.
- Miri (nightly-2026-11-02), CI's filter plus `image::`:
  `cargo miri test --locked -p robigo-heap --lib -- 'layout::' 'heap::bitmap_tests' 'heap::medium_tests' 'arena::' 'gc::freeze' 'image::'`:
  52 passed, including the 4 image tests. Miri found two bugs, both
  fixed:
  - the writer copied each slot's padding, which the heap never
    initializes; it now copies a vector's defined bytes and zeros the
    rest, so an image's bytes depend only on the graph;
  - the loader wrote relocated words as integers, which have no
    provenance when read as pointers; they are now stored as pointers
    with the exposed provenance (`put_word`), which compiles to the same
    store.
- `python3 scripts/check-sexp-safety.py`: passes.
- `scripts/rt-startup.py --robigo-rt BIN --checkout DIR --trees --starts rdb-jit,rdb-nojit`.
  Release `robigo-rt` of the base commit (a1652ca9b) and of this branch,
  on the same VM, with no image in use. Instructions are the mean over
  the 15 layout shifts:

  | start | base | this branch | change |
  |-------|-----:|------------:|-------:|
  | rdb-jit | 66,334,267 | 66,341,050 | +0.010% |
  | rdb-nojit | 40,533,215 | 40,550,684 | +0.043% |

  Both are within 0.5%. The malloc peak moves by 37 and 39 bytes.
- `scripts/lint-job.sh` (rustc 1.100.0, run under `setsid` with default
  signals): "lint-job: all 13 checks passed".

### Measurements

callgrind instruction counts of `image::load` alone
(`--toggle-collect='*timed_load*'`; the function is now
`heap_image::native::timed_load`), release build, one Colab VM,
`crates/robigo-heap/examples/heap_image.rs`:

```
heap_image write IMG                 # the synthetic heap, below
heap_image load IMG                  # fixed: at the link address
heap_image load IMG --occupy         # relocated: the range taken first
```

The synthetic heap stands in for the default start's boot heap (276,320
objects, 15.9 MB; docs/ledger/g6/2026-12-09-namespace-snapshot-measurements.md).
It has 276,318 objects in R's boot mix: 62% call and pairlist nodes, 18%
distinct strings, 12% short numeric vectors, 8% short string and generic
vectors. One vector reaches them all, and everything is frozen. It also
has 6,907 symbols and 65 ordinary objects.

| | |
|---|---|
| objects (frozen / immortal / ordinary) | 276,319 / 283,226 / 65 |
| symbols | 6,907 |
| pointer words (bitmap) | 1,265,752 |
| body / file | 19,791,872 / 21,757,952 bytes |

| load | instructions | per pointer word |
|------|-------------:|-----------------:|
| fixed (`words_rewritten: 0`) | 24,047,074 | — |
| relocated (`words_rewritten: 1,265,752`) | 41,176,912 | 32.5 overall; 13.5 for the relocation alone |
| snapload, relocating (the design's prototype) | 22.4M | 24.4 |

The relocation loop costs **13.5 instructions per pointer word**:
(41,176,912 − 24,047,074) / 1,265,752. That is below snapload's 24.4.
These are the numbers of the rebased code. Before the rebase they were
24,044,969 and 41,141,492, so they moved by +0.01% (fixed) and +0.09%
(relocated). The digest and the report are unchanged.
The whole relocated load is 32.5 a word, above snapload's, because our
fixed part is larger. snapload's fixed path was 3–15k instructions; ours
is 24.0M. The body here is also 25% larger than the target's 15.9 MB:
the synthetic strings are longer than base's average.

Where the fixed load's 24.0M go (inclusive):

| part | instructions |
|------|-------------:|
| `install`, self: block header checks, the frozen list decoded from its bitmap (276k pushes), the heap's lists | 8.3M |
| `Tables::parse`, of which `check_lists` (every CHARSXP cache slot and list entry classified) is 3.4M | 5.1M |
| the keyed checksum over header and tables | 2.9M |
| `arena::adopt` (6,907 symbols: id check, symbol table inserts) | 2.9M |
| `Vec<Sexp>` building for the lists and the CHARSXP table | 3.1M |

These costs scale with objects, not pointers. The fix is a format change:
keep the frozen list, the CHARSXP cache and the symbol table in the body
as the heap's own structures, read in place. Then a fixed load is header,
tables of a few hundred words, and block-header patching. That is
follow-up work (below). Two changes during this work:

- the relocation fast path (+delta for all words when every process
  object stayed where the image put it, a loop of its own): relocated
  load 150.0M → 37.7M on the first synthetic heap (118 → 30 per word);
- the frozen list as a granule bitmap instead of an address list:
  fixed load 37.6M → 17.9M on the same heap.

### Review fixes (macOS, forged ids, test guards, 32-bit)

A review of PR #1233 found five defects; each is fixed.

- **macOS did not compile.** `os::map_file` and the tests' `occupy()`
  used `MAP_FIXED_NOREPLACE`, which only Linux and Android have, and
  robigo-heap is built for `aarch64-apple-darwin` and
  `x86_64-apple-darwin` (nightly.yml, platforms.yml). `map_file` now asks
  for the link address with `MAP_FIXED_NOREPLACE` on Linux and Android.
  Elsewhere it passes the address as a hint without `MAP_FIXED`, which
  the kernel follows when the range is free. A mapping that lands
  anywhere else is kept if it is 64 KiB-aligned (a relocated load). If
  it is not aligned, it is unmapped and the aligned reservation is used,
  as before. No call replaces a mapping that is not the loader's own:
  the only `MAP_FIXED` is over the loader's own `PROT_NONE` reservation.
  `occupy()` (the test and the example) does the same: `NOREPLACE` on
  Linux, a hint elsewhere, and an assert that the range is at the
  address. The other calls compile against macOS's libc: `off_t` (now
  `off_t::try_from`, `EOVERFLOW` rather than a silent cut on a 32-bit
  `off_t`), `MAP_ANONYMOUS`, `MAP_NORESERVE`, `dladdr`/`Dl_info`
  (`object_base`).
- **Page size.** The body's file offset, its length, the link address
  and every unmapped part (`Mapping::keep`) are multiples of a block,
  64 KiB. Apple silicon's 16 KiB pages and 4 KiB pages divide that, so
  those loads work as on Linux. A system whose page is larger than 64 KiB
  (or does not divide it) is now `Miss::PageSize(n)` ("this system's
  page size (N bytes) does not divide the image's 65536-byte blocks").
  Before the change, mmap's `EINVAL` would come back as `Miss::Map`.
  `os::page_size()` is `sysconf(_SC_PAGESIZE)`, read at each mapped load.
- **The first errno.** When both attempts fail, `map_file` returns the
  first attempt's error unless that error only said "the range is taken"
  (`EEXIST`, or a hint not followed). The second attempt's error is then
  the reason. A file that cannot be mapped at all is reported by its own
  errno.
- **Symbol id `u32::MAX`.** A forged table with that id passed
  `Tables::parse` and reached `arena::adopt`'s `checked_add(1).expect`,
  a panic. It is now `Miss::Table("a symbol id with no id after it")` in
  `parse`. `adopt` also keeps image ids only when every id is below
  `u32::MAX`, so a caller that skipped the tables' checks cannot reach the
  panic either. The new unit test `forged_symbol_ids_are_misses` re-seals
  the first symbol's id word as `u32::MAX` and as `2^32`, and checks that
  both `check_bytes` and `load_bytes` return the right `Miss::Table`.
  Writing the test found an error in this ledger: the shared-offsets
  table has 5 words (`shared::OFFSETS`), not 7 (the table above is
  corrected).
- **Test guards.** What each configuration does now:

  | configuration | `tests/image.rs` (5) | rtcore `image_tests` (1) |
  |---|---|---|
  | default, `ROBIGO_GC_FREEZE=1` | runs | runs |
  | `ROBIGO_GC_MOVE` (any mode) | returns at once: a mover's heap is never written (`Refusal::Mover`) and a load is `Miss::Mover` | the same; the old guard (`set_freeze_enabled(true); if !freeze_enabled()`) never fired, so the test failed at `write_image` |
  | `ROBIGO_GC_FREEZE=0` | the freeze is switched on for the writer (`set_freeze_enabled`, the tests' switch, before any boundary), so the heap is written as a default start's would be. Each load is then asserted to be `Miss::FreezeOff`, and the test ends there. `a_damaged_or_foreign_image_is_a_miss` runs whole: its misses come before the preflight. | the same: written with the freeze on, the load asserted `Miss::FreezeOff` |

  Before, `build()` asserted "froze 0" under `ROBIGO_GC_FREEZE=0`. Run
  on one Colab VM (8 vCPUs, high-RAM), with `cargo test --locked
  --profile quick -p robigo-heap --features test-support` and `cargo test
  --locked --profile quick -p robigo-rtcore image`, under default,
  `ROBIGO_GC_MOVE=1`, `ROBIGO_GC_FREEZE=0`, and the env of each of
  scripts/rt-ci.py's crate-test steps: gctorture (`ROBIGO_GCTORTURE=1
  ROBIGO_GC_STATS=check ROBIGO_GC_FREEZE=1 ROBIGO_GC_FREEZE_CHECK=1
  ROBIGO_TORTURE_AFTER_START=1`), the mover (`ROBIGO_GCTORTURE=1
  ROBIGO_GC_MOVE=1 ROBIGO_GC_FREEZE=0 ROBIGO_TORTURE_AFTER_START=1`),
  `ROBIGO_MATERIALIZE=1`, `ROBIGO_NO_INPLACE=1`,
  `ROBIGO_FRAME_QUARANTINE=1` and `ROBIGO_GC_PIN_REPORT` (each with
  `ROBIGO_RT_HOME_DB=1`). Every one of the 9 passes 236 tests, 0 failed
  (robigo-heap 235: the 234 above and the new unit test; rtcore 1). The
  pin report has no line.
- **32-bit.** `tests/image.rs` is now `#![cfg(all(not(target_family =
  "wasm"), target_pointer_width = "64"))]`: its ranges are fixed
  addresses above 32 bits. The `heap_image` example (built by `cargo
  test`) says so and exits 2 on a 32-bit native target. The rtcore test
  now takes `Spec::new` (the default range, which 32-bit targets have
  too; a load from memory relocates anyway). Today no 32-bit target
  builds these test crates natively. On main, robigo-heap has no i686
  port (`gc.rs`'s `spill_callee_saved` and `unwind/c.rs`'s `JMPBUF_SIZE`
  name only x86-64 and arm64; `cargo check --target
  i686-unknown-linux-gnu` fails there, with or without this branch).
  robigo-rtcore does not build for wasm32 (its build script needs a
  wasm C compiler). The 32-bit target that builds is wasm32-wasip1
  (below).

Proof, all on the final code, on one Colab VM (8 vCPUs, high-RAM; rustc
1.100.0):

- macOS: `cargo check --locked -p robigo-heap --all-targets --features
  test-support --target aarch64-apple-darwin` and `--target
  x86_64-apple-darwin`, and `cargo clippy ... -- -D warnings` for both,
  with and without `test-support`: all clean. (On Linux there is no
  darwin C compiler for build.rs's `shim.c`, so `CC_<target>` was a stub
  that writes an empty object. A check does not link, and the Rust code
  is checked whole.)
- wasm32-wasip1, the ledger's commands, this branch before the fixes
  (2e4601d9c) and after, same VM: clippy without and with
  `test-support` is clean. The lib passes 86 of 101 before and 87 of 102
  after; the new test passes, and the 15 failures are the same tests.
  `tests/heap.rs` passes 84 of 87 on both, trace 4/4, hold_env 1/1,
  freeze_check_env and symbol_rule 0/1, `tests/image.rs` 0 (native-only).
  The failures are the same set as before. This VM passes more than the
  earlier table's VM (lib 83, heap 78), so only the two trees on one VM
  are compared.
- Miri, CI's two steps, from a cold target directory: `cargo
  +nightly-2026-11-02 miri test --locked -p robigo-rtcore` took 885 s
  (with the sysroot build). The heap step (`... -p robigo-heap --lib --
  'layout::' 'heap::bitmap_tests' 'heap::medium_tests' 'arena::'
  'gc::freeze' 'image::'`, 53 passed, the new test included) took 691 s.
  Together that is 1,576 s, 26.3 minutes. The job's 14 minutes before
  the image tests were measured on GitHub's runner, and this VM's rt-core
  step alone took 14.75 minutes, so this VM is not faster than the
  runner. The job's `timeout-minutes: 40` stays: that is the measured 26
  minutes and half again. The comment in ci.yml gives the numbers.
- `python3 scripts/heap-image-mutate.py --runs 300 --rehash-runs 150
  --seed 1`: the same as above. 300 misses; 150 forged, 80 accepted and
  70 missed. The 16 "the header is damaged" are the earlier 12 plus the
  4 header-length misses, now `Miss::Header`.
- `scripts/lint-job.sh` (`setsid env --default-signal=INT,HUP`,
  `LANG=C.UTF-8`, idle VM): "lint-job: all 13 checks passed".
- Load cost (callgrind, as in "Measurements", one run each): fixed
  24,042,876 instructions (before 24,047,074, −0.02%); relocated
  41,172,744 (before 41,176,912, −0.01%). The report and digest are
  unchanged: `words_rewritten` 0 and 1,265,752.
- The macOS runner: see the PR (platforms.yml, dispatched after the push
  with `packages=robigo-heap`).

### Rebased onto main 205a759d0, and #1220's review items (2026-12-18)

The branch was 51 commits behind main. The rebase had one textual
conflict (`docs/verification.md`'s lint-job list: main's new suites and
this branch's `test-heap-image-mutate`, both kept). The heap changes on
main since (#1290's `AltrepStorage`, #1289's immortal headers and
per-heap logical scalars, #1274/#1301's OsPal, immutable `Code` blobs
and VA48 assert, #1256/#1302's aarch64 and software long double, #1300's
`NumericPolicy`) merged without a conflict in the code; the five review
items on #1220 are below.

- **The shared objects' table is derived, not copied.** main kept
  `shared::OBJECTS = 5` (logical scalars stay per heap). `shared.rs` now
  has one list, `OBJECT_KINDS` (each object's type and length), and
  derives from it `OFFSETS`, `SEGMENT`, `POINTER_WORDS` (the words a
  load relocates: R_NilValue's node words, a symbol's but its id word, a
  string's none) and `counts()`. `make` places each object at its
  `OFFSETS` entry and checks type and offset against the list. The image
  takes `POINTER_WORDS` and the `BLANK_STRING` index from there; its own
  copy of the table is gone. The layout version hashes each object's
  offset, type and length, so a change to the list is `Miss::Layout`.
- **`AltrepStorage` in the layout key.** The layout version now hashes the
  storage bits' shift and mask, `OWN_ALTREP`, each `AltrepStorage`
  variant's bits, `is_non_allocating` and what `decode` makes of them
  with and without `flags::ALTREP`, and the compact sequence's info
  offsets. (The `TABLE` it already hashed has the masks; the decoding did
  not count.) The writer still refuses an ALTREP instance whose class is
  not robigo's own (`OWN_ALTREP` clear), whatever its storage bits.
- **Header keys for the ABI and the numeric policy.** Two header words,
  each a typed miss:
  - offset 112, the ABI version (`format::abi_version`): byte order, word
    size, `c_char` signedness, and `sym_hash` and `hash_bytes` of a probe
    with bytes past ASCII. On main `sym_hash` reads every byte as signed
    on every target (aarch64 Linux included), so signedness does not
    change it today; the probe catches a build where it would, and the
    signedness word catches the C side. `Miss::Abi`.
  - offset 120, the numeric policy the heap was made under, from
    `Spec::numeric` (`Spec::new` takes it; stage 2 passes
    `Cx::numeric_policy`). Compiled code folds `sum`/`prod` of constants
    under it, so a fast-mode image in an exact session is
    `Miss::NumericPolicy { image, this }`. robigo-heap depends on
    robigo-numerics on every target now (it already did on wasm), which
    the crate diagram has as below the heap.
  The format version is 2.
- **Generation on load.** See the next section: young, first collection
  full, kept, and pinned by a test.
- **`R_hashtab`'s epoch stamp.** The C API's hash tables keep the move
  epoch they hashed under in their external pointer's address word, as
  an odd integer, and rehash when it differs from `Cx::gc_move_epoch`.
  The writer refused that word as an external pointer outside the binary.
  Now the stamp is a format-level object:
  - `extra::extptr::EPOCH_TAG` (bit 0 of an EXTPTRSXP's extra word, in
    `TABLE` for C) says the address word is a tag. `Sexp::set_extptr_epoch`
    writes `(epoch << 1) | 1` and sets it; `Sexp::extptr_epoch` reads it
    back. `Sexp::set_extptr_addr`, and the C API's `R_SetExternalPtrAddr`
    and `R_ClearExternalPtr`, clear it. robigo-rtapi's `hashtab.rs` uses
    the two calls instead of its own encoding.
  - The writer keeps a tagged word as it is (not a binary word, not in
    the bitmap). An untagged odd address outside the binary is still
    `Refusal::ExternalPointer`, as is a tag bit over an even word.
  - The epoch is the heap's: `Core::move_epoch` is the moving
    collections plus a base. The image stores the writer's epoch (the
    heap state's 16th word), and a load sets the new heap's to one past
    it, at every load, not only a relocated one: the writer lays every
    object out anew in the image's range, so even at the link address no
    object is where it was when the writer's table hashed it.
    `Cx::gc_move_epoch` reads `Core::move_epoch`.
  - Tests: `gc::image::tests::an_epoch_tag_is_written_as_it_is_and_a_load_starts_a_new_epoch`
    (Miri's filter includes it), and the rtcore round trip, which binds a
    stamped external pointer in the global environment and checks the
    tag after the load and the new epoch.
- **OpenCodeReview's last two findings** (on `image_tests.rs`): the rtcore
  test now asserts `Refusal::Mover` under `ROBIGO_GC_MOVE` instead of
  returning, and its `unsafe` blocks are one call each.

### Generation on load

#1220 says the image's ordinary objects are restored as old-generation
objects; the loader restores them young (unmarked, `BARRIER` clear) and
the first collection is full. Kept, for these reasons:

- **The first collection of any `Core` is full** (`stats.collections ==
  0`), so loading them old saves nothing unless the loader also fakes a
  collection history (sticky mark bits in every ordinary block, the
  large chunks' epochs, `has_sticky_marks`) and lets the first
  collection be minor.
- **Old would need more state than marks.** A minor collection is sound
  only if every old object that may point at a young one is found: armed
  barriers, and the `SEEN_BY_C` pointer vectors C may write without one
  (`Core.unprotected_old`, which every minor rescans), and the large
  chunks' ages (`old_dirty`). An old-on-load
  heap must rebuild those from the image; a miss there frees live
  objects. Young-on-load has no such list to get right: the full
  collection builds it, as for any heap.
- **What the first full collection costs** (below): one trace of the
  image's ordinary objects, once.

**Measured (2026-12-19).** `heap_image write IMG --ordinary M` writes
the synthetic heap (276,319 frozen objects, as above) with M ordinary
ones; `heap_image load IMG --collect` then runs two collections that the
same allocation makes due (4 KiB vectors until one is), served at a
safepoint, in `first_collection` and `second_collection`. Callgrind
instructions with `--toggle-collect` on each, release build:

| M (ordinary objects) | first (major) | second (minor) | first - second |
|---:|---:|---:|---:|
| 64 | 2,874,256 | 1,558,267 | 1,315,989 |
| 10,000 | 4,138,951 | 1,522,095 | 2,616,856 |
| 100,000 | 14,497,609 | 1,193,723 | 13,303,886 |

Both kinds are as the test pins: (1, 0), then (1, 1). The first costs
about 1.3M instructions more than a minor collection at any size (a
major's fixed work: every block's sweep and age reset), plus about 119
instructions per ordinary object (from 10k to 100k: 10.7M for 90k
objects), which is `Core::trace` and `promote_obj_barrier` arming the
survivors (the top functions of the 100k run). That is once per process.
A start image's ordinary part is what the freeze leaves out, so it is
small; against that, old-on-load would have to rebuild the minor
collector's lists from the image correctly.

`a_loaded_heaps_first_collection_is_full_and_leaves_its_ordinary_survivors_old`
(tests/image.rs) pins it: after a load the ordinary objects are not
`IMMORTAL` and their barrier is not armed; the first collection a
safepoint serves is major (1, 0), frees an unreachable ordinary object
and arms the survivors' barrier; a store of a young object into one of
them is logged; and the next due collection is minor (1, 1) and keeps
that young object. (The minor half is skipped where every collection is
full: `ROBIGO_GC_GEN=0`, or `ROBIGO_GC_FREEZE_CHECK`.)

On this VM (2 cores, rustc 1.100.0), after the rebase and these changes:

- `cargo test -p robigo-heap --profile quick --features test-support
  --lib image`: 9 passed (the 6 `gc::image` tests, 2 of them new, and the
  3 `image::format` tests). `--test image`: 6 passed, the new
  first-collection test among them.
- `cargo test -p robigo-rtcore --profile quick --lib image_tests`: the
  round trip passes (now with the stamped external pointer and the new
  epoch).
- `cargo clippy -p robigo-heap -p robigo-rtcore -p robigo-rtapi
  --all-targets --features robigo-heap/test-support -- -D warnings`:
  clean (robigo-rtapi's `api.c` compiled with the new `TABLE` entry).
- `python3 scripts/heap-image-mutate.py --runs 300 --rehash-runs 150
  --seed 1`: 300 of 300 damaged images are misses (162 checksum, 84
  length, 19 header, 18 build, 8 the new ABI word, 5 magic, 3 layout, 1
  format); 150 forged, 79 accepted by the table checks and 71 missed,
  none crashed or hung.
- `cargo fmt --check`, `scripts/test-heap-image-mutate.py`,
  `scripts/check-sexp-safety.py`, `scripts/test-rt-ci.py`,
  `scripts/check-address-keys.py`.
- Not run here (the VM's disk was at its limit while other builds ran):
  the rest of robigo-heap's suites (a run waited on the shared build lock
  past its time limit), Miri, the first-collection measurement and
  `scripts/lint-job.sh` as a whole. CI runs the suites, Miri and lint.
  (The measurement and lint-job ran in the next round, below.)

### Rebased onto main c9f1f67bb (#1304), and perf-rt's `capi-alloc-real1` (2026-12-19)

CI's perf-rt failed `capi-alloc-real1` on 4408a42 and a3b606a: 130,675.6
instructions per iteration against main's 128,457.0 (+1.73%, 1.507x GNU R
against a 1.5x bar), the same on every heap shift (130,482-130,681; main
128,443-128,460). Callgrind on this VM (QEMU AMD, glibc 2.41, valgrind
3.24, `ROBIGO_RT_BOOT=rdb`):

| binary | instructions per iteration |
|---|---:|
| CI's own a3b606a `dist/robigo-rt` (perf-rt-bins artifact) | 128,450 |
| CI's own main `dist/robigo-rt-main` (same artifact) | 128,445 |
| local release build of this branch on c9f1f67bb, median of the 5 shifts | 128,358 (128,353-128,405) |
| local release build of main c9f1f67bb, shift 0 | 128,445 |

The per-function diff of CI's two binaries (N = 50 against 2N, per
iteration) is +2.2 in `Heap::alloc_small` and +1.5 in `mk_char`, nothing
else: +4.6 instructions (+0.004%). The disassembly of
`robigo_rtapi_alloc_vector_quiet`, which the row's loop runs, is the same
in both apart from symbol numbers. Moving the trees' home by 13, 47 and
85 characters moves neither binary by more than 10 instructions here. The
2,218 extra instructions appear only on CI's runner (AMD EPYC 9V45).
Other PRs on the same runner move the row as much without touching
allocation: #1252 +1.60% (on c9f1f67bb), a00c4bc3a -0.73%, 12fb6575a
-1.09%.

**Root cause (found 2026-12-19, on 96c2f6697's CI binaries, which failed
the same way: 130,663.7 against 128,457.9).** The extra instructions are
not in this PR's code. They are glibc `malloc` startup work that does not
cancel in the row's N - 2N. `idiom-vs-r.py` wrote the loop's count as it
is (`1:50`, `1:100`, in `idiom-50.R` and `idiom-100.R`), so the N and 2N
runs parsed and allocated different bytes before the loop, from different
C library heaps. Where a `realloc` then grows in place in one run and
copies in the other, the copy lands in the difference. On the perf-rt
runner (AMD EPYC 9V45, ERMS/FSRM) glibc copies with `rep movsb`, which
callgrind counts by the byte, so that noise reaches about 2% of the row.
This VM's CPU has no ERMS, which is why the gap did not reproduce here:

| CI's 96c2f6697 binaries, `capi-alloc-real1`, instr/iteration | branch | main |
|---|---:|---:|
| this VM | 128,449 | 128,443 |
| CI's image (`oracle-4.6.2-49a8ee77bb6c46db`), CI's paths, valgrind 3.24.0-3, 5 shifts | 128,491 | 128,504 |
| this VM, `GLIBC_TUNABLES=glibc.cpu.hwcaps=Prefer_ERMS,Prefer_FSRM` | 129,433 | 127,893 |
| the same length of environment, no tunable (a control) | 128,442 | 128,453 |
| ERMS tunable, scripts of one length (#1308) | 129,211 | 129,210 |
| no tunable, scripts of one length (#1308) | 128,452 | 128,444 |

Under the ERMS tunable the gap (+1,540) sits in glibc's malloc internals
and in startup callers whose call counts are the same in N and 2N (0.00
per iteration): the regex compiler, `bc_encode`, `finish_grow`'s
`realloc`, the serializer. The robigo allocation path
(`robigo_rtapi_alloc_vector_quiet`) disassembles the same in both
binaries apart from `Core`'s field offsets (+0x28: `move_epoch_base` and
the image mapping), and all 1,000 allocations per iteration take its bump
path in both. The fix is the harness's: #1308 writes the count
zero-padded to one width (`1:000000050`) in the text and the file name,
so both runs allocate the same until the loop starts. GNU R's side of
this row moves by -0.006% with it (94,183 to 94,177, local 4.6.2), so
the 1.5x bar's ratio holds. #1307's `capi-scalar-logical` +0.78% is the
same effect.

The three OpenCodeReview findings on a3b606a are fixed: `adjust_count`
is clamped into `i32`, `set_extptr_epoch` documents its `usize::BITS - 1`
payload and debug-asserts it, and `image` is `Core`'s last field again.
Also from the earlier round: the extptr extra bits' free list leaves out
7 (`AST_SOURCE`), and the example's argument errors exit 2.

Verification after this rebase: `scripts/lint-job.sh` (all 18 checks,
the workspace clippy among them); `cargo test -p robigo-heap --profile
quick --features test-support` `--lib image` (9), `--test image` (6),
`--lib heapsize` (5); `cargo test -p robigo-rtcore --profile quick --lib
image_tests` (1); the first-collection measurement above.

### What is unproven

- **A real boot heap.** The measurements use the example's synthetic heap
  (below), not robigo-rt's frozen base. The rtcore test round-trips an
  isolate's heap after `freeze_boot_heap`, but that is a small isolate
  (356 objects), not a booted base. Stage 2's first real image is the
  first proof that nothing in a booted heap is refused or mis-relocated.
- **Untraced address words** (see the deviations): not audited outside
  `robigo-heap`.
- **Concurrent processes.** Two processes mapping one image share the
  file's pages until they write. Nothing tests that page sharing; it
  follows from `MAP_PRIVATE`.
- **Wall time and page faults.** callgrind counts instructions in user
  space. The fixed load's page faults (the body is touched only where the
  loader reads) and the relocated load's copy-on-write faults (every page
  that holds a pointer) are not in these numbers.
- **The checksum's strength.** It is a damage check, not a MAC; its key
  management is stage 2's.

### For stage 2 (#1221)

- **API.** `Spec::new(build_id, key, cx.numeric_policy())`, then `Core::write_image(roots,
  &spec)` → `image::publish(path, &bytes)`, and at a start
  `image::load(path, &spec)` → `Loaded { core, roots, report }`. A `Miss`
  is the reason to start without the image. Its `Display` is the
  message.
- **Load into a pristine process.** Load before anything makes a symbol
  or the shared constants. Then the image's symbols keep their ids and
  addresses, `shared_adopted` is true, and a fixed load rewrites nothing
  (`words_rewritten: 0`). The test
  `a_fresh_process_loads_at_the_link_address_without_relocating` shows
  this.
- **Address-keyed tables.** Every object of a loaded heap is at another
  address than in the writer's heap, even at the link address. An
  `R_hashtab` rehashes at its first use (its epoch tag no longer matches
  `Core::move_epoch`). Any other table keyed on object addresses
  (`scripts/check-address-keys.py`'s subjects in robigo-rtcore and
  robigo-rt) must either key on the move epoch the same way or be
  rebuilt at load: part of #1235's audit.
- **Roots are positional.** The writer takes a `Trace` root set and the
  loader returns the roots in trace order. Stage 2 must define the
  isolate's root order (globals, the base environment, the namespace
  registry, ...) and write it the same way every time.
- **Refusals to expect.** External pointers outside the binary (a
  connection, a DLL's info), external data, weak references, package
  ALTREP classes, code with weak caches. The isolate must drop or rebuild
  these before writing, or keep them out of the image's roots.
- **The build ID and key.** `Spec.build_id` should be the binary's build
  ID (the translation cache has one). `Spec.key` is a per-user secret in
  the cache directory.
- **The link range.** `DEFAULT_BASE` is `0x1e00_0000_0000` with a 4 GiB
  span. Stage 2 should take the range from the build, so that two builds
  do not fight for it.
- **The mover and `ROBIGO_GC_FREEZE=0`** are misses (`Miss::Mover`,
  `Miss::FreezeOff`), not errors.
- **Audit** the object kinds of `robigo-rtcore` and `robigo-rt` for words
  that hold heap addresses without being traced (see the deviations)
  before the first real image.
- **The fixed load's floor** (below) was dominated by per-object tables:
  the frozen list, the CHARSXP cache table, and the checksum over both.
  Resolved by #1234 (format version 3, below): fixed load is now 136k
  instructions at 276k objects.

### In-body tables and sub-1M fixed load (#1234, format version 3, 2026-12-19)

Format version 3 removes every O(N) table from the checksummed `tables`
section and keeps the heap's and arena's lookup tables directly inside the
mapped body, read in place with zero copy and zero extra branch on the hot
lookup paths (`crates/robigo-heap/src/image/buf.rs`):

- **`SexpSlice` and `SexpBuf`** (`image/buf.rs`) back `CharTable`,
  `SymTable`, `Core::printnames` and `Core::frozen`. On a normal heap they
  own `Box<[Sexp]>` / `Vec<Sexp>`. On a loaded heap they point straight
  into the image's mapping (`Mapping`), with `Deref<Target = [Sexp]>`
  compiling to the same pointer+length slice read as before. In-place
  mutations touch only the affected copy-on-write page; growth or rebuild
  allocates an owned buffer without unmapping the image.
- **Process prefix (`Kind::ArenaSymTab`, segment kind 4):** the process
  symbol arena's open-addressed `SymTable` lives at the end of the process
  prefix (`Shared`, `Symbols`, `Names`, `ArenaSymTab`), kept permanently
  via `Mapping::keep(process_end)` when adopted. Into a pristine process,
  `arena::adopt_pristine` adopts the mapped table and id watermark in O(1)
  without walking or hashing the 6,907 symbols.
- **Heap tables (`Kind::HeapTables`, segment kind 8):** `Core::chars`,
  `Core::syms`, `Core::printnames` (indexed by symbol id) and
  `Core::frozen` are packed sequentially in one block-aligned segment at
  the end of the body (unmapped when `Core` drops, after all table fields).
  `Core::new_for_image` avoids allocating and zeroing 64 KiB of throwaway
  tables before wiring them.
- **Trailing `reloc` section (`RELOC_OFF`, `RELOC_LEN`, `RELOC_SUM` in
  the header at offsets 128, 136, 144):** the pointer bitmap sits after
  the body with its own keyed checksum (`RELOC_SUM`). A fixed load into a
  pristine process never reads or checksums `reloc`. A relocated or
  non-pristine load reads and verifies `reloc` before mutating any process
  global, then relocates heap objects through the bitmap and the in-body
  tables in place (rebuilding `printnames` by final symbol id when a
  non-pristine arena changes symbol ids).
- **Compact checksummed `tables`:** now holds only segments, shared
  offsets, `(sym_count, sym_max_id)`, the 5 in-body table descriptors,
  binary-relative words, the 16 heap-state words, and the small root/log
  lists — **696 bytes** at 276k objects (down from ~1.9 MB).

**Measurements** (callgrind `--toggle-collect='*timed_load*'`, release
build of `crates/robigo-heap/examples/heap_image.rs`, same host,
valgrind 3.24.0, default synthetic heap of 283,323 objects / 276,319
frozen / 6,907 symbols):

| load | before (format v2, 6b6fc821f) | after (format v3) | speedup |
|---|---:|---:|---:|
| fixed (`words_rewritten: 0`) | 24,014,530 | **136,237** | **176.3×** |
| relocated (`words_rewritten: 1,265,912` / `1,265,752`) | 41,146,744 | **24,657,879** | **1.67×** (19.5 instr/word overall) |

Of the fixed load's 136,237 instructions, 93,826 (68.9%) are glibc's
`pthread_getattr_np` inside `Core::new_inner`, 12,213 (9.0%) are
`std::env::var` calls, and 10,539 (7.7%) are `Keys::of` (`layout_version`
and `abi_version`); the image load itself (header, checksum, table parse,
`mmap`, block-header checks and patching, and table wiring) is ~19.6k
instructions. Both fixed and relocated loads produce the exact same
`GraphDigest` as before (`hash: [8504127839755123550, 1885197260207914877]`).

**Mutation & regression checks:**
- `python3 scripts/test-heap-image-mutate.py`: 3/3 passed.
- `python3 scripts/heap-image-mutate.py --runs 300 --rehash-runs 150 --seed 1`:
  300/300 damaged images missed cleanly (152 checksum, 109 length, 22
  header, 9 build, 4 ABI, 2 layout, 2 format); 150/150 forged images
  handled cleanly (111 missed by table checks, 39 accepted, 0 crashes/hangs).
- `cargo test -p robigo-heap --profile quick --features test-support` (all
  unit and integration tests, plus `ROBIGO_GC_FREEZE=0` and
  `ROBIGO_GC_MOVE=1` for `--test image`) and
  `cargo test -p robigo-rtcore --profile quick --lib image_tests` (default,
  `ROBIGO_GC_FREEZE=0`, `ROBIGO_GC_MOVE=1`): all passed.
- `cargo clippy --locked -p robigo-heap --target wasm32-wasip1 --all-targets --features test-support -- -D warnings`: clean.
- `scripts/lint-job.sh`: all checks passed.
