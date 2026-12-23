//! Shared logical `FrameState` and PC-mapping metadata across the bytecode VM
//! and Tier 1 Cranelift `native_jit` (`#1330`).
//!
//! # Two-layer design
//!
//! Metadata is kept strictly out-of-band from immutable `Code` instruction
//! blobs (`#1274`) and cleanly separated into two layers:
//!
//! 1. **Layer 1 — Lightweight immutable PC / source identity**
//!    ([`SourceSpan`], [`LogicalFrameId`], [`PcSpanEntry`], [`InlineSite`],
//!    [`NativePcRange`]): designed for lock-free, allocation-free lookup by
//!    sampling profilers (`#138` `Rprof`), debuggers (`#148` DAP), and stack
//!    walkers (`debug::print_where`, `walk_logical_stack`).
//!    Compiled native code ranges are published into an immutable sorted slab
//!    pointer (`Cell<(*const NativePcRange, usize)>`) updated only at compile
//!    time; old slabs stay live for the isolate's lifetime so lookups never
//!    borrow a `RefCell` and never allocate.
//! 2. **Layer 2 — Extensible deoptimization materialization recipes**
//!    ([`ValueLoc`], [`SlotRecipe`], [`DeoptRecipe`], [`DeoptTable`]):
//!    cold side-table entries indexed from Layer 1 (`deopt_recipe_idx`) so
//!    Tier 1 / G8 (`#1277`) deoptimization can materialize live VM registers,
//!    closure locals, and virtual sequences without burdening sampling paths.
//!
//! # Zero hot-path overhead for native leaf closures
//!
//! Tier 1 compiled closures (`native_jit/closures.rs`) do not push `RCNTXT` or
//! `Act` frames on recursive native calls. Instead, VM->native transitions
//! push a tiny stack-allocated [`ActiveNativeFrame`] onto `RtState::active_native`
//! once per transition (2 pointer writes on entry, 1 on drop; 0 extra
//! instructions inside recursive native code or tight loops). Stack walkers
//! splice these active native frames (plus their recursive depth from
//! `JitCtx::depth_budget`) seamlessly above the `RCNTXT` chain.
//!
//! # Persistence policy
//!
//! [`FrameStateRegistry`] is an isolate extension with
//! `robigo_rtcore::impl_rebuilt_ext!` — it holds no heap `Sexp`s (only
//! `code_stamp: u64`, interned strings, and finalized native PC ranges) and is
//! lazily installed only when native code is compiled, so startup and Start
//! Image capture/restore pay zero cost.

use crate::code::View;
use crate::ir::Op;
use robigo_heap::types::*;
use robigo_rtcore::{Char, ContextId, Cx, Ref, ctxt};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

/// Sentinel index meaning "no parent inline site" or "no deopt recipe".
pub const NO_INDEX: u32 = u32::MAX;

/// Compact source location span referencing an interned filename ID in
/// [`FrameStateRegistry`] (`file_id == 0` means unknown/no `srcfile`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SourceSpan {
    pub file_id: u32,
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
}

impl SourceSpan {
    pub const UNKNOWN: SourceSpan = SourceSpan { file_id: 0, line: 0, col: 0, end_line: 0, end_col: 0 };

    #[inline]
    pub const fn is_known(self) -> bool {
        self.file_id != 0 || self.line != 0
    }
}

/// Stable logical identity of an R closure or script code object across VM,
/// `native_jit`, profiling (`#138`), debugging (`#148`), and event tracing
/// (`#5`). Uses `code_stamp` rather than raw `Sexp` addresses so identities
/// survive moving GC (`docs/g3.md` §9.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LogicalFrameId {
    pub code_stamp: u64,
    pub name_id: u32,
    pub span: SourceSpan,
}

/// Kind of compiled native code region described by [`NativeCodeMeta`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum NativeCodeKind {
    Closure = 0,
    Loop = 1,
}

/// Layer 1 sorted PC-mapping entry inside a compiled native function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcSpanEntry {
    /// Byte offset from `NativeCodeMeta::start_pc` (sorted ascending).
    pub native_offset: u32,
    /// Logical VM instruction index in the originating `Code` object.
    pub vm_pc: u32,
    /// Source span active at `vm_pc` (resolved from `Op::SetSrcref` at compile time).
    pub span: SourceSpan,
    /// Index into `NativeCodeMeta::inline_sites`, or [`NO_INDEX`] if outermost.
    pub inline_parent: u32,
    /// Index into `NativeCodeMeta::deopt.recipes`, or [`NO_INDEX`] if none.
    pub deopt_recipe_idx: u32,
}

/// Describes one inlined callee frame inside a native function (for G8
/// cross-closure inlining and multi-frame sampling/stack reconstruction).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InlineSite {
    pub frame: LogicalFrameId,
    pub call_vm_pc: u32,
    pub call_span: SourceSpan,
    /// Parent inline site index, or [`NO_INDEX`] if directly inlined into the root.
    pub parent: u32,
}

// ---- Layer 2: Extensible Deoptimization Materialization Recipes (G8 #1277) ----

