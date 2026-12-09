//! The native tier above the bytecode VM, and the one seam the VM calls it
//! through: [`Tier`] (`docs/g3.md` §9.2, §9.3, M6; G5 track W).
//!
//! robigo-rt's `jit` feature (default on) selects [`Active`]: with it, the
//! Tier 1 Cranelift JIT (`Cranelift` and the modules it owns:
//! `abi`, `closures`, `loops`, `apply`); without it, `Off`, whose every
//! entry declines, so the VM runs everything as it does under `ROBIGO_JIT=0`
//! with the feature on, and Cranelift is not compiled at all (wasm32). Every
//! `cfg` on the feature in `src` is in this file; the rest of the runtime names only
//! the items below.
//!
//! The configuration ([`Config`], `ROBIGO_JIT`, `ROBIGO_JIT_OPT`), the
//! statistics and the back-edge mask are the same in both builds; without
//! the feature the configuration's tiers are off whatever the environment
//! says (its tokens are still checked).

#![allow(unsafe_code)]

#[cfg(feature = "jit")]
pub mod abi;
#[cfg(feature = "jit")]
mod apply;
#[cfg(feature = "jit")]
pub mod closures;
pub mod config;
#[cfg(feature = "jit")]
mod engine;
#[cfg(feature = "jit")]
pub mod loops;
#[cfg(not(feature = "jit"))]
mod off;

pub use config::Config;
#[cfg(feature = "jit")]
pub(crate) use engine::{CLOSURE_THRESHOLD, EngineInner, LOOP_THRESHOLD, ensure_engine};
#[cfg(feature = "jit")]
pub use engine::{Cranelift, Engine};
#[cfg(not(feature = "jit"))]
pub use off::Off;

/// The native tier this build has: [`Cranelift`] with the `jit`
/// feature (`Off` without).
#[cfg(feature = "jit")]
pub type Active = engine::Cranelift;
/// The native tier this build has: [`Off`] without the `jit`
/// feature (`Cranelift` with it).
#[cfg(not(feature = "jit"))]
pub type Active = off::Off;

/// Whether this build has a native tier (robigo-rt's `jit` feature).
pub const COMPILED_IN: bool = cfg!(feature = "jit");

/// The per-isolate hotness state `RtState` holds for the active tier.
pub type Hot = <Active as Tier>::Hot;

/// What the VM and the call paths ask of the native tier. Each entry may
/// decline (the VM then runs the code itself), and declining is always
/// correct: `Off`, the tier of a build without the `jit` feature, declines
/// everything.
pub trait Tier {
    /// Per-isolate hotness counters, on `RtState` (allocation-free at start).
    type Hot: Default;

    /// A `BackJmp`'s slow path, after its poll (`eval::bc_tick_backjmp`):
    /// the pc the VM continues at, `target` when the loop stays in the VM.
    fn on_backjmp(cx: &mut Cx, act: &mut Act, target: usize, backjmp_pc: usize) -> RResult<usize>;

    /// A one-load pre-filter for [`Tier::try_call`] (`args::apply`).
    ///
    /// # Safety
    /// `fun` is a live `CLOSXP`.
    unsafe fn may_be_native(fun: Sexp) -> bool;

    /// Run closure `fun` natively for `call` from `act`, writing its result
    /// to `out_slot`: `Ok(true)`, or `Ok(false)` to run it in the VM.
    ///
    /// # Safety
    /// `fun` is a live `CLOSXP`, `call` a live `LANGSXP`, and `out_slot` a
    /// live empty value-stack slot of this isolate.
    unsafe fn try_call(cx: &mut Cx, act: &Act, out_slot: NonNull<Slot>, fun: Sexp, call: Sexp) -> RResult<bool>;

    /// `lapply`/`vapply`'s `FUN(X[[i]], ...)` with closure `fun` run
    /// natively: `Ok(None)` when its value is in `out`, else `out` back.
    #[allow(clippy::too_many_arguments)]
    fn try_apply<'o>(
        cx: &mut Cx,
        call: Root<'_>,
        fun: Root<'_>,
        rho: Root<'_>,
        x: Root<'_>,
        ind: Root<'_>,
        out: Out<'o>,
    ) -> RResult<Option<Out<'o>>>;

    /// The batch hooks robigo-rtbuiltins' `lapply`/`vapply` run whole
    /// stretches of elements with, if the tier has them.
    fn apply_batch() -> Option<robigo_rtbuiltins::apply::ApplyBatch>;

    /// The isolate's statistics so far (zeros before any compilation).
    fn stats(cx: &Cx) -> Stats;
}

use crate::vm::Act;
use robigo_heap::Sexp;
use robigo_rtcore::{Cx, Out, RResult, Root, Slot};
use std::ptr::NonNull;

/// Runtime statistics for `ROBIGO_JIT_OPT=report` and tests.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub loops_compiled: u64,
    pub loops_rejected: u64,
    pub loop_entries: u64,
    pub loop_deopts: u64,
    pub closures_compiled: u64,
    pub closures_rejected: u64,
    pub closure_entries: u64,
    pub closure_bails: u64,
}

/// Return a snapshot of the isolate's native JIT statistics (zeros if the
/// engine was never initialized, or the build has none).
pub fn stats(cx: &Cx) -> Stats {
    Active::stats(cx)
}

/// Compute `Cx::native_loop_mask()` for `cfg`: always `(1 << k) - 1` with `k <= 10`
/// so `c == 1024` always hits the single `bc_tick_backjmp` branch.
pub(crate) const fn loop_mask(cfg: Config) -> i32 {
    if !cfg.loops {
        1023
    } else if cfg.eager {
        0
    } else {
        127
    }
}

/// Update the isolate's native JIT configuration (for tests).
pub fn set_config(cx: &mut Cx, cfg: Config) {
    let cfg = cfg.for_build();
    crate::prims::state(cx).native_jit_cfg.set(cfg);
    cx.set_native_loop_mask(loop_mask(cfg));
}

/// Print the `ROBIGO_JIT_OPT=report` summary to stderr at session exit, if enabled.
pub fn report_at_exit(cx: &Cx) {
    let cfg = crate::prims::state(cx).native_jit_cfg.get();
    if !cfg.report {
        return;
    }
    let s = stats(cx);
    eprintln!(
        "robigo: ROBIGO_JIT_OPT=report: loops compiled={} rejected={} entries={} deopts={}; \
         closures compiled={} rejected={} entries={} bails={}",
        s.loops_compiled,
        s.loops_rejected,
        s.loop_entries,
        s.loop_deopts,
        s.closures_compiled,
        s.closures_rejected,
        s.closure_entries,
        s.closure_bails,
    );
}
