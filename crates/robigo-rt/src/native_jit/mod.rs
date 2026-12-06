//! Tier 1 Cranelift Native JIT on `robigo-rt`'s IR (`docs/g3.md` §9.2, §9.3, M6).
//!
//! # Architecture & isolate-state purity (`docs/g3.md` §11, L6)
//!
//! - Zero mutable `static`s, zero `thread_local!`s, zero background threads.
//! - [`Config`] is parsed once per isolate and stored on `RtState`.
//! - A tiny inline [`HotTable`] on `RtState` counts loop back-edges and
//!   closure calls with zero heap allocations at startup (`--vanilla -e 1`).
//! - [`Engine`] (holding the Cranelift `JITModule` and compiled-code tables)
//!   is lazily installed via `Cx::ext` ONLY when a loop or closure first
//!   crosses its compilation threshold — never during startup!
//! - Compiled entries are keyed by code-object stamps (`code::stamp`) rather
//!   than bare pointers, and validated against `Cx::watched_changes()` and
//!   `Cx::code_is_current()` before every entry (`docs/g3.md` §9.3).

#![allow(unsafe_code)]

pub mod abi;
pub mod closures;
pub mod config;
pub mod loops;

pub use config::Config;

use cranelift_codegen::ir::{AbiParam, Signature, types};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::FunctionBuilderContext;
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module, default_libcall_names};
use robigo_rtcore::Cx;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

/// Default loop back-edge threshold before Tier 1 compilation.
pub(crate) const LOOP_THRESHOLD: u32 = 16;
/// Default closure call threshold before Tier 1 compilation.
pub(crate) const CLOSURE_THRESHOLD: u32 = 16;
/// Sentinel count marking a site statically ineligible (never re-analyzed).
pub(crate) const REJECTED: u32 = u32::MAX;

/// Size of the inline hotness counter table on `RtState` (power of 2).
const HOT_SLOTS: usize = 16;

/// One entry in the inline hotness table (16 bytes).
#[derive(Clone, Copy, Default)]
struct HotEntry {
    key: u64,
    count: u32,
    _pad: u32,
}

/// Fixed-size inline counter table stored directly on `RtState`: zero heap
/// allocation during startup, O(1) lookup on hot back-edges and calls.
pub struct HotTable {
    entries: [Cell<HotEntry>; HOT_SLOTS],
}

impl Default for HotTable {
    fn default() -> HotTable {
        HotTable { entries: [const { Cell::new(HotEntry { key: 0, count: 0, _pad: 0 }) }; HOT_SLOTS] }
    }
}

impl HotTable {
    #[inline(always)]
    fn slot(key: u64) -> usize {
        // SplitMix64-style single multiply for good low-bit spread.
        let h = key.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        ((h ^ (h >> 32)) as usize) & (HOT_SLOTS - 1)
    }

    /// Increment the counter for `key` and return the new count (or `REJECTED`
    /// if this key was already marked permanently ineligible).
    #[inline(always)]
    pub(crate) fn bump(&self, key: u64) -> u32 {
        let cell = &self.entries[Self::slot(key)];
        let mut e = cell.get();
        if e.key == key {
            if e.count == REJECTED {
                return REJECTED;
            }
            e.count = e.count.saturating_add(1);
            cell.set(e);
            e.count
        } else {
            cell.set(HotEntry { key, count: 1, _pad: 0 });
            1
        }
    }

    /// Mark `key` as permanently ineligible so future hits skip it in 1 load.
    #[inline(always)]
    pub(crate) fn reject(&self, key: u64) {
        let cell = &self.entries[Self::slot(key)];
        cell.set(HotEntry { key, count: REJECTED, _pad: 0 });
    }

    /// Check whether `key` is already marked rejected.
    #[inline(always)]
    pub(crate) fn is_rejected(&self, key: u64) -> bool {
        let e = self.entries[Self::slot(key)].get();
        e.key == key && e.count == REJECTED
    }
}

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