/// Where a live logical R value resides at a deoptimization safepoint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ValueLoc {
    /// Known scalar double constant.
    ConstReal(f64),
    /// Known scalar integer constant.
    ConstInt(i32),
    /// Known scalar logical constant.
    ConstLgl(i32),
    /// Known `NULL` constant.
    ConstNil,
    /// Already materialized in VM register `r`.
    VmReg(u16),
    /// Held in closure local/formal slot `slot`.
    FrameSlot(u16),
    /// Held in native loop `scalars` / `regs_out` spill buffer at index `idx`.
    SpillSlot(u16),
    /// Native stack spill offset relative to frame pointer (reserved for G8).
    StackOffset(i32),
    /// Hardware register identifier (reserved for G8).
    RegId(u8),
    /// Virtual arithmetic sequence `start:end` / slice materialized on deopt.
    VirtualSeq { start_slot: u16, len_slot: u16, step_slot: u16 },
}

/// Materialization recipe for a single logical VM register or closure slot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlotRecipe {
    pub vm_reg: u16,
    /// `native_jit::abi::JType` discriminant, or `0xFF` for boxed `Sexp`.
    pub jtype: u8,
    pub loc: ValueLoc,
}

/// Complete Layer 2 materialization recipe for resuming the VM at `vm_pc`.
#[derive(Clone, Debug, PartialEq)]
pub struct DeoptRecipe {
    pub vm_pc: u32,
    pub frame: LogicalFrameId,
    /// Visibility state (`VIS_KEEP = 0`, `VIS_TRUE = 1`, `VIS_FALSE = 2`).
    pub visible: u8,
    pub slots: Box<[SlotRecipe]>,
}

/// Layer 2 table of deoptimization materialization recipes for one native unit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeoptTable {
    pub recipes: Box<[DeoptRecipe]>,
}

impl DeoptTable {
    pub fn empty() -> Self {
        Self { recipes: Box::new([]) }
    }

    #[inline]
    pub fn get(&self, idx: u32) -> Option<&DeoptRecipe> {
        if idx == NO_INDEX { None } else { self.recipes.get(idx as usize) }
    }

    /// Find the recipe for an exact `vm_pc`.
    pub fn find_by_vm_pc(&self, vm_pc: u32) -> Option<(u32, &DeoptRecipe)> {
        self.recipes.iter().enumerate().find(|(_, r)| r.vm_pc == vm_pc).map(|(i, r)| (i as u32, r))
    }
}

/// Complete side-table metadata for one finalized native JIT function.
#[derive(Debug)]
pub struct NativeCodeMeta {
    pub start_pc: usize,
    pub end_pc: usize,
    pub kind: NativeCodeKind,
    pub frame: LogicalFrameId,
    /// Layer 1: sorted ascending by `native_offset`.
    pub pc_map: Box<[PcSpanEntry]>,
    /// Layer 1: inlined callee chain table.
    pub inline_sites: Box<[InlineSite]>,
    /// Layer 2: extensible deoptimization materialization recipes.
    pub deopt: DeoptTable,
}

impl NativeCodeMeta {
    /// Binary-search the Layer 1 `pc_map` for a native instruction pointer `ip`
    /// inside `start_pc..end_pc` (lock-free, allocation-free).
    #[inline]
    pub fn lookup_offset(&self, offset: u32) -> Option<&PcSpanEntry> {
        if self.pc_map.is_empty() {
            return None;
        }
        let idx = self.pc_map.partition_point(|e| e.native_offset <= offset);
        if idx == 0 { Some(&self.pc_map[0]) } else { Some(&self.pc_map[idx - 1]) }
    }
}

/// Compact sorted range entry stored in the lock-free lookup slab.
#[derive(Clone, Copy, Debug)]
pub struct NativePcRange {
    pub start_pc: usize,
    pub end_pc: usize,
    pub meta_idx: u32,
    pub meta_ptr: *const NativeCodeMeta,
}

/// Result of a lock-free, allocation-free native PC lookup.
#[derive(Clone, Copy, Debug)]
pub struct ResolvedNativePc<'a> {
    pub meta_idx: u32,
    pub meta: &'a NativeCodeMeta,
    pub entry: Option<&'a PcSpanEntry>,
}

/// Per-isolate `FrameState` & PC-mapping side-table registry.
///
/// Rebuilt empty on Start Image load (zero startup cost, never blocks
/// snapshots, holds no heap `Sexp`s).
pub struct FrameStateRegistry {
    /// Lock-free sorted range slice pointer for allocation-free / signal-safe
    /// binary search in [`Self::lookup_native_pc`].
    sorted_ranges: Cell<(*const NativePcRange, usize)>,
    /// Backing slabs for `sorted_ranges`. When `pc_map_pins == 0`, superseded
    /// slabs are dropped at the next `register_native` or `retire_metas` swap so
    /// slab memory stays bounded (`#1332`); while any [`PcMapPinGuard`] is live,
    /// slabs are retained so profiler/debugger lookups remain valid until unpin.
    range_slabs: RefCell<Vec<Box<[NativePcRange]>>>,
    /// Stable boxed `NativeCodeMeta` entries indexed by `meta_idx`.
    /// Each live entry keeps a stable heap address across `Vec` growth because
    /// `NativePcRange.meta_ptr` holds a raw pointer into the `Box`. Retired
    /// generations replace their slots with `None` at safepoints (`#1332`).
    #[allow(clippy::vec_box)]
    metas: RefCell<Vec<Option<Box<NativeCodeMeta>>>>,
    /// Number of active profiler/debugger PC-map pins preventing safepoint
    /// reclamation of retired native code generations (`#1332`).
    pc_map_pins: std::rc::Rc<Cell<u32>>,
    /// Interned source filenames (`0` = `""` / unknown).
    files: RefCell<InternTable>,
    /// Interned frame/function names (`0` = `"<anonymous>"`).
    names: RefCell<InternTable>,
}

