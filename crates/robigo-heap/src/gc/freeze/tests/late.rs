//! The late freeze ([`Core::freeze_late`]): a value fetched after the boot
//! boundary freezes at the next collection where a frozen promise holds it
//! (docs/ledger/g3/2026-12-04-h-late-freeze.md). The tests without a
//! collection run the collection's first steps directly (the pass, then the
//! late step), so Miri runs them too.

use super::*;
use crate::layout::{node, promise};

/// Roots without freeze roots or a search path: the heap interface's
/// partial roots.
struct Plain(Vec<Sexp>);
impl Trace for Plain {
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        for x in &mut self.0 {
            v.edge(x);
        }
    }
}

/// Ordinary roots and the search path, no freeze roots.
struct PathOnly {
    all: Vec<Sexp>,
    path: Vec<Sexp>,
}
impl Trace for PathOnly {
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        for x in &mut self.all {
            v.edge(x);
        }
    }
    fn trace_search_path<V: Visitor + ?Sized>(&mut self, v: &mut V) -> bool {
        for x in &mut self.path {
            v.edge(x);
        }
        true
    }
}

/// A frozen list `root` of `n` unforced promises `ps` (value nil, an
/// INTSXP code each), the late freeze turned on and then the list frozen
/// eagerly from it, the eager freeze's DIRTY note decided by a pass from
/// `root` as the freeze root (the witness: `Core::freeze`), the boot
/// boundary taken as done: a namespace's lazy bindings after the boot.
struct Fx {
    c: Box<Core>,
    root: Sexp,
    ps: Vec<Sexp>,
}

/// # Safety
/// Nothing: the heap is fresh.
unsafe fn fixture(n: usize) -> Option<Fx> {
    let mut c = freeze_core();
    if !c.freeze_enabled() {
        return None;
    }
    let nil = c.nil();
    // SAFETY: fresh objects of this heap, rooted by the frozen list.
    unsafe {
        let mut root = nil;
        let mut ps = Vec::new();
        for _ in 0..n {
            let code = c.alloc_vector(INTSXP, 1).unwrap();
            let p = c.alloc_node(PROMSXP, nil, code, nil).unwrap();
            root = c.alloc_node(LISTSXP, p, root, nil).unwrap();
            ps.push(p);
        }
        c.enable_late_freeze();
        c.freeze(&mut WithFreeze { all: vec![root], freeze: root }, |_| false);
        assert_eq!(c.remembered.1.get(), Remembered::DIRTY, "the eager freeze noted DIRTY");
        c.frozen_pass(&mut WithFreeze { all: vec![root], freeze: root });
        assert_eq!(c.remembered.1.get(), 0, "a pass from the freeze root decided");
        assert!(ps.iter().all(|&p| c.is_frozen(p)));
        c.boundary_done = true;
        Some(Fx { c, root, ps })
    }
}

/// A fetch's result `v` registered, then stored as `p`'s value (the
/// promise forced).
///
/// # Safety
/// `p` is a live promise and `v` a live object of `c`.
unsafe fn force(c: &mut Core, p: Sexp, v: Sexp) {
    // SAFETY: the caller's contract.
    unsafe {
        c.note_fetched(v);
        p.set_promise_value(v);
    }
}

/// A collection's first steps without its marking: the pass, then the late
/// step. Returns whether the late step froze anything.
///
/// # Safety
/// Every edge `roots` shows is null or live.
unsafe fn late_step<R: Trace>(c: &mut Core, roots: &mut R) -> bool {
    // SAFETY: the caller's contract; nothing is marked.
    unsafe {
        c.frozen_pass(roots);
        c.freeze_late()
    }
}

fn queue(c: &Core) -> Vec<Sexp> {
    // SAFETY: outside a collection, nothing else borrows the queue.
    unsafe { (*c.remembered.3.list.get()).clone() }
}

fn lists_empty(c: &Core) -> bool {
    queue(c).is_empty() && c.late.fetched.is_empty() && c.late.boundary.is_empty()
}

fn logged(c: &Core, x: Sexp) -> bool {
    // SAFETY: outside a collection, nothing else borrows the log.
    unsafe { (*c.remembered.0.get()).contains(&x) }
}

/// Whether `x` is an allocated object of `c` (the sweep's view): after a
/// collection, a freed object is not.
fn live(c: &Core, x: Sexp) -> bool {
    let mut found = false;
    c.for_each_live_object(|p| found |= p as usize == x.addr());
    found
}

/// A weak reference keyed on `key`, registered.
///
/// # Safety
/// `key` is null or a live object of `c`.
unsafe fn weak_ref(c: &mut Core, key: Sexp) -> Sexp {
    let nil = c.nil();
    // SAFETY: a fresh WEAKREFSXP of this heap, its fields set before it is
    // registered.
    unsafe {
        let w = c.alloc_vector(WEAKREFSXP, 4).unwrap();
        w.set_elt(0, key);
        w.set_elt(1, nil);
        w.set_elt(2, nil);
        c.register_weak_ref(w);
        w
    }
}

/// The value of promise `p`, read raw.
///
/// # Safety
/// `p` is a live promise with tag 0.
unsafe fn value(p: Sexp) -> Sexp {
    // SAFETY: the caller's contract.
    unsafe { p.sexp_at(promise::OFF_VALUE) }
}

/// Test 1: a fetched value a frozen promise holds freezes, with what it
/// reaches, at the next collection's late step: FROZEN, on the frozen list,
/// immortal (marking does not trace it); the lists end empty; I1 to I3
/// hold.
#[test]
fn a_fetched_value_freezes_at_the_next_late_step() {
    // SAFETY: fresh objects of this heap, rooted by `roots` or the promise.
    unsafe {
        let Some(Fx { mut c, root, ps }) = fixture(1) else { return };
        let p = ps[0];
        let nil = c.nil();
        let leaf = c.alloc_vector(INTSXP, 2).unwrap();
        let v = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
        force(&mut c, p, v);
        assert_eq!(queue(&c), [p], "the store queued the promise");
        assert_eq!(c.late.fetched, [v], "the fetch is registered");
        let mut roots = WithFreeze { all: vec![root], freeze: root };
        let n = c.frozen_count();
        assert!(late_step(&mut c, &mut roots), "a batch froze");
        assert!(c.is_frozen(v) && c.is_frozen(leaf) && v.flags() & flags::IMMORTAL != 0);
        assert_eq!(c.frozen_count(), n + 2);
        assert!(c.frozen.contains(&v) && c.frozen.contains(&leaf));
        assert!(lists_empty(&c), "every list ends empty");
        assert!(c.late.i2_pending, "I2 is pending until a check runs it");
        let st = c.late_freeze_stats();
        assert_eq!((st.registrations, st.queued, st.batches, st.frozen), (1, 1, 1, 2));
        c.check_frozen();
        assert!(c.check_frozen_reach(&mut roots), "I2 ran, and it and I3 held");
    }
}

