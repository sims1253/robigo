//! The Cranelift engine of the Tier 1 native JIT (`docs/g3.md` §9.2, §9.3,
//! M6), and [`Cranelift`], the native tier the VM calls through
//! [`super::Tier`] when robigo-rt is built with its `jit` feature.
//!
//! # Architecture & isolate-state purity (`docs/g3.md` §11, L6)
//!
//! - Zero mutable `static`s, zero `thread_local!`s, zero background threads.
//! - [`super::Config`] is parsed once per isolate and stored on `RtState`.
//! - A tiny inline [`HotTable`] on `RtState` counts loop back-edges and
//!   closure calls with zero heap allocations at startup (`--vanilla -e 1`).
//! - [`Engine`] (holding the Cranelift `JITModule` and compiled-code tables)
//!   is lazily installed via `Cx::ext` ONLY when a loop or closure first
//!   crosses its compilation threshold — never during startup!
//! - Compiled entries are keyed by code-object stamps (`code::stamp`) rather
//!   than bare pointers, and by the numeric policy (`Cx::numeric_policy`;
//!   no compiled code depends on it today, the key keeps it so when one
//!   does), and validated against `Cx::watched_changes()` and
//!   `Cx::code_is_current()` before every entry (`docs/g3.md` §9.3).

use super::{Config, Stats, abi, apply, closures, fusion, loops};
use crate::vm::Act;
use cranelift_codegen::ir::{AbiParam, Signature, types};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::FunctionBuilderContext;
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module, default_libcall_names};
use robigo_heap::Sexp;
use robigo_rtcore::{Cx, Out, RResult, Root, Slot};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ptr::NonNull;

/// Default loop back-edge threshold before Tier 1 compilation.
pub(crate) const LOOP_THRESHOLD: u32 = 16;
/// Default closure call threshold before Tier 1 compilation.
pub(crate) const CLOSURE_THRESHOLD: u32 = 16;
/// Sentinel count marking a site statically ineligible (never re-analyzed).
pub(crate) const REJECTED: u32 = u32::MAX;

