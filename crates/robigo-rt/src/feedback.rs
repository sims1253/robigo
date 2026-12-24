//! Per-isolate side feedback state for compiled bytecode loops
//! ([`FeedbackVector`]).
//!
//! Loop hotness and permanent rejection live here — never in `Code`
//! instruction blobs (`Ins::c` or `Header::marks`) — so instruction memory
//! stays strictly immutable after [`crate::code::build`] (required for CoW
//! start images, debugger breakpoints, and background JIT readers; #1274).
//!
//! Startup-clean: `FeedbackVector::new()` allocates nothing on the heap; the
//! backing maps only allocate when a loop is first promoted to hot or
//! permanently rejected.
use robigo_rtcore::Cx;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Back-edge poll mask used once every `Op::BackJmp` in a code object has been
/// decided (`Hot` or `Rejected`). Matches `bc_evalcount`'s 1024-tick SIGINT
/// wraparound and `native_jit::loop_mask`'s `k <= 10` upper bound so
/// `c == 1024` always reaches `poll(cx)` while avoiding redundant probes.
pub(crate) const ALL_DECIDED_MASK: i32 = 1023;

/// Overflow bucket bit mask in `CodeFeedback::hot_bits` / `Act::backjmp_hot`
/// for code objects with more than 15 `Op::BackJmp` instructions (bits 0..14
/// identify the first 15 loops individually as pre-shifted one-hot `u16` masks;
/// bit 15 = `0x8000` is the overflow bucket).
pub(crate) const HOT_BIT_OVERFLOW: u16 = 0x8000;

/// Fast non-cryptographic hasher for internal monotonic code stamps (`u64`)
/// and bytecode PCs (`u32`) — never exposed to untrusted input.
#[derive(Default)]
pub(crate) struct StampHasher(u64);

impl Hasher for StampHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h = (h ^ b as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        self.0 = h;
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0 ^ i as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0 ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

pub(crate) type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<StampHasher>>;

#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoopState {
    #[default]
    Default = 0,
    Hot = 1,
    Rejected = 2,
}

#[inline(always)]
pub const fn stamp_bloom(stamp: u64) -> u64 {
    let h = stamp.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    (1u64 << ((h >> 58) & 63)) | (1u64 << ((h >> 52) & 63))
}

#[derive(Clone, Copy, Default)]
struct CodeFeedback {
    /// One-hot bit (`Op::BackJmp`'s immutable `Ins::c`: `1 << idx` for loops
    /// `0..15`, [`HOT_BIT_OVERFLOW`] for loops `>= 15`) is set iff at least
    /// one loop mapping to that bit is [`LoopState::Hot`].
    hot_bits: u16,
    all_decided: bool,
    all_rejected: bool,
}

pub const MAX_CONTEXT_VERSIONS: usize = 4;

/// Maximum deoptimizations allowed for one `(code_stamp, CallContext)` before
/// that context is marked rejected (prevents deopt/re-entry thrashing).
pub const MAX_OPT_DEOPTS: u8 = 4;

#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ArgContext {
    #[default]
    Missing = 0,
    Real = 1,
    Int = 2,
    Lgl = 3,
    Str = 4,
    Boxed = 5,
    Delayed = 6,
    Default = 7,
}

impl ArgContext {
    #[inline(always)]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Real,
            2 => Self::Int,
            3 => Self::Lgl,
            4 => Self::Str,
            5 => Self::Boxed,
            6 => Self::Delayed,
            7 => Self::Default,
            _ => Self::Missing,
        }
    }
}

pub const CTX_ALL_PLAIN: u8 = 1 << 0;
pub const CTX_NO_NAMED: u8 = 1 << 1;
pub const CTX_NO_DOTS: u8 = 1 << 2;
pub const CTX_HAS_DEFAULT: u8 = 1 << 3;

/// Compact 64-bit Ř-style call-site context descriptor (`#1299`).
///
/// Layout:
/// - bits `0..4`: `nargs` (`0..=4`)
/// - bits `4..20`: 4 × 4-bit [`ArgContext`] for formals `0..4`
/// - bits `20..24`: context assumption flags (`CTX_*`)
/// - bits `24..56`: 32-bit hash of specialized constant string/default args
///   (`0` when no constant-value specialization is active)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CallContext(pub u64);