/// Test 1 under the check: the batch's collection is checked in full
/// (`ROBIGO_GC_FREEZE_CHECK=1`), I2 runs there, and the stats report the
/// batch and the collections after the boundary.
#[test]
#[cfg(not(miri))]
fn a_fetched_value_freezes_at_the_next_collection_under_the_check() {
    // SAFETY: fresh objects of this heap, rooted by `roots` or the promise.
    unsafe {
        let Some(Fx { mut c, root, ps }) = fixture(1) else { return };
        (c.freeze_check, c.freeze_full, c.freeze_grow) = (1, 1, 0);
        let mut roots = WithFreeze { all: vec![root], freeze: root };
        c.collect(&mut roots);
        let nil = c.nil();
        let leaf = c.alloc_vector(INTSXP, 2).unwrap();
        let v = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
        force(&mut c, ps[0], v);
        let full = c.freeze_full_checks;
        c.collect(&mut roots);
        assert!(c.is_frozen(v) && c.is_frozen(leaf));
        assert_eq!(c.freeze_full_checks, full + 1, "checked in full");
        assert!(!c.late.i2_pending, "I2 ran at the batch");
        let r = c.stats_report();
        assert!(r.contains("frozen-reachability passes, 2 collections after the boot boundary"), "{r}");
        assert!(
            r.contains("robigo gc: the late freeze (ROBIGO_GC_LATE_FREEZE): 1 fetches registered, 1 promise stores queued (0 dropped), 1 batches froze 2 objects, 1 empty and 0 deferred exits, longest queue 1, longest fetched list 1"),
            "{r}"
        );
    }
}

/// Test 2, source (b): a promise forced between the boundary and the first
/// collection is not frozen when its value is stored, so the store queues
/// nothing; the boundary walk stops at the later value and makes the
/// promise a candidate, and the late step of the same collection freezes
/// the value. Small and large values, reached first through the promise
/// or through another boot object.
#[test]
#[cfg(not(miri))]
fn the_boundary_walk_makes_a_promise_forced_after_it_a_candidate() {
    for (large, other_first) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        // SAFETY: fresh objects of this heap, rooted by `roots`.
        unsafe {
            c.enable_late_freeze();
            let nil = c.nil();
            let code = c.alloc_vector(INTSXP, 1).unwrap();
            let p = c.alloc_node(PROMSXP, nil, code, nil).unwrap();
            let other = c.alloc_node(LISTSXP, nil, nil, nil).unwrap();
            let root = if other_first {
                let rest = c.alloc_node(LISTSXP, p, nil, nil).unwrap();
                c.alloc_node(LISTSXP, other, rest, nil).unwrap()
            } else {
                let rest = c.alloc_node(LISTSXP, other, nil, nil).unwrap();
                c.alloc_node(LISTSXP, p, rest, nil).unwrap()
            };
            assert!(c.freeze_boundary(nil.addr(), &[]));
            let v = if large {
                c.alloc_vector(REALSXP, 100_000).unwrap()
            } else {
                let leaf = c.alloc_vector(INTSXP, 1).unwrap();
                c.alloc_node(LISTSXP, leaf, nil, nil).unwrap()
            };
            force(&mut c, p, v);
            other.store(other.as_ptr().add(node::OFF_CAR) as *mut Sexp, v);
            assert!(queue(&c).is_empty(), "({large}, {other_first}): the promise is not frozen yet");
            let mut roots = WithFreeze { all: vec![root], freeze: root };
            c.collect(&mut roots);
            assert!(c.is_frozen(p) && c.is_frozen(other), "({large}, {other_first}): the boot objects froze");
            assert!(c.is_frozen(v), "({large}, {other_first}): the later value froze at the late step");
            assert!(logged(&c, other), "({large}, {other_first}): its other referrer was logged at the boundary");
            assert_eq!(c.late_freeze_stats().batches, 1);
            assert!(lists_empty(&c));
            c.check_frozen();
        }
    }
}

/// Test 3: what does not freeze. An unregistered value; a heap with the
/// late freeze off; a candidate whose re-read fails (its value replaced,
/// made unboxed, or the promise thawed by the same collection's pass); a
/// promise tried once whatever the queue holds; the queue's cap.
#[test]
fn a_value_that_is_not_eligible_stays_ordinary() {
    // SAFETY: fresh objects of this heap, rooted by `roots` or a promise.
    unsafe {
        // unregistered: the early exit (nothing fetched)
        let Some(Fx { mut c, root, ps }) = fixture(1) else { return };
        let mut roots = WithFreeze { all: vec![root], freeze: root };
        let v = c.alloc_vector(INTSXP, 1).unwrap();
        ps[0].set_promise_value(v);
        assert!(!late_step(&mut c, &mut roots) && !c.is_frozen(v), "unregistered");
        assert_eq!(c.late_freeze_stats().empty_exits, 1);
        assert!(lists_empty(&c));

        // the late freeze off: no registration, no queue
        let mut c = freeze_core();
        let nil = c.nil();
        let code = c.alloc_vector(INTSXP, 1).unwrap();
        let p = c.alloc_node(PROMSXP, nil, code, nil).unwrap();
        let root = c.alloc_node(LISTSXP, p, nil, nil).unwrap();
        let mut roots = WithFreeze { all: vec![root], freeze: root };
        c.freeze(&mut roots, |_| false);
        c.boundary_done = true;
        assert!(!c.late_freeze_enabled());
        let v = c.alloc_vector(INTSXP, 1).unwrap();
        force(&mut c, p, v);
        assert!(lists_empty(&c), "nothing registered or queued");
        assert!(!late_step(&mut c, &mut roots) && !c.is_frozen(v), "off");
        assert_eq!(c.late_freeze_stats(), LateFreezeStats::default());
        assert!(!c.stats_report().contains("the late freeze"), "no line when off");

        // the value replaced by an unregistered one
        let Some(Fx { mut c, root, ps }) = fixture(1) else { return };
        let mut roots = WithFreeze { all: vec![root], freeze: root };
        let (v, w) = (c.alloc_vector(INTSXP, 1).unwrap(), c.alloc_vector(INTSXP, 1).unwrap());
        force(&mut c, ps[0], v);
        ps[0].set_promise_value(w);
        assert_eq!(queue(&c), [ps[0]], "queued once in a row");
        assert!(!late_step(&mut c, &mut roots), "the re-read fails");
        assert!(!c.is_frozen(v) && !c.is_frozen(w));
        assert_eq!((c.late_freeze_stats().batches, c.late.probe.tries), (1, 0));

        // the value made unboxed
        let Some(Fx { mut c, root, ps }) = fixture(1) else { return };
        let mut roots = WithFreeze { all: vec![root], freeze: root };
        let v = c.alloc_vector(INTSXP, 1).unwrap();
        force(&mut c, ps[0], v);
        v.decref();
        ps[0].set_promise_unboxed(REALSXP, 1.0f64.to_bits());
        assert!(!late_step(&mut c, &mut roots) && !c.is_frozen(v), "unboxed");
        assert_eq!(c.late.probe.tries, 0);

        // the promise thawed by this collection's pass
        let Some(Fx { mut c, root, ps }) = fixture(1) else { return };
        let mut roots = WithFreeze { all: vec![root], freeze: root };
        let v = c.alloc_vector(INTSXP, 1).unwrap();
        force(&mut c, ps[0], v);
        c.request_unfreeze(ps[0]);
        assert!(!late_step(&mut c, &mut roots), "the promise thawed");
        assert!(!c.is_frozen(ps[0]) && !c.is_frozen(v));
        assert_eq!(c.late.probe.tries, 0);

        // a promise queued twice, not in a row, is tried once; a value
        // that stops is tried once per promise and stays ordinary
        let Some(Fx { mut c, root, ps }) = fixture(2) else { return };
        let mut roots = WithFreeze { all: vec![root], freeze: root };
        let v = c.alloc_vector(INTSXP, 1).unwrap();
        v.mark_seen_by_c();
        force(&mut c, ps[0], v);
        force(&mut c, ps[1], v);
        ps[0].set_promise_value(v);
        assert_eq!(queue(&c), [ps[0], ps[1], ps[0]]);
        assert!(!late_step(&mut c, &mut roots), "the value stops");
        assert!(!c.is_frozen(v));
        assert_eq!(c.late.probe.tries, 2, "each promise tried once");
        c.check_frozen();

        // the cap
        let Some(Fx { mut c, root, ps }) = fixture(2) else { return };
        let mut roots = WithFreeze { all: vec![root], freeze: root };
        let v = c.alloc_vector(INTSXP, 1).unwrap();
        for i in 0..=crate::heap::LateQueue::MAX {
            ps[i % 2].set_promise_value(v);
        }
        let st = c.late_freeze_stats();
        assert_eq!((queue(&c).len(), st.queued, st.dropped), (4096, 4096, 1));
        assert!(!late_step(&mut c, &mut roots));
        assert!(lists_empty(&c));
        assert_eq!(c.late_freeze_stats().max_queue, 4096);
    }
}