/// Size of the inline hotness counter table on `RtState` (power of 2).
const HOT_SLOTS: usize = 32;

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
    fn set_base(key: u64) -> usize {
        // SplitMix64-style single multiply; 2-way set-associative over
        // `HOT_SLOTS` (16 sets × 2 ways) so two nested hot callees (e.g.
        // `g` -> `id`, or inner + outer loops) never ping-pong evict each
        // other and stay stuck below `CLOSURE_THRESHOLD`.
        let h = key.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        (((h ^ (h >> 32)) as usize) & (HOT_SLOTS - 1)) & !1
    }

    /// Increment the counter for `key` and return the new count (or `REJECTED`
    /// if this key was already marked permanently ineligible).
    #[inline(always)]
    pub(crate) fn bump(&self, key: u64) -> u32 {
        let i0 = Self::set_base(key);
        let i1 = i0 + 1;
        let e0 = self.entries[i0].get();
        if e0.key == key {
            if e0.count == REJECTED {
                return REJECTED;
            }
            let c = e0.count.saturating_add(1);
            self.entries[i0].set(HotEntry { key, count: c, _pad: 0 });
            return c;
        }
        let e1 = self.entries[i1].get();
        if e1.key == key {
            if e1.count == REJECTED {
                return REJECTED;
            }
            let c = e1.count.saturating_add(1);
            self.entries[i1].set(HotEntry { key, count: c, _pad: 0 });
            return c;
        }
        // Never pin a `REJECTED` tombstone over an active warmup counter:
        // closures already carry `NO_NATIVE` + `MARK_NATIVE_REJECT` on their
        // headers and loops already record `LoopState::Rejected` in
        // `FeedbackVector`.
        let victim = if e1.key == 0 || e1.count == REJECTED {
            i1
        } else if e0.key == 0 || e0.count == REJECTED || e0.count <= e1.count {
            i0
        } else {
            i1
        };
        self.entries[victim].set(HotEntry { key, count: 1, _pad: 0 });
        1
    }

    /// Add `delta` to the counter for `key` (capped below [`REJECTED`]) and
    /// return the updated total, or [`REJECTED`] if already rejected.
    #[inline(always)]
    pub(crate) fn bump_by(&self, key: u64, delta: u32) -> u32 {
        let cap = REJECTED - 1;
        let i0 = Self::set_base(key);
        let i1 = i0 + 1;
        let e0 = self.entries[i0].get();
        if e0.key == key {
            if e0.count == REJECTED {
                return REJECTED;
            }
            let c = e0.count.saturating_add(delta).min(cap);
            self.entries[i0].set(HotEntry { key, count: c, _pad: 0 });
            return c;
        }
        let e1 = self.entries[i1].get();
        if e1.key == key {
            if e1.count == REJECTED {
                return REJECTED;
            }
            let c = e1.count.saturating_add(delta).min(cap);
            self.entries[i1].set(HotEntry { key, count: c, _pad: 0 });
            return c;
        }
        let c = delta.min(cap);
        let victim = if e1.key == 0 || e1.count == REJECTED {
            i1
        } else if e0.key == 0 || e0.count == REJECTED || e0.count <= e1.count {
            i0
        } else {
            i1
        };
        self.entries[victim].set(HotEntry { key, count: c, _pad: 0 });
        c
    }

    /// Remove `key` from the table so a closure that just stamped permanent
    /// header flags (`NO_NATIVE` / `MARK_NATIVE_REJECT`) frees its slot.
    #[inline(always)]
    pub(crate) fn clear(&self, key: u64) {
        let i0 = Self::set_base(key);
        if self.entries[i0].get().key == key {
            self.entries[i0].set(HotEntry { key: 0, count: 0, _pad: 0 });
            return;
        }
        let i1 = i0 + 1;
        if self.entries[i1].get().key == key {
            self.entries[i1].set(HotEntry { key: 0, count: 0, _pad: 0 });
        }
    }

    /// Mark `key` as permanently ineligible so future hits skip it in 1 load.
    #[inline(always)]
    pub(crate) fn reject(&self, key: u64) {
        let i0 = Self::set_base(key);
        let i1 = i0 + 1;
        let e0 = self.entries[i0].get();
        let e1 = self.entries[i1].get();
        let target = if e0.key == key {
            i0
        } else if e1.key == key || e1.key == 0 || e1.count == REJECTED {
            i1
        } else if e0.key == 0 || e0.count == REJECTED || e0.count <= e1.count {
            i0
        } else {
            i1
        };
        self.entries[target].set(HotEntry { key, count: REJECTED, _pad: 0 });
    }

    /// Check whether `key` is already marked rejected.
    #[inline(always)]
    pub(crate) fn is_rejected(&self, key: u64) -> bool {
        let i0 = Self::set_base(key);
        let e0 = self.entries[i0].get();
        if e0.key == key && e0.count == REJECTED {
            return true;
        }
        let e1 = self.entries[i0 + 1].get();
        e1.key == key && e1.count == REJECTED
    }
}

/// Helper `FuncId`s imported into the isolate's `JITModule`.
pub(crate) struct Helpers {
    pub poll_check: FuncId,
    pub interrupt_check: FuncId,
    pub r_pow: FuncId,
    pub myfmod: FuncId,
    pub myfloor: FuncId,
    pub hypot: FuncId,
    pub math1: FuncId,
    pub logbase: FuncId,
    pub list_set_scalar: FuncId,
    pub list_get_scalar: FuncId,
    pub super_assign_scalar: FuncId,
    pub read_free_scalar: FuncId,
}

/// One self-contained Cranelift executable-code generation (`#1332`).
///
/// Functions in a generation only emit direct calls to runtime helpers or to
/// other functions inside the *same* generation (`id`), so retiring and freeing
/// a generation at a safepoint can never leave a dangling cross-generation call.
pub(crate) struct CodeGeneration {
    pub(crate) id: u64,
    pub(crate) module: Option<JITModule>,
    pub(crate) helpers: Helpers,
    pub(crate) code_bytes: usize,
    pub(crate) fn_count: usize,
    pub(crate) last_used_epoch: u64,
    pub(crate) meta_indices: Vec<u32>,
}

