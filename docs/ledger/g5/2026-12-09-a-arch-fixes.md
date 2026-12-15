# G5 track A, A3: aarch64's differences from x86_64, fixed where robigo makes them (2026-12-09)

Goal (#1192, brief items 3-5): the aarch64 baseline (run 48174458902,
docs/ledger/g5/2026-12-09-a-platforms-full.md) failed 14 ratcheted
conformance cases that x86_64 passes. This batch fixes the causes robigo
owns, per the foreman's rulings of 2026-12-09, with x86_64's exact mode
unchanged.

Measured on the shared workstation (AMD Ryzen 9 5900X), x86_64.

## 1. `capabilities("long.double")`

`platform.c:do_capabilities` reports `sizeof(LDOUBLE) > sizeof(double)`.
robigo's long double is the x87 format on every target (`LDouble`, the
soft port off x86_64), so it is `TRUE` everywhere; it was
`cfg!(target_arch = "x86_64")` (caps-esoft failed on aarch64).

## 2. C's `char` is signed (ruling 4)

aarch64 Linux's `char` is unsigned. GNU R's C on x86_64 (the spec) sees
signed bytes, and two robigo ports took `c_char` from the target:

- `robigo-heap`'s `sym_hash` (`envir.c:R_Newhashpjw`): a non-ASCII byte
  entered unsigned, so hashed environments listed names in another order
  (time-locale).
- `robigo-rtcore`'s `clib.rs`: `localeconv()`'s unset fields are C's
  `CHAR_MAX`, 127 on x86_64 and 255 on aarch64 (`Sys.localeconv()`).

Both now use `i8`. Checked for the same assumption:

- every `c_char` in the runtime crates (52 files): the rest pass strings
  to and from C and never convert a byte to an integer, and no other use
  of `c_char::MAX`/`MIN` exists;