unsafe extern "C" fn released(_: usize) {}

/// Test 4: the stops. An environment, a weak key, a weak reference, an
/// object C has seen, external data with a release callback and a
/// NO_FREEZE raw vector in a fetched value stay ordinary, and the value,
/// their frozen parent, is logged.
#[test]
fn the_late_walk_stops_where_the_boot_walk_does_and_at_environments() {
    let mut buf = [0.0f64; 2];
    // SAFETY: fresh objects of this heap, rooted by `roots` and the
    // promise; `buf` outlives the heap's use of it (nothing collects).
    unsafe {
        let Some(Fx { mut c, root, ps }) = fixture(1) else { return };
        let mut roots = WithFreeze { all: vec![root], freeze: root };
        let nil = c.nil();
        let env = c.alloc_node(ENVSXP, nil, nil, nil).unwrap();
        let key = c.alloc_node(EXTPTRSXP, nil, nil, nil).unwrap();
        let w = weak_ref(&mut c, key);
        let seen = c.alloc_vector(INTSXP, 1).unwrap();
        seen.mark_seen_by_c();
        let ext = c.alloc_extdata(REALSXP, buf.as_mut_ptr() as *mut u8, 2, 0, Some(released)).unwrap();
        let raw = c.alloc_vector(RAWSXP, 8).unwrap();
        raw.set_extra(raw.extra() | crate::extra::vector::NO_FREEZE);
        let plain = c.alloc_vector(INTSXP, 1).unwrap();
        let v = c.alloc_vector(VECSXP, 7).unwrap();
        for (i, x) in [env, key, w, seen, ext, raw, plain].into_iter().enumerate() {
            v.set_elt(i, x);
        }
        force(&mut c, ps[0], v);
        assert!(late_step(&mut c, &mut roots));
        assert!(c.is_frozen(v) && c.is_frozen(plain));
        for (x, what) in [(env, "env"), (key, "key"), (w, "weakref"), (seen, "seen"), (ext, "extdata"), (raw, "raw")] {
            assert_eq!(x.flags() & flags::IMMORTAL, 0, "{what} stays ordinary");
        }
        assert!(logged(&c, v), "their frozen parent is logged");
        c.check_frozen();
        assert!(c.check_frozen_reach(&mut roots));
    }
}

/// A release callback that counts its calls in its owner, an `AtomicUsize`.
///
/// # Safety
/// `owner` is the address of a live `AtomicUsize`.
unsafe extern "C" fn count_release(owner: usize) {
    // SAFETY: the caller's contract.
    unsafe { &*(owner as *const std::sync::atomic::AtomicUsize) }.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// §6: external data with a release callback in a late-frozen graph stays
/// ordinary, and its callback is queued at its death, after the cut, and
/// called once for its owner when the queue is drained.
#[test]
#[cfg(not(miri))]
fn external_data_under_a_late_frozen_value_dies_after_the_cut() {
    let mut buf = [0.0f64; 2];
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let owner = &calls as *const std::sync::atomic::AtomicUsize as usize;
    // SAFETY: fresh objects of this heap, rooted by `roots` and the promise
    // until the cut; `buf` outlives the heap.
    unsafe {
        let Some(Fx { mut c, root, ps }) = fixture(1) else { return };
        let mut roots = WithFreeze { all: vec![root], freeze: root };
        let nil = c.nil();
        let ext = c.alloc_extdata(REALSXP, buf.as_mut_ptr() as *mut u8, 2, owner, Some(count_release)).unwrap();
        let v = c.alloc_node(LISTSXP, ext, nil, nil).unwrap();
        force(&mut c, ps[0], v);
        c.collect(&mut roots);
        assert!(c.is_frozen(v) && !c.is_frozen(ext) && logged(&c, v));
        assert!(c.take_releases().is_empty());
        ps[0].set_promise_value(nil);
        assert_ne!(c.remembered.1.get() & Remembered::DIRTY, 0, "the cut is noted");
        c.collect(&mut roots);
        let releases = c.take_releases();
        assert_eq!(releases.len(), 1, "the external data died with its thawed parent");
        for (f, o) in releases {
            f(o);
        }
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1, "its callback ran once, for its owner");
    }
}

/// Test 6, the early exit (Sol r4 finding 4): with weak references
/// registered and data to discard, a queued candidate without a fetch,
/// and a fetch without a candidate, take the counted empty exit with no
/// visitor, key scan or sort, and leave every list empty.
#[test]
fn the_early_exit_builds_nothing_and_discards_the_lists() {
    // SAFETY: fresh objects of this heap, rooted by `roots` or the promise.
    unsafe {
        for fetch_only in [false, true] {
            let Some(Fx { mut c, root, ps }) = fixture(1) else { return };
            let mut roots = WithFreeze { all: vec![root], freeze: root };
            let nil = c.nil();
            let key = c.alloc_node(EXTPTRSXP, nil, nil, nil).unwrap();
            weak_ref(&mut c, key);
            let v = c.alloc_vector(INTSXP, 1).unwrap();
            if fetch_only {
                c.note_fetched(v);
            } else {
                ps[0].set_promise_value(v);
            }
            assert!(!lists_empty(&c), "data to discard");
            assert!(!late_step(&mut c, &mut roots));
            let pr = &c.late.probe;
            assert_eq!((pr.visitors, pr.key_scans, pr.sorts, pr.key_yields.get()), (0, 0, 0, 0), "{fetch_only}");
            assert_eq!(c.late_freeze_stats().empty_exits, 1);
            assert!(lists_empty(&c));
            assert!(!c.is_frozen(v));
        }
    }
}