impl CodeGeneration {
    fn new(id: u64, cfg: Config, use_epoch: u64) -> CodeGeneration {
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
        jb.symbol("robigo_jit_interrupt_check", abi::jit_interrupt_check as *const u8);
        jb.symbol("robigo_jit_r_pow", abi::jit_r_pow as *const u8);
        jb.symbol("robigo_jit_myfmod", abi::jit_myfmod as *const u8);
        jb.symbol("robigo_jit_myfloor", abi::jit_myfloor as *const u8);
        jb.symbol("robigo_jit_hypot", abi::jit_hypot as *const u8);
        jb.symbol("robigo_jit_math1", abi::jit_math1 as *const u8);
        jb.symbol("robigo_jit_logbase", abi::jit_logbase as *const u8);
        jb.symbol("robigo_jit_list_set_scalar", abi::jit_list_set_scalar as *const u8);
        jb.symbol("robigo_jit_list_get_scalar", abi::jit_list_get_scalar as *const u8);
        jb.symbol("robigo_jit_super_assign_scalar", abi::jit_super_assign_scalar as *const u8);
        jb.symbol("robigo_jit_read_free_scalar", abi::jit_read_free_scalar as *const u8);
        let mut module = JITModule::new(jb);

        let ptr_ty = module.target_config().pointer_type();
        let mut sig_poll = Signature::new(module.target_config().default_call_conv);
        sig_poll.params.push(AbiParam::new(ptr_ty));
        sig_poll.returns.push(AbiParam::new(types::I32));
        let poll_check =
            module.declare_function("robigo_jit_poll_check", Linkage::Import, &sig_poll).expect("declare poll_check");
        let interrupt_check = module
            .declare_function("robigo_jit_interrupt_check", Linkage::Import, &sig_poll)
            .expect("declare interrupt_check");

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
        let hypot = module.declare_function("robigo_jit_hypot", Linkage::Import, &sig_f64_2).expect("declare hypot");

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

        let mut sig_super_assign = Signature::new(module.target_config().default_call_conv);
        sig_super_assign.params.push(AbiParam::new(ptr_ty));
        sig_super_assign.params.push(AbiParam::new(types::I64));
        sig_super_assign.params.push(AbiParam::new(types::I64));
        sig_super_assign.params.push(AbiParam::new(types::I64));
        sig_super_assign.params.push(AbiParam::new(types::I32));
        sig_super_assign.returns.push(AbiParam::new(types::I32));
        let super_assign_scalar = module
            .declare_function("robigo_jit_super_assign_scalar", Linkage::Import, &sig_super_assign)
            .expect("declare super_assign_scalar");

        let mut sig_read_free = Signature::new(module.target_config().default_call_conv);
        sig_read_free.params.push(AbiParam::new(ptr_ty));
        sig_read_free.params.push(AbiParam::new(types::I64));
        sig_read_free.params.push(AbiParam::new(types::I64));
        sig_read_free.params.push(AbiParam::new(types::I32));
        sig_read_free.params.push(AbiParam::new(ptr_ty));
        sig_read_free.returns.push(AbiParam::new(types::I32));
        let read_free_scalar = module
            .declare_function("robigo_jit_read_free_scalar", Linkage::Import, &sig_read_free)
            .expect("declare read_free_scalar");

        CodeGeneration {
            id,
            module: Some(module),
            helpers: Helpers {
                poll_check,
                interrupt_check,
                r_pow,
                myfmod,
                myfloor,
                hypot,
                math1,
                logbase,
                list_set_scalar,
                list_get_scalar,
                super_assign_scalar,
                read_free_scalar,
            },
            code_bytes: 0,
            fn_count: 0,
            last_used_epoch: use_epoch,
            meta_indices: Vec::new(),
        }
    }

