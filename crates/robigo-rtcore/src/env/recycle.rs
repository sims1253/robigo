#![allow(unsafe_code)]

use super::frame::layout::{self, CELL, OFF_CALLER, OFF_OVERFLOW, OFF_SHAPE, OFF_VERSION, SlotRef};
use robigo_heap::extra::env::ESCAPED;
use robigo_heap::{Sexp, Trace, Visitor, flags};
use std::cell::UnsafeCell;

pub(crate) fn mark_escaped(x: Sexp) {
    // SAFETY: a context record's environment words are live objects or
    // R_NilValue (records are precise roots); the bit is a header field.
    unsafe {
        if !x.is_null() && x.typ() == robigo_heap::types::ENVSXP && layout::is_slots(x) {
            x.set_extra(x.extra() | ESCAPED);
        }
    }
}

const MAX_CAPACITY: usize = 32;
const PER_CAPACITY: usize = 64;

pub(crate) struct FramePool {
    lists: UnsafeCell<Vec<Vec<Sexp>>>,
    quarantine: UnsafeCell<Vec<Sexp>>,
    quarantine_mode: bool,
}

impl Default for FramePool {
    fn default() -> FramePool {
        FramePool {
            lists: UnsafeCell::new((0..=MAX_CAPACITY).map(|_| Vec::new()).collect()),
            quarantine: UnsafeCell::new(Vec::new()),
            quarantine_mode: robigo_inputs::var("ROBIGO_FRAME_QUARANTINE").is_ok_and(|v| !v.is_empty() && v != "0"),
        }
    }
}

impl Trace for FramePool {
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        for l in self.lists.get_mut() {
            l.clear();
        }
        for x in self.quarantine.get_mut() {
            v.edge(x);
        }
    }
}

impl FramePool {
    pub(crate) fn for_each_root(&self, f: &mut dyn FnMut(Sexp)) {
        // SAFETY: a shared read; `f` gets copies and nothing it calls
        // reaches the pool (a collection runs with no `&EnvState` in use).
        let q: Vec<Sexp> = unsafe { (*self.quarantine.get()).clone() };
        for x in q {
            f(x);
        }
    }

    pub(crate) fn clear_pool(&self) {
        // SAFETY: a borrow that ends with this call, which calls nothing of
        // ours.
        for l in unsafe { &mut *self.lists.get() } {
            l.clear();
        }
    }

    pub(crate) fn take(&self, capacity: usize) -> Option<Sexp> {
        if capacity > MAX_CAPACITY {
            return None;
        }
        // SAFETY: a borrow that ends with this call, which calls nothing of
        // ours.
        unsafe { (&mut *self.lists.get())[capacity].pop() }
    }

    /// # Safety
    /// `f` is a live environment and `v` null or a live object, of the heap
    /// this pool's isolate owns (`core`); the call's `R_CleanupEnvir` and
    /// argument list cleanup have run.
    pub(crate) unsafe fn offer(&self, f: Sexp, v: Sexp, nil: Sexp, core: &mut robigo_heap::Core) {
        // SAFETY: the caller's contract.
        unsafe {
            if f == v || !layout::is_slots(f) || f.refcnt() != 0 || f.has_flag(robigo_heap::flags::IMMORTAL) {
                return;
            }
            if f.extra() & (ESCAPED | robigo_heap::extra::SEEN_BY_C | robigo_heap::extra::env::DEBUG) != 0
                || f.attrib_raw() != nil
            {
                return;
            }
            let cap = layout::capacity(f);
            if cap > MAX_CAPACITY {
                return;
            }
            for off in [OFF_OVERFLOW, OFF_VERSION, OFF_CALLER] {
                if layout::get(f, off) != nil {
                    return;
                }
            }
            if (0..cap).any(|index| matches!(SlotRef { owner: f, index }.kind(), CELL | layout::ACTIVE)) {
                return;
            }
            if self.quarantine_mode {
                core.recharge(f, |f| {
                    layout::set(f, OFF_SHAPE, nil);
                    f.set_flag(flags::SLOTS, false);
                });
                (*self.quarantine.get()).push(f);
                return;
            }
            let l = &mut (&mut *self.lists.get())[cap];
            if l.len() < PER_CAPACITY {
                l.push(f);
            }
        }
    }
}

/// # Safety
/// `f` came from [`FramePool::take`] in this interval (no collection
/// since), and `enclos` is a live environment of the same heap.
pub(crate) unsafe fn reinit(f: Sexp, enclos: Sexp) {
    // SAFETY: the caller's contract.
    unsafe {
        f.set_gp(0);
        f.set_extra(0);
        robigo_heap::env::set_enclos(f, enclos);
        layout::set_counter(f, 0);
    }
}