/// Test 10, the thaw: a cut makes the next pass thaw the late-frozen
/// graph, and marking frees it. A seed thawed by the same collection's
/// pass is skipped, and its newly fetched value dies with it.
#[test]
#[cfg(not(miri))]
fn a_cut_late_frozen_graph_thaws_and_dies() {
    // SAFETY: fresh objects of this heap; what is read after a collection
    // is rooted.
    unsafe {
        let Some(Fx { mut c, root, ps }) = fixture(1) else { return };
        let mut roots = WithFreeze { all: vec![root], freeze: root };
        let nil = c.nil();
        let leaf = c.alloc_vector(INTSXP, 1).unwrap();
        let v = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
        force(&mut c, ps[0], v);
        c.collect(&mut roots);
        assert!(c.is_frozen(v));
        let n = c.frozen_count();
        assert!(live(&c, v) && live(&c, leaf));
        ps[0].set_promise_value(nil);
        c.collect(&mut roots);
        assert_eq!(c.frozen_count(), n - 2, "the value and its leaf thawed");
        assert_eq!(c.freeze_events().thawed_unreached, 2);
        assert!(!live(&c, v) && !live(&c, leaf), "and the same collection freed them");

        // the seed cut off as its new value is stored: skipped at the late
        // step, and both die
        let w = c.alloc_vector(INTSXP, 1).unwrap();
        force(&mut c, ps[0], w);
        let (seed, code) = (ps[0], ps[0].cdr());
        root.store(root.as_ptr().add(node::OFF_CAR) as *mut Sexp, nil);
        let tries = c.late.probe.tries;
        c.collect(&mut roots);
        assert_eq!(c.freeze_events().thawed_unreached, 4, "the seed and its code thawed");
        assert_eq!(c.late.probe.tries, tries, "the seed was skipped");
        assert_eq!(c.late_freeze_stats().frozen, 2, "nothing more froze");
        assert!(!live(&c, seed) && !live(&c, code) && !live(&c, w), "the seed, its code and its new value were freed");
    }
}

/// Test 11, a deferral: a frozen edge cut in a frozen object (DIRTY) and a
/// collection whose roots show no freeze roots defer the pass; the late
/// step drops its lists and freezes nothing. A later collection that
/// decides, after a new fetch, freezes the value.
#[test]
fn a_deferred_pass_drops_the_lists_and_a_later_fetch_freezes() {
    // SAFETY: fresh objects of this heap, rooted by the roots or a promise.
    unsafe {
        let Some(Fx { mut c, root, ps }) = fixture(2) else { return };
        let nil = c.nil();
        let mut full = WithFreeze { all: vec![root], freeze: root };
        let code = ps[1].cdr();
        ps[1].store(ps[1].as_ptr().add(promise::OFF_CODE) as *mut Sexp, nil);
        assert!(c.is_frozen(code));
        let v = c.alloc_vector(INTSXP, 1).unwrap();
        force(&mut c, ps[0], v);
        assert!(!late_step(&mut c, &mut Plain(vec![root])), "deferred");
        assert!(!c.is_frozen(v) && lists_empty(&c), "nothing froze, the lists dropped");
        assert_ne!(c.remembered.1.get() & Remembered::DIRTY, 0, "the note waits");
        assert_eq!(c.late_freeze_stats().deferred_exits, 1);
        // a deciding collection, a new fetch, a deciding late step
        c.frozen_pass(&mut full);
        assert_eq!(c.remembered.1.get(), 0);
        force(&mut c, ps[0], v);
        assert!(late_step(&mut c, &mut full), "a later fetch freezes");
        assert!(c.is_frozen(v));
    }
}

/// Ordinary roots and several freeze roots.
struct Freezes {
    all: Vec<Sexp>,
    freeze: Vec<Sexp>,
}
impl Trace for Freezes {
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        for x in &mut self.all {
            v.edge(x);
        }
    }
    fn trace_freeze<V: Visitor + ?Sized>(&mut self, v: &mut V) -> bool {
        for x in &mut self.freeze {
            v.edge(x);
        }
        true
    }
}

/// Test 11, a reported root removal (`enable_late_freeze`'s contract, §3):
/// two freeze roots, each a frozen list holding a promise; the root
/// provider drops the second from its freeze roots, keeps it among its
/// ordinary roots, and reports it (`note_overwritten` of the frozen old
/// target). A fetch stored into the first root's promise, then a
/// collection whose roots show no freeze roots: the pass defers, the late
/// step drops its lists and freezes nothing. The next full collection's
/// pass thaws the disconnected branch (its list, its promise and the
/// promise's code), which lives on as ordinary objects, and leaves the
/// first root's frozen.
#[test]
#[cfg(not(miri))]
fn a_reported_root_removal_defers_the_batch_and_the_next_pass_thaws_its_branch() {
    let mut c = freeze_core();
    if !c.freeze_enabled() {
        return;
    }
    // SAFETY: fresh objects of this heap, rooted by the roots.
    unsafe {
        let nil = c.nil();
        let mut lists = Vec::new();
        let mut ps = Vec::new();
        for _ in 0..2 {
            let code = c.alloc_vector(INTSXP, 1).unwrap();
            let p = c.alloc_node(PROMSXP, nil, code, nil).unwrap();
            lists.push(c.alloc_node(LISTSXP, p, nil, nil).unwrap());
            ps.push(p);
        }
        c.enable_late_freeze();
        c.freeze(&mut Freezes { all: lists.clone(), freeze: lists.clone() }, |_| false);
        c.boundary_done = true;
        // the eager freeze's note, decided from both freeze roots
        c.collect(&mut Freezes { all: lists.clone(), freeze: lists.clone() });
        assert_eq!(c.remembered.1.get(), 0, "decided: no note left");
        let branch = [lists[1], ps[1], ps[1].cdr()];
        assert!(branch.iter().all(|&x| c.is_frozen(x)));
        // the provider's removal, reported: the report alone notes it
        crate::gc::note_overwritten(lists[1]);
        assert_eq!(c.remembered.1.get(), Remembered::DIRTY, "the report noted DIRTY");
        let mut after = Freezes { all: lists.clone(), freeze: vec![lists[0]] };
        let v = c.alloc_vector(INTSXP, 1).unwrap();
        force(&mut c, ps[0], v);
        c.collect(&mut Plain(lists.clone()));
        assert!(!c.is_frozen(v), "deferred: nothing froze");
        assert_eq!(c.late_freeze_stats().deferred_exits, 1);
        assert_eq!((c.late_freeze_stats().batches, c.late.probe.tries), (0, 0));
        assert!(lists_empty(&c), "the lists dropped");
        assert_ne!(c.remembered.1.get() & Remembered::DIRTY, 0, "the note waits");
        assert!(branch.iter().all(|&x| c.is_frozen(x)), "nothing thawed yet");
        c.collect(&mut after);
        assert_eq!(c.remembered.1.get(), 0, "the pass decided");
        assert!(branch.iter().all(|&x| !c.is_frozen(x)), "the disconnected branch thawed");
        assert!(branch.iter().all(|&x| live(&c, x)), "and lives as ordinary objects");
        assert!(c.is_frozen(lists[0]) && c.is_frozen(ps[0]), "the other root's stays frozen");
        assert!(!c.is_frozen(v), "the dropped batch froze nothing later");
        c.check_frozen();
    }
}