    #[allow(unsafe_code)]
    fn free_memory(&mut self) {
        if let Some(module) = self.module.take() {
            // SAFETY: caller guarantees all entry-point tables referencing
            // this generation are cleared, no active native frame executes in
            // this generation, and FrameStateRegistry holds no PC-map pins to it.
            unsafe { module.free_memory() };
        }
    }
}

/// Per-isolate Cranelift native JIT engine, lazily installed via `Cx::ext`.
///
/// Explicitly blocks Start Image snapshots (`impl_blocking_ext!`) because it
/// owns host-specific executable memory mappings (`#1332`).
pub struct Engine {
    pub(crate) inner: RefCell<EngineInner>,
}
robigo_rtcore::impl_blocking_ext!(Engine);

pub(crate) struct EngineInner {
    pub(crate) cfg: Config,
    pub(crate) budget_bytes: usize,
    pub(crate) gen_chunk_bytes: usize,
    pub(crate) next_gen_id: u64,
    pub(crate) use_epoch: u64,
    pub(crate) last_sweep_watched: u64,
    pub(crate) active_gen: CodeGeneration,
    pub(crate) sealed_gens: Vec<CodeGeneration>,
    pub(crate) retired_gens: Vec<CodeGeneration>,
    pub(crate) live_code_bytes: usize,
    pub(crate) retired_code_bytes: usize,
    pub(crate) builder_ctx: FunctionBuilderContext,
    pub(crate) cl_ctx: cranelift_codegen::Context,
    pub(crate) next_fn: u64,
    pub(crate) loops: HashMap<loops::LoopKey, loops::LoopEntry>,
    /// A loop site's most recent key per numeric policy.
    pub(crate) loop_sites: HashMap<(u64, usize, usize, robigo_rtcore::NumericPolicy), loops::LoopKey>,
    pub(crate) closures: HashMap<closures::ClosureKey, closures::ClosureEntry>,
    pub(crate) opt_closures:
        crate::feedback::FastMap<super::opt_tier::OptClosureKey, std::rc::Rc<super::opt_tier::CompiledOptClosure>>,
    pub(crate) fused_vecs: crate::feedback::FastMap<(u64, usize), fusion::FusedEntry>,
    pub(crate) stats: Stats,
}

fn chunk_bytes_for_budget(budget_bytes: usize) -> usize {
    (budget_bytes / 4).clamp(512, 4 * 1024 * 1024)
}

impl EngineInner {
    #[inline]
    pub(crate) fn module_ref(&self) -> &JITModule {
        self.active_gen.module.as_ref().expect("robigo: JITModule used after drop")
    }

    #[inline]
    pub(crate) fn module_mut(&mut self) -> &mut JITModule {
        self.active_gen.module.as_mut().expect("robigo: JITModule used after drop")
    }

    #[inline]
    pub(crate) fn helpers(&self) -> &Helpers {
        &self.active_gen.helpers
    }

    #[inline]
    pub(crate) fn active_gen_id(&self) -> u64 {
        self.active_gen.id
    }

    pub(crate) fn set_budget_bytes(&mut self, budget_bytes: usize) {
        self.budget_bytes = budget_bytes.max(512);
        self.gen_chunk_bytes = chunk_bytes_for_budget(self.budget_bytes);
        self.cfg.budget_bytes = self.budget_bytes;
    }

    /// Record a freshly finalized function in `active_gen` and update live byte
    /// accounting (`#1209`, `#1332`).
    pub(crate) fn register_compiled_fn(&mut self, code_bytes: usize, meta_idx: u32) {
        self.use_epoch = self.use_epoch.wrapping_add(1);
        self.active_gen.code_bytes += code_bytes;
        self.active_gen.fn_count += 1;
        self.active_gen.last_used_epoch = self.use_epoch;
        if meta_idx != crate::framestate::NO_INDEX {
            self.active_gen.meta_indices.push(meta_idx);
        }
        self.live_code_bytes += code_bytes;
        self.stats.total_code_bytes += code_bytes as u64;
        self.stats.live_code_bytes = self.live_code_bytes as u64;
    }