struct InternTable {
    strings: Vec<String>,
    by_str: HashMap<String, u32>,
}

impl InternTable {
    fn new(zero: &str) -> Self {
        let mut by_str = HashMap::new();
        by_str.insert(zero.to_string(), 0);
        Self { strings: vec![zero.to_string()], by_str }
    }

    fn intern(&mut self, s: &str) -> u32 {
        if let Some(&id) = self.by_str.get(s) {
            return id;
        }
        let id = self.strings.len() as u32;
        self.strings.push(s.to_string());
        self.by_str.insert(s.to_string(), id);
        id
    }

    fn get(&self, id: u32) -> Option<&str> {
        self.strings.get(id as usize).map(String::as_str)
    }
}

impl Default for FrameStateRegistry {
    fn default() -> Self {
        Self {
            sorted_ranges: Cell::new((std::ptr::null(), 0)),
            range_slabs: RefCell::new(Vec::new()),
            metas: RefCell::new(Vec::new()),
            pc_map_pins: std::rc::Rc::new(Cell::new(0)),
            files: RefCell::new(InternTable::new("")),
            names: RefCell::new(InternTable::new("<anonymous>")),
        }
    }
}

robigo_rtcore::impl_rebuilt_ext!(FrameStateRegistry);

impl FrameStateRegistry {
    /// Intern a source filename and return its compact `file_id` (`0` for `""`).
    pub fn intern_file(&self, path: &str) -> u32 {
        if path.is_empty() {
            return 0;
        }
        self.files.borrow_mut().intern(path)
    }

    /// Intern a logical function/closure name and return its compact `name_id`.
    pub fn intern_name(&self, name: &str) -> u32 {
        if name.is_empty() {
            return 0;
        }
        self.names.borrow_mut().intern(name)
    }

    /// Resolve a `file_id` back to a filename string (`None` for `0`/unknown).
    pub fn file_name(&self, file_id: u32) -> Option<String> {
        if file_id == 0 {
            return None;
        }
        self.files.borrow().get(file_id).map(str::to_string)
    }

    /// Resolve a `name_id` back to a frame name string.
    pub fn frame_name(&self, name_id: u32) -> String {
        self.names.borrow().get(name_id).unwrap_or("<anonymous>").to_string()
    }

    /// Register finalized native code metadata and atomically publish a fresh
    /// sorted range slab for lock-free PC lookups. Returns `meta_idx`.
    pub fn register_native(&self, meta: NativeCodeMeta) -> u32 {
        let mut metas = self.metas.borrow_mut();
        let meta_idx = metas.len() as u32;
        let boxed = Box::new(meta);
        let meta_ptr: *const NativeCodeMeta = &*boxed;
        let range = NativePcRange { start_pc: boxed.start_pc, end_pc: boxed.end_pc, meta_idx, meta_ptr };
        metas.push(Some(boxed));

        let mut new_ranges = Vec::with_capacity(metas.len());
        let (old_ptr, old_len) = self.sorted_ranges.get();
        if !old_ptr.is_null() && old_len > 0 {
            #[allow(unsafe_code)]
            // SAFETY: `old_ptr` points to an immutable slab owned by `self.range_slabs`.
            let old_slice = unsafe { std::slice::from_raw_parts(old_ptr, old_len) };
            new_ranges.extend_from_slice(old_slice);
        }
        let pos = new_ranges.partition_point(|r| r.start_pc < range.start_pc);
        new_ranges.insert(pos, range);
        let slab = new_ranges.into_boxed_slice();
        let slab_ptr = slab.as_ptr();
        let slab_len = slab.len();
        let mut slabs = self.range_slabs.borrow_mut();
        slabs.push(slab);
        self.sorted_ranges.set((slab_ptr, slab_len));
        // When no PC-map pin is active, drop superseded slabs so long-running
        // sessions compiling many functions keep slab memory bounded (#1332).
        if self.pc_map_pins.get() == 0 && slabs.len() > 1 {
            let keep = slabs.pop().expect("just pushed");
            slabs.clear();
            slabs.push(keep);
        }
        meta_idx
    }

    /// Pin all currently registered PC maps and `NativeCodeMeta` entries so
    /// safepoint code retirement (`#1332`) defers reclamation until the
    /// returned owned guard drops.
    pub fn pin_pc_maps(&self) -> PcMapPinGuard {
        self.pc_map_pins.set(self.pc_map_pins.get().saturating_add(1));
        PcMapPinGuard { pins: std::rc::Rc::clone(&self.pc_map_pins) }
    }

