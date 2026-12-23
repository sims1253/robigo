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

use crate::vm::Act;
use robigo_heap::Sexp;
use robigo_rtcore::{Cx, Out, RResult, Root, Slot};
use std::ptr::NonNull;

#[cfg(feature = "jit")]
pub mod abi;
#[cfg(feature = "jit")]
mod apply;
#[cfg(feature = "jit")]
pub mod closures;
pub mod config;
#[cfg(feature = "jit")]
pub mod deopt;
#[cfg(feature = "jit")]
mod engine;
#[cfg(feature = "jit")]
pub mod fusion;
#[cfg(feature = "jit")]
pub mod loops;
#[cfg(not(feature = "jit"))]
mod off;
#[cfg(feature = "jit")]
pub mod opt_ir;
#[cfg(feature = "jit")]
pub mod opt_tier;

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

/// Minimum vector length to attempt single-expression guarded vector fusion (`#380`).
pub(crate) const FUSION_MIN_LEN: usize = 64;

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

    /// Try single-expression guarded vector fusion (`#380`) starting at `pc`.
    /// Returns `Ok(Some(next_pc))` if fused and executed, `Ok(None)` to run
    /// the unfused op normally.
    fn try_fuse_vec(cx: &mut Cx, act: &mut Act, v: &crate::code::View, pc: usize) -> RResult<Option<usize>>;

    /// The isolate's statistics so far (zeros before any compilation).
    fn stats(cx: &Cx) -> Stats;
}

/// Monotonic timestamp for JIT compile-phase wall-time telemetry (`#1209`).
#[cfg(feature = "jit")]
#[inline]
pub(crate) fn jit_now() -> std::time::Instant {
    #[allow(clippy::disallowed_methods)] // inputs: JIT compile telemetry clock (not persisted)
    std::time::Instant::now()
}

/// Categorized reason a hot loop or closure was rejected by the native JIT (`#1209`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RejectReason {
    /// Size, register, instruction, arity, or slot limit exceeded.
    SizeOrArity = 0,
    /// Unsupported IR opcode (`Loop`/`LoopEnd`, `SpecialFn`, `List`, etc.).
    UnsupportedOp = 1,
    /// Unsupported builtin or `Math1` function.
    UnsupportedBuiltin = 2,
    /// Unsupported constant in `LdConst` (complex, string, vector, etc.).
    UnsupportedConst = 3,
    /// Unsupported variable or runtime type (`for` seq type, missing var, DDVAL, `<<-` conflict).
    UnsupportedType = 4,
    /// Subassign or subset shape / index expression not supported.
    SubassignOrSubset = 5,
    /// Callee lookup, non-compiled/non-pure callee, or call argument mismatch.
    CallTarget = 6,
    /// Type-inference fixed-point failure (polymorphic register/slot/return type).
    TypeInference = 7,
    /// Closure has neither a loop nor self-recursion (handled by `inline::site`).
    NoLoopOrRec = 8,
    /// Dynamic guard failed (shadowed base op, free var guard, env check).
    GuardFailed = 9,
    /// Cranelift codegen, verification, or finalization failed.
    CodegenFailed = 10,
    /// Excessive runtime deoptimizations caused permanent rejection.
    ExcessiveDeopt = 11,
}

impl RejectReason {
    /// All variants in discriminant order.
    pub const ALL: &'static [RejectReason] = &[
        RejectReason::SizeOrArity,
        RejectReason::UnsupportedOp,
        RejectReason::UnsupportedBuiltin,
        RejectReason::UnsupportedConst,
        RejectReason::UnsupportedType,
        RejectReason::SubassignOrSubset,
        RejectReason::CallTarget,
        RejectReason::TypeInference,
        RejectReason::NoLoopOrRec,
        RejectReason::GuardFailed,
        RejectReason::CodegenFailed,
        RejectReason::ExcessiveDeopt,
    ];

    /// Number of distinct [`RejectReason`] variants.
    pub const COUNT: usize = Self::ALL.len();

    /// Short stable label for `ROBIGO_JIT_OPT=report` output.
    pub const fn name(self) -> &'static str {
        match self {
            RejectReason::SizeOrArity => "size_arity",
            RejectReason::UnsupportedOp => "op",
            RejectReason::UnsupportedBuiltin => "builtin",
            RejectReason::UnsupportedConst => "const",
            RejectReason::UnsupportedType => "type",
            RejectReason::SubassignOrSubset => "subassign",
            RejectReason::CallTarget => "call",
            RejectReason::TypeInference => "type_infer",
            RejectReason::NoLoopOrRec => "no_loop_rec",
            RejectReason::GuardFailed => "guard",
            RejectReason::CodegenFailed => "codegen",
            RejectReason::ExcessiveDeopt => "deopt",
        }
    }
}

/// Runtime statistics for `ROBIGO_JIT_OPT=report` and tests (`#1209`).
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
    /// Number of single-expression fused vector kernels compiled (`#380`).
    pub fused_compiled: u64,
    /// Number of single-expression fused vector kernel invocations (`#380`).
    pub fused_entries: u64,
    /// Total finalized machine-code bytes emitted across all native compiles.
    pub total_code_bytes: u64,
    /// Currently live (active + sealed) native machine-code bytes (`#1332`).
    pub live_code_bytes: u64,
    /// Retired machine-code bytes awaiting safepoint reclamation (`#1332`).
    pub retired_code_bytes: u64,
    /// Cumulative machine-code bytes freed at safepoints (`#1332`).
    pub reclaimed_code_bytes: u64,
    /// Cumulative number of retired code generations freed at safepoints (`#1332`).
    pub reclaimed_generations: u64,
    /// Cumulative wall time (ns) spent in loop/closure analysis.
    pub analyze_ns: u64,
    /// Cumulative wall time (ns) spent building Cranelift IR (CLIF).
    pub clif_build_ns: u64,
    /// Cumulative wall time (ns) spent in Cranelift codegen (`define_function`).
    pub codegen_ns: u64,
    /// Cumulative wall time (ns) spent in `finalize_definitions`.
    pub finalize_ns: u64,
    /// Loop rejections broken down by [`RejectReason`].
    pub loop_rejections: [u64; RejectReason::COUNT],
    /// Closure rejections broken down by [`RejectReason`].
    pub closure_rejections: [u64; RejectReason::COUNT],
}