    /// Bump the LRU use-epoch for generation `gen_id` when a compiled loop or
    /// closure executes.
    #[inline]
    pub(crate) fn touch_gen(&mut self, gen_id: u64) {
        self.use_epoch = self.use_epoch.wrapping_add(1);
        let ep = self.use_epoch;
        if self.active_gen.id == gen_id {
            self.active_gen.last_used_epoch = ep;
            return;
        }
        for g in &mut self.sealed_gens {
            if g.id == gen_id {
                g.last_used_epoch = ep;
                return;
            }
        }
    }

    /// Seal `active_gen` into `sealed_gens` and open a fresh writable generation.
    fn rollover_active_gen(&mut self) {
        let new_id = self.next_gen_id;
        self.next_gen_id += 1;
        self.use_epoch = self.use_epoch.wrapping_add(1);
        let fresh = CodeGeneration::new(new_id, self.cfg, self.use_epoch);
        let prev = std::mem::replace(&mut self.active_gen, fresh);
        if prev.code_bytes > 0 || prev.fn_count > 0 {
            self.sealed_gens.push(prev);
        } else {
            let mut empty = prev;
            empty.free_memory();
        }
    }

    /// Remove all `loops`, `loop_sites`, and `closures` entries referencing `gen_id`.
    fn unlink_generation(&mut self, gen_id: u64) {
        self.loops.retain(|_, entry| match entry {
            loops::LoopEntry::Compiled(cl) => cl.gen_id != gen_id,
            loops::LoopEntry::Rejected => true,
        });
        self.loop_sites.retain(|_, k| self.loops.contains_key(k));
        self.closures.retain(|_, entry| match entry {
            closures::ClosureEntry::Compiled(cc) => cc.gen_id != gen_id,
            closures::ClosureEntry::Rejected | closures::ClosureEntry::ApplyRejected => true,
        });
        self.opt_closures.retain(|_, oc| oc.gen_id != gen_id);
        self.fused_vecs.retain(|_, entry| match entry {
            fusion::FusedEntry::Compiled(cf) => cf.gen_id != gen_id,
            fusion::FusedEntry::Rejected => true,
        });
    }

    /// True if any currently live compiled loop, closure, or fused vector kernel references `gen_id`.
    fn has_live_entries(&self, gen_id: u64) -> bool {
        self.loops.values().any(|e| matches!(e, loops::LoopEntry::Compiled(cl) if cl.gen_id == gen_id))
            || self.closures.values().any(|e| matches!(e, closures::ClosureEntry::Compiled(cc) if cc.gen_id == gen_id))
            || self.opt_closures.values().any(|oc| oc.gen_id == gen_id)
            || self.fused_vecs.values().any(|e| matches!(e, fusion::FusedEntry::Compiled(cf) if cf.gen_id == gen_id))
    }

    /// Sweep entries invalidated by `watched != cur_watched` and move any
    /// unreferenced generation into `retired_gens`.
    fn sweep_invalidated(&mut self, cur_watched: u64) {
        self.last_sweep_watched = cur_watched;
        self.loops.retain(|_, entry| match entry {
            loops::LoopEntry::Compiled(cl) => cl.watched == cur_watched,
            loops::LoopEntry::Rejected => true,
        });
        self.loop_sites.retain(|_, k| self.loops.contains_key(k));
        self.closures.retain(|_, entry| match entry {
            closures::ClosureEntry::Compiled(cc) => cc.watched == cur_watched,
            closures::ClosureEntry::Rejected | closures::ClosureEntry::ApplyRejected => true,
        });
        self.opt_closures.retain(|_, oc| oc.watched == cur_watched);
        self.fused_vecs.retain(|_, entry| match entry {
            fusion::FusedEntry::Compiled(cf) => cf.watched == cur_watched,
            fusion::FusedEntry::Rejected => true,
        });

        // Retire any sealed generation with zero remaining live entries.
        let mut keep_sealed = Vec::with_capacity(self.sealed_gens.len());
        let old_sealed = std::mem::take(&mut self.sealed_gens);
        for g in old_sealed {
            if self.has_live_entries(g.id) {
                keep_sealed.push(g);
            } else {
                self.live_code_bytes = self.live_code_bytes.saturating_sub(g.code_bytes);
                self.retired_code_bytes += g.code_bytes;
                self.retired_gens.push(g);
            }
        }
        self.sealed_gens = keep_sealed;

        // If `active_gen` itself has compiled bytes but zero live entries left
        // (everything in it was invalidated), retire it immediately too!
        if self.active_gen.code_bytes > 0 && !self.has_live_entries(self.active_gen.id) {
            let new_id = self.next_gen_id;
            self.next_gen_id += 1;
            self.use_epoch = self.use_epoch.wrapping_add(1);
            let fresh = CodeGeneration::new(new_id, self.cfg, self.use_epoch);
            let dead = std::mem::replace(&mut self.active_gen, fresh);
            self.live_code_bytes = self.live_code_bytes.saturating_sub(dead.code_bytes);
            self.retired_code_bytes += dead.code_bytes;
            self.retired_gens.push(dead);
        }
        self.stats.live_code_bytes = self.live_code_bytes as u64;
        self.stats.retired_code_bytes = self.retired_code_bytes as u64;
    }