    /// Whether any profiler/debugger currently holds a PC-map pin (`#1332`).
    #[inline]
    pub fn is_pc_map_pinned(&self) -> bool {
        self.pc_map_pins.get() > 0
    }

    /// Remove `retired_indices` from the live sorted PC-range slab and free
    /// their [`NativeCodeMeta`] boxes at a safepoint (`#1332`).
    ///
    /// No-ops defensively if `self.is_pc_map_pinned()` is true. Caller must
    /// guarantee (e.g. via [`active_native_meta_indices`]) that no
    /// [`ActiveNativeFrame`] references any index in `retired_indices`.
    pub fn retire_metas(&self, retired_indices: &[u32]) {
        if retired_indices.is_empty() || self.is_pc_map_pinned() {
            return;
        }
        let (old_ptr, old_len) = self.sorted_ranges.get();
        if !old_ptr.is_null() && old_len > 0 {
            #[allow(unsafe_code)]
            // SAFETY: `old_ptr` points to the current slab owned by `self.range_slabs`.
            let old_slice = unsafe { std::slice::from_raw_parts(old_ptr, old_len) };
            let mut retired = retired_indices.to_vec();
            retired.sort_unstable();
            let new_ranges: Vec<NativePcRange> =
                old_slice.iter().copied().filter(|r| retired.binary_search(&r.meta_idx).is_err()).collect();
            if new_ranges.is_empty() {
                self.sorted_ranges.set((std::ptr::null(), 0));
                self.range_slabs.borrow_mut().clear();
            } else {
                let slab = new_ranges.into_boxed_slice();
                let slab_ptr = slab.as_ptr();
                let slab_len = slab.len();
                let mut slabs = self.range_slabs.borrow_mut();
                slabs.push(slab);
                self.sorted_ranges.set((slab_ptr, slab_len));
                if slabs.len() > 1 {
                    let drop_count = slabs.len() - 1;
                    slabs.drain(..drop_count);
                }
            }
        }
        let mut metas = self.metas.borrow_mut();
        for &idx in retired_indices {
            if let Some(slot) = metas.get_mut(idx as usize) {
                *slot = None;
            }
        }
    }

    /// Lock-free, allocation-free lookup of a native instruction pointer `ip`.
    #[inline]
    pub fn lookup_native_pc(&self, ip: usize) -> Option<ResolvedNativePc<'_>> {
        let (ptr, len) = self.sorted_ranges.get();
        if ptr.is_null() || len == 0 {
            return None;
        }
        #[allow(unsafe_code)]
        // SAFETY: `ptr` points into an immutable slab owned by `self.range_slabs`
        // that remains live until a safepoint retires it with zero active pins;
        // each `meta_ptr` points into a live `Box<NativeCodeMeta>` in `self.metas`.
        let ranges = unsafe { std::slice::from_raw_parts(ptr, len) };
        let idx = ranges.partition_point(|r| r.start_pc <= ip);
        if idx == 0 {
            return None;
        }
        let r = ranges[idx - 1];
        if ip < r.start_pc || ip >= r.end_pc {
            return None;
        }
        #[allow(unsafe_code)]
        // SAFETY: `r.meta_ptr` points to a live boxed `NativeCodeMeta` owned by `self.metas`.
        let meta = unsafe { &*r.meta_ptr };
        let offset = (ip - r.start_pc) as u32;
        let entry = meta.lookup_offset(offset);
        Some(ResolvedNativePc { meta_idx: r.meta_idx, meta, entry })
    }

    /// Direct metadata lookup by `meta_idx` (e.g. from [`ActiveNativeFrame`]).
    #[inline]
    pub fn meta_by_index(&self, meta_idx: u32) -> Option<*const NativeCodeMeta> {
        let metas = self.metas.borrow();
        metas.get(meta_idx as usize).and_then(|opt| opt.as_deref().map(|b| b as *const NativeCodeMeta))
    }

    /// Number of currently live (non-retired) registered native code units.
    pub fn live_native_count(&self) -> usize {
        self.metas.borrow().iter().filter(|m| m.is_some()).count()
    }

    /// Total number of native metadata slots allocated (including retired slots).
    pub fn native_count(&self) -> usize {
        self.metas.borrow().len()
    }
}

/// Owned RAII pin protecting [`FrameStateRegistry`] PC maps and retired native
/// code generations from safepoint reclamation while held (`#1332`).
#[must_use = "the pin ends when this guard drops; dropping it at once makes it a no-op"]
pub struct PcMapPinGuard {
    pins: std::rc::Rc<Cell<u32>>,
}

impl Drop for PcMapPinGuard {
    fn drop(&mut self) {
        debug_assert!(self.pins.get() > 0, "PcMapPinGuard dropped without a matching pin_pc_maps");
        self.pins.set(self.pins.get().saturating_sub(1));
    }
}