impl Stats {
    /// Total compile wall time across all phases (ns).
    pub const fn total_compile_ns(&self) -> u64 {
        self.analyze_ns + self.clif_build_ns + self.codegen_ns + self.finalize_ns
    }
}

/// Lazy per-isolate rejection telemetry stored outside [`Engine`] so programs
/// that reject loops/closures without ever compiling anything still record
/// accurate rejection counts and analysis wall time without allocating a
/// Cranelift `JITModule` or blocking Start Images (`#1209`).
#[cfg(feature = "jit")]
pub(crate) struct RejectCounters {
    pub(crate) inner: std::cell::RefCell<RejectCountersInner>,
}

#[cfg(feature = "jit")]
#[derive(Clone, Copy, Default)]
pub(crate) struct RejectCountersInner {
    pub(crate) loops_rejected: u64,
    pub(crate) closures_rejected: u64,
    pub(crate) analyze_ns: u64,
    pub(crate) loop_rejections: [u64; RejectReason::COUNT],
    pub(crate) closure_rejections: [u64; RejectReason::COUNT],
}

#[cfg(feature = "jit")]
robigo_rtcore::impl_rebuilt_ext!(RejectCounters);

#[cfg(feature = "jit")]
#[cold]
#[inline(never)]
pub(crate) fn record_loop_reject(cx: &mut Cx, reason: RejectReason, analyze_ns: u64) {
    if cx.ext::<RejectCounters>().is_none() {
        cx.set_ext(RejectCounters { inner: std::cell::RefCell::new(RejectCountersInner::default()) });
    }
    let rc = cx.ext::<RejectCounters>().expect("robigo: RejectCounters");
    let mut inner = rc.inner.borrow_mut();
    inner.loops_rejected += 1;
    inner.analyze_ns += analyze_ns;
    inner.loop_rejections[reason as usize] += 1;
}

#[cfg(feature = "jit")]
#[cold]
#[inline(never)]
pub(crate) fn record_closure_reject(cx: &mut Cx, reason: RejectReason, analyze_ns: u64) {
    if cx.ext::<RejectCounters>().is_none() {
        cx.set_ext(RejectCounters { inner: std::cell::RefCell::new(RejectCountersInner::default()) });
    }
    let rc = cx.ext::<RejectCounters>().expect("robigo: RejectCounters");
    let mut inner = rc.inner.borrow_mut();
    inner.closures_rejected += 1;
    inner.analyze_ns += analyze_ns;
    inner.closure_rejections[reason as usize] += 1;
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
    #[cfg(feature = "jit")]
    if let Some(eng) = cx.ext::<Engine>() {
        eng.inner.borrow_mut().set_budget_bytes(cfg.budget_bytes);
    }
}

/// Request immediate safepoint reclamation of retired native code generations
/// (for tests and explicit budget verification, `#1332`).
pub fn request_reclaim(cx: &Cx) {
    cx.request_jit_retire();
}

fn format_reject_buckets(counts: &[u64; RejectReason::COUNT]) -> String {
    let mut out = String::new();
    for &r in RejectReason::ALL {
        let n = counts[r as usize];
        if n > 0 {
            if !out.is_empty() {
                out.push(',');
            }
            out.push_str(r.name());
            out.push('=');
            out.push_str(&n.to_string());
        }
    }
    out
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
         closures compiled={} rejected={} entries={} bails={}; \
         fused compiled={} entries={}; \
         code_bytes={} live_bytes={} reclaimed_bytes={} reclaimed_gens={} \
         compile_ns={} (analyze={} clif={} codegen={} finalize={})",
        s.loops_compiled,
        s.loops_rejected,
        s.loop_entries,
        s.loop_deopts,
        s.closures_compiled,
        s.closures_rejected,
        s.closure_entries,
        s.closure_bails,
        s.fused_compiled,
        s.fused_entries,
        s.total_code_bytes,
        s.live_code_bytes,
        s.reclaimed_code_bytes,
        s.reclaimed_generations,
        s.total_compile_ns(),
        s.analyze_ns,
        s.clif_build_ns,
        s.codegen_ns,
        s.finalize_ns,
    );
    if s.loops_rejected > 0 || s.closures_rejected > 0 {
        let lp = format_reject_buckets(&s.loop_rejections);
        let cl = format_reject_buckets(&s.closure_rejections);
        match (lp.is_empty(), cl.is_empty()) {
            (false, false) => eprintln!("robigo: ROBIGO_JIT_OPT=report: rejections loops({lp}); closures({cl})"),
            (false, true) => eprintln!("robigo: ROBIGO_JIT_OPT=report: rejections loops({lp})"),
            (true, false) => eprintln!("robigo: ROBIGO_JIT_OPT=report: rejections closures({cl})"),
            (true, true) => {}
        }
    }
}
