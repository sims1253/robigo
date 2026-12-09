# 2026-12-08: the `jit` feature, and wasm32's reach (G5 track W, PR W1)

robigo-rt depended on Cranelift unconditionally, so nothing built for
`wasm32`. This PR makes the Tier 1 native JIT robigo-rt's `jit` cargo
feature (default on) and puts the VM's every use of it behind one trait.
Before it, the reach report below measured what else stands between main
and a wasm32-wasip1 build; it sets the order of the W PRs.

## W1: the `jit` feature

- `native_jit::Tier` (`crates/robigo-rt/src/native_jit/mod.rs`): the six
  entries the runtime makes into the native tier (`on_backjmp`,
  `may_be_native`, `try_call`, `try_apply`, `apply_batch`, `stats`) and its
  hotness state type. `engine::Cranelift` implements it with the existing
  code (each entry `#[inline(always)]` over the function it called before,
  which keeps its own attributes); `off::Off` declines every entry. `Active`
  is one of the two; `mod.rs` is the only file that names the feature.
- Moved, not changed: the lapply/vapply native path (`apply.rs` →
  `native_jit/apply.rs`, 538 lines) and the two plan decoders only the loop
  compiler uses (`bcassign.rs` → `native_jit/loops.rs`), so the build
  without the feature has no dead code and no `cfg` outside `mod.rs`.