- the C the runtime compiles (`robigo-heap`'s shim.c, `robigo-rtcore`'s
  capi.c and context.c, `robigo-rtapi`'s api.c, the test routines): byte
  arithmetic is on `unsigned char` (UTF-8 scans in api.c), none on
  `char`;
- `robigo-text` and the Rust ports of R's C work on `u8`.

Packages' own C, built on aarch64, sees unsigned `char` as GNU R's does
there; that is the package's behaviour on that platform, not robigo's.

## 3. Platform identity (ruling 5)

`R.version`'s platform and arch stay the honest values. A new
`.requires` feature per architecture (`arch-x86_64`, `arch-aarch64`,
set by the conformance runner from its build target) marks a case
recorded on one: `tests/rt/builtins/version-platform.R` (platform, arch,
`R.version$platform`) requires `arch-x86_64`.
`tests/rt/builtins/version-paths.R` printed every `R.version` field; it
now leaves out platform and arch, which the new case holds, so it runs
on every target. A crate test (`version.rs`,
`the_platform_is_configures`) asserts aarch64's strings there.

## 4. NaN sign (ruling 2)

x86_64's SSE gives the negative QNaN indefinite for an invalid operation
and propagates the first NaN operand, quieted; aarch64 gives the positive
default NaN and lets a signaling NaN (R's `NA_real_`) win. GNU R's results
carry the x86 bits, which `writeBin`, `serialize` and the NA/NaN
distinction show. `robigo-numerics`' `sse` module (moved from
`robigo-rtbuiltins`' `kernel/nan.rs`) has the x86 rules; `hw_div`,
`hw_mul`, `hw_add`, `hw_sub` are the bare operator on x86_64 (cfg) and
the rules elsewhere, and `libm2` repairs a libm result. Applied to:

- `/` on integers and logicals (`int_divide`), `^` (`r_pow_inner`'s
  `pow`), `%%` and `%/%` (nmath's `myfmod`, `myfloor`);
- complex `%*%` (`cmul_matprod`, `cmul_matprod_nonfinite`) and the
  complex kernels' `x.i - x.i` (`cexp` and four more);
- the native JIT's loop arithmetic (`emit_arith`: + - * / go through
  `emit_x86_nan`, a select on unordered, on non-x86 targets only).

`tests/rt/arith/nan-bits.R` prints the sign and NA-ness of each family's
NaN results (integer and logical `/`, `^` on doubles and integers, `%%`
and `%/%` with Inf, NaN and integers, complex `^` and `%*%`, and a
JIT-compiled loop of + - * /). It passes on x86_64 (unchanged code); the
arm run checks it fails without the fix (the baseline's na-nan-order and
inline/typed are its cases there).

Not changed: nmath's internal `R_pow` (`robigo-numerics` lib.rs), which
the distributions call; whether one of its NaNs reaches an R value with
its sign was not checked, and the arm run's nmath cases would show it.

Zero cost on x86_64: every repaired path is `#[cfg(not(target_arch =
"x86_64"))]`; on x86_64 the functions are the bare operators. Checked on
the release robigo-rt against main's (a1652ca9b), function by function
(objdump, addresses and symbol hashes masked; 16,106 functions each):

- The first build found one cost: the complex kernels' `x - x` repairs
  called the explicit `sub` on every target, so `cexp` grew and was no
  longer inlined into `cpow`. They are `hw_sub` now, and `cexp`, `ccosh`,
  `csinh` and `cpow` are main's code again.
- What differs now: the LAPACK loader (`ROBIGO_LAPACK`, section 5),
  `init_r_home` (the checkout's path length, as in the builds PR), and
  register, stack-slot and padding layout in `real_product`,
  `complex_product` and `GEXspline`. `complex_product` has main's
  floating-point instructions, one for one; its extra call is a second
  copy of the allocation-failure path. `nan_result` moved crate
  (`robigo_numerics::sse`).
- `perf.py rt-bars` (m1-bars.toml, both binaries on their own trees,
  rdb boot): 28 rows, each within -0.01% to +0.04% of main
  (guard-vec-arith, fib, binarytrees, scalars: +-0.00%); peak RSS the
  same; 0 failures.
- The native JIT's loop arithmetic, which no bars row isolates:
  `idiom-vs-r.py 's <- 0.5' 's <- s + i * 0.5 - i / 3' 20000` and
  `'s <- (s - i) / (i + 0.25) * 2'`: 39 instructions per iteration on
  both binaries.

## 5. LAPACK (ruling 1)

The oracle's LAPACK is Debian trixie's reference `liblapack3`/`libblas3`
3.12.1-6 (`La_library()`: `/usr/lib/x86_64-linux-gnu/lapack/liblapack.so.3.12.1`;
BLAS `/usr/lib/x86_64-linux-gnu/blas/libblas.so.3.12.1`). The arm lane's
container is the same Debian, whose arm64 build of the same source lets
gfortran contract a*b+c into FMAs; x86_64's baseline has no FMA, so the
8 linalg cases print other last bits on aarch64.

`scripts/lapack-build.sh` builds that source (Debian's orig tarball,
sha256-pinned; none of Debian's five patches touches library code) with
Debian's amd64 flags (`-O2 -frecursive`, `-O0` for the NOOPT files,
`BUILD_DEPRECATED=1`, libblas from the BLAS objects, liblapack linked
to it with RUNPATH `$ORIGIN`) plus `-ffp-contract=off` and
`-fno-tree-loop-vectorize`. The second keeps a gfortran newer than
Debian's 14 (this host's is 16) from turning `dlarnv`'s `cos`/`log` into
libmvec's `_ZGV*` calls, which the oracle's library does not make; the
script fails if any is left. `lapack.rs` loads the library
`ROBIGO_LAPACK` names (`open_lapack`, inside W's `load_system_lapack`
seam), else the system's as before; a named library that does not load
is an error.

x86_64 with the self-built library, against the oracle image's own two
files (copied out, loaded with `ROBIGO_LAPACK` and `LD_LIBRARY_PATH`):

| run | outputs compared | differ |
|---|---|---|
| tests/rt/linalg + tests/r/linalg (23 scripts) | stdout, stderr, status | 0 |
| a `%a` probe: 42 random real, symmetric, Hermitian and complex matrices through solve, qr (LAPACK), chol (pivoted), chol2inv, eigen, svd, La.svd, rcond, norm, kappa, backsolve (1,722 lines) | stdout | 0 |
| control: the same probe on a build with `-mfma -ffp-contract=fast` | stdout | 949 lines, and 8 linalg scripts (the 8 aarch64 fails) |

The probe and its runner are in
`~/.cache/robigo-research/g5-a/lapack-proof/`.

The corpora's linear-algebra cases (`corpus.py run --runtime rt`, filter
`eigen|svd|qr|chol|solve|det|kappa|rcond|norm|backsolve|La[._]|lapack|crossprod|colMeans|rowMeans|rowSums|matrix`,
the A3 robigo-rt), once with the oracle's library and once with the
self-built one; every case's stdout, stderr and status compared:

| corpus | cases | pass (oracle's / self-built) | results that differ |
|---|---|---|---|
| gnur-examples | 28 | 27 / 27 | 1: `base/La_library`, which prints the library's path (fails with both; no marker) |
| fastr | 856 | 855 / 855 | 0 (`TestBuiltin_dqr/f1ed717e57091d3a` fails with both, the same output; no marker) |
| gnur-tests | 1 (`lapack`) | 1 / 1 | 0 |

## Results

| check | before | after |
|---|---|---|
| RT conformance, x86_64 (debug test profile) | 1529/1543 | 1529/1543 + nan-bits (env/large-frames timed out at load 23 in the full run, passes alone) |