    /// Enforce generation rollover, invalidation retirement, and the executable-
    /// memory budget before compiling a new function (`#1332`).
    ///
    /// Returns [`PrepareOutcome::Proceed`] if compilation may emit into
    /// `active_gen`, or [`PrepareOutcome::Deferred`] if total live + retired
    /// executable memory exceeds the hard ceiling (`2 * budget_bytes`) awaiting
    /// a safepoint to reclaim retired generations. Callers MUST NOT permanently
    /// cache a rejection on `Deferred`.
    pub(crate) fn prepare_for_compile(&mut self, cx: &Cx) -> PrepareOutcome {
        let cur_watched = cx.watched_changes();
        if cur_watched != self.last_sweep_watched || self.live_code_bytes >= self.budget_bytes {
            self.sweep_invalidated(cur_watched);
        }

        if self.active_gen.code_bytes >= self.gen_chunk_bytes {
            self.rollover_active_gen();
        }

        // Evict coldest off-stack sealed generations until live executable bytes
        // fit within `budget_bytes`. Generations with active frames on
        // `RtState::active_native` are never unlinked so post-call deopt maps
        // remain intact until those frames return.
        let active_metas = crate::framestate::active_native_meta_indices(cx);
        let active_set: std::collections::HashSet<u32> = active_metas.into_iter().collect();
        while self.live_code_bytes >= self.budget_bytes {
            if self.sealed_gens.is_empty() {
                if self.active_gen.code_bytes > 0 {
                    self.rollover_active_gen();
                } else {
                    break;
                }
            }
            let victim_idx = self
                .sealed_gens
                .iter()
                .enumerate()
                .filter(|(_, g)| active_set.is_empty() || !g.meta_indices.iter().any(|m| active_set.contains(m)))
                .min_by_key(|(_, g)| g.last_used_epoch)
                .map(|(i, _)| i);
            let Some(idx) = victim_idx else {
                break;
            };
            let victim = self.sealed_gens.remove(idx);
            self.unlink_generation(victim.id);
            self.live_code_bytes = self.live_code_bytes.saturating_sub(victim.code_bytes);
            self.retired_code_bytes += victim.code_bytes;
            self.retired_gens.push(victim);
        }

        self.stats.live_code_bytes = self.live_code_bytes as u64;
        self.stats.retired_code_bytes = self.retired_code_bytes as u64;

        if !self.retired_gens.is_empty() {
            cx.request_jit_retire();
        }

        // Hard safety cap: if retired or on-stack generations have not yet
        // reached a safe epoch to reclaim and total live + retired code exceeds
        // 2x budget, defer new compiles without permanently rejecting the site.
        if self.live_code_bytes.saturating_add(self.retired_code_bytes) <= self.budget_bytes.saturating_mul(2) {
            PrepareOutcome::Proceed
        } else {
            PrepareOutcome::Deferred
        }
    }
}