/// Test 12, counts: the late freeze sets no count; a late-frozen value is
/// counted through a store into a frozen container, a binding, a drop and
/// a thaw, as an ordinary one is; `mark_not_mutable` saturates it.
#[test]
fn a_late_frozen_value_keeps_its_count() {
    // SAFETY: fresh objects of this heap, rooted by the roots, a promise
    // or `cell`.
    unsafe {
        let Some(Fx { mut c, root, ps }) = fixture(2) else { return };
        let mut roots = WithFreeze { all: vec![root], freeze: root };
        let nil = c.nil();
        let v = c.alloc_vector(INTSXP, 1).unwrap();
        let u = c.alloc_vector(INTSXP, 1).unwrap();
        force(&mut c, ps[0], v);
        force(&mut c, ps[1], u);
        assert_eq!(v.refcnt(), 1, "the promise's reference");
        assert!(late_step(&mut c, &mut roots));
        assert!(c.is_frozen(v) && v.refcnt() == 1, "frozen, no count set");
        let spare = root.cdr();
        spare.store(spare.as_ptr().add(node::OFF_CDR) as *mut Sexp, v);
        assert_eq!(v.refcnt(), 2, "a store into a frozen container counts");
        let cell = c.alloc_node(LISTSXP, v, nil, nil).unwrap();
        assert_eq!(v.refcnt(), 3, "a binding counts");
        spare.store(spare.as_ptr().add(node::OFF_CDR) as *mut Sexp, nil);
        assert_eq!(v.refcnt(), 2, "a drop");
        ps[0].set_promise_value(nil);
        assert_eq!(v.refcnt(), 1);
        c.frozen_pass(&mut roots);
        assert!(!c.is_frozen(v) && v.refcnt() == 1, "the thaw keeps the count: the binding's");
        cell.store(cell.as_ptr().add(node::OFF_CAR) as *mut Sexp, nil);
        assert_eq!(v.refcnt(), 0);
        assert!(c.is_frozen(u));
        u.mark_not_mutable();
        assert_eq!(u.refcnt(), u16::MAX, "saturated while frozen");
    }
}

/// §5's death sequence, variants A (the key registered before the late
/// walk: stopped) and B (a late-frozen EXTPTRSXP keyed afterwards: thawed
/// by `request_unfreeze` in a collection before the cut, alive), each with
/// step 3 a full-roots collection (the reference is ready there) or a
/// partial-roots one (not ready; the note kept; a pending fetch dropped),
/// then a deciding one (ready).
///
/// # Safety
/// Nothing: the heap is fresh.
#[cfg(not(miri))]
unsafe fn death(b: bool, partial: bool) {
    // SAFETY: fresh objects of this heap; the key is rooted by its
    // referrer until the cut, and a collection decides it after.
    unsafe {
        let Some(Fx { mut c, root, ps }) = fixture(2) else { return };
        let (p, p2) = (ps[0], ps[1]);
        let nil = c.nil();
        let key = c.alloc_node(EXTPTRSXP, nil, nil, nil).unwrap();
        let v = c.alloc_node(LISTSXP, key, nil, nil).unwrap();
        let mut full = WithFreeze { all: vec![root], freeze: root };
        if !b {
            weak_ref(&mut c, key);
        }
        force(&mut c, p, v);
        c.collect(&mut full);
        assert!(c.is_frozen(v), "({b}, {partial}): the value froze");
        assert_eq!(c.is_frozen(key), b, "({b}, {partial}): a registered key stops");
        if b {
            weak_ref(&mut c, key);
            assert_eq!(c.pending_unfreeze, [key]);
            c.collect(&mut full);
            assert!(!c.is_frozen(key) && c.pending_finalizer_count() == 0, "({b}, {partial}): thawed, alive");
            assert!(logged(&c, v), "its frozen referrer is logged");
        }
        // the cut: an upstream frozen edge to the key's referrer
        p.set_promise_value(nil);
        assert_ne!(c.remembered.1.get() & Remembered::DIRTY, 0, "({b}, {partial}): the cut is noted");
        if partial {
            let u = c.alloc_vector(INTSXP, 1).unwrap();
            force(&mut c, p2, u);
            c.collect(&mut Plain(vec![root]));
            assert_eq!(c.pending_finalizer_count(), 0, "({b}, {partial}): not ready, the pass deferred");
            assert_ne!(c.remembered.1.get() & Remembered::DIRTY, 0, "({b}, {partial}): the note is kept");
            assert!(lists_empty(&c) && !c.is_frozen(u), "({b}, {partial}): the late lists dropped");
            assert_eq!(c.late_freeze_stats().deferred_exits, 1);
        }
        c.collect(&mut full);
        assert_eq!(c.pending_finalizer_count(), 1, "({b}, {partial}): ready at the deciding collection");
    }
}

#[test]
#[cfg(not(miri))]
fn a_stopped_weak_key_dies_after_the_cut() {
    // SAFETY: `death`'s.
    unsafe {
        death(false, false);
        death(false, true);
    }
}

#[test]
#[cfg(not(miri))]
fn a_late_frozen_key_thaws_when_keyed_and_dies_after_the_cut() {
    // SAFETY: `death`'s.
    unsafe {
        death(true, false);
        death(true, true);
    }
}

/// §5, a pending unfreeze alone with roots that show no freeze roots: the
/// pass defers and keeps the queue, nothing late-freezes, and a later pass
/// with freeze roots thaws the queued object.
#[test]
fn a_pending_unfreeze_alone_defers_and_is_kept() {
    // SAFETY: fresh objects of this heap, rooted by the roots or a promise.
    unsafe {
        let Some(Fx { mut c, root, ps }) = fixture(2) else { return };
        let mut full = WithFreeze { all: vec![root], freeze: root };
        let nil = c.nil();
        let key = c.alloc_node(EXTPTRSXP, nil, nil, nil).unwrap();
        let v = c.alloc_node(LISTSXP, key, nil, nil).unwrap();
        force(&mut c, ps[0], v);
        assert!(late_step(&mut c, &mut full) && c.is_frozen(key));
        weak_ref(&mut c, key);
        assert_eq!(c.remembered.1.get(), 0, "no note: the queue alone");
        let u = c.alloc_vector(INTSXP, 1).unwrap();
        force(&mut c, ps[1], u);
        assert!(!late_step(&mut c, &mut Plain(vec![root])));
        assert_eq!(c.pending_unfreeze, [key], "the queue is kept");
        assert!(!c.is_frozen(u) && lists_empty(&c));
        c.frozen_pass(&mut full);
        assert!(!c.is_frozen(key) && c.pending_unfreeze.is_empty(), "thawed by the deciding pass");
    }
}

/// §5, a late batch inside a finalizer pass (Sol r3 finding 1, r4 finding
/// 1): the finalizer's own reference is a null entry of the list; a second,
/// live reference is keyed on an EXTPTRSXP the fetched value reaches. The
/// batch skips the null entry, stops the key, and logs its frozen parent.
#[test]
#[cfg(not(miri))]
fn a_late_batch_inside_a_finalizer_pass_skips_its_null_entry() {
    // SAFETY: fresh objects of this heap, rooted by the roots.
    unsafe {
        let Some(Fx { mut c, root, ps }) = fixture(1) else { return };
        let nil = c.nil();
        let dead = c.alloc_node(EXTPTRSXP, nil, nil, nil).unwrap();
        weak_ref(&mut c, dead);
        let key = c.alloc_node(EXTPTRSXP, nil, nil, nil).unwrap();
        weak_ref(&mut c, key);
        let mut roots = WithFreeze { all: vec![root, key], freeze: root };
        c.collect(&mut roots);
        assert_eq!(c.pending_finalizer_count(), 1);
        assert!(c.pop_finalizable().is_some(), "the pass takes the ready one");
        assert!(c.weak_refs.iter().any(|w| w.is_null()), "a null entry until the pass ends");
        // the finalizer forces a binding and calls gc()
        let v = c.alloc_node(LISTSXP, key, nil, nil).unwrap();
        force(&mut c, ps[0], v);
        c.collect(&mut roots);
        assert!(c.is_frozen(v) && !c.is_frozen(key), "the key stays ordinary");
        assert!(logged(&c, v), "its frozen parent is logged");
        assert_eq!(c.late.probe.key_yields.get(), 1, "the live key, and not the null entry");
        c.end_finalizer_pass();
        c.check_frozen();
    }
}

