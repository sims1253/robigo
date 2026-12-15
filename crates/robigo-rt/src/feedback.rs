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
struct StampHasher(u64);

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

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<StampHasher>>;

/// Per-`Op::BackJmp` native loop JIT state kept in [`FeedbackVector`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoopState {
    /// Warm-up: probe the native loop JIT on the isolate's regular
    /// `native_loop_mask` cadence.
    #[default]
    Default = 0,
    /// Compiled hot loop: re-enter the native tier immediately on the next
    /// back-edge (`Cx::native_hot_bloom` accelerates the fast path).
    Hot = 1,
    /// Permanently ineligible (or deopted too often): skip the native tier
    /// without re-analyzing the loop.
    Rejected = 2,
}

/// 2-bit Bloom mask for `stamp` used by `Cx::native_hot_bloom()` at activation
/// entry (`vm::exec`) to decide whether an activation's `Act::backjmp_mask`
/// starts at `0` (immediate native re-entry for compiled hot loops) or at
/// `Cx::native_loop_mask()` without touching `RtState` / `FeedbackVector`.
#[inline(always)]
pub const fn stamp_bloom(stamp: u64) -> u64 {
    let h = stamp.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    (1u64 << ((h >> 58) & 63)) | (1u64 << ((h >> 52) & 63))
}

/// Per-code-object summary of loop feedback states, used to initialize an
/// activation's `(backjmp_mask, backjmp_hot)` without scanning instructions on
/// the fast path.
#[derive(Clone, Copy, Default)]
struct CodeFeedback {
    /// One-hot bit (`Op::BackJmp`'s immutable `Ins::c`: `1 << idx` for loops
    /// `0..15`, [`HOT_BIT_OVERFLOW`] for loops `>= 15`) is set iff at least
    /// one loop mapping to that bit is [`LoopState::Hot`].
    hot_bits: u16,
    /// True once every `Op::BackJmp` in this code object is either `Hot` or
    /// `Rejected` (so no `Default` loop remains to probe at `native_loop_mask`).
    all_decided: bool,
    /// True once every `Op::BackJmp` in this code object is `Rejected`.
    all_rejected: bool,
}

/// Per-isolate feedback table for compiled bytecode loops, stored on `RtState`.
#[derive(Default)]
pub struct FeedbackVector {
    /// Fast guard: `false` until the first hot or rejected loop is recorded,
    /// so cold lookups skip borrowing `loops` entirely.
    has_entries: Cell<bool>,
    /// Monotonic counter incremented whenever a loop's state changes (`Hot` or
    /// `Rejected`), so `bc_tick_backjmp_slow` skips refreshing `Act`'s cached
    /// mask/bitset on steady-state hot re-entries.
    generation: Cell<u32>,
    /// Per-`(code_stamp, backjmp_pc)` loop state.
    ///
    /// Code stamps never repeat (`Cx::next_code_stamp`), so entries for dead
    /// code objects — and their OR-accumulated `Cx::native_hot_bloom` bits,
    /// which are rebuilt on `Hot -> Rejected` transitions — live until
    /// `RtState` is replaced (e.g. `define_builtins`, which clears the Bloom
    /// filter in tandem) or the isolate is dropped. Correctness does not depend
    /// on eviction (`LoopState::Default` guards cold loops on Bloom hits), and
    /// typical sessions promote far fewer than 32 distinct hot code stamps; add
    /// periodic pruning/rebuilding if long-lived sessions re-stamp many hot
    /// closures.
    loops: RefCell<FastMap<(u64, u32), LoopState>>,
    /// Per-code-stamp summary (`hot_bits`, `all_decided`, `all_rejected`).
    codes: RefCell<FastMap<u64, CodeFeedback>>,
}

impl FeedbackVector {
    /// An empty feedback table (zero heap allocations).
    pub fn new() -> FeedbackVector {
        FeedbackVector::default()
    }

    /// Current feedback mutation generation (changes only on `Hot` / `Rejected`
    /// state transitions).
    #[inline(always)]
    pub fn generation(&self) -> u32 {
        self.generation.get()
    }

    /// Look up the feedback state for `Op::BackJmp` at `backjmp_pc` in the
    /// code object with `stamp`.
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

    /// Return `(backjmp_mask, backjmp_hot)` for an activation of `stamp`:
    /// `backjmp_mask` is [`ALL_DECIDED_MASK`] once every loop in `stamp` is
    /// decided (either hot or rejected) and `default_mask` otherwise;
    /// `backjmp_hot` has each hot loop's one-hot bit set.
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

    /// True if the code object with `stamp` currently has at least one hot
    /// compiled loop.
    #[inline]
    pub fn has_hot_loop(&self, stamp: u64) -> bool {
        if !self.has_entries.get() {
            return false;
        }
        self.codes.borrow().get(&stamp).is_some_and(|cf| cf.hot_bits != 0)
    }

    /// True if all loops in the code object with `stamp` were permanently
    /// rejected.
    #[inline]
    pub fn is_code_loops_rejected(&self, stamp: u64) -> bool {
        if !self.has_entries.get() {
            return false;
        }
        self.codes.borrow().get(&stamp).is_some_and(|cf| cf.all_rejected)
    }

    /// Mark `(stamp, backjmp_pc)` as a hot compiled loop for immediate
    /// re-entry on subsequent back-edges, updating `stamp`'s summary and `cx`'s
    /// inline hot-loop Bloom filter.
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

    /// Mark `(stamp, backjmp_pc)` permanently rejected and update `stamp`'s
    /// summary (`hot_bits`, `all_decided`, `all_rejected`). If this clears the
    /// last hot loop of `stamp`, rebuilds `cx`'s hot Bloom filter so rejected
    /// code no longer triggers the hot activation-entry path.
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

        // Once the second loop is rejected, `all_decided` throttles non-hot
        // back-edges to 1023 while keeping bit 0 hot for immediate re-entry.
        fb.loops.borrow_mut().insert((99, 20), LoopState::Rejected);
        fb.codes.borrow_mut().insert(99, CodeFeedback { hot_bits: 1u16 << 0, all_decided: true, all_rejected: false });
        assert_eq!(fb.activation_state(99, 127), (1023, 1));
        assert!(fb.has_hot_loop(99));
        assert!(!fb.is_code_loops_rejected(99));
    }
}