/// Collect `meta_idx` values of all currently active native JIT stack frames
/// on `cx` (`RtState::active_native`), used by safepoint code retirement
/// (`#1332`) to protect active return addresses from reclamation.
#[cfg(feature = "jit")]
pub(crate) fn active_native_meta_indices(cx: &Cx) -> Vec<u32> {
    let mut out = Vec::new();
    let Some(st) = cx.ext::<crate::prims::RtState>() else {
        return out;
    };
    let mut cur = st.active_native.get();
    while !cur.is_null() {
        #[allow(unsafe_code)]
        // SAFETY: `cur` points to a live stack-allocated `ActiveNativeFrame`
        // kept valid by `ActiveNativeGuard`.
        let f = unsafe { &*cur };
        if f.meta_idx != NO_INDEX {
            out.push(f.meta_idx);
        }
        cur = f.prev;
    }
    out
}

/// Ensure [`FrameStateRegistry`] is installed on `cx` and return a shared ref.
pub fn ensure_registry(cx: &mut Cx) -> &FrameStateRegistry {
    if cx.ext::<FrameStateRegistry>().is_none() {
        cx.set_ext(FrameStateRegistry::default());
    }
    cx.ext::<FrameStateRegistry>().expect("just installed")
}

/// Read the isolate's [`FrameStateRegistry`] if native code has been registered.
#[inline]
pub fn registry(cx: &Cx) -> Option<&FrameStateRegistry> {
    cx.ext::<FrameStateRegistry>()
}

// ---- Active Native Leaf Frame Intrusive Stack (0 hot-path RCNTXT cost) ----

/// Stack-allocated intrusive frame pushed once at a VM -> native JIT boundary
/// (never pushed on recursive native calls inside a compiled closure).
#[repr(C)]
pub struct ActiveNativeFrame {
    pub prev: *const ActiveNativeFrame,
    pub meta_idx: u32,
    pub kind: NativeCodeKind,
    pub code_stamp: u64,
    pub entry_pc: usize,
    /// Initial `JitCtx::depth_budget` at entry; for self-recursive closures,
    /// `initial_depth - current_depth_budget` gives the active recursion depth
    /// without pushing any `RCNTXT` or `Act`.
    pub initial_depth: i32,
    /// Pointer to the caller's stack-allocated `JitCtx::depth_budget` field
    /// (`null` for non-recursive loops).
    pub depth_budget_ptr: *const i32,
    /// Pointer to the caller's stack-allocated `JitCtx::deopt_pc` field
    /// (`null` when unused).
    pub deopt_pc_ptr: *const u32,
}

/// RAII guard pushing an [`ActiveNativeFrame`] onto `RtState::active_native`
/// and popping it on exit (including unwinds).
///
/// Stores a raw pointer to `RtState::active_native` so `&mut Cx` safepoints
/// and callbacks can run while an active native frame is on the stack (`#1332`,
/// `#1277`). `RtState` must keep a stable box address while any guard is live
/// (enforced by the `active_native.is_null()` check in `take_state`).
#[must_use = "popping happens when this guard drops; dropping it at once leaves no active frame"]
pub struct ActiveNativeGuard {
    head: *const Cell<*const ActiveNativeFrame>,
    prev: *const ActiveNativeFrame,
}

impl ActiveNativeGuard {
    /// Push `frame` onto `head`.
    ///
    /// # Safety
    /// `frame` must remain pinned at its stack address for the lifetime of the
    /// returned guard, `head` must outlive the guard (e.g. `RtState::active_native`),
    /// and `frame.prev` must equal `head.get()`.
    #[inline(always)]
    #[allow(unsafe_code)]
    pub(crate) unsafe fn push(head: &Cell<*const ActiveNativeFrame>, frame: &ActiveNativeFrame) -> Self {
        let prev = frame.prev;
        head.set(std::ptr::from_ref(frame));
        Self { head: std::ptr::from_ref(head), prev }
    }

    /// Push `frame` onto the isolate's active native-frame stack.
    ///
    /// # Safety
    /// `frame` must remain pinned at its stack address for the lifetime of the
    /// returned guard, `cx`'s isolate must outlive the guard, and `frame.prev`
    /// must equal the current head pointer.
    #[inline(always)]
    #[allow(unsafe_code)]
    pub unsafe fn push_on(cx: &Cx, frame: &ActiveNativeFrame) -> Self {
        let head = &crate::prims::state(cx).active_native;
        // SAFETY: caller upholds pinning, isolate lifetime, and `frame.prev` invariant.
        unsafe { Self::push(head, frame) }
    }
}

impl Drop for ActiveNativeGuard {
    #[inline(always)]
    fn drop(&mut self) {
        #[allow(unsafe_code)]
        // SAFETY: `self.head` points to `RtState::active_native`, which
        // outlives every active native frame on this isolate's stack.
        unsafe {
            (*self.head).set(self.prev);
        }
    }
}

// ---- Unified Logical Stack Representation & Walker ----

/// Origin tier of a [`LogicalFrame`] in [`walk_logical_stack`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogicalFrameKind {
    Interpreted,
    BytecodeVm,
    NativeJitClosure,
    NativeJitLoop,
    Builtin,
}

/// One unified logical frame visible to `debug.rs`, `Rprof` (`#138`), DAP
/// (`#148`), and `ROBIGO_FRAME_PROFILE` (`#5`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogicalFrame {
    pub name: String,
    pub code_stamp: Option<u64>,
    pub vm_pc: Option<u32>,
    pub native_pc: Option<usize>,
    pub span: SourceSpan,
    pub filename: Option<String>,
    pub kind: LogicalFrameKind,
    pub is_inlined: bool,
    pub context_id: Option<ContextId>,
}

