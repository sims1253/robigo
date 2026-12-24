//! `robigo-kernels`: runtime-free, fork-safe worker pool and bit-exact parallel
//! slice/BLAS kernels (`docs/spare-cores-council.md`, Track 2 / #378).
//!
//! This crate intentionally depends ONLY on `robigo-numerics` (and `libc` on
//! Unix), never on `robigo-rtcore`, `robigo-rt`, `robigo-heap`,
//! `robigo-rtbuiltins`, `robigo-inputs`, or `rayon`, enforcing at compile time
//! that worker threads can never touch `Cx`, `Sexp`, or interpreter TLS.

#![cfg_attr(test, allow(clippy::disallowed_methods))] // inputs: unit tests read the machine directly, no start
#![deny(unsafe_code)]

#[allow(unsafe_code)] // disjoint panel UnsafeCell claiming across workers
pub mod blas;
#[allow(unsafe_code)] // disjoint output chunk UnsafeCell partitioning
pub mod colsum;
#[allow(unsafe_code)] // disjoint chunk UnsafeCell partitioning and MaybeUninit slices
pub mod elem;
#[allow(unsafe_code)] // inline assembly to read/write x87 CW / MXCSR / FPCR
pub mod fp;
#[allow(unsafe_code)] // scoped job pointer erasure and libc::getpid fork check
pub mod pool;

pub use pool::{
    ForkGuard, configure, effective_threads, fork_prepare, fork_release, is_forked_child, par_min_override,
    spawned_worker_count, threshold,
};

/// Pool and threshold configuration passed in by the runtime after reading
/// `ROBIGO_THREADS` and `ROBIGO_PAR_MIN` through `robigo-inputs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    /// Maximum worker count including the calling thread (`1` = sequential, zero threads spawned).
    pub threads: usize,
    /// Optional override for per-class parallelization thresholds (`None` = class defaults).
    pub par_min: Option<usize>,
}

impl Default for Config {
    fn default() -> Self {
        Self { threads: 1, par_min: None }
    }
}

/// Parse a `ROBIGO_THREADS` byte value (`""` -> `1`, `"auto"` -> `available()`,
/// or positive integer `>= 1`).
pub fn parse_threads_spec(raw: &[u8], available: impl FnOnce() -> usize) -> Result<usize, String> {
    if raw.is_empty() {
        return Ok(1);
    }
    let Ok(s) = std::str::from_utf8(raw) else {
        return Err(format!(
            "ROBIGO_THREADS={:?} is neither a positive integer nor \"auto\"",
            String::from_utf8_lossy(raw)
        ));
    };
    if s.eq_ignore_ascii_case("auto") {
        return Ok(available().max(1));
    }
    match s.parse::<usize>() {
        Ok(n) if n >= 1 => Ok(n),
        _ => Err(format!("ROBIGO_THREADS={s:?} is neither a positive integer nor \"auto\"")),
    }
}

/// Parse a `ROBIGO_PAR_MIN` byte value (`""` -> `None`, or positive integer `>= 1`).
pub fn parse_par_min(raw: &[u8]) -> Result<Option<usize>, String> {
    if raw.is_empty() {
        return Ok(None);
    }
    let Ok(s) = std::str::from_utf8(raw) else {
        return Err(format!("ROBIGO_PAR_MIN={:?} is not a positive integer", String::from_utf8_lossy(raw)));
    };
    match s.parse::<usize>() {
        Ok(n) if n >= 1 => Ok(Some(n)),
        _ => Err(format!("ROBIGO_PAR_MIN={s:?} is not a positive integer")),
    }
}