/// Helper `FuncId`s imported into the isolate's `JITModule`.
pub(crate) struct Helpers {
    pub poll_check: FuncId,
    pub r_pow: FuncId,
    pub myfmod: FuncId,
    pub myfloor: FuncId,
    pub math1: FuncId,
    pub logbase: FuncId,
    pub list_set_scalar: FuncId,
    pub list_get_scalar: FuncId,
}

/// Per-isolate Cranelift Tier 1 JIT engine, lazily installed via `Cx::ext`.
pub struct Engine {
    pub(crate) inner: RefCell<EngineInner>,
}

pub(crate) struct EngineInner {
    pub(crate) module: Option<JITModule>,
    pub(crate) builder_ctx: FunctionBuilderContext,
    pub(crate) cl_ctx: cranelift_codegen::Context,
    pub(crate) helpers: Helpers,
    pub(crate) next_fn: u64,
    pub(crate) loops: HashMap<loops::LoopKey, loops::LoopEntry>,
    pub(crate) loop_sites: HashMap<(u64, usize, usize), loops::LoopKey>,
    pub(crate) closures: HashMap<closures::ClosureKey, closures::ClosureEntry>,
    pub(crate) stats: Stats,
}

impl EngineInner {
    #[inline]
    pub(crate) fn module_mut(&mut self) -> &mut JITModule {
        self.module.as_mut().expect("robigo: JITModule used after drop")
    }
}

impl Drop for Engine {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        let inner = self.inner.get_mut();
        // Drop all compiled function-pointer tables before unmapping their code.
        inner.loops.clear();
        inner.loop_sites.clear();
        inner.closures.clear();
        if let Some(module) = inner.module.take() {
            // SAFETY: `Engine` is dropped only during isolate teardown after
            // every compiled entry point has been removed from `loops` and
            // `closures` and no native JIT frame is active on the stack.
            unsafe { module.free_memory() };
        }
    }
}

