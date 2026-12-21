## Your track: `g5-portability` (numeric policy and platforms)

G5's goalpost (`docs/design.md` §5.6, F7 and F8): `wasm32` (JIT off) and `aarch64` pass the suite byte for byte in CI, and a fast mode passes a tolerance suite.

**Already landed on `main`:**

- **Opt-in `NumericPolicy` (`#1300`):** `Exact`/`Fast` wired through reductions, long-double sites, and JIT cache keys, with the fast-mode tolerance suite.
- **Bit-identical software 80-bit long double (`#1256`):** verified equal to x87 across platforms.
- **Gating `aarch64` CI (`#1302`):** `rt-aarch64` runs crate tests, conformance, and corpora ratchets on `ubuntu-24.04-arm` (including `zgemm` NaN repair `#1253`).
- **WASI core groundwork:** `robigo-rt` builds without Cranelift behind the `jit` feature (`#1228`); `robigo-rtcore` builds and tests on `wasm32` with 32-bit `Ref`/`Loc` (`#1250`), typed `Cx::call_c` (`#1257`), and `OsPal` / 32-bit `RconnC` (`#1301`).

**Remaining split issues:**

1. **`#1326` (wasm32 1/3):** WASI OS facilities and VM-only build through `robigo-rtbuiltins`, `robigo-rt`, `robigo-stdpkgs`, `robigo-session`, and `robigo-inputs`.
2. **`#1327` (wasm32 2/3):** WASI native boundary (32-bit `CSexp`, exact-signature dispatch, `entry.rs`) and executable boot.
3. **`#1328` (wasm32 3/3):** Wasmtime conformance CI lane (`robigo-heap`/`robigo-rtcore` immediately, then the full VM-only suite).
4. **`#1329` (aarch64):** recurring full 7-corpus ARM CI coverage policy.

Measure on one machine per comparison: instruction counts come from callgrind on x86_64; on aarch64 and wasm32 the metric is cases passing, not speed.

You own `crates/robigo-numerics/`, `.github/workflows/platforms.yml`, and the WASI/platform plumbing you add across the runtime crates (shared files minimal and called out). Metric: `passing-rt/` cases green on `aarch64` and `wasm32`; recurring 7-corpus `aarch64` coverage; exact mode bit-identical across platforms.