/// §5, the boot variant: a ready reference popped before the boundary is
/// drawn, a live weak key among the pins. The boundary rejects that pin
/// (asserted at once), the first collection runs before the pass ends, and
/// the key stays ordinary in the boot walk with its frozen referrer logged.
#[test]
#[cfg(not(miri))]
fn the_boot_walk_inside_a_finalizer_pass_skips_its_null_entry() {
    let mut c = freeze_core();
    if !c.freeze_enabled() {
        return;
    }
    // SAFETY: fresh objects of this heap, rooted by the roots.
    unsafe {
        let nil = c.nil();
        let dead = c.alloc_node(ENVSXP, nil, nil, nil).unwrap();
        weak_ref(&mut c, dead);
        let key = c.alloc_node(ENVSXP, nil, nil, nil).unwrap();
        weak_ref(&mut c, key);
        let holder = c.alloc_node(LISTSXP, key, nil, nil).unwrap();
        let root = c.alloc_node(LISTSXP, holder, nil, nil).unwrap();
        let mut roots = WithFreeze { all: vec![root], freeze: root };
        c.collect(&mut roots);
        assert!(c.pop_finalizable().is_some());
        assert!(c.freeze_boundary(nil.addr(), &[key]));
        assert!((*c.remembered.2.get()).is_empty(), "the weak key's pin is rejected at the boundary");
        c.collect(&mut roots);
        assert!(c.is_frozen(holder) && !c.is_frozen(key), "the key stays ordinary");
        assert!(logged(&c, holder));
        c.end_finalizer_pass();
        c.check_frozen();
    }
}

/// §5, the key guard (Sol r5 finding 5): references whose key is null or
/// immortal give the boundary's key set, the boot walk and the late walk
/// nothing to stop; a live key is given once a reference has one.
#[test]
fn null_and_immortal_weak_keys_are_not_stopped() {
    let mut c = freeze_core();
    if !c.freeze_enabled() {
        return;
    }
    // SAFETY: fresh objects of this heap, rooted by the roots; nothing
    // collects (the collector's own weak-reference walks read a key).
    unsafe {
        c.enable_late_freeze();
        let nil = c.nil();
        weak_ref(&mut c, Sexp::NULL);
        weak_ref(&mut c, nil);
        let code = c.alloc_vector(INTSXP, 1).unwrap();
        let p = c.alloc_node(PROMSXP, nil, code, nil).unwrap();
        let root = c.alloc_node(LISTSXP, p, nil, nil).unwrap();
        let mut roots = WithFreeze { all: vec![root], freeze: root };
        assert!(c.freeze_boundary(nil.addr(), &[]));
        assert_eq!(c.late.probe.key_yields.get(), 0, "the boundary's key set");
        c.freeze_at_boundary(&mut roots);
        assert!(c.is_frozen(p));
        assert_eq!(c.late.probe.key_yields.get(), 0, "the boot walk");
        let v = c.alloc_vector(INTSXP, 1).unwrap();
        force(&mut c, p, v);
        assert!(late_step(&mut c, &mut roots) && c.is_frozen(v));
        assert_eq!(c.late.probe.key_yields.get(), 0, "the late walk");
        let key = c.alloc_node(EXTPTRSXP, nil, nil, nil).unwrap();
        weak_ref(&mut c, key);
        let w = c.alloc_vector(INTSXP, 1).unwrap();
        force(&mut c, p, w);
        assert!(late_step(&mut c, &mut roots), "a deciding pass, then a batch");
        assert_eq!(c.late.probe.key_yields.get(), 1, "a live key is yielded");
    }
}

/// §5, a clean partial-root batch (Sol r3 finding 5): after a deciding
/// pass, a fetch, then roots with the same ordinary edges but no freeze
/// roots. The batch runs on the last pass's witness (no pass walks), and
/// I2 run explicitly with the freeze roots, before any pass could repair
/// the graph, holds.
#[test]
fn a_clean_batch_runs_without_freeze_roots_and_i2_holds() {
    // SAFETY: fresh objects of this heap, rooted by the roots or a promise.
    unsafe {
        let Some(Fx { mut c, root, ps }) = fixture(1) else { return };
        let mut full = WithFreeze { all: vec![root], freeze: root };
        c.remembered.note(Remembered::DIRTY);
        c.frozen_pass(&mut full);
        let passes = c.frozen_passes();
        let nil = c.nil();
        let leaf = c.alloc_vector(INTSXP, 1).unwrap();
        let v = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
        force(&mut c, ps[0], v);
        assert!(late_step(&mut c, &mut Plain(vec![root])));
        assert!(c.is_frozen(v) && c.is_frozen(leaf));
        assert_eq!(c.frozen_passes(), passes, "no walk");
        assert!(c.late.i2_pending);
        assert!(c.check_frozen_reach(&mut full), "I2 ran and held");
    }
}

/// A frozen root list with an unforced promise and a frozen environment on
/// the search path, frozen with the path shown (the snapshot known).
///
/// # Safety
/// Nothing: the heap is fresh.
unsafe fn path_fixture() -> Option<(Box<Core>, Sexp, Sexp, Sexp)> {
    let mut c = freeze_core();
    if !c.freeze_enabled() {
        return None;
    }
    let nil = c.nil();
    // SAFETY: fresh objects of this heap, rooted by the frozen list.
    unsafe {
        let code = c.alloc_vector(INTSXP, 1).unwrap();
        let p = c.alloc_node(PROMSXP, nil, code, nil).unwrap();
        let root = c.alloc_node(LISTSXP, p, nil, nil).unwrap();
        let env = c.alloc_node(ENVSXP, nil, nil, nil).unwrap();
        c.enable_late_freeze();
        c.freeze(&mut WithPath { all: vec![root, env], freeze: root, path: vec![env] }, |_| false);
        // (the eager freeze's DIRTY note, decided from the freeze root)
        c.frozen_pass(&mut WithPath { all: vec![root, env], freeze: root, path: vec![env] });
        assert_eq!(c.remembered.1.get(), 0);
        assert!(c.path_snapshot.is_some() && c.is_frozen(env));
        c.boundary_done = true;
        Some((c, root, p, env))
    }
}

/// §5, the path-only note: PATH_WRITTEN alone with no search-path view
/// defers the pass and nothing late-freezes; with a view whose frozen
/// members are unchanged the note clears without a walk, and the batch
/// runs without freeze roots.
#[test]
fn a_path_note_alone_defers_without_the_path_and_clears_with_it() {
    // SAFETY: fresh objects of this heap, rooted by the roots or the promise.
    unsafe {
        let Some((mut c, root, p, env)) = path_fixture() else { return };
        let v = c.alloc_vector(INTSXP, 1).unwrap();
        c.remembered.note(Remembered::PATH_WRITTEN);
        force(&mut c, p, v);
        assert!(!late_step(&mut c, &mut Plain(vec![root, env])));
        assert!(!c.is_frozen(v) && c.remembered.1.get() == Remembered::PATH_WRITTEN, "deferred");
        assert_eq!(c.late_freeze_stats().deferred_exits, 1);
        let passes = c.frozen_passes();
        force(&mut c, p, v);
        assert!(late_step(&mut c, &mut PathOnly { all: vec![root, env], path: vec![env] }));
        assert!(c.is_frozen(v) && c.remembered.1.get() == 0, "the note cleared, the batch ran");
        assert_eq!(c.frozen_passes(), passes, "without a walk");
    }
}