/// Extract `(filename, SourceSpan)` from an R `srcref` object (`INTSXP` with
/// `srcfile` environment attribute) without allocating any R objects.
pub fn extract_srcref_raw(cx: &Cx, srcref: Ref<'_>) -> Option<(String, SourceSpan)> {
    if srcref.sexptype() == NILSXP {
        return None;
    }
    let elem = if srcref.sexptype() == VECSXP {
        srcref.as_vector::<Ref<'_>>().and_then(|v| (!v.is_empty()).then(|| v.get(0)))?
    } else {
        srcref
    };
    let ints = elem.as_ints()?;
    let line = ints.first().copied().unwrap_or(0).max(0) as u32;
    let col = ints.get(1).copied().unwrap_or(0).max(0) as u32;
    let end_line = ints.get(2).copied().unwrap_or(line as i32).max(0) as u32;
    let end_col = ints.get(3).copied().unwrap_or(col as i32).max(0) as u32;

    let mut filename = String::new();
    if let Some(attrs) = elem.attrib() {
        let mut cur = attrs.as_cons();
        while let Some(cell) = cur {
            if cell.tag().as_sym().is_some_and(|sym| sym.name_bytes() == b"srcfile") {
                let srcfile = cell.car();
                if srcfile.sexptype() == ENVSXP {
                    let sym_sexp = cx.find_symbol(b"filename").map(|s| s.as_ref().sexp());
                    if let Some(sym) = sym_sexp {
                        #[allow(unsafe_code)]
                        // SAFETY: `sym` is an installed immortal symbol and `srcfile` is a live ENVSXP.
                        let binding = unsafe { cx.var_lookup_raw(sym, srcfile.sexp()) };
                        if let robigo_rtcore::RawBinding::Value(val) | robigo_rtcore::RawBinding::Forced(val) = binding
                        {
                            #[allow(unsafe_code)]
                            // SAFETY: `val` is a live binding value in rooted `srcfile`.
                            let val_ref = unsafe { Ref::from_sexp(val, cx) };
                            if let Some(sv) = val_ref.as_vector::<Char<'_>>()
                                && !sv.is_empty()
                            {
                                filename = String::from_utf8_lossy(sv.get(0).bytes()).into_owned();
                            }
                        }
                    }
                }
                break;
            }
            cur = cell.cdr().as_cons();
        }
    }
    Some((filename, SourceSpan { file_id: 0, line, col, end_line, end_col }))
}

/// Extract and intern `(SourceSpan)` from an R `srcref` into `reg`.
pub fn intern_srcref(cx: &Cx, reg: &FrameStateRegistry, srcref: Ref<'_>) -> SourceSpan {
    let Some((fname, mut span)) = extract_srcref_raw(cx, srcref) else {
        return SourceSpan::UNKNOWN;
    };
    span.file_id = reg.intern_file(&fname);
    span
}

/// Scan an immutable `Code` object's `Op::SetSrcref` instructions to build a
/// per-`vm_pc` source span vector (never mutating `Code`, `#1274`).
///
/// # Safety
/// `code` must be a live, verified `Code` object in `cx`.
#[cfg(feature = "jit")]
#[allow(unsafe_code)]
pub(crate) unsafe fn collect_code_vm_spans(
    cx: &Cx,
    reg: &FrameStateRegistry,
    code: robigo_heap::Sexp,
    default_span: SourceSpan,
) -> Vec<SourceSpan> {
    // SAFETY: caller guarantees `code` is a live verified Code object.
    let v = unsafe { View::of(code) };
    let mut out = vec![default_span; v.nins];
    let mut cur = default_span;
    for pc in 0..v.nins {
        // SAFETY: `pc < v.nins`.
        let ins = unsafe { v.at(pc) };
        if ins.op == Op::SetSrcref && ins.g == 1 {
            if ins.e == 0 {
                cur = default_span;
            } else {
                // SAFETY: verified constant index `e - 1`, live in `code`.
                let k = unsafe { v.k(ins.e - 1) };
                // SAFETY: `k` is a live constant in rooted `code`.
                let k_ref = unsafe { Ref::from_sexp(k, cx) };
                let s = intern_srcref(cx, reg, k_ref);
                if s.is_known() {
                    cur = s;
                }
            }
        }
        out[pc] = cur;
    }
    out
}

/// Resolve the source span at a given VM bytecode `vm_pc` in an immutable
/// `Code` object (allocating no R objects and mutating nothing).
pub fn vm_pc_to_span(cx: &Cx, code: Ref<'_>, vm_pc: usize) -> Option<(String, SourceSpan)> {
    #[allow(unsafe_code)]
    // SAFETY: `code` is a rooted live `Code` VECSXP checked by `is_code`.
    let v = unsafe {
        if code.sexptype() != VECSXP {
            return None;
        }
        View::of(code.sexp())
    };
    if vm_pc >= v.nins {
        return None;
    }
    let mut best: Option<(String, SourceSpan)> = None;
    for pc in 0..=vm_pc {
        #[allow(unsafe_code)]
        // SAFETY: `pc <= vm_pc < v.nins`.
        let ins = unsafe { v.at(pc) };
        if ins.op == Op::SetSrcref && ins.g == 1 {
            if ins.e == 0 {
                best = None;
            } else {
                #[allow(unsafe_code)]
                // SAFETY: verified constant index `e - 1`, live in rooted `code`.
                let k_ref = unsafe { Ref::from_sexp(v.k(ins.e - 1), cx) };
                best = extract_srcref_raw(cx, k_ref);
            }
        }
    }
    best
}

