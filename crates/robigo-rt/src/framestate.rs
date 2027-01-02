#[cfg(feature = "jit")]
use crate::code::View;
#[cfg(feature = "jit")]
use crate::ir::Op;
use robigo_heap::types::*;
use robigo_rtcore::{Char, ContextId, Cx, Ref, ctxt};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum NativeCodeKind {
    Closure = 0,
    Loop = 1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcSpanEntry {
    pub native_offset: u32,
    pub vm_pc: u32,
    pub span: SourceSpan,
    pub inline_parent: u32,
    pub deopt_recipe_idx: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InlineSite {
    pub frame: LogicalFrameId,
    pub call_vm_pc: u32,
    pub call_span: SourceSpan,
    pub parent: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ValueLoc {
    ConstReal(f64),
    ConstInt(i32),
    ConstLgl(i32),
    ConstNil,
    VmReg(u16),
    FrameSlot(u16),
    SpillSlot(u16),
    StackOffset(i32),
    RegId(u8),
    VirtualSeq { start_slot: u16, len_slot: u16, step_slot: u16 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlotRecipe {
    pub vm_reg: u16,
    /// `native_jit::abi::JType` discriminant, or `0xFF` for boxed `Sexp`.
    pub jtype: u8,
    pub loc: ValueLoc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeoptRecipe {
    pub vm_pc: u32,
    pub frame: LogicalFrameId,
    /// Visibility state (`VIS_KEEP = 0`, `VIS_TRUE = 1`, `VIS_FALSE = 2`).
    pub visible: u8,
    pub slots: Box<[SlotRecipe]>,
}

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

    pub fn find_by_vm_pc(&self, vm_pc: u32) -> Option<(u32, &DeoptRecipe)> {
        self.recipes.iter().enumerate().find(|(_, r)| r.vm_pc == vm_pc).map(|(i, r)| (i as u32, r))
    }
}

#[derive(Debug)]
pub struct NativeCodeMeta {
    pub start_pc: usize,
    pub end_pc: usize,
    pub kind: NativeCodeKind,
    pub frame: LogicalFrameId,
    pub pc_map: Box<[PcSpanEntry]>,
    pub inline_sites: Box<[InlineSite]>,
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

#[derive(Clone, Copy, Debug)]
pub struct NativePcRange {
    pub start_pc: usize,
    pub end_pc: usize,
    pub meta_idx: u32,
    pub meta_ptr: *const NativeCodeMeta,
}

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
    by_str: HashMap<String, u32, robigo_heap::BuildFx>,
}

impl InternTable {
    fn new(zero: &str) -> Self {
        let mut by_str = HashMap::default();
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
    pub fn intern_file(&self, path: &str) -> u32 {
        if path.is_empty() {
            return 0;
        }
        self.files.borrow_mut().intern(path)
    }

    pub fn intern_name(&self, name: &str) -> u32 {
        if name.is_empty() {
            return 0;
        }
        self.names.borrow_mut().intern(name)
    }

    pub fn file_name(&self, file_id: u32) -> Option<String> {
        if file_id == 0 {
            return None;
        }
        self.files.borrow().get(file_id).map(str::to_string)
    }

    pub fn frame_name(&self, name_id: u32) -> String {
        self.names.borrow().get(name_id).unwrap_or("<anonymous>").to_string()
    }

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
        if self.pc_map_pins.get() == 0 && slabs.len() > 1 {
            let keep = slabs.pop().expect("just pushed");
            slabs.clear();
            slabs.push(keep);
        }
        meta_idx
    }

    pub fn pin_pc_maps(&self) -> PcMapPinGuard {
        self.pc_map_pins.set(self.pc_map_pins.get().saturating_add(1));
        PcMapPinGuard { pins: std::rc::Rc::clone(&self.pc_map_pins) }
    }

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

    #[inline]
    pub fn meta_by_index(&self, meta_idx: u32) -> Option<*const NativeCodeMeta> {
        let metas = self.metas.borrow();
        metas.get(meta_idx as usize).and_then(|opt| opt.as_deref().map(|b| b as *const NativeCodeMeta))
    }

    pub fn native_count(&self) -> usize {
        self.metas.borrow().len()
    }
}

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

pub fn ensure_registry(cx: &mut Cx) -> &FrameStateRegistry {
    if cx.ext::<FrameStateRegistry>().is_none() {
        cx.set_ext(FrameStateRegistry::default());
    }
    cx.ext::<FrameStateRegistry>().expect("just installed")
}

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
    pub depth_budget_ptr: *const i32,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogicalFrameKind {
    Interpreted,
    BytecodeVm,
    NativeJitClosure,
    NativeJitLoop,
    Builtin,
}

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

pub fn intern_srcref(cx: &Cx, reg: &FrameStateRegistry, srcref: Ref<'_>) -> SourceSpan {
    let Some((fname, mut span)) = extract_srcref_raw(cx, srcref) else {
        return SourceSpan::UNKNOWN;
    };
    span.file_id = reg.intern_file(&fname);
    span
}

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