/// Outcome of [`EngineInner::prepare_for_compile`] (`#1332`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrepareOutcome {
    /// Budget admitted: emit into `active_gen`.
    Proceed,
    /// Over the hard cap awaiting safepoint reclamation: callers must bail
    /// without caching a permanent rejection so the site retries later.
    Deferred,
}

impl Drop for Engine {
    fn drop(&mut self) {
        let inner = self.inner.get_mut();
        // Drop all compiled function-pointer tables before unmapping their code.
        inner.loops.clear();
        inner.loop_sites.clear();
        inner.closures.clear();
        inner.opt_closures.clear();
        inner.fused_vecs.clear();
        inner.active_gen.free_memory();
        for g in &mut inner.sealed_gens {
            g.free_memory();
        }
        inner.sealed_gens.clear();
        for g in &mut inner.retired_gens {
            g.free_memory();
        }
        inner.retired_gens.clear();
    }
}

impl Engine {
    /// Construct a fresh generational Cranelift JIT engine for this isolate.
    fn new(cfg: Config, cur_watched: u64) -> Engine {
        let budget_bytes = cfg.budget_bytes.max(512);
        let gen_chunk_bytes = chunk_bytes_for_budget(budget_bytes);
        let active_gen = CodeGeneration::new(1, cfg, 0);
        let cl_ctx = active_gen.module.as_ref().expect("fresh module").make_context();
        Engine {
            inner: RefCell::new(EngineInner {
                cfg,
                budget_bytes,
                gen_chunk_bytes,
                next_gen_id: 2,
                use_epoch: 0,
                last_sweep_watched: cur_watched,
                active_gen,
                sealed_gens: Vec::new(),
                retired_gens: Vec::new(),
                live_code_bytes: 0,
                retired_code_bytes: 0,
                builder_ctx: FunctionBuilderContext::new(),
                cl_ctx,
                next_fn: 0,
                loops: HashMap::new(),
                loop_sites: HashMap::new(),
                closures: HashMap::new(),
                opt_closures: crate::feedback::FastMap::default(),
                fused_vecs: crate::feedback::FastMap::default(),
                stats: Stats::default(),
            }),
        }
    }
}

/// Safepoint callback (`Cx::set_jit_retire_tick`) reclaiming retired native
/// code generations whose return addresses are no longer on `RtState::active_native`
/// and when `FrameStateRegistry` holds no active PC-map pins (`#1332`).
#[cold]
#[inline(never)]
pub(crate) fn reclaim_at_safepoint(cx: &mut Cx) {
    if crate::framestate::registry(cx).is_some_and(|reg| reg.is_pc_map_pinned()) {
        return;
    }
    let Some(eng) = cx.ext::<Engine>() else {
        return;
    };
    let Ok(mut inner) = eng.inner.try_borrow_mut() else {
        return;
    };
    if inner.retired_gens.is_empty() {
        return;
    }
    let active_metas = crate::framestate::active_native_meta_indices(cx);
    let active_set: std::collections::HashSet<u32> = active_metas.into_iter().collect();
    let mut still_pinned = Vec::new();
    let mut to_free = Vec::new();
    for g in inner.retired_gens.drain(..) {
        let on_stack = !active_set.is_empty() && g.meta_indices.iter().any(|m| active_set.contains(m));
        if on_stack {
            still_pinned.push(g);
        } else {
            to_free.push(g);
        }
    }
    inner.retired_gens = still_pinned;
    let reg = crate::framestate::registry(cx);
    for mut g in to_free {
        if let Some(reg) = reg {
            reg.retire_metas(&g.meta_indices);
        }
        let bytes = g.code_bytes;
        inner.retired_code_bytes = inner.retired_code_bytes.saturating_sub(bytes);
        inner.stats.retired_code_bytes = inner.retired_code_bytes as u64;
        inner.stats.reclaimed_code_bytes += bytes as u64;
        inner.stats.reclaimed_generations += 1;
        g.free_memory();
    }
}

