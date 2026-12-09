# G5 track A: robigo builds and links on aarch64 Linux (2026-12-09)

Goal (#1192, track A; brief item 3): `aarch64-unknown-linux-gnu` runs
everything x86_64 runs, the C API included (packages load as on x86_64).
Before this PR, the aarch64 build stopped in `robigo-rtapi` and, once it
compiled, at the link, so nothing under `rt-ci.py` could run there.

## What was there

1. `crates/robigo-rtapi/src/entry.rs` had a `compile_error!` off x86_64:
   the C API's machine entries (naked stubs that push the callee-saved
   registers, pass the lowest saved register's address to the body as the
   C scan segment's end, and call it) existed for x86-64 SysV only. The
   graphics callbacks and the stats entries with more than six arguments
   carried their own x86-only asm (`entry_many!` in `stats_part2`,
   `entry6/7/8` in `stats`).
2. `pkgs/graphics/gpar.rs` implemented `SnapshotField` for both `c_char`
   and `u8`: on aarch64 `c_char` is `u8`, so the impls conflicted.
3. `sysutils.rs`'s `Rf_wtransChar` converted to `wchar_t` (`i32` on
   x86_64) through a fallible path; on aarch64 `wchar_t` is `u32`.
4. `rtapi-exports.ver` listed `local:` before `global:`. rustc links
   x86_64 Linux with its own lld, which accepts either order; aarch64
   links with the system's GNU ld, whose grammar takes only
   `global:` then `local:` (`rtapi-exports.ver:9: syntax error in VERSION
   script` for `robigo-rt` and every rtapi test binary).

## What this changes

1. **One stub pair per architecture for every entry** (`entry.rs`):
   `__entry_stub!(n)` (the body's extra argument in the n-th integer
   argument register) and `__entry_spill_stub!()` (every argument register
   spilled next to the callee-saved ones, for entries whose arguments do
   not all fit in registers). x86-64 SysV keeps its sequence; AAPCS64
   pushes the frame record (x29, x30) and x19-x28, passes `sp` in x{n},
   and for the spill stub stores x0-x7 and hands the body the registers'
   and the caller's stack arguments' addresses. `INT_ARG_REGS` (6 / 8)
   bounds `n` at compile time.
2. **`entry_spilled!`** replaces `entry_many!` and `entry6/7/8`: the body
   reads its arguments through `SpilledArgs` (registers first, then 8-byte
   stack slots; integer-class arguments of at most 8 bytes only, asserted).
   `stats`' twelve all-`Sexp` entries go through `entry_sexps!`, a wrapper,
   and `rcont2`'s eight mixed arguments through `entry_spilled!` directly.
3. `SnapshotField` for `i8` (what `c_char` is on x86_64) instead of
   `c_char`; `Rf_wtransChar` casts through `u32`.
4. `rtapi-exports.ver` lists `global: *;` before the `local:` patterns.
   The order does not change which symbols are exported (a lone `*` is the
   lowest-priority match for both linkers): checked with GNU ld and lld on
   a test program, and the x86_64 `robigo-rt` exports the same 323 `Rf_`
   symbols and no Rust-mangled one.
5. **`tests/rt/capi/spilled-entries.R`**: the stats natives that go
   through the spill stub (phyper, runmed's two algorithms, numericDeriv,
   loess with arguments on the stack, ppr), plus r2dtable, recorded with
   GNU R 4.6.2. r2dtable runs rcont2's kernel directly; the `rcont2` entry
   itself (eight arguments, two on x86-64's stack) is `stats_part1`'s
   `call_stats_rcont2_stub_for_test`.

Shared files: `robigo-rtapi` is G4's crate. The changes there are the
per-arch stubs (`entry.rs`, track A's `cfg(target_arch)` sites), the
three call sites' macro names, two type fixes and the version script.

## x86_64's code

Release `robigo-rt` of main a1652ca9b and of this branch, on x86_64,
compared function by function (`objdump -d`, addresses and Rust symbol
hashes normalized away, each function's instructions hashed):

- The 1,293 dynamic symbols (the C API's exports) are the same list.
- 37 of 16,106 functions differ. 33 are the 15 stats entries this PR
  moves onto the spill stub (the stubs and bodies of `Approx`, `LogLin`,
  `numeric_deriv`, `phyper`, `pnbeta`, `pnf`, `ptukey`, `qhyper`,
  `qnbeta`, `qnf`, `qtukey`, `runmed`, `rcont2`; the bodies only of the
  eight `stats_part2` entries, whose x86 stub is the old `entry_many!`
  sequence instruction for instruction). They read their arguments
  through `SpilledArgs` instead of a pointer to a pushed array.
- The other 4 are not code changes. `cli::init_r_home` embeds the
  checkout's path (43 vs 62 bytes: `mov $0x2c` vs `mov $0x3f`).
  `Rf_XLENGTH` differs only in its `int3` alignment padding.
  `fmt::format_inner` and addr2line's `find_location` differ only in a
  read-only data address.
- Every other C API entry stub is the same code. No `rt-bars` row calls a
  stats native, so the bars cannot move; the 15 entries are covered for
  correctness by `tests/rt/capi/spilled-entries.R` and `stats_part1`.

## Results

- x86_64: `tests/rt/capi`, `tests/rt/stats`, `tests/rt/math` slices and
  `stats_part1`'s tests pass; the new case passes.
- aarch64 (`platforms.yml -f suite=full` on `ubuntu-24.04-arm`, run
  48174458902): everything builds and links; conformance 1516/1543 in the
  default step. The remaining failures and their causes are A1's baseline
  ledger (`2026-12-09-a-platforms-full.md`).
- Cross `cargo check --target aarch64-unknown-linux-gnu` of the workspace
  is clean (a Debian trixie arm64 sysroot, clang, lld).
