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
use std::collections::{HashMap, HashSet};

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

/// 2-bit Bloom mask for `(stamp, backjmp_pc)` used by `Cx::native_hot_bloom()`
/// to avoid touching `RtState` / `FeedbackVector` on the `Op::BackJmp` fast
/// path for cold or rejected loops.
#[inline(always)]
pub const fn bloom_mask(stamp: u64, backjmp_pc: usize) -> u64 {
    let h = (stamp ^ ((backjmp_pc as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    (1u64 << ((h >> 58) & 63)) | (1u64 << ((h >> 52) & 63))
}

/// Per-isolate feedback table for compiled bytecode loops, stored on `RtState`.
#[derive(Default)]
pub struct FeedbackVector {
    /// Fast guard: `false` until the first hot or rejected loop is recorded,
    /// so cold lookups skip borrowing `loops` entirely.
    has_entries: Cell<bool>,
    /// Per-`(code_stamp, backjmp_pc)` loop state.
    ///
    /// Code stamps never repeat (`Cx::next_code_stamp`), so entries for dead
    /// code objects — and their OR-accumulated `Cx::native_hot_bloom` bits,
    /// which are rebuilt on `Hot -> Rejected` transitions — live until
    /// `RtState` is replaced (e.g. `define_builtins`, which clears the Bloom
    /// filter in tandem) or the isolate is dropped. Correctness does not depend
    /// on eviction (`LoopState::Default` guards cold loops on Bloom hits), and
    /// typical sessions promote far fewer than 32 distinct hot loop sites; add
    /// periodic pruning/rebuilding if long-lived sessions re-stamp many hot
    /// closures.
    loops: RefCell<HashMap<(u64, u32), LoopState>>,
    /// Code stamps whose every `Op::BackJmp` has been permanently rejected.
    rejected_codes: RefCell<HashSet<u64>>,
}

impl FeedbackVector {
    /// An empty feedback table (zero heap allocations).
    pub fn new() -> FeedbackVector {
        FeedbackVector::default()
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

    /// True if all loops in the code object with `stamp` were permanently
    /// rejected.
    #[inline]
    pub fn is_code_loops_rejected(&self, stamp: u64) -> bool {
        if !self.has_entries.get() {
            return false;
        }
        self.rejected_codes.borrow().contains(&stamp)
    }

    /// Mark `(stamp, backjmp_pc)` as a hot compiled loop for immediate
    /// re-entry on subsequent back-edges, updating `cx`'s inline hot-loop
    /// Bloom filter.
    pub fn mark_loop_hot(&self, cx: &Cx, stamp: u64, backjmp_pc: usize) {
        let Ok(pc) = u32::try_from(backjmp_pc) else {
            return;
        };
        self.loops.borrow_mut().insert((stamp, pc), LoopState::Hot);
        self.has_entries.set(true);
        cx.set_native_hot_bloom(cx.native_hot_bloom() | bloom_mask(stamp, backjmp_pc));
    }

    /// Mark `(stamp, backjmp_pc)` permanently rejected. When `all_in_code` is
    /// true, also records `stamp` in `rejected_codes` so `on_backjmp` skips
    /// immediately. Updates `cx`'s rejected-loop Bloom filter so the fast path
    /// throttles this site back to the 1023 poll cadence, and if the loop was
    /// previously marked hot, rebuilds `cx`'s hot Bloom filter so the rejected
    /// loop no longer hits the hot fast path.
    pub fn mark_loop_rejected(&self, cx: &Cx, stamp: u64, backjmp_pc: usize, all_in_code: bool) {
        let Ok(pc) = u32::try_from(backjmp_pc) else {
            return;
        };
        let prev = {
            let mut map = self.loops.borrow_mut();
            map.insert((stamp, pc), LoopState::Rejected)
        };
        if all_in_code {
            self.rejected_codes.borrow_mut().insert(stamp);
        }
        self.has_entries.set(true);
        cx.set_native_rejected_bloom(cx.native_rejected_bloom() | bloom_mask(stamp, backjmp_pc));
        if prev == Some(LoopState::Hot) {
            let mut bloom = 0u64;
            for (&(s, p), &st) in self.loops.borrow().iter() {
                if st == LoopState::Hot {
                    bloom |= bloom_mask(s, p as usize);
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
    fn bloom_mask_sets_at_least_one_bit_and_distinguishes_sites() {
        let m1 = bloom_mask(1, 10);
        let m2 = bloom_mask(1, 11);
        let m3 = bloom_mask(2, 10);
        assert_ne!(m1, 0);
        assert_ne!(m2, 0);
        assert_ne!(m3, 0);
        assert!(m1 != m2 || m1 != m3);
    }

    #[test]
    fn empty_feedback_returns_default() {
        let fb = FeedbackVector::new();
        assert_eq!(fb.loop_state(42, 7), LoopState::Default);
        assert!(!fb.is_code_loops_rejected(42));
    }
}