/// §5, the unknown snapshot: PATH_WRITTEN with no snapshot known needs a
/// walk even for an empty path; with no freeze roots the pass defers and
/// nothing late-freezes.
#[test]
fn a_path_note_with_an_unknown_snapshot_defers_without_freeze_roots() {
    // SAFETY: fresh objects of this heap, rooted by the roots or the promise.
    unsafe {
        let Some(Fx { mut c, root, ps }) = fixture(1) else { return };
        assert!(c.path_snapshot.is_none());
        c.remembered.note(Remembered::PATH_WRITTEN);
        let v = c.alloc_vector(INTSXP, 1).unwrap();
        force(&mut c, ps[0], v);
        assert!(!late_step(&mut c, &mut PathOnly { all: vec![root], path: vec![] }));
        assert!(!c.is_frozen(v) && c.remembered.1.get() == Remembered::PATH_WRITTEN);
        assert_eq!(c.late_freeze_stats().deferred_exits, 1);
    }
}

/// §5, I2-pending across an ineligible check, off the full stride (Sol r6
/// finding 3), `ROBIGO_GC_FREEZE_CHECK=2,4`: a clean partial-root batch
/// with a planted fault (its value orphaned without a note); at a due
/// check whose roots show freeze roots but no search path while a path
/// note waits, the pass defers, I1 and I3 run and I2 stays pending; at a
/// later due check off the full stride with the unchanged path, the note
/// clears without a walk and I2 runs and names the orphan.
#[test]
#[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
#[cfg(not(miri))]
fn i2_stays_pending_until_a_check_can_run_it() {
    // SAFETY: fresh objects of this heap, rooted by the roots; the orphan
    // is frozen (never freed).
    unsafe {
        let Some((mut c, root, p, env)) = path_fixture() else { return };
        (c.freeze_check, c.freeze_full, c.freeze_grow) = (2, 4, 0);
        let nil = c.nil();
        let mut with_path = WithPath { all: vec![root, env], freeze: root, path: vec![env] };
        c.collect(&mut with_path);
        assert_eq!(c.freeze_full_checks, 1, "the first checked collection with a frozen set");
        let v = c.alloc_vector(INTSXP, 1).unwrap();
        force(&mut c, p, v);
        let full = c.freeze_full_checks;
        c.collect(&mut PathOnly { all: vec![root, env], path: vec![env] });
        assert!(c.is_frozen(v) && c.freeze_full_checks == full + 1, "the batch's collection is checked in full");
        assert!(c.late.i2_pending, "without freeze roots I2 could not run");
        *(p.word(promise::OFF_VALUE) as *mut Sexp) = nil;
        c.remembered.note(Remembered::PATH_WRITTEN);
        let mut no_path = WithFreeze { all: vec![root, env], freeze: root };
        let due = |c: &Core| c.freeze_check_count + 1 >= c.freeze_check;
        // step 3: the next due check, its pass deferred
        loop {
            let (checks, reach) = (c.freeze_checks, c.late.probe.reach_checks.get());
            let d = due(&c);
            c.collect(&mut no_path);
            if d {
                assert_eq!(c.freeze_checks, checks + 1, "I1 ran");
                assert_eq!(c.late.probe.reach_checks.get(), reach + 1, "I3 ran");
                break;
            }
        }
        assert!(c.late.i2_pending && c.remembered.1.get() == Remembered::PATH_WRITTEN, "I2 is still pending");
        // step 4: a due check off the full stride, with the path
        while !(due(&c) && !c.freeze_checks_frozen.is_multiple_of(c.freeze_full as u64)) {
            c.collect(&mut no_path);
        }
        let passes = c.frozen_passes();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.collect(&mut with_path)));
        let msg = r.expect_err("I2 names the orphan");
        let msg = msg.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(msg.contains("is unreachable from the freeze roots"), "{msg}");
        assert_eq!(c.frozen_passes(), passes, "the note cleared without a walk");
        assert!(c.is_frozen(v));
    }
}

/// §8, the cadence: a batch at a collection where neither the period nor
/// the full stride is due completes a full check.
#[test]
#[cfg(not(miri))]
fn a_batch_makes_its_collection_a_full_check() {
    // SAFETY: fresh objects of this heap, rooted by the roots or a promise.
    unsafe {
        let Some(Fx { mut c, root, ps }) = fixture(1) else { return };
        (c.freeze_check, c.freeze_full, c.freeze_grow) = (4, 4, 0);
        let mut roots = WithFreeze { all: vec![root], freeze: root };
        c.collect(&mut roots);
        c.collect(&mut roots);
        let (checks, full) = (c.freeze_checks, c.freeze_full_checks);
        assert_eq!(c.freeze_check_count, 1, "the period is not due");
        let v = c.alloc_vector(INTSXP, 1).unwrap();
        force(&mut c, ps[0], v);
        c.collect(&mut roots);
        assert!(c.is_frozen(v));
        assert_eq!((c.freeze_checks, c.freeze_full_checks), (checks + 1, full + 1), "checked in full");
        assert!(!c.late.i2_pending);
    }
}

/// §8, planted failures, each named at the batch's collection under
/// `ROBIGO_GC_FREEZE_CHECK=16,16`: an unlogged late-frozen parent whose
/// stopped child only it reaches (I1); a grandchild the main marker skips
/// (the independent trace); a late-frozen value cut without a note (I2);
/// one left off the frozen list, and one listed twice (I3).
#[test]
#[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
#[cfg(not(miri))]
fn the_check_names_a_defect_of_the_batch_at_its_collection() {
    for (fault, skip, expect) in [
        (LateFault::NoLog, false, "unmarked after marking"),
        (LateFault::None, true, "the frozen-aware trace left it unmarked"),
        (LateFault::CutSeed, false, "is unreachable from the freeze roots"),
        (LateFault::Unlisted, false, "has FROZEN but is not on the frozen list"),
        (LateFault::ListedTwice, false, "is on the frozen list twice"),
    ] {
        // SAFETY: fresh objects of this heap, rooted by the roots or a
        // promise; the planted defect is the test's.
        unsafe {
            let Some(Fx { mut c, root, ps }) = fixture(1) else { return };
            (c.freeze_check, c.freeze_full, c.freeze_grow) = (16, 16, 0);
            let mut roots = WithFreeze { all: vec![root], freeze: root };
            c.collect(&mut roots);
            c.collect(&mut roots);
            let nil = c.nil();
            let grandchild = c.alloc_vector(INTSXP, 1).unwrap();
            let env = c.alloc_node(ENVSXP, grandchild, nil, nil).unwrap();
            let v = c.alloc_node(LISTSXP, env, nil, nil).unwrap();
            force(&mut c, ps[0], v);
            c.late.probe.fault = fault;
            if skip {
                c.late.probe.skip_mark = Some(grandchild);
            }
            let checks = c.freeze_checks;
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.collect(&mut roots)));
            let msg = r.expect_err("the check fails");
            let msg = msg.downcast_ref::<String>().cloned().unwrap_or_default();
            assert!(msg.contains(expect), "{fault:?}: {msg}");
            assert_eq!(c.freeze_checks, checks + 1, "{fault:?}: at the batch's collection");
        }
    }
}