/// Ensure the isolate's lazy [`Engine`] and [`crate::framestate::FrameStateRegistry`]
/// are installed on `Cx::ext`. Called ONLY when a hot loop or closure is about to compile.
#[cold]
#[inline(never)]
pub(crate) fn ensure_engine(cx: &mut Cx) {
    crate::framestate::ensure_registry(cx);
    if cx.ext::<Engine>().is_none() {
        let cfg = crate::prims::state(cx).native_jit_cfg.get();
        let watched = cx.watched_changes();
        cx.set_ext(Engine::new(cfg, watched));
        cx.set_jit_retire_tick(Some(reclaim_at_safepoint));
    }
}

/// Extract exact native code byte count, non-zero PC-map span size, and sorted
/// `(native_offset, vm_pc)` source-location entries from Cranelift's
/// `Context::compiled_code` (`#1330`, `#1209`).
pub(crate) fn extract_compiled_pc_map(cl_ctx: &cranelift_codegen::Context) -> (usize, usize, Vec<(u32, u32)>) {
    let Some(cc) = cl_ctx.compiled_code() else {
        return (0, 1, Vec::new());
    };
    let code_bytes = cc.code_buffer().len();
    let size = code_bytes.max(1);
    let base = cl_ctx.func.params.base_srcloc();
    let srclocs = cc
        .buffer
        .get_srclocs_sorted()
        .iter()
        .filter_map(|loc| {
            let abs = if loc.loc.is_rel() { loc.loc.relocate(base) } else { loc.loc.as_abs() };
            (!abs.is_default()).then_some((loc.start, abs.bits()))
        })
        .collect();
    (code_bytes, size, srclocs)
}

/// The native tier with the engine: [`super::Active`] under the `jit`
/// feature.
pub struct Cranelift;

impl super::Tier for Cranelift {
    type Hot = HotTable;

    #[inline(always)]
    fn on_backjmp(cx: &mut Cx, act: &mut Act, target: usize, backjmp_pc: usize) -> RResult<usize> {
        loops::on_backjmp(cx, act, target, backjmp_pc)
    }

    #[inline(always)]
    unsafe fn may_be_native(fun: Sexp) -> bool {
        // SAFETY: the trait's contract is the function's.
        unsafe { closures::may_be_native(fun) }
    }

    #[inline(always)]
    unsafe fn try_call(cx: &mut Cx, act: &Act, out_slot: NonNull<Slot>, fun: Sexp, call: Sexp) -> RResult<bool> {
        // SAFETY: the trait's contract is the function's.
        unsafe { closures::try_call(cx, act, out_slot, fun, call) }
    }

    #[inline(always)]
    fn try_apply<'o>(
        cx: &mut Cx,
        call: Root<'_>,
        fun: Root<'_>,
        rho: Root<'_>,
        x: Root<'_>,
        ind: Root<'_>,
        out: Out<'o>,
    ) -> RResult<Option<Out<'o>>> {
        apply::try_apply_native_closure(cx, call, fun, rho, x, ind, out)
    }

    #[inline(always)]
    fn apply_batch() -> Option<robigo_rtbuiltins::apply::ApplyBatch> {
        Some(robigo_rtbuiltins::apply::ApplyBatch { vapply: apply::batch_vapply, lapply: apply::batch_lapply })
    }

    #[inline(always)]
    fn try_fuse_vec(cx: &mut Cx, act: &mut Act, pc: usize) -> RResult<Option<usize>> {
        fusion::try_fuse_vec(cx, act, pc)
    }

    fn stats(cx: &Cx) -> Stats {
        let mut s = cx.ext::<Engine>().map_or(Stats::default(), |e| e.inner.borrow().stats);
        if let Some(rc) = cx.ext::<super::RejectCounters>() {
            let r = rc.inner.borrow();
            s.loops_rejected += r.loops_rejected;
            s.closures_rejected += r.closures_rejected;
            s.analyze_ns += r.analyze_ns;
            for i in 0..super::RejectReason::COUNT {
                s.loop_rejections[i] += r.loop_rejections[i];
                s.closure_rejections[i] += r.closure_rejections[i];
            }
        }
        s
    }
}