- Without the feature, `Config::for_build` turns the tiers off whatever
  `ROBIGO_JIT` says (its values and `ROBIGO_JIT_OPT`'s tokens are still
  checked, `report` still prints, with zeros): the runtime is today's
  `ROBIGO_JIT=0`. GNU R has no native tier, so no R-visible control changes
  (`enableJIT` and the byte-code compiler are the VM's, untouched).
- robigo-rtapi and robigo-cli depend on robigo-rt with
  `default-features = false` and forward `jit` (default on).
  `cargo tree -p robigo-rtapi --no-default-features`: 0 cranelift crates
  (22 with the default).
- rt-ci: the feature-builds shard ends with the build without the feature
  (`--no-default-features`), the database tree its binary writes, and the
  conformance on the same recordings (`NO_JIT`; after the retry-torture and
  poison-dead steps, so every step before runs a binary with the JIT).
  `scripts/test-rt-ci.py` pins the three steps.

### Measurements

| check | result |
|---|---|
| clippy, rt/rtapi/cli with tests, default and `--no-default-features` | clean |
| `scripts/test-rt-ci.py` | 91 tests OK (one new) |
| `tests/native_jit.rs` (quick) | 23 passed |
| conformance slices, default build (quick): tests/rt/apply, tests/rt/jit, tests/r/jit, tests/rt/bytecode, tests/r/apply | ok; FAILs only on unmarked cases |
| conformance, the whole suite, `--no-default-features` (quick) | ok: no marked case fails; 12 FAILs, all unmarked |
| callgrind, default release build (b36f0faa8, this PR's code) against main a1652ca9b, both built and measured on VM g5-1: `perf.py rt-bars` | 28 rows, every change within ±0.04% (largest: guard-dots, d0-paste0 -0.04%), 0 failures |
| the same: `perf.py rt-starts` | rdb-jit +0.04%, rdb-nojit +0.02%, rdb-nocache -0.01%, rdb-late-off +0.01%; 0 failures |

The VM's chroot is on overlayfs, where `scripts/rss.py` refuses to measure,
so rt-bars ran on a copy of `m1-bars.toml` without its `[[rss]]` tables:
instructions only (peak RSS is CI's perf-rt). `.text` 6,329,372 bytes
against main's 6,329,564: the moved functions are compiled with new symbol
paths, so the binary is not identical, but no row moves.

### The feature-builds shard's budget

On main the shard already took 36-38 minutes in six runs of 2026-12-07/08
and 49 in one, against a 28-minute budget (measured 23.32 on 2026-12-05):
its retry-torture conformance grew from 17.25 to 40.48 minutes (run
47724312340). Not this PR's doing, but its steps add about 5.6 minutes
(the build 3.44 and tree 1.69 as the retry-torture build's, the plain
conformance 0.45 as in `modes`), which would cross the 56-minute timeout.
By the rt-ci rule: 35 + 5.58 = 40.58 measured, budget 49, timeout 98; to
remeasure from this PR's CI run.

## The wasm32-wasip1 reach report (main a1652ca9b)

Method: `cargo check -p <crate> --target wasm32-wasip1` bottom up, rustc
1.100.0, wasi-sdk 34 as the C compiler (`CC_wasm32_wasip1`, its sysroot).
Where a crate failed, throwaway stubs (a local WIP branch, never filed) let
the check reach the next crate: robigo-heap was stubbed to type-check, so
robigo-rtcore's errors below are real compiler errors. robigo-rtcore was
not stubbed, so the crates above it are a source inventory (`rg`), not
compiler output; their compiler errors come once rtcore builds.

### Builds as is

| crate | result |
|---|---|
| robigo-syntax | builds |
| robigo-numerics | builds (software long double and the non-glibc `ldmath` path are already selected by `cfg` off x86_64) |
| robigo-text | builds |
| robigo-collate-data | builds |

### robigo-heap (22 errors, then 0 with stubs)

1. **C shim** (`shim.c`): `sigsetjmp`/`siglongjmp` trampolines for native
   entries (package C code) and `robigo_heap_scan_words`. WASI has no
   setjmp without the exception-handling proposal (`-mllvm
   -wasm-enable-sjlj`). The native entries exist only for package C code,
   which wasm32 cannot load: compile the shim's trampolines out with the C
   API (no `dlopen`), keep `scan_words` (portable C) or move it to Rust.
   `unwind.rs` `JmpBuf` has no wasm32 size.
2. **64-bit object layout** (`layout/defs.rs` `WORD = 8`, `GRANULE = 16`,
   header 16 bytes with an 8-byte `attrib` pointer; `heap.rs` `Block`
   offsets 40/44/48/56/64). Every pointer field is 4 bytes on wasm32, so
   the `HeaderView`/`Block` asserts fail. Decision needed (below, D1).
3. **Conservative scan** (`gc.rs` `spill_callee_saved`: x86_64/aarch64
   asm only). wasm32 cannot scan its stack (locals live in the engine);
   the council already decided wasm32 = strict mode (pin scan off,
   `ROBIGO_GC_STRICT=1` semantics), g3-council §2.4.
4. **`mprotect`** (`gc/mover.rs`, `ROBIGO_GC_MOVE` quarantine): debug
   facility, compile out on wasm32.
5. **`pthread_atfork`** (`fork.rs`): no fork on WASI; no-op.
6. **`getrusage`** (`gc.rs` `proc_times`, `gc.time`/`proc.time`): WASI
   has neither `getrusage` nor a real `times()`; GNU R's
   `R_getProcTime` (`sys-unix.c:247-259`) uses `getrusage` under
   `HAVE_GETRUSAGE`, else `times()`. Port the `times()` branch over
   wasi-libc's emulation (`CLOCK_PROCESS_CPUTIME_ID`).
7. **`dladdr`** (`gc/diag.rs`): diagnostics only, compile out.

### robigo-rtcore (58 errors)

- **48-bit slot locations** (`env/mod.rs` `Loc`: "needs a 64-bit usize: 48
  address bits and 16 index bits"): on wasm32 a `Loc` is 32 address +
  16 index bits, so `Loc` becomes a `u64` there (or address 32 + index
  in a second half). Same class: `ContextId` size asserts (`lib.rs`,
  `context.rs`, `== 8`).
- **Address-space reservation** (`sys.rs`: `mmap` `MAP_NORESERVE`,
  `mprotect` guard pages, `madvise`, `munmap`): the value stack and the
  symbol arena. Council decisions R11/R14/item 16: a fixed array on
  wasm32, symbol ids in the symbol itself, no guard page (stack overflow
  detection by explicit depth/size checks, which GNU R's own
  `R_CStackLimit` checks already are).
- **`dlopen`/`dlsym`** (`lapack.rs`, `icu.rs`): LAPACK and ICU are loaded
  at run time. wasm32: no LAPACK (`La_*` raise not-implemented, or a
  ported reference LAPACK later), ICU: robigo-collate-data's baked ICU4X
  data is already in Rust; the dlopen'd ICU path is replaced by it or
  raises.
- **glibc C library layer** (`clib.rs`: "for Linux with glibc (the
  environment writer relies on glibc's getenv)"; `std::os::unix`,
  `Permissions::mode`, `tm_gmtoff`/`tm_zone`, `LC_PAPER`/
  `LC_MEASUREMENT`): environment, locale, time zones, file modes. WASI:
  `std::os::wasi::ffi::OsStrExt` replaces the unix one; no file modes
  (`file.info()$mode`, `Sys.chmod`); time zones: wasi-libc has no tz
  database, so `Sys.timezone()`/`as.POSIXlt(tz=)` need R's own tzcode
  (GNU R ships `src/extra/tzone` for exactly this, `--with-internal-tzcode`)
  plus the zoneinfo files preopened; locale: only "C"/"C.UTF-8".
- **C shims** (`context.c`, `capi.c`): the C API's context records;
  compile out with the C API.

### robigo-rtbuiltins (inventory; `#![forbid(unsafe_code)]`, no libc)

`std::os::unix` in 5 files (`platform.rs`, `sysutils.rs`, `datetime.rs`,
`errors.rs`, `renviron.rs`), `std::process` in 2 (`system()`,
`Sys.getpid`), `std::thread::sleep` in 2 (WASI has it). Expected small:
an existing `platform.rs` already collects the platform calls.

### robigo-rt (inventory)

- **Cranelift**: `native_jit/` (3 files), `jit.rs`, `jitcache.rs`,
  workspace deps `cranelift-{codegen,frontend,jit,module,native}` 0.138
  (cranelift-jit maps executable memory: impossible on wasm32). W1.
- **sockets** (`connections/sock.rs`: 59 `libc::` uses, `std::net`):
  `socketConnection`, `make.socket`, `serverSocket`. WASI preview 1 has
  no socket creation.
- **`dlopen`** (`connections/compress.rs`, `internet.rs`: libcurl, zstd/xz
  libraries at run time): `url()`, `download.file()`, xz/zstd.
- **`std::os::unix`** in 8 files (`platform.rs`, `connections.rs`,
  `util.rs`, `tcache.rs`, `serialize/`, `base.rs`, `jit.rs`): fds, pipes,
  file modes.
- **`std::process`** in 7 files: `system()`, `pipe()`, `system2`.
- **signals**: 26 files mention `SIGINT`/interrupt handling; WASI has no
  signals, so interrupts never arrive (`R_interrupts_pending` stays 0).
- **size asserts** (8): `inline.rs` `Fused`/`ArgShape == 24`, `ir.rs`
  `Ins == 16`, `Header == 32`, `rconn.rs` `RconnC == 488` (the C API's
  `Rconn` struct: C-API-only), `args.rs` `Plan`. Pointer-width dependent.

### robigo-rtapi (inventory)

The C API (`api.c`, 50 files with `extern "C"`, 443 sites, `entry.rs`:
`compile_error!` off x86_64, naked asm stubs, `-rdynamic` link flags,
`dotcode.rs`, `rdynload.rs`, `pkgs/parallel/fork.rs`, the graphics
device ABI) is unbuildable on wasm32 and also blocks aarch64 (`entry.rs`
is x86_64-only: track A's concern). The driver (`cli.rs`, `boot.rs`,
`main.rs`), the Rust natives of the base packages (`pkgs/`,
`stats_kernels`) and the R-level graphics engine are what the wasm
binary needs. Plan: a `capi` feature (default on) in robigo-rtapi gating
`api.c`, `entry`, `dotcode`, `rdynload`, the device ABI and the link
flags; off, `.Call`/`.External`/`dyn.load` of a non-registered routine
raise `robigo: 'dyn.load' is not implemented yet`. robigo-cli has no
platform code.

### Cross-cutting

- **Unwinding**: R conditions propagate as `Result`s, not panics, so
  `panic = "abort"` (wasm32-wasip1's std) loses only the
  panic-to-R-error conversion at `catch_unwind` (`repl.rs`,
  `trycatch.rs`, 31 sites). A Rust panic aborts the process on wasm32.
- **Threads**: 11 `thread_local!`s (fine on wasm32: one thread);
  `std::thread::spawn` appears only in tests (`arena.rs`, `clib.rs`,
  `grdevices`), never on the runtime path.
- **`fork`** (`mcparallel`/`mclapply`, `fork.rs` in heap/rtcore/rtapi):
  not-implemented error; `mclapply` with `mc.cores = 1` must still work.
- **File system**: WASI preopens: the lane runs `wasmtime run
  --dir=<R_HOME tree> --dir=<case dir> --dir=<tmp>`; `tempdir()` needs a
  preopened TMPDIR.
- **Long vectors**: GNU R on a 32-bit platform has no
  `LONG_VECTOR_SUPPORT` (`Rinternals.h:71-81`: `R_XLEN_T_MAX =
  R_LEN_T_MAX`), `.Machine$sizeof.pointer` = 4 (`machine.c:146`),
  `object.size` per-object sizes differ. robigo's `isize` lengths must
  cap at `R_LEN_T_MAX` on wasm32 with GNU R's 32-bit errors. A ruling on
  which recordings differ comes with the lane (brief item 5).

### Decisions proposed (sent to the foreman 2026-12-08)

- **D1 object layout on wasm32**: keep 8-byte words, with pointer
  fields stored as `u64` (zero-extended) so that the layout table, the
  header and `GRANULE` stay identical on every platform and only the
  load/store helpers narrow. Rationale: one layout to verify; frozen heap
  images and the `robigo_layout.h` table stay platform-independent; the
  cost (memory) does not matter on wasm32, where the metric is cases
  passing. The alternative (a native 32-bit layout, header 8 bytes)
  doubles the layout table and every offset assert. To measure before
  committing: how many layout sites read pointer fields as `*mut u8`
  directly vs through helpers.
- **D2 the wasm artifact**: `robigo-rt` from robigo-rtapi with
  `--no-default-features` (`capi` off, `jit` off), not a new crate; the
  driver stays where it is.
- **D3 GC on wasm32**: strict mode (no Rust stack scan), as decided in
  G3 (g3-council §2.4, B1).

### PR sequence (from this report)

W1 `jit` feature (robigo-rt, Cranelift optional, one native-tier seam).
W2 heap: layout words (D1), shim split (trampolines with the C API,
scan words portable), conservative scan off on wasm32, mover/fork/diag
gates, `proc_times`.
W3 rtcore: `Loc`/`ContextId` 64-bit packing, `sys.rs` reservation
(fixed arrays), `clib.rs` WASI port (env, locale, time zones via R's
tzcode), `lapack`/`icu` platform modules.
W4 rtapi `capi` feature + platform layer modules (sockets, `system`,
fork, `dyn.load`, url/compress) in rt/rtbuiltins; the wasm binary links.
W5 boot (own tree under WASI vs x86_64's), 32-bit lengths.
W6 the lane (`wasmtime` runner mode, capability `.requires`, `wasm32` job).