/// Walk all active native JIT leaf frames on `cx` (innermost first), expanding
/// self-recursive closure depth from `ActiveNativeFrame::initial_depth` vs
/// `depth_budget` without touching `RCNTXT`.
pub fn active_native_frames(cx: &Cx) -> Vec<LogicalFrame> {
    let mut out = Vec::new();
    let Some(st) = cx.ext::<crate::prims::RtState>() else {
        return out;
    };
    let mut cur = st.active_native.get();
    let reg = registry(cx);
    while !cur.is_null() {
        #[allow(unsafe_code)]
        // SAFETY: `cur` points to a live stack-allocated `ActiveNativeFrame`
        // kept valid by `ActiveNativeGuard`.
        let f = unsafe { &*cur };
        let (name, span, filename, vm_pc) = if let Some(reg) = reg
            && let Some(meta_ptr) = reg.meta_by_index(f.meta_idx)
        {
            #[allow(unsafe_code)]
            // SAFETY: `meta_ptr` points to a stable boxed `NativeCodeMeta` owned by `reg`.
            let meta = unsafe { &*meta_ptr };
            let name = reg.frame_name(meta.frame.name_id);
            let deopt_pc = if !f.deopt_pc_ptr.is_null() {
                #[allow(unsafe_code)]
                // SAFETY: `deopt_pc_ptr` points into the active `JitCtx` on the stack.
                let pc = unsafe { *f.deopt_pc_ptr };
                (pc != u32::MAX).then_some(pc)
            } else {
                None
            };
            let entry =
                deopt_pc.and_then(|pc| meta.pc_map.iter().find(|e| e.vm_pc == pc)).or_else(|| meta.pc_map.first());
            let span = entry.map_or(meta.frame.span, |e| if e.span.is_known() { e.span } else { meta.frame.span });
            let filename = reg.file_name(span.file_id);
            let vm_pc = deopt_pc.or_else(|| entry.map(|e| e.vm_pc));
            (name, span, filename, vm_pc)
        } else {
            ("<native>".to_string(), SourceSpan::UNKNOWN, None, None)
        };

        let kind = match f.kind {
            NativeCodeKind::Closure => LogicalFrameKind::NativeJitClosure,
            NativeCodeKind::Loop => LogicalFrameKind::NativeJitLoop,
        };

        // For self-recursive native closures, `initial_depth - cur_depth`
        // reflects how many recursive native invocations are currently live
        // inside `code_ptr` (at least 1 for the entry frame itself).
        let depth_count = if f.kind == NativeCodeKind::Closure && !f.depth_budget_ptr.is_null() {
            #[allow(unsafe_code)]
            // SAFETY: `depth_budget_ptr` points into the active `JitCtx` on the stack.
            let cur_budget = unsafe { *f.depth_budget_ptr };
            (f.initial_depth - cur_budget).clamp(1, 4096) as usize
        } else {
            1
        };

        for _ in 0..depth_count {
            out.push(LogicalFrame {
                name: name.clone(),
                code_stamp: Some(f.code_stamp),
                vm_pc,
                native_pc: Some(f.entry_pc),
                span,
                filename: filename.clone(),
                kind,
                is_inlined: false,
                context_id: None,
            });
        }
        cur = f.prev;
    }
    out
}

/// Walk the complete logical call stack (innermost first): active Tier 1
/// native JIT leaf frames spliced seamlessly above `RCNTXT` function/builtin
/// frames, with unified [`SourceSpan`] and frame identity (`#1330`).
pub fn walk_logical_stack(cx: &Cx) -> Vec<LogicalFrame> {
    let mut frames = active_native_frames(cx);
    let mut cur = Some(cx.global_context());
    while let Some(c) = cur {
        let cf = c.callflag();
        if (cf & (ctxt::FUNCTION | ctxt::BUILTIN)) != 0 {
            let call = c.call();
            let name = if let Some(cons) = call.as_cons() {
                let head = cons.car();
                if let Some(sym) = head.as_sym() {
                    String::from_utf8_lossy(sym.name_bytes()).into_owned()
                } else {
                    crate::repl::deparse_call_line(cx, head)
                }
            } else {
                "<anonymous>".to_string()
            };
            let (filename, span) = extract_srcref_raw(cx, c.srcref())
                .map(|(f, s)| ((!f.is_empty()).then_some(f), s))
                .unwrap_or((None, SourceSpan::UNKNOWN));
            let kind = if cf & ctxt::BUILTIN != 0 {
                LogicalFrameKind::Builtin
            } else if c.callfun().sexptype() == CLOSXP && {
                #[allow(unsafe_code)]
                // SAFETY: `c.callfun()` is a live CLOSXP rooted by the context record.
                unsafe {
                    crate::jit::compiled(c.callfun().sexp())
                }
            } {
                LogicalFrameKind::BytecodeVm
            } else {
                LogicalFrameKind::Interpreted
            };
            let code_stamp = if c.callfun().sexptype() == CLOSXP {
                #[allow(unsafe_code)]
                // SAFETY: `c.callfun()` is a live CLOSXP rooted by the context record.
                let aux = unsafe { c.callfun().sexp().aux() };
                #[allow(unsafe_code)]
                // SAFETY: `is_closure_code` validates `aux` before reading its stamp.
                unsafe {
                    if crate::code::is_closure_code(cx, aux, crate::ir::Profile::Bc, c.callfun().sexp().car()) {
                        Some(crate::code::stamp(aux))
                    } else {
                        None
                    }
                }
            } else {
                None
            };
            frames.push(LogicalFrame {
                name,
                code_stamp,
                vm_pc: None,
                native_pc: None,
                span,
                filename,
                kind,
                is_inlined: false,
                context_id: Some(c.id()),
            });
        }
        cur = c.next();
    }
    frames
}