impl CallContext {
    #[inline(always)]
    pub const fn new(nargs: u8, args: [ArgContext; 4], flags: u8, const_hash: u32) -> Self {
        let mut bits = (nargs as u64) & 0xF;
        bits |= ((args[0] as u64) & 0xF) << 4;
        bits |= ((args[1] as u64) & 0xF) << 8;
        bits |= ((args[2] as u64) & 0xF) << 12;
        bits |= ((args[3] as u64) & 0xF) << 16;
        bits |= ((flags as u64) & 0xF) << 20;
        bits |= (const_hash as u64) << 24;
        Self(bits)
    }

    #[inline(always)]
    pub const fn nargs(self) -> u8 {
        (self.0 & 0xF) as u8
    }

    #[inline(always)]
    pub const fn arg(self, i: usize) -> ArgContext {
        if i >= 4 {
            return ArgContext::Missing;
        }
        ArgContext::from_u8(((self.0 >> (4 + i * 4)) & 0xF) as u8)
    }

    #[inline(always)]
    pub const fn flags(self) -> u8 {
        ((self.0 >> 20) & 0xF) as u8
    }

    #[inline(always)]
    pub const fn const_hash(self) -> u32 {
        (self.0 >> 24) as u32
    }

    /// Ř-style context subtyping check (`self <= specialized`): returns `true`
    /// iff a call arriving with `self` satisfies all assumptions required by a
    /// compiled version specialized for `specialized`.
    #[inline(always)]
    pub const fn satisfies(self, specialized: CallContext) -> bool {
        if self.nargs() != specialized.nargs() {
            return false;
        }
        if (self.flags() & specialized.flags()) != specialized.flags() {
            return false;
        }
        let sh = specialized.const_hash();
        if sh != 0 && self.const_hash() != sh {
            return false;
        }
        let n = self.nargs() as usize;
        let mut i = 0;
        while i < n {
            let actual = self.arg(i);
            let req = specialized.arg(i);
            let ok = match req {
                ArgContext::Boxed => true,
                _ => (actual as u8) == (req as u8),
            };
            if !ok {
                return false;
            }
            i += 1;
        }
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptContextState {
    Warming(u32),
    Compiled,
    Rejected,
}

#[derive(Clone, Copy, Debug)]
struct OptContextEntry {
    calls: u32,
    deopts: u8,
    state: u8, // 0 = Warming, 1 = Compiled, 2 = Rejected
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CallSiteIC {
    pub entries: [Option<(u64, CallContext)>; 2],
    pub megamorphic: bool,
}

/// Lazily boxed opt-tier contextual specialization tables (`#1299`), allocated
/// only when a closure actually enters opt-tier feedback (zero startup cost and
/// keeps `FeedbackVector` / `RtState` compact).
#[derive(Default)]
struct OptFeedback {
    opt_contexts: FastMap<(u64, u64), OptContextEntry>,
    opt_version_counts: FastMap<u64, u8>,
    opt_misses: FastMap<u64, u8>,
    call_sites: FastMap<(u64, u32), CallSiteIC>,
}

#[derive(Default)]
pub struct FeedbackVector {
    has_entries: Cell<bool>,
    has_opt_entries: Cell<bool>,
    has_opt_versions: Cell<bool>,
    generation: Cell<u32>,
    loops: RefCell<FastMap<(u64, u32), LoopState>>,
    codes: RefCell<FastMap<u64, CodeFeedback>>,
    opt: RefCell<Option<Box<OptFeedback>>>,
}

impl FeedbackVector {
    pub fn new() -> FeedbackVector {
        FeedbackVector::default()
    }

    #[inline(always)]
    pub fn generation(&self) -> u32 {
        self.generation.get()
    }

    #[inline]
    pub fn loop_state(&self, stamp: u64, backjmp_pc: usize) -> LoopState {
        if !self.has_entries.get() {
            return LoopState::Default;
        }
        let Ok(pc) = u32::try_from(backjmp_pc) else {
            return LoopState::Default;
        };
        self.loops.borrow().get(&(stamp, pc)).copied().unwrap_or(LoopState::Default)
    }

    #[inline]
    pub fn activation_state(&self, stamp: u64, default_mask: i32) -> (u16, u16) {
        debug_assert!((0..=ALL_DECIDED_MASK).contains(&default_mask));
        if !self.has_entries.get() {
            return (default_mask as u16, 0);
        }
        match self.codes.borrow().get(&stamp).copied() {
            Some(cf) => (if cf.all_decided { ALL_DECIDED_MASK as u16 } else { default_mask as u16 }, cf.hot_bits),
            None => (default_mask as u16, 0),
        }
    }

    #[inline]
    pub fn has_hot_loop(&self, stamp: u64) -> bool {
        if !self.has_entries.get() {
            return false;
        }
        self.codes.borrow().get(&stamp).is_some_and(|cf| cf.hot_bits != 0)
    }

    #[inline]
    pub fn is_code_loops_rejected(&self, stamp: u64) -> bool {
        if !self.has_entries.get() {
            return false;
        }
        self.codes.borrow().get(&stamp).is_some_and(|cf| cf.all_rejected)
    }

    pub fn mark_loop_hot(&self, cx: &Cx, stamp: u64, backjmp_pc: usize, hot_bits: u16, all_decided: bool) {
        let Ok(pc) = u32::try_from(backjmp_pc) else {
            return;
        };
        let prev = self.loops.borrow_mut().insert((stamp, pc), LoopState::Hot);
        self.codes.borrow_mut().insert(stamp, CodeFeedback { hot_bits, all_decided, all_rejected: false });
        self.has_entries.set(true);
        if prev != Some(LoopState::Hot) {
            self.generation.set(self.generation.get().wrapping_add(1));
        }
        cx.set_native_hot_bloom(cx.native_hot_bloom() | stamp_bloom(stamp));
    }

    pub fn mark_loop_rejected(
        &self,
        cx: &Cx,
        stamp: u64,
        backjmp_pc: usize,
        hot_bits: u16,
        all_decided: bool,
        all_rejected: bool,
    ) {
        let Ok(pc) = u32::try_from(backjmp_pc) else {
            return;
        };
        let prev = {
            let mut map = self.loops.borrow_mut();
            map.insert((stamp, pc), LoopState::Rejected)
        };
        self.codes.borrow_mut().insert(stamp, CodeFeedback { hot_bits, all_decided, all_rejected });
        self.has_entries.set(true);
        if prev != Some(LoopState::Rejected) {
            self.generation.set(self.generation.get().wrapping_add(1));
        }
        if prev == Some(LoopState::Hot) && hot_bits == 0 {
            let mut bloom = 0u64;
            for (&s, &cf) in self.codes.borrow().iter() {
                if cf.hot_bits != 0 {
                    bloom |= stamp_bloom(s);
                }
            }
            cx.set_native_hot_bloom(bloom);
        }
    }

    pub fn promote_outer_loop(&self, cx: &Cx, stamp: u64, hot_bits: u16, all_decided: bool) {
        self.codes.borrow_mut().insert(stamp, CodeFeedback { hot_bits, all_decided, all_rejected: false });
        self.has_entries.set(true);
        self.generation.set(self.generation.get().wrapping_add(1));
        cx.set_native_hot_bloom(cx.native_hot_bloom() | stamp_bloom(stamp));
    }

    #[inline]
    pub fn opt_context_state(&self, stamp: u64, ctx: CallContext) -> OptContextState {
        if !self.has_opt_entries.get() {
            return OptContextState::Warming(0);
        }
        let guard = self.opt.borrow();
        let Some(opt) = guard.as_deref() else {
            return OptContextState::Warming(0);
        };
        match opt.opt_contexts.get(&(stamp, ctx.0)).copied() {
            None => OptContextState::Warming(0),
            Some(e) if e.state == 1 => OptContextState::Compiled,
            Some(e) if e.state == 2 => OptContextState::Rejected,
            Some(e) => OptContextState::Warming(e.calls),
        }
    }

    pub fn bump_opt_call(&self, stamp: u64, ctx: CallContext) -> u32 {
        self.has_opt_entries.set(true);
        let mut guard = self.opt.borrow_mut();
        let opt = guard.get_or_insert_with(Default::default);
        let e = opt.opt_contexts.entry((stamp, ctx.0)).or_insert(OptContextEntry { calls: 0, deopts: 0, state: 0 });
        e.calls = e.calls.saturating_add(1);
        e.calls
    }

    #[inline(always)]
    pub fn has_opt_version(&self, stamp: u64) -> bool {
        if !self.has_opt_versions.get() {
            return false;
        }
        self.opt.borrow().as_deref().and_then(|o| o.opt_version_counts.get(&stamp).copied()).unwrap_or(0) > 0
    }

    #[inline]
    pub fn can_specialize_more(&self, stamp: u64) -> bool {
        if !self.has_opt_versions.get() {
            return true;
        }
        self.opt.borrow().as_deref().and_then(|o| o.opt_version_counts.get(&stamp).copied()).unwrap_or(0)
            < MAX_CONTEXT_VERSIONS as u8
    }

    pub fn record_opt_miss(&self, stamp: u64) -> bool {
        if self.has_opt_version(stamp) {
            return false;
        }
        self.has_opt_entries.set(true);
        let mut guard = self.opt.borrow_mut();
        let opt = guard.get_or_insert_with(Default::default);
        let c = opt.opt_misses.entry(stamp).or_insert(0);
        *c = c.saturating_add(1);
        *c >= 4
    }

    #[inline]
    pub fn is_opt_exhausted(&self, stamp: u64) -> bool {
        if !self.has_opt_entries.get() || self.has_opt_version(stamp) {
            return false;
        }
        self.opt.borrow().as_deref().and_then(|o| o.opt_misses.get(&stamp).copied()).unwrap_or(0) >= 4
    }

    pub fn total_opt_versions(&self) -> usize {
        if !self.has_opt_versions.get() {
            return 0;
        }
        self.opt.borrow().as_deref().map_or(0, |o| o.opt_version_counts.values().map(|&c| c as usize).sum())
    }

    pub fn mark_opt_compiled(&self, stamp: u64, ctx: CallContext) {
        self.has_opt_entries.set(true);
        self.has_opt_versions.set(true);
        let mut guard = self.opt.borrow_mut();
        let opt = guard.get_or_insert_with(Default::default);
        let e = opt.opt_contexts.entry((stamp, ctx.0)).or_insert(OptContextEntry { calls: 0, deopts: 0, state: 0 });
        let was_compiled = e.state == 1;
        e.state = 1;
        if !was_compiled {
            let c = opt.opt_version_counts.entry(stamp).or_insert(0);
            *c = c.saturating_add(1);
        }
        opt.opt_misses.remove(&stamp);
    }

    /// Record an unexpected deoptimization for `(stamp, ctx)`. Returns `true`
    /// when `deopts >= MAX_OPT_DEOPTS` and the context is now marked rejected.
    pub fn record_opt_deopt(&self, stamp: u64, ctx: CallContext) -> bool {
        self.has_opt_entries.set(true);
        let mut guard = self.opt.borrow_mut();
        let opt = guard.get_or_insert_with(Default::default);
        let e = opt.opt_contexts.entry((stamp, ctx.0)).or_insert(OptContextEntry { calls: 0, deopts: 0, state: 0 });
        e.deopts = e.deopts.saturating_add(1);
        if e.deopts >= MAX_OPT_DEOPTS {
            let was_compiled = e.state == 1;
            e.state = 2;
            if was_compiled && let Some(c) = opt.opt_version_counts.get_mut(&stamp) {
                *c = c.saturating_sub(1);
                if *c == 0 {
                    opt.opt_version_counts.remove(&stamp);
                    if opt.opt_version_counts.is_empty() {
                        self.has_opt_versions.set(false);
                    }
                }
            }
            return true;
        }
        false
    }

    pub fn mark_opt_rejected(&self, stamp: u64, ctx: CallContext) {
        self.has_opt_entries.set(true);
        let mut guard = self.opt.borrow_mut();
        let opt = guard.get_or_insert_with(Default::default);
        let e = opt.opt_contexts.entry((stamp, ctx.0)).or_insert(OptContextEntry { calls: 0, deopts: 0, state: 0 });
        let was_compiled = e.state == 1;
        e.state = 2;
        if was_compiled && let Some(cnt) = opt.opt_version_counts.get_mut(&stamp) {
            *cnt = cnt.saturating_sub(1);
        }
    }

    pub fn record_call_site(&self, caller_stamp: u64, call_pc: u32, callee_stamp: u64, ctx: CallContext) {
        self.has_opt_entries.set(true);
        let mut guard = self.opt.borrow_mut();
        let opt = guard.get_or_insert_with(Default::default);
        let ic = opt.call_sites.entry((caller_stamp, call_pc)).or_default();
        if ic.megamorphic {
            return;
        }
        let pair = (callee_stamp, ctx);
        if ic.entries[0] == Some(pair) || ic.entries[1] == Some(pair) {
            return;
        }
        if ic.entries[0].is_none() {
            ic.entries[0] = Some(pair);
        } else if ic.entries[1].is_none() {
            ic.entries[1] = Some(pair);
        } else {
            ic.megamorphic = true;
        }
    }

    #[inline]
    pub fn call_site_ic(&self, caller_stamp: u64, call_pc: u32) -> Option<CallSiteIC> {
        if !self.has_opt_entries.get() {
            return None;
        }
        self.opt.borrow().as_deref()?.call_sites.get(&(caller_stamp, call_pc)).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamp_bloom_sets_at_least_one_bit_and_distinguishes_stamps() {
        let m1 = stamp_bloom(1);
        let m2 = stamp_bloom(2);
        let m3 = stamp_bloom(3);
        assert_ne!(m1, 0);
        assert_ne!(m2, 0);
        assert_ne!(m3, 0);
        let distinct = (0u64..256).map(stamp_bloom).collect::<std::collections::HashSet<_>>().len();
        assert!(distinct > 192, "stamp_bloom discriminates poorly: {distinct}/256 distinct masks");
    }

    #[test]
    fn empty_feedback_returns_default() {
        let fb = FeedbackVector::new();
        assert_eq!(fb.loop_state(42, 7), LoopState::Default);
        assert_eq!(fb.activation_state(42, 127), (127, 0));
        assert!(!fb.has_hot_loop(42));
        assert!(!fb.is_code_loops_rejected(42));
    }

    #[test]
    fn activation_state_tracks_mixed_hot_and_rejected_loops() {
        let fb = FeedbackVector::new();
        // Simulate a code object with 2 loops: bit 0 hot, bit 1 still default.
        fb.loops.borrow_mut().insert((99, 10), LoopState::Hot);
        fb.codes.borrow_mut().insert(99, CodeFeedback { hot_bits: 1u16 << 0, all_decided: false, all_rejected: false });
        fb.has_entries.set(true);
        assert_eq!(fb.activation_state(99, 127), (127, 1));
        assert!(fb.has_hot_loop(99));
        assert!(!fb.is_code_loops_rejected(99));

        fb.loops.borrow_mut().insert((99, 20), LoopState::Rejected);
        fb.codes.borrow_mut().insert(99, CodeFeedback { hot_bits: 1u16 << 0, all_decided: true, all_rejected: false });
        assert_eq!(fb.activation_state(99, 127), (1023, 1));
        assert!(fb.has_hot_loop(99));
        assert!(!fb.is_code_loops_rejected(99));
    }

    #[test]
    fn call_context_lattice_and_feedback_dispatch_table_cap() {
        let c_int = CallContext::new(
            2,
            [ArgContext::Int, ArgContext::Real, ArgContext::Missing, ArgContext::Missing],
            CTX_ALL_PLAIN | CTX_NO_NAMED | CTX_NO_DOTS,
            0,
        );
        let c_gen = CallContext::new(
            2,
            [ArgContext::Boxed, ArgContext::Real, ArgContext::Missing, ArgContext::Missing],
            CTX_ALL_PLAIN | CTX_NO_DOTS,
            0,
        );
        assert!(c_int.satisfies(c_int));
        assert!(c_int.satisfies(c_gen));
        assert!(!c_gen.satisfies(c_int));

        let fb = FeedbackVector::new();
        assert_eq!(fb.opt_context_state(7, c_int), OptContextState::Warming(0));
        assert_eq!(fb.bump_opt_call(7, c_int), 1);
        fb.mark_opt_compiled(7, c_int);
        assert_eq!(fb.opt_context_state(7, c_int), OptContextState::Compiled);

        // Exceeding MAX_CONTEXT_VERSIONS caps new specializations cleanly.
        for k in 1..MAX_CONTEXT_VERSIONS {
            assert!(fb.can_specialize_more(7));
            let ck = CallContext::new(
                1,
                [ArgContext::from_u8((k + 1) as u8), ArgContext::Missing, ArgContext::Missing, ArgContext::Missing],
                CTX_ALL_PLAIN,
                k as u32,
            );
            fb.mark_opt_compiled(7, ck);
        }
        assert!(!fb.can_specialize_more(7));

        // Repeated deopts auto-reject a context after MAX_OPT_DEOPTS.
        for _ in 0..(MAX_OPT_DEOPTS - 1) {
            assert!(!fb.record_opt_deopt(7, c_int));
        }
        assert!(fb.record_opt_deopt(7, c_int));
        assert_eq!(fb.opt_context_state(7, c_int), OptContextState::Rejected);

        // Call-site inline cache transitions monomorphic -> polymorphic -> megamorphic.
        fb.record_call_site(10, 5, 100, c_int);
        assert!(!fb.call_site_ic(10, 5).unwrap().megamorphic);
        fb.record_call_site(10, 5, 101, c_gen);
        assert!(!fb.call_site_ic(10, 5).unwrap().megamorphic);
        fb.record_call_site(10, 5, 102, c_int);
        assert!(fb.call_site_ic(10, 5).unwrap().megamorphic);
    }
}