/// §7, the movers (`ROBIGO_GC_MOVE=1` and `young:16`): a value moved once
/// before its fetch registers freezes where it is, a large one too, at a
/// collection that moves; a NO_FREEZE raw child stays ordinary and moves,
/// forwarded through the log: the frozen parent's slot names the copy.
#[test]
#[cfg(not(miri))]
fn a_late_frozen_value_stays_put_and_its_stopped_child_moves() {
    for young in [true, false] {
        let mut c = freeze_core();
        if !c.freeze_enabled() || c.freeze_check != 0 {
            return;
        }
        // SAFETY: fresh objects of this heap, rooted by `roots`; nothing
        // has been handed to C.
        unsafe {
            if young {
                c.set_gc_move_young(16)
            } else {
                c.set_gc_move(true)
            }
            c.set_torture(false);
            c.enable_late_freeze();
            let nil = c.nil();
            let code = c.alloc_vector(INTSXP, 1).unwrap();
            let p = c.alloc_node(PROMSXP, nil, code, nil).unwrap();
            let root = c.alloc_node(LISTSXP, p, nil, nil).unwrap();
            assert!(c.freeze_boundary(nil.addr(), &[]));
            let mut roots = WithFreeze { all: vec![root], freeze: root };
            c.collect(&mut roots);
            assert!(c.is_frozen(p) && roots.all[0] == root);
            // a mixed block: dead fillers around the value
            let _ = c.alloc_vector(INTSXP, 3).unwrap();
            let big = c.alloc_vector(REALSXP, 100_000).unwrap();
            let v0 = c.alloc_vector(VECSXP, 2).unwrap();
            let _ = c.alloc_vector(INTSXP, 3).unwrap();
            v0.set_elt(1, big);
            roots.all.push(v0);
            c.collect(&mut roots);
            let v = roots.all.pop().unwrap();
            assert_ne!(v, v0, "young {young}: the value moved once");
            // a young child, movable by either mover
            let raw1 = c.alloc_vector(RAWSXP, 8).unwrap();
            raw1.set_extra(raw1.extra() | crate::extra::vector::NO_FREEZE);
            v.set_elt(0, raw1);
            let big1 = *(v.std_data() as *const Sexp).add(1);
            force(&mut c, p, v);
            c.collect(&mut roots);
            // (addresses first, through the frozen promise and the live
            // parent: a header is read only once its object is known live)
            assert_eq!(value(p), v, "young {young}: the value stayed put");
            assert!(c.is_frozen(v), "young {young}: frozen in place");
            let (raw2, big2) = (*(v.std_data() as *const Sexp), *(v.std_data() as *const Sexp).add(1));
            assert_eq!(big2, big1, "young {young}: the large element stayed put");
            assert!(c.is_frozen(big2), "young {young}: and froze");
            assert!(
                raw2 != raw1 && live(&c, raw2),
                "young {young}: the raw child moved, and the parent's slot names a live copy"
            );
            assert!(!c.is_frozen(raw2), "young {young}: the copy is ordinary");
            assert_eq!(raw2.typ(), RAWSXP, "young {young}: the parent's slot names the copy");
            assert!(logged(&c, v), "young {young}: through the log");
            c.check_frozen();
        }
    }
}

/// The late freeze's activation without a witness is refused (Sol code r1
/// finding 1): once anything is frozen, `enable_late_freeze` panics, since
/// that freeze may not have walked from the freeze roots. Nothing is
/// changed: the late freeze stays off.
#[test]
#[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
fn turning_the_late_freeze_on_after_a_freeze_is_refused() {
    let mut c = freeze_core();
    if !c.freeze_enabled() {
        return;
    }
    let nil = c.nil();
    // SAFETY: fresh objects of this heap, rooted by `roots`; the eager
    // freeze runs with the late freeze off, whose contract it then has not.
    unsafe {
        let x = c.alloc_vector(INTSXP, 1).unwrap();
        let root = c.alloc_node(LISTSXP, x, nil, nil).unwrap();
        c.freeze(&mut Plain(vec![root]), |_| false);
        assert!(c.is_frozen(x));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.enable_late_freeze()));
        let msg = r.expect_err("refused");
        let msg = msg.downcast_ref::<&str>().copied().unwrap_or_default();
        assert_eq!(
            msg,
            "robigo: the late freeze is turned on before anything is frozen (its witness starts at the next freeze)"
        );
        assert!(!c.late_freeze_enabled());
    }
}

/// An eager freeze from roots that are not the collector's freeze roots is
/// no witness (Sol code r2 finding 1): with the late freeze on it notes
/// DIRTY, so a collection whose roots show no freeze roots defers, and the
/// next one that shows them decides the frozen set from its own freeze
/// roots before its late step: the promise the eager freeze reached only
/// through a temporary root thaws, and the value stored into it stays
/// ordinary. The cut between the eager freeze and the first collection
/// (the temporary root gone) needs no report.
#[test]
#[cfg(not(miri))]
fn an_eager_freeze_from_other_roots_is_decided_before_any_batch() {
    let mut c = freeze_core();
    if !c.freeze_enabled() {
        return;
    }
    // SAFETY: fresh objects of this heap, rooted by the roots.
    unsafe {
        let nil = c.nil();
        let code = c.alloc_vector(INTSXP, 1).unwrap();
        let p = c.alloc_node(PROMSXP, nil, code, nil).unwrap();
        let tmp = c.alloc_node(LISTSXP, p, nil, nil).unwrap();
        let kept = c.alloc_node(LISTSXP, nil, nil, nil).unwrap();
        c.enable_late_freeze();
        c.freeze(&mut Freezes { all: vec![tmp, kept], freeze: vec![tmp, kept] }, |_| false);
        c.boundary_done = true;
        assert!(c.is_frozen(p) && c.is_frozen(kept));
        assert_eq!(c.remembered.1.get(), Remembered::DIRTY, "the eager freeze noted DIRTY");
        // the collector's freeze roots: `kept` only; `p` is an ordinary root
        let v = c.alloc_vector(INTSXP, 1).unwrap();
        force(&mut c, p, v);
        c.collect(&mut Plain(vec![p, kept]));
        assert!(!c.is_frozen(v), "no freeze roots shown: deferred");
        assert_eq!((c.late_freeze_stats().deferred_exits, c.late_freeze_stats().batches), (1, 0));
        let w = c.alloc_vector(INTSXP, 1).unwrap();
        force(&mut c, p, w);
        let passes = c.frozen_passes();
        let unreached = c.freeze_events().thawed_unreached;
        let mut after = Freezes { all: vec![p, kept], freeze: vec![kept] };
        c.collect(&mut after);
        assert_eq!(c.frozen_passes(), passes + 1, "the pass decided from the collector's freeze roots");
        assert_eq!(c.remembered.1.get(), 0);
        // (`tmp` is swept: only the live objects' headers are read)
        assert_eq!(c.freeze_events().thawed_unreached, unreached + 3, "the temporary root's branch thawed");
        assert!(!live(&c, tmp), "the list dies");
        assert!(live(&c, p) && !c.is_frozen(p) && !c.is_frozen(code), "the promise lives on as an ordinary root");
        assert!(c.is_frozen(kept));
        // (the batch ran: its one candidate, thawed by the pass, froze nothing)
        assert!(!c.is_frozen(w), "the value stays ordinary");
        assert_eq!((c.late_freeze_stats().batches, c.late_freeze_stats().frozen), (1, 0));
        c.check_frozen();
        assert!(c.check_frozen_reach(&mut after), "I2 holds");
    }
}