impl Engine {
    /// Construct a fresh Cranelift `JITModule` for this isolate.
    fn new(cfg: Config) -> Engine {
        let mut flags = settings::builder();
        flags.set("opt_level", "speed").expect("robigo: cranelift opt_level");
        flags.set("preserve_frame_pointers", "true").expect("robigo: cranelift preserve_frame_pointers");
        let verify = cfg!(debug_assertions) || cfg.verify;
        flags.set("enable_verifier", if verify { "true" } else { "false" }).expect("robigo: cranelift enable_verifier");
        flags
            .set("regalloc_checker", if cfg.verify { "true" } else { "false" })
            .expect("robigo: cranelift regalloc_checker");
        let isa = cranelift_native::builder()
            .expect("robigo: host ISA not supported by Cranelift")
            .finish(settings::Flags::new(flags))
            .expect("robigo: cranelift ISA finish");
        let mut jb = JITBuilder::with_isa(isa, default_libcall_names());
        jb.symbol("robigo_jit_poll_check", abi::jit_poll_check as *const u8);
        jb.symbol("robigo_jit_r_pow", abi::jit_r_pow as *const u8);
        jb.symbol("robigo_jit_myfmod", abi::jit_myfmod as *const u8);
        jb.symbol("robigo_jit_myfloor", abi::jit_myfloor as *const u8);
        jb.symbol("robigo_jit_math1", abi::jit_math1 as *const u8);
        jb.symbol("robigo_jit_logbase", abi::jit_logbase as *const u8);
        jb.symbol("robigo_jit_list_set_scalar", abi::jit_list_set_scalar as *const u8);
        jb.symbol("robigo_jit_list_get_scalar", abi::jit_list_get_scalar as *const u8);
        let mut module = JITModule::new(jb);

        let ptr_ty = module.target_config().pointer_type();
        let mut sig_poll = Signature::new(module.target_config().default_call_conv);
        sig_poll.params.push(AbiParam::new(ptr_ty));
        sig_poll.returns.push(AbiParam::new(types::I32));
        let poll_check =
            module.declare_function("robigo_jit_poll_check", Linkage::Import, &sig_poll).expect("declare poll_check");

        let mut sig_ctx_f64_2 = Signature::new(module.target_config().default_call_conv);
        sig_ctx_f64_2.params.push(AbiParam::new(ptr_ty));
        sig_ctx_f64_2.params.push(AbiParam::new(types::F64));
        sig_ctx_f64_2.params.push(AbiParam::new(types::F64));
        sig_ctx_f64_2.returns.push(AbiParam::new(types::F64));
        let r_pow =
            module.declare_function("robigo_jit_r_pow", Linkage::Import, &sig_ctx_f64_2).expect("declare r_pow");
        let myfmod =
            module.declare_function("robigo_jit_myfmod", Linkage::Import, &sig_ctx_f64_2).expect("declare myfmod");
        let logbase =
            module.declare_function("robigo_jit_logbase", Linkage::Import, &sig_ctx_f64_2).expect("declare logbase");

        let mut sig_ctx_u32_f64 = Signature::new(module.target_config().default_call_conv);
        sig_ctx_u32_f64.params.push(AbiParam::new(ptr_ty));
        sig_ctx_u32_f64.params.push(AbiParam::new(types::I32));
        sig_ctx_u32_f64.params.push(AbiParam::new(types::F64));
        sig_ctx_u32_f64.returns.push(AbiParam::new(types::F64));
        let math1 =
            module.declare_function("robigo_jit_math1", Linkage::Import, &sig_ctx_u32_f64).expect("declare math1");

        let mut sig_f64_2 = Signature::new(module.target_config().default_call_conv);
        sig_f64_2.params.push(AbiParam::new(types::F64));
        sig_f64_2.params.push(AbiParam::new(types::F64));
        sig_f64_2.returns.push(AbiParam::new(types::F64));
        let myfloor =
            module.declare_function("robigo_jit_myfloor", Linkage::Import, &sig_f64_2).expect("declare myfloor");

        let mut sig_list_set = Signature::new(module.target_config().default_call_conv);
        sig_list_set.params.push(AbiParam::new(ptr_ty));
        sig_list_set.params.push(AbiParam::new(ptr_ty));
        sig_list_set.params.push(AbiParam::new(types::I64));
        sig_list_set.params.push(AbiParam::new(types::I64));
        sig_list_set.params.push(AbiParam::new(types::I32));
        sig_list_set.returns.push(AbiParam::new(types::I32));
        let list_set_scalar = module
            .declare_function("robigo_jit_list_set_scalar", Linkage::Import, &sig_list_set)
            .expect("declare list_set_scalar");

        let mut sig_list_get = Signature::new(module.target_config().default_call_conv);
        sig_list_get.params.push(AbiParam::new(ptr_ty));
        sig_list_get.params.push(AbiParam::new(types::I64));
        sig_list_get.params.push(AbiParam::new(types::I32));
        sig_list_get.params.push(AbiParam::new(ptr_ty));
        sig_list_get.returns.push(AbiParam::new(types::I32));
        let list_get_scalar = module
            .declare_function("robigo_jit_list_get_scalar", Linkage::Import, &sig_list_get)
            .expect("declare list_get_scalar");

        let cl_ctx = module.make_context();
        Engine {
            inner: RefCell::new(EngineInner {
                module: Some(module),
                builder_ctx: FunctionBuilderContext::new(),
                cl_ctx,
                helpers: Helpers {
                    poll_check,
                    r_pow,
                    myfmod,
                    myfloor,
                    math1,
                    logbase,
                    list_set_scalar,
                    list_get_scalar,
                },
                next_fn: 0,
                loops: HashMap::new(),
                loop_sites: HashMap::new(),
                closures: HashMap::new(),
                stats: Stats::default(),
            }),
        }
    }
}

/// Ensure the isolate's lazy [`Engine`] is installed on `Cx::ext`. Called ONLY
/// when a hot loop or closure is about to compile.
#[cold]
#[inline(never)]
pub(crate) fn ensure_engine(cx: &mut Cx) {
    if cx.ext::<Engine>().is_none() {
        let cfg = crate::prims::state(cx).native_jit_cfg.get();
        cx.set_ext(Engine::new(cfg));
    }
}

/// Return a snapshot of the isolate's native JIT statistics (zeros if the
/// engine was never initialized).
pub fn stats(cx: &Cx) -> Stats {
    cx.ext::<Engine>().map_or(Stats::default(), |e| e.inner.borrow().stats)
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