/// Extract a human-readable closure name from a `self_sym` or `call` head for
/// registering [`NativeCodeMeta`].
///
/// # Safety
/// `self_sym` (if `Some`) must be a live `SYMSXP`; `call` (if `Some`) must be
/// a live `LANGSXP` or `R_NilValue`.
#[cfg(feature = "jit")]
#[allow(unsafe_code)]
pub(crate) unsafe fn resolve_closure_name(
    cx: &Cx,
    self_sym: Option<robigo_heap::Sexp>,
    call: Option<robigo_heap::Sexp>,
) -> String {
    if let Some(sym) = self_sym
        // SAFETY: `sym` is a live SYMSXP (caller's contract).
        && let Some(s) = unsafe { Ref::from_sexp(sym, cx) }.as_sym()
    {
        return String::from_utf8_lossy(s.name_bytes()).into_owned();
    }
    if let Some(c) = call
        // SAFETY: `c` is a live LANGSXP or R_NilValue (caller's contract).
        && let Some(cons) = unsafe { Ref::from_sexp(c, cx) }.as_cons()
    {
        let head = cons.car();
        if let Some(s) = head.as_sym() {
            return String::from_utf8_lossy(s.name_bytes()).into_owned();
        }
        return crate::repl::deparse_call_line(cx, head);
    }
    "<anonymous>".to_string()
}

/// Extract a closure's definition `srcref` attribute (if present) as a
/// [`SourceSpan`] interned in `reg`.
///
/// # Safety
/// `fun` must be a live `CLOSXP` in `cx`.
#[cfg(feature = "jit")]
#[allow(unsafe_code)]
pub(crate) unsafe fn closure_def_span(cx: &Cx, reg: &FrameStateRegistry, fun: robigo_heap::Sexp) -> SourceSpan {
    // SAFETY: `fun` is a live CLOSXP (caller's contract).
    let fref = unsafe { Ref::from_sexp(fun, cx) };
    if let Some(attrs) = fref.attrib() {
        let mut cur = attrs.as_cons();
        while let Some(cell) = cur {
            if cell.tag().as_sym().is_some_and(|s| s.name_bytes() == b"srcref") {
                return intern_srcref(cx, reg, cell.car());
            }
            cur = cell.cdr().as_cons();
        }
    }
    SourceSpan::UNKNOWN
}

/// Build sorted Layer 1 [`PcSpanEntry`] records from Cranelift's emitted
/// `(native_offset, vm_pc)` source locations, linking any matching Layer 2
/// [`DeoptTable`] recipes.
#[cfg(feature = "jit")]
pub(crate) fn build_pc_map(
    srclocs: &[(u32, u32)],
    vm_spans: &[SourceSpan],
    default_span: SourceSpan,
    deopt: &DeoptTable,
) -> Box<[PcSpanEntry]> {
    let mut entries: Vec<PcSpanEntry> = Vec::with_capacity(srclocs.len());
    let mut last_vm_pc = u32::MAX;
    for &(native_offset, vm_pc) in srclocs {
        if vm_pc == last_vm_pc && !entries.is_empty() {
            continue;
        }
        last_vm_pc = vm_pc;
        let span = vm_spans.get(vm_pc as usize).copied().unwrap_or(default_span);
        let deopt_recipe_idx = deopt.find_by_vm_pc(vm_pc).map_or(NO_INDEX, |(i, _)| i);
        entries.push(PcSpanEntry { native_offset, vm_pc, span, inline_parent: NO_INDEX, deopt_recipe_idx });
    }
    if entries.is_empty() {
        let deopt_recipe_idx = deopt.find_by_vm_pc(0).map_or(NO_INDEX, |(i, _)| i);
        entries.push(PcSpanEntry {
            native_offset: 0,
            vm_pc: 0,
            span: default_span,
            inline_parent: NO_INDEX,
            deopt_recipe_idx,
        });
    }
    entries.into_boxed_slice()
}
