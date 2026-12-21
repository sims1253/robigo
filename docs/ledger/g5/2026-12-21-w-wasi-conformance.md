# G5 track W: `wasm32-wasip1` WASI boot, conformance, and CI gate (2026-12-21)

Goal (#1192, track W; #1326, #1327, #1328): compile the entire VM-only G3
runtime (`robigo-heap` through `robigo-cli`, with Cranelift and `robigo-libr`
excluded) for `wasm32-wasip1`, boot all nine built-in base packages under
Wasmtime against the standard `R_HOME` database tree (`scripts/rt-home-db.sh`),
and enforce byte-for-byte conformance and corpora ratchets in CI (`rt-wasm32`)
with explicit accounting for WASI-unsupported OS capabilities.

## Toolchain and runtime pins

- Rust target: `wasm32-wasip1` (VM-only: `--no-default-features`, verified free
  of `robigo-libr` and `cranelift` via `cargo tree`).
- Wasmtime: `v51.0.2` (`x86_64-linux`, sha256
  `e612cc8230a5c48671944e35d5f49ebe485c4280ab5caed201ec52b6e5f6ebfe`).
- `wasi-sdk`: `34.0` (`x86_64-linux`, sha256
  `b761e3a0721dbae9c09a0059e5fdb2bf917d1b4a8a7b430fb3b5aafb0984b2c4`), compiling
  static `pcre2-sys` (`-USUPPORT_JIT`), `liblzma-sys`, and `libdeflate`.
- Wasm linear shadow stack: `-zstack-size=8388608` (8 MiB, matching Linux's
  default `RLIMIT_STACK`) bounded in `robigo-heap::os::thread_stack()` via
  `wasm-ld`'s `[__stack_low, __stack_high)`, paired with Wasmtime
  `-W max-wasm-stack=16777216` so `R_CheckStack` raises `CStackOverflowError`
  cleanly and default `options(expressions = 5000)` passes byte-for-byte.

## Key portability boundaries landed

1. **OS facilities & VM-only upper crates (#1326, PR #1341):** portable `errno`
   constants, `OsStrExt`/path handling, `dirchmod`, `signals`, `parallel`
   no-fork stubs, `R_popen`/`R_system` `ENOSYS`, `wasi-libc` `iconv`, and
   explicit non-Unix/non-Windows socket errors while preserving `StdPkgsHost`,
   `GraphicsHost`, and `robigo-stdpkgs`'s `#![forbid(unsafe_code)]`.
2. **32-bit `CSexp`, exact-signature dispatch, and WASI boot (#1327, PR #1342):**
   - `#[repr(transparent)] pub struct CSexp(*mut u8)` across every `extern "C"`
     boundary (`robigo-heap`, `robigo-rtcore`, `robigo-rt`, `robigo-rtapi`) so
     32-bit `SEXP` signatures match WebAssembly's pointer width.
   - Non-SJLJ `JmpBuf` (`crates/robigo-heap/src/unwind/none.rs`), `Landing::mark_jumped()`,
     and exact-arity `try_call65` (0..=65 args) / `try_call6` (0..=6 args) so
     WebAssembly `call_indirect` never traps on arity mismatch, including raw
     `NativeSymbol` `.Call`/`.C` calls with trailing arguments.
   - Plain `extern "C"` `wasm32` stubs in `entry.rs` (`cfg(robigo_no_c)` skips
     `api.c`/`libr_stubs.c`/`barrier.c` on `wasm32-wasip1`) leaving Linux
     x86_64/aarch64, macOS arm64/x86_64, and Windows x86_64 (`R.dll` + Win64
     SEH) stubs and `scripts/check-exports.py` (`rtapi=1086, libr=1178,
     leaked=0`) completely intact.
   - `.Internal(Sys.which)` enabled on `not(unix)` and rebound into
     `base::Sys.which` on `target_os = "wasi"` after `Stage0::Done`, allowing
     `utils:::.onLoad` and all nine built-in base packages (`tools`, `utils`,
     `methods`, `stats`, `splines`, `grDevices`, `graphics`, `grid`,
     `parallel`) to boot with zero warnings against the host-built `rt-home-db`.
3. **WASI POSIX conformance fixes & CI gate (#1328):**
   - `wasi-libc` (musl) `newlocale` accepts `"C.UTF-8"`/`"C.utf8"` for every
     category but reports `"C"` for non-`LC_CTYPE` categories; preserving
     `"C.UTF-8"` in `robigo-rtcore::clib` restores POSIX `Sys.getlocale()` and
     activates pure-Rust ICU root collation (`robigo-text`) under `C.UTF-8`.
   - `robigo-inputs` rejects empty paths `""` with `ENOENT` / `false` on
     `target_os = "wasi"` (where `wasi-libc` erroneously resolves `""` to `.`),
     fixing `file.exists("")`, `list.files("")`, and `methods:::.hasCodeTools()`
     across S4/RefClass tests.
   - `robigo-rt::platform::do_fileremove` enables the POSIX `EISDIR` ->
     `remove_dir` fallback on `not(target_os = "windows")` (including WASI).
   - `scripts/wasm-robigo.sh`, `ROBIGO_RT_PREBUILT_TREE=1`,
     `scripts/wasi-conformance.py`, and `tests/wasi-conformance-skip.txt` wire
     precompiled `.cwasm` AOT execution against `dist/rt-trees.tar` into
     `ci.yml`'s gating `rt-wasm32` job.

## Measurements (GNU R 4.6.2 oracle, Wasmtime v51.0.2)

### Crate unit tests under Wasmtime (329 passed, 0 failed)

| Crate | Passed | Failed | Ignored |
|---|---:|---:|---:|
| `robigo-heap` | 121 | 0 | 0 |
| `robigo-inputs` | 8 | 0 | 0 |
| `robigo-rtcore` | 67 | 0 | 12 |
| `robigo-rtbuiltins` | 16 | 0 | 2 |
| `robigo-rt` (`--no-default-features`) | 108 | 0 | 1 |
| `robigo-stdpkgs` | 3 | 0 | 0 |
| `robigo-session` | 6 | 0 | 0 |
| **Total** | **329** | **0** | **15** |

### Byte-for-byte conformance (`tests/rt` + ratcheted `tests/r`)

- **Gated passing (byte-for-byte identical to GNU R 4.6.2): 1,400 / 1,400**
  ratcheted non-skipped cases (0 regressions, 0 wasm traps, 0 timeouts;
  `ROBIGO_CONF_WITHHOLD=glibc-locpath,arch-x86_64,arch-aarch64`, 226.7 s on 2
  cores with precompiled `.cwasm`).
- **Explicitly accounted WASI-unsupported skips (`tests/wasi-conformance-skip.txt`): 159**

| Category | Skipped | Capability boundary |
|---|---:|---|
| `no-dlopen` | 58 | External `.so` `dyn.load()` unavailable on WASI (raises `robigo: 'dyn.load' ... is not implemented yet`) |
| `no-lapack` | 25 | Dynamic LAPACK shared module unavailable on WASI (raises `robigo: 'LAPACK' is not implemented yet`) |
| `wasi-locale-iconv-icu` | 17 | `wasi-libc` (musl) lacks glibc extra `LC_*` categories, full `iconv` translit/tables, and `dlopen`'d `libicu` |
| `wasi-fs-sandbox-and-passwd` | 15 | WASI sandbox lacks `/dev/full`, `/dev/null`, `/proc/self/statm`, `/etc/passwd`, POSIX `uid`/`chmod`, and musl stdio/env quirks |
| `no-subprocess-fifo-sockets` | 11 | WASI preview 1 has no process spawn (`system`/`popen`/`edit`), FIFOs, or BSD sockets/`curl` |
| `32bit-no-long-vectors` | 10 | `wasm32` is 32-bit (`sizeof.pointer/long == 4`, no `LONG_VECTOR_SUPPORT`, 4 GiB address space) |
| `wasi-no-x87-ldouble-and-musl-libm` | 9 | `wasm32` uses 64-bit `f64` `LDouble` (no x87 80-bit) and musl `libm` |
| `wasi-tzdb` | 7 | WASI preview 1 has no OS tzdb beyond UTC (raises explicit `robigo:` error) and musl `%Y` zero-pads years `< 1000` |
| `wasi-platform-identity-and-features` | 7 | WASI `os`/`sysname` identity, `--no-default-features` (no Cairo/zstd, PCRE2 JIT off), non-Unix `.Internal(Sys.which)` |
| **Total skipped** | **159** | Zero `passing-rt/` ratchet markers modified or removed |

### Corpora ratchets under Wasmtime

| Corpus / slice | Passing | Regressions |
|---|---:|---:|
| `r-intro` (full corpus) | 11/13 (100% of ratcheted) | 0 |
| `fastr` builtins slice (`paste|substr|nchar|toupper|strsplit|lapply|sapply|vapply|mapply|ifelse|sum|prod|mean`) | 559/559 | 0 |

## Verdict and follow-ups

`rt-wasm32` is promoted from a 3-crate baseline to a full 9-crate clippy,
7-crate Wasmtime unit test, VM-only `robigo.wasm` build, and 1,400-case
byte-for-byte conformance + corpora ratchet CI gate. Milestone 3
(`G5-portability`) WASI goals are complete.

Follow-ups (outside M3 scope):
1. Pure-Rust ports of `stats::optim`, `stats::optimHess`, `stats::integrate`,
   and `stats::nlm` to eliminate the C-mode `api.c` dependency on `wasm32`
   (currently cleanly raising `robigo: ... is not implemented yet`).
2. Static pure-Rust or `wasm32`-compiled reference LAPACK/BLAS to unlock the 25
   `no-lapack` linear-algebra and `stats::lm`/`glm` cases on WASI.
3. WASI Preview 2 (`wasm32-wasip2`) socket/tzdb support when upstream Rust std
   and Wasmtime stabilize the relevant interfaces.
