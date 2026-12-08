# G5 track A, A2: the software long double equals the x87 (2026-12-08)

Goal (#1192 item 4, aarch64 half; brief item 2): exact mode off x86_64
runs `robigo-numerics`' software 80-bit long double (`ldouble/soft.rs`),
so it must give the x87's bits for every operation GNU R's C reaches, and
every platform must be able to check that without an x86_64 machine.

Measured on main a1652ca9b plus this branch, on the shared workstation
(AMD Ryzen 9 5900X, glibc of the host).

## What was there

`ldouble.rs`'s `x87_vs_soft` tests compare `soft` with the FPU on x86_64
(a million random and edge inputs per operation, NaN rules, alignment
sweeps, the loop kernels) and the libm ports with glibc
(`powl_matches_glibc`, `libm_matches_glibc`). They run only where the x87
is: nothing checked `soft` on aarch64 or wasm32.

## What this adds

1. **Digests** (`ldouble/digest.rs`, `ldouble/digests.txt`): 19 operations
   x 16 blocks (65,536 cases a block; the loop kernels 4,096 slices),
   each block's results hashed (FNV-1a 64) and committed, 304 lines. Every
   platform checks its own implementation against them; x86_64 checks
   `soft` too. The inputs come from the generators the property tests used,
   moved to `ldouble/testgen.rs` and extended: binary64 rounding
   boundaries (`gen_round53`: the 11 bits under a double's last place at,
   below and above the tie, in the normal, subnormal and overflow ranges),
   integers at 2^53 and 2^63, two-double round trips through long double
   (double rounding), every edge pair, and NaN classes in the loop slices.
   A failing block is named; `ROBIGO_LDDIGEST_SHOW=op:block` prints its
   cases (inputs -> results) for comparing two machines.
   Sources: the IEEE operations' digests are the x87's results, which are
   the same on every x86 processor. The libm functions' (`expl`, `logl`,
   `log1pl`, `powl`) are `soft`'s own: glibc computes them with `f2xm1`,
   `fyl2x`, `fyl2xp1`, whose last bit differs between processors (below).
   Mutation check: one hash digit changed fails exactly that block, for
   both implementations.
2. **`soft-ldouble`** (a `robigo-numerics` feature): the software long
   double and libm on x86_64 too. The whole RT conformance (1,541 cases)
   with it runs aarch64's numerics on x86_64.
3. **A fix it found**: `sum(c(NaN, NA))` is `NaN` in GNU R and was `NA`
   under `soft`. GNU R's `s += x[i]` compiles to `fadd m64`, whose memory
   operand keeps a signaling NaN signaling (R's `NA_real_` is one); with a
   quiet NaN accumulator the x87 returns the quiet NaN. `soft` converted
   the double first (`fld` semantics, quieting it), so the larger
   significand, NA's, won. `soft`'s `sum_from`, `prod_from`,
   `cumsum_from`, `cumprod_from` and `add_each` now take the double as the
   memory operand. The loop tests had no slice with two NaNs; they now
   cover every pair of NaN classes in both orders (fails without the fix).

## Results

| check | before | after |
|---|---|---|
| RT conformance on x86_64 with `soft-ldouble` (quick profile) | 1527/1541; 1 ratcheted failure (`tests/r/vec/sum-prod.R`) | sum-prod passes; the other 13 failures are the same unratcheted cases a plain run fails (1528/1541) |
| `cargo test -p robigo-numerics` (x86_64) | 52 passed | 52 passed (digests included) |
| `cargo test -p robigo-numerics --features soft-ldouble` | - | 43 passed (the x87 tests are off) |

## Open: libm's last bit depends on the processor

GNU R reaches glibc's `long double` libm in format.c (`powl(10, kp)`,
`scientific()`'s `r_prec`), pnchisq (`expl`, `logl`), pnbeta and dnbeta
(`logl`, `log1pl`) and pgamma's `logspace_sum` (`expl`, `logl`). On
x86_64 glibc runs them on the x87's transcendental instructions, which
miss the correctly rounded result in the last bit on 0.1-3% of inputs,
differently per processor (`Tally`: Zen 3 0.34% of `expl`, a GitHub
runner type 0.65%). `soft` ports glibc's code exactly (bit for bit on the
x87's own microcode) and runs it on correctly rounded microcode off x86.
So an x86_64 GNU R's output can itself differ between processors there,
and aarch64 matches none in particular.

Measured here: `soft::powl(10, kp)` differs from this machine's glibc for
kp = 200 and 331 of -400..400 (one ulp of the 80-bit result). Whether it
reaches a printed digit is untested; the conformance with
`soft-ldouble` passes every ratcheted case.

Options (the foreman's decision): (a) accept (the recordings' truth is one
processor's; correctly rounded is the reproducible choice); (b) a table of
glibc's `powl(10, kp)` from the oracle's processor for format.c (one
call site, 801 values), leaving the nmath sites to (a).

## Not done here

`ldmath` is used by nmath only on the paths above; aarch64's own libm
(`exp`, `pow`, `lgamma`, ... in double) is brief item 3, measured on the
arm runner.
