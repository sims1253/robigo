//! The boot heap's freeze (docs/ledger/g3/2026-11-21-h-boot-freeze-bar.md
//! and its amendment, 2026-11-21-h-boot-freeze-check.md).
//!
//! **On by default** since the fold (step 2,
//! docs/ledger/g3/2026-11-23-h-freeze-fold.md): `ROBIGO_GC_FREEZE=0` turns
//! it off ([`Core::freeze_enabled`]). Off, none of it runs.
//!
//! **Lazy:** the embedder draws the boot boundary at the end of its boot
//! ([`Core::freeze_boundary`]): a flag, and the blocks in use marked, no
//! object visited, so a session that never collects pays nothing. The first
//! collection after it, before it marks ([`Core::freeze_at_boundary`]),
//! makes every boot object reachable from the roots' freeze roots
//! ([`Trace::trace_freeze`]) immortal, so that no later collection traces it
//! again. A boot object is one allocated before the boundary: a later one
//! (`options(x = <1e8 doubles>)` stored under base before that collection)
//! stays ordinary, so that replacing it frees it. An immortal object is
//! never marked (marking stops at it) and never swept (the sweep keeps it by
//! its flag, and a block whose objects are all marked or immortal skips its
//! bitmap walk). [`Core::freeze`] freezes at once (the heap's tests).
//!
//! **The invariant:** at every collection, every ordinary (not immortal)
//! object that a frozen object points to is reachable from a root. It holds
//! because:
//! - at the freeze, every frozen object with an ordinary child is logged in
//!   the remembered set, which is a root;
//! - after it, every store of a pointer into a frozen object passes the store
//!   barrier (`Sexp::store`, `store_uncounted`), which logs the object on its
//!   first store: `make_immortal` sets `BARRIER`;
//! - C's first writable `DATAPTR` of a frozen vector of objects logs it too
//!   ([`Core::remember`]).
//!
//! **What is not frozen:** weak references (their death and their keys'
//! are observable), the keys of every weak reference (a finalizer's or a
//! weak value's), objects C has seen (`SEEN_BY_C`: C may write their
//! payload without a barrier), and whatever the embedder's `exclude` says
//! (its global environment). The walk stops at each of them, and they
//! stay ordinary.
//!
//! **Unfreezing, batched:** an event that needs a frozen object to become
//! collectable (a weak reference keyed on it: `reg.finalizer`,
//! `R_MakeWeakRef`) queues it ([`Core::request_unfreeze`]). Nothing frees
//! it before a collection anyway. The next collection's first step is one
//! pass over the frozen set that logs every frozen object referring to a
//! queued one. It then makes the queued objects ordinary again, so one
//! pass serves the whole queue. The queued objects' frozen children stay
//! frozen, and their own references to frozen objects need nothing: a
//! frozen object is never freed.
//!
//! **Reference counts:** a frozen object keeps its count, and the counts go
//! on as for an ordinary object ([`Sexp::incref`]: they skip only the
//! maximum, which the process's shared objects hold). So its count is the
//! one it would have with the freeze off, and a thaw keeps it. (Until 2026-12-03 the freeze set it to the maximum, the boot bar's
//! amendment 3: a value base held then read as shared, and
//! `.Internal("comment<-"(base::nchar, "B"))` wrote into a copy where GNU R
//! writes into the value; docs/ledger/g3/2026-12-03-h-frozen-counts.md.)
//! A frozen object pinned for good (`pin_frozen`) keeps counting too.
//!
//! **Under the moving collector** (`ROBIGO_GC_MOVE`, chosen before the
//! boundary: a mover never starts after it) the frozen objects stay where
//! they are, immortal, and the movers move the rest
//! (docs/ledger/g3/2026-11-29-h-mover-freeze.md): every edge from a frozen
//! object to a movable one is in the log (I1), which a young collection
//! marks from and rewrites and a full one forwards; the forwarding checks
//! that no frozen object outside the log names a moved one. A thawed
//! object is young, so it moves at the next young collection, unless C
//! was handed it (marked [`crate::extra::SEEN_BY_C`] under the mover even
//! while frozen). The freeze's check does not run under a mover (refused).
//! A step that must move the boot objects too runs with the freeze off.
//!
//! **Frozen garbage thaws:** the frozen-reachability pass
//! ([`Core::frozen_pass`], docs/ledger/g3/2026-11-23-h-frozen-pass.md), at
//! the next collection after an edge into a frozen object left the frozen
//! graph (a dirty note), walks from the freeze roots through frozen objects
//! and makes ordinary what it does not reach, so a detached environment
//! attached at the freeze dies as in GNU R
//! (tests/rt/memory/freeze-garbage-detach.R).

use super::*;
use std::collections::HashSet;

/// The edges of one object, collected.
struct Edges<'a>(&'a mut Vec<Sexp>);

impl Visitor for Edges<'_> {
    fn edge(&mut self, edge: &mut Sexp) {
        if !edge.is_null() {
            self.0.push(*edge);
        }
    }
}

/// The check's I2 walk ([`Core::check_frozen_reach`]): each frozen edge
/// reached once (its bit), queued as it is shown, as [`PassWalk`] does
/// without logging anything.
struct CheckWalk<'a> {
    core: &'a Core,
    large: &'a mut HashSet<usize, BuildFx>,
    /// The reached frozen objects, in the order reached: the walk's queue.
    reached: Vec<Sexp>,
}

impl Visitor for CheckWalk<'_> {
    #[inline]
    fn edge(&mut self, edge: &mut Sexp) {
        let x = *edge;
        // SAFETY: `check_frozen_reach`'s: every edge the roots show, and
        // every field of a live object, is null or live.
        unsafe {
            if !x.is_null() && x.flags() & flags::FROZEN != 0 && self.core.reach(x, self.large) {
                self.reached.push(x);
            }
        }
    }
}

/// The check's direct loop ([`Core::check_frozen_marked`]): the first
/// field of the object traced that is ordinary and unmarked.
struct UnmarkedKid<'a> {
    core: &'a Core,
    found: Option<Sexp>,
}

impl Visitor for UnmarkedKid<'_> {
    #[inline]
    fn edge(&mut self, edge: &mut Sexp) {
        let k = *edge;
        // SAFETY: `check_frozen_marked`'s: a live object's fields are null
        // or live, after marking and before the sweep.
        unsafe {
            if self.found.is_none() && !k.is_null() && k.flags() & flags::IMMORTAL == 0 && !self.core.is_marked(k) {
                self.found = Some(k);
            }
        }
    }
}

/// Phase 1 of the freezing collection ([`Core::freeze_from`]): the visitor
/// that decides each object when an edge first shows it.
struct FreezeMark<'a, E: Fn(Sexp) -> bool> {
    core: &'a mut Core,
    exclude: &'a E,
    boot: Option<&'a HashSet<usize, BuildFx>>,
    /// The frozen objects, in the order frozen.
    frozen: Vec<Sexp>,
    /// The small stopped objects, whose mark bits phase 1 sets.
    stopped: Vec<Sexp>,
    /// The large stopped objects.
    stopped_large: HashSet<usize, BuildFx>,
    /// The object whose fields are shown, or null for a root.
    parent: Sexp,
    /// The late freeze's walk ([`Core::freeze_late`]): environments are
    /// stopped too, and every edge has a parent (no pin is counted).
    late: bool,
}

impl<E: Fn(Sexp) -> bool> FreezeMark<'_, E> {
    /// Stop at `x` (it stays ordinary): its bit set; false if it was
    /// already stopped.
    ///
    /// # Safety
    /// `x` is a live object of this heap that is not immortal.
    #[inline]
    unsafe fn stop(&mut self, x: Sexp) -> bool {
        // SAFETY: the caller's contract.
        unsafe {
            let small = (*self.core.heap.block_of(x.0)).magic == 0x524f4249474f4241;
            let new = self.core.reach(x, &mut self.stopped_large);
            if new && small {
                self.stopped.push(x);
            }
            new
        }
    }
}

impl<E: Fn(Sexp) -> bool> FreezeMark<'_, E> {
    /// The kinds that are never frozen, `exclude`, and in the late walk
    /// every environment (bindings are R code's hot stores, and an
    /// environment is the only link a fetched graph has to the session).
    ///
    /// # Safety
    /// `x` is a live object.
    #[inline(always)]
    unsafe fn never(&self, x: Sexp) -> bool {
        // SAFETY: the caller's contract.
        unsafe {
            x.flags() & flags::EXTDATA != 0
                || x.typ() == WEAKREFSXP
                || x.extra() & crate::extra::SEEN_BY_C != 0
                // replaced soon after the boot (C1's translation-cache
                // stub): left ordinary, so its replacement overwrites no
                // frozen value (the bit means this on a RAWSXP only)
                || (x.typ() == RAWSXP && x.extra() & crate::extra::vector::NO_FREEZE != 0)
                || (self.late && x.typ() == ENVSXP)
                || (self.exclude)(x)
        }
    }

    /// Freeze `x`: immortal, `FROZEN` and its first store logged (one flag
    /// store: `make_immortal_raw`'s, with the block already read), on the
    /// frozen list (which is also the walk's queue). Its count is left as
    /// it is: a frozen object is counted ([`Sexp::incref`]).
    ///
    /// # Safety
    /// `x` is a live object of this heap that is not immortal; `b` is its
    /// block if it is a small one, else null.
    #[inline(always)]
    unsafe fn freeze(&mut self, x: Sexp, b: *mut Block) {
        // SAFETY: the caller's contract.
        unsafe {
            // (the heap's own objects only: no other isolate reads a frozen
            // header, which the counts write, flags::FROZEN)
            debug_assert!(!crate::shared::is_shared(x), "robigo: a shared object frozen");
            x.set_flag_raw(flags::IMMORTAL | flags::BARRIER | flags::FROZEN, true);
            if x.typ() == CHARSXP && x.gp() & gp::charsxp::CACHED != 0 {
                self.core.immortal_chars += 1;
            }
            if !b.is_null() {
                (*b).immortals += 1;
            }
            self.frozen.push(x);
        }
    }

    /// A stopped child of the object being traced: that object, if it is
    /// not a root, is a root from now on.
    ///
    /// # Safety
    /// As for [`Core::remember`].
    #[inline(always)]
    unsafe fn log_parent(&mut self) {
        #[cfg(test)]
        if self.late && self.core.late.probe.fault == LateFault::NoLog {
            return;
        }
        if !self.parent.is_null() {
            // SAFETY: the caller's contract.
            unsafe { self.core.remember(self.parent) }
        }
    }
}

impl<E: Fn(Sexp) -> bool> Visitor for FreezeMark<'_, E> {
    #[inline]
    fn edge(&mut self, edge: &mut Sexp) {
        let x = *edge;
        // SAFETY: `freeze_from`'s: every edge shown is null or live, so its
        // block (or large chunk) header is readable, and a granule index
        // from a live object's address is in its bitmap.
        unsafe {
            if x.is_null() || x.flags() & flags::IMMORTAL != 0 {
                return;
            }
            let b = self.core.heap.block_of(x.0);
            if (*b).magic == 0x524f4249474f4241 {
                // one read of the block decides: stopped already, before the
                // boundary, never frozen
                let g = (x.0 as usize - Block::data_ptr(b) as usize) / GRANULE;
                let (w, bit) = (g >> 6, 1u64 << (g & 63));
                if (*b).marks[w] & bit != 0 {
                    self.log_parent();
                    return;
                }
                let after = self.boot.is_some() && ((*b).boot == 0 || g >= (*b).boot_bump as usize);
                if after || self.never(x) {
                    (*b).marks[w] |= bit;
                    self.stopped.push(x);
                    self.log_parent();
                    return;
                }
                self.freeze(x, b);
                // a promise the freeze roots show directly (the late walk
                // shows none: each of its edges has a parent)
                if self.parent.is_null() {
                    self.core.count_pin_promise(x);
                }
            } else {
                // a large object (rare): its stopped mark in a set
                if self.stopped_large.contains(&(b as usize)) {
                    self.log_parent();
                    return;
                }
                if self.boot.is_some_and(|l| !l.contains(&(b as usize))) || self.never(x) {
                    self.stopped_large.insert(b as usize);
                    self.log_parent();
                    return;
                }
                self.freeze(x, std::ptr::null_mut());
            }
        }
    }
}

/// The frozen-reachability pass's walk ([`Core::frozen_pass`]): each edge
/// decided when it is shown. A frozen target not reached yet is reached
/// (its mark bit, a large one's base in `large`) and queued on `kept`; an
/// ordinary one (neither frozen nor immortal) makes the object being
/// traced one to log.
struct PassWalk<'a> {
    core: &'a mut Core,
    large: &'a mut HashSet<usize, BuildFx>,
    /// The reached frozen objects, in the order reached: the walk's queue.
    kept: Vec<Sexp>,
    /// The object being traced points to an ordinary object.
    ordinary: bool,
}

impl Visitor for PassWalk<'_> {
    #[inline]
    fn edge(&mut self, edge: &mut Sexp) {
        let x = *edge;
        // SAFETY: `frozen_pass`'s: every edge the roots show, and every
        // field of a live object, is null or live.
        unsafe {
            if x.is_null() {
                return;
            }
            let f = x.flags();
            if f & flags::FROZEN != 0 {
                if self.core.reach(x, self.large) {
                    self.kept.push(x);
                }
            } else if f & flags::IMMORTAL == 0 {
                self.ordinary = true;
            }
        }
    }
}

/// What made frozen objects ordinary, counted for `ROBIGO_GC_STATS`
/// ([`Core::freeze_events`]): the unfreeze queue's entries by kind, and
/// what the frozen-reachability passes thawed (H's L5 recount,
/// docs/ledger/g3/2026-11-23-h-frozen-pass.md (h)).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FreezeEvents {
    /// Frozen objects queued because a weak reference was keyed on them
    /// (`reg.finalizer`, `R_MakeWeakRef`: [`Core::request_unfreeze`]).
    pub weak_keys: u64,
    /// Frozen vectors queued because C took a writable `DATAPTR`
    /// ([`Core::exposed_to_c`]).
    pub c_dataptr: u64,
    /// Objects the passes made ordinary because they were queued.
    pub thawed_queued: u64,
    /// Objects the passes made ordinary because the frozen graph no longer
    /// reached them (frozen garbage, and what only a queued object reached).
    pub thawed_unreached: u64,
    /// The bytes of the objects the passes made ordinary (their slots'
    /// class sizes, a large one's chunk).
    pub thawed_bytes: u64,
}

/// The late freeze's counts ([`Core::late_freeze_stats`],
/// `ROBIGO_GC_STATS`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LateFreezeStats {
    /// Fetched values registered ([`Core::note_fetched`]).
    pub registrations: u64,
    /// Frozen promises queued by a store of their value, and the stores
    /// dropped because the queue was full ([`crate::heap::LateQueue`]).
    pub queued: u64,
    pub dropped: u64,
    /// Collections that ran a batch, and the objects the batches froze.
    pub batches: u64,
    pub frozen: u64,
    /// Collections whose late step had no candidate with a fetched value
    /// to try (the early exit), and those whose pass step left the frozen
    /// graph undecided (the lists dropped).
    pub empty_exits: u64,
    pub deferred_exits: u64,
    /// The longest late queue and `fetched` list a collection took.
    pub max_queue: u64,
    pub max_fetched: u64,
}

/// The late freeze's state in the core ([`Core::freeze_late`]): its flag
/// and its queue are the log's ([`crate::heap::LateQueue`]).
#[derive(Default)]
pub(super) struct LateFreeze {
    /// The values fetched since the last collection
    /// ([`Core::note_fetched`]), by address: compared, never read.
    pub(super) fetched: Vec<Sexp>,
    /// The boundary walk's candidates (source (b)): frozen promises whose
    /// value the walk stopped.
    pub(super) boundary: Vec<Sexp>,
    stats: LateFreezeStats,
    /// A batch froze objects and no check since ran I2 on a decided pass
    /// with the freeze roots shown: every due check runs I2 and I3 until
    /// one does (the cadence in `collect_needing`).
    pub(super) i2_pending: bool,
    #[cfg(test)]
    pub(super) probe: LateProbe,
}

/// What the late step did, for the tests: the weak keys the enumerator
/// yielded, the batches' visitors, key scans and sorts, the candidates
/// whose value edge was shown; and the defects the check's tests plant.
#[cfg(test)]
#[derive(Default)]
pub(super) struct LateProbe {
    pub(super) key_yields: std::cell::Cell<u64>,
    pub(super) visitors: u64,
    pub(super) key_scans: u64,
    pub(super) sorts: u64,
    pub(super) tries: u64,
    /// `check_frozen_reach` calls (I3 runs in each).
    pub(super) reach_checks: std::cell::Cell<u64>,
    pub(super) fault: LateFault,
    /// An object the main marker does not mark (`Core::mark_obj`).
    pub(super) skip_mark: Option<Sexp>,
}

/// A defect a batch plants for the check's tests.
#[cfg(test)]
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum LateFault {
    #[default]
    None,
    /// The walk logs no parent (I1).
    NoLog,
    /// The last object frozen is left off the frozen list (I3).
    Unlisted,
    /// The first object frozen is listed twice (I3).
    ListedTwice,
    /// The first seed's value edge is cut without a note (I2).
    CutSeed,
}

/// The boot boundary's state, between [`Core::freeze_boundary`] and the
/// lazy freeze.
pub(super) struct BootBoundary {
    /// The address of what the embedder leaves out (its global
    /// environment): compared, never read.
    exclude: usize,
    /// The large chunks' bases at the boundary (their objects are boot
    /// objects; a small one's block says it: [`Block::boot`]).
    large: HashSet<usize, BuildFx>,
    /// The boot blocks' free lists, set aside for the boundary.
    lists: Vec<(usize, usize)>,
}

/// A root set's freeze roots, as a root set (`Trace::trace_freeze`).
struct FreezeView<'a, R: ?Sized>(&'a mut R);

impl<R: Trace + ?Sized> Trace for FreezeView<'_, R> {
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        self.0.trace_freeze(v);
    }
    fn trace_search_path<V: Visitor + ?Sized>(&mut self, v: &mut V) -> bool {
        self.0.trace_search_path(v)
    }
}

impl Core {
    /// Whether the freeze runs in this heap: `ROBIGO_GC_FREEZE` unset or `1`
    /// (`0` turns it off). The moving collector's modes run with it: the
    /// frozen objects are immortal, so they never move, and every edge from
    /// one to a movable object is in the log, which the movers forward (the
    /// freeze ledger's I1).
    pub fn freeze_enabled(&self) -> bool {
        self.freeze_on
    }

    /// Turn the freeze on or off for this heap, as `ROBIGO_GC_FREEZE` does
    /// when it is made (the tests' switch). Its check's period is the
    /// environment's, read now when turning it on.
    ///
    /// # Panics
    /// Once the boot boundary is drawn or anything is frozen.
    pub fn set_freeze_enabled(&mut self, on: bool) {
        // (a freeze that froze nothing still drew its boundary: Sol step 2
        // r4 S17)
        assert!(
            !self.boundary_drawn() && self.frozen.is_empty(),
            "robigo: the freeze is switched before the boot boundary"
        );
        let check = if on && !self.freeze_on { Some(freeze_check_from_env()) } else { None };
        refuse_check_under_mover(on, check.map_or(self.freeze_check, |c| c.0), self.gc_move);
        if let Some(c) = check {
            (self.freeze_check, self.freeze_full, self.freeze_grow) = c;
        }
        self.freeze_on = on;
        if !on {
            self.remembered.3.on.set(false);
        }
    }

    /// The boot boundary (the lazy freeze): the end of the boot, where
    /// #959's eager freeze ran. Only a flag and the boot blocks marked
    /// ([`Heap::mark_boot_blocks`]: O(blocks), no object visited), so a
    /// session that never collects pays nothing more. The first collection
    /// after it freezes, before it marks: every object reachable from the
    /// roots' freeze roots ([`Trace::trace_freeze`]) that was allocated
    /// before this boundary, the kinds that are never frozen and `exclude`
    /// left out (an address compared, nothing read: any address may be
    /// given). Nothing when the freeze is off or has run.
    ///
    /// `pins` are the embedder's lazy-load frames (base's, step 2's (b)):
    /// environments base's promises are to be evaluated in. Each is counted
    /// with the frozen promises whose PRENV it is (phase 1, every pass), and
    /// a frozen promise's PRENV cleared over it takes no note until the last
    /// (`gc::store_slow`), when it is unpinned with a note. A pin roots
    /// nothing: the frame lives while something reaches it, as in GNU R (Sol
    /// step 2 r4 S15). A weak key among them is left out (its death is
    /// observable), and one that becomes a weak key later is unpinned
    /// ([`Core::request_unfreeze`]). Installed only with the boundary: a
    /// refused call changes nothing (Sol step 2 r1 S3). Returns whether the
    /// boundary was drawn.
    ///
    /// # Safety
    /// Each of `pins` is a live object of this heap.
    pub unsafe fn freeze_boundary(&mut self, exclude: usize, pins: &[Sexp]) -> bool {
        // (once: a freeze that froze nothing, or a pass that thawed
        // everything, does not reopen it, Sol step 2 r2 S9)
        if !self.freeze_enabled() || self.boundary_drawn() || !self.frozen.is_empty() || self.collecting {
            return false;
        }
        let keys: HashSet<usize, BuildFx> = self.weak_keys().map(|k| k.addr()).collect();
        let mut kept: Vec<(Sexp, u32)> = Vec::new();
        for &p in pins {
            if !p.is_null() && !keys.contains(&p.addr()) && !kept.iter().any(|k| k.0 == p) {
                kept.push((p, 0));
            }
        }
        // SAFETY: outside a collection, nothing else borrows the list (the
        // barrier reads it only while a store runs on this thread).
        unsafe { *self.remembered.2.get() = kept };
        let (large, lists) = self.heap.mark_boot_blocks();
        self.boot_boundary = Some(Box::new(BootBoundary { exclude, large: large.into_iter().collect(), lists }));
        true
    }

    /// Whether the boot boundary was drawn (its freeze pending or done): the
    /// embedder's boot is over for the freeze. (The eager [`Core::freeze`]
    /// draws none.)
    pub fn boundary_drawn(&self) -> bool {
        self.boot_boundary.is_some() || self.boundary_done
    }

    /// Count frozen promise `x`, one the freeze roots show directly, against
    /// the pinned frame that is its PRENV (phase 1, the pass: the pins'
    /// counts are rebuilt by each walk; Sol step 2 r5 S18).
    ///
    /// # Safety
    /// `x` is a live frozen object; outside marking.
    #[inline]
    unsafe fn count_pin_promise(&self, x: Sexp) {
        // SAFETY: the caller's contract; the list is not borrowed elsewhere.
        unsafe {
            let pins = &mut *self.remembered.2.get();
            if pins.is_empty() || x.typ() != PROMSXP || x.promise_tag() != 0 {
                return;
            }
            let env = x.tag();
            if let Some(p) = pins.iter_mut().find(|p| p.0 == env) {
                p.1 += 1;
            }
        }
    }

    /// The lazy freeze, at the start of the first collection after the
    /// boot boundary (`collect_needing`), before it marks: the boundary's
    /// rule, then the boundary ends (the boot blocks take allocations
    /// again, from this collection's sweep on). A root set without freeze
    /// roots freezes nothing, and the boundary ends all the same.
    ///
    /// # Safety
    /// As for [`Core::collect`]: every edge `roots` shows is null or live.
    pub(super) unsafe fn freeze_at_boundary<R: Trace + ?Sized>(&mut self, roots: &mut R) {
        let Some(b) = self.boot_boundary.take() else { return };
        self.boundary_done = true;
        let exclude = b.exclude;
        // SAFETY: the caller's contract; the freeze roots are a part of the roots.
        unsafe { self.freeze_from(&mut FreezeView(roots), |x| x.addr() == exclude, Some(&b.large)) };
        self.heap.end_boot_blocks(&b.lists);
    }

    /// Whether `x` was allocated before the boot boundary: its block is a
    /// boot block, or it is the object of a large chunk `large` lists.
    ///
    /// # Safety
    /// `x` is a live object of this heap, at the boundary.
    #[cfg(test)]
    unsafe fn is_boot_object(&self, x: Sexp, large: &HashSet<usize, BuildFx>) -> bool {
        let b = self.heap.block_of(x.0);
        // SAFETY: the caller's contract: `x`'s block (or large chunk) header
        // is readable; a large chunk's first word is 0, not the magic.
        unsafe {
            if (*b).magic == 0x524f4249474f4241 {
                (*b).boot != 0
                    && ((x.addr() - Block::data_ptr(b) as usize) / crate::layout::GRANULE) < (*b).boot_bump as usize
            } else {
                large.contains(&(b as usize))
            }
        }
    }

    /// How many frozen-reachability passes ran.
    pub fn frozen_passes(&self) -> u64 {
        self.frozen_passes
    }

    /// What made frozen objects ordinary so far ([`FreezeEvents`]).
    pub fn freeze_events(&self) -> FreezeEvents {
        self.freeze_events
    }

    /// The bytes `x` takes: its slot's class size, or a large one's chunk.
    ///
    /// # Safety
    /// `x` is a live object of this heap.
    unsafe fn object_bytes(&self, x: Sexp) -> usize {
        let b = self.heap.block_of(x.0);
        // SAFETY: the caller's contract: `x`'s block (or large chunk) header
        // is readable; a large chunk's first word is 0, not the magic.
        unsafe {
            if (*b).magic == 0x524f4249474f4241 {
                SIZES[(*b).class as usize]
            } else {
                // (a binary search: a pass may thaw many large objects)
                self.heap.chunk_of(b as usize).map_or(0, |c| c.end - c.base)
            }
        }
    }

    /// How many objects the freeze made immortal and are still frozen.
    pub fn frozen_count(&self) -> usize {
        // (a pinned object waits on the list for the next collection)
        self.frozen.len() - self.stale_frozen
    }

    /// The bytes the frozen objects take: their slots' class sizes, and a
    /// large one's chunk (`ROBIGO_GC_STATS`'s report; premise 6's bound).
    pub fn frozen_bytes(&self) -> usize {
        let large: HashMap<usize, usize, BuildFx> =
            self.heap.chunks.iter().filter(|c| c.large).map(|c| (c.base, c.end - c.base)).collect();
        self.frozen
            .iter()
            // SAFETY: the list's members are live.
            .filter(|f| unsafe { f.flags() } & flags::FROZEN != 0)
            .map(|f| {
                let b = self.heap.block_of(f.0);
                // SAFETY: a frozen object is live: its block (or large
                // chunk) header is readable.
                large.get(&(b as usize)).copied().unwrap_or_else(|| unsafe { SIZES[(*b).class as usize] })
            })
            .sum()
    }

    /// Freeze every object reachable from `roots` (see the module's doc),
    /// stopping at the objects `exclude` names and at the kinds that are
    /// never frozen. Returns how many objects are frozen when it ends: those
    /// it froze less those the thaw at its end made ordinary again (the
    /// weak keys' and external data's frozen referrers). Run once, after a
    /// full collection, so that only survivors are frozen.
    ///
    /// With the late freeze on ([`Core::enable_late_freeze`]), an eager
    /// freeze that froze anything notes DIRTY: `roots` need not be the
    /// freeze roots of the collections that follow, so its frozen set is no
    /// witness for a batch. The next collection whose roots show freeze
    /// roots decides the frozen set from them (thawing what they do not
    /// reach), and every late step defers until then (Sol code r2 finding
    /// 1). The boundary walk needs no note: it walks the collection's own
    /// freeze roots.
    ///
    /// # Safety
    /// Every edge `roots` shows is null or a live object of this heap, as
    /// for [`Core::collect`]; nothing else runs on the heap meanwhile.
    pub unsafe fn freeze<R: Trace + ?Sized>(&mut self, roots: &mut R, exclude: impl Fn(Sexp) -> bool) -> usize {
        assert!(!self.poisoned, "robigo: this heap was left halfway by a panic: it can only be dropped");
        // a panic out of the walk (a root set's trace) leaves headers
        // flagged and a partial frozen list: the heap is poisoned until it
        // ends, as a collection's marking leaves it (Sol step 2 r1 S1)
        self.poisoned = true;
        // SAFETY: the caller's contract; `freeze_from` borrows block `marks`
        // as a scratch visited bitmap, so clear any sticky marks first and
        // schedule the next collection as major.
        unsafe { self.clear_all_marks() };
        self.next_major = true;
        // SAFETY: the caller's contract.
        let n = unsafe { self.freeze_from(roots, exclude, None) };
        self.poisoned = false;
        if self.late_freeze_enabled() && !self.frozen.is_empty() {
            self.remembered.note(Remembered::DIRTY);
        }
        n
    }

    /// [`Core::freeze`], and with `boot` the lazy freeze's rule: only the
    /// objects allocated before the boot boundary (the others stay
    /// ordinary, and a frozen object that points to one is logged).
    ///
    /// # Safety
    /// As for [`Core::freeze`].
    unsafe fn freeze_from<R: Trace + ?Sized>(
        &mut self,
        roots: &mut R,
        exclude: impl Fn(Sexp) -> bool,
        boot: Option<&HashSet<usize, BuildFx>>,
    ) -> usize {
        if !self.freeze_enabled() || !self.frozen.is_empty() {
            return 0;
        }
        let keys: Vec<Sexp> = self.weak_keys().collect();
        // the late freeze's candidates of source (b): only at the boundary
        let candidates = boot.is_some() && self.late_freeze_enabled();
        // Phase 1 of the freezing collection (step 2, the fold: the
        // ordinary marking is phase 2, unchanged). Each object is decided
        // when an edge first shows it: frozen at once (immortal, so phase 2
        // stops at it), or stopped (a kind never frozen, an object after the
        // boundary, `exclude`). A frozen parent that shows a stopped child is
        // logged then, so no second trace of the frozen set decides the log
        // (#984's 4.8M). The visited set of the stopped objects is the mark
        // bitmap (a large one's in a set), cleared below before phase 2.
        //
        // SAFETY: the caller's contract: every edge the roots show is null
        // or live, so are the fields of a live object; the bitmaps are clear
        // (the sweep clears them; a pass clears its own bits).
        unsafe {
            let mut fz = FreezeMark {
                core: self,
                exclude: &exclude,
                boot,
                frozen: Vec::new(),
                stopped: Vec::new(),
                stopped_large: HashSet::default(),
                parent: Sexp::NULL,
                late: false,
            };
            // the keys of weak references are stopped first: their death is
            // observable
            for k in keys {
                fz.stop(k);
            }
            roots.trace(&mut fz);
            // the frozen list is the walk's queue: each frozen object's
            // fields once, in the order frozen
            let mut i = 0;
            while i < fz.frozen.len() {
                let x = fz.frozen[i];
                fz.parent = x;
                x.trace_fields(&mut fz);
                // (b): a promise whose value the walk stopped (made after
                // the boundary, or a kind never frozen), small or large,
                // whatever stopped it first
                if candidates && x.typ() == PROMSXP && x.promise_tag() == 0 {
                    let v = x.sexp_at(crate::layout::promise::OFF_VALUE);
                    if !v.is_null() && v.flags() & flags::IMMORTAL == 0 {
                        fz.core.late.boundary.push(x);
                    }
                }
                i += 1;
            }
            let FreezeMark { frozen, stopped, .. } = fz;
            for x in stopped {
                self.unreach(x);
            }
            // a frame no counted promise uses, or that stayed ordinary (a
            // stopped one, say), is no pin (Sol step 2 r5 S19)
            (*self.remembered.2.get()).retain(|p| p.1 != 0 && p.0.flags() & flags::FROZEN != 0);
            // (unsorted: membership is the header's FROZEN bit)
            self.frozen = frozen.into();
        }
        // A weak key or an external-data vector stays ordinary (the walk
        // stopped at it), and a frozen referrer of one is logged above. Its
        // reachability decides its death (Sol S3) because a referrer that
        // becomes garbage is thawed by the next frozen-reachability pass:
        // the edge that made it garbage was a dirty event.
        // SAFETY: the caller's contract.
        self.path_snapshot = unsafe { self.search_path_frozen(roots) };
        // (notes made before the freeze name no frozen object)
        self.remembered.1.set(0);
        self.frozen.len()
    }

    /// Log `x` in the remembered set (a root at every collection), once: the
    /// store barrier's slow path without a store. For an immortal object
    /// whose fields may change without a barrier (C's writable `DATAPTR` of
    /// a frozen vector of objects). Nothing for an object already logged
    /// or not immortal.
    ///
    /// # Safety
    /// `x` is a live object of this heap, on its thread, and the log is not
    /// borrowed elsewhere: outside a collection, or inside one before marking
    /// reads the log (the freeze's phase 1, the frozen-reachability pass).
    pub unsafe fn remember(&mut self, x: Sexp) {
        // SAFETY: the caller's contract (`barrier_only`'s).
        unsafe {
            if x.flags() & flags::BARRIER != 0 && !crate::shared::is_shared(x) {
                if x.flags() & flags::IMMORTAL != 0 {
                    super::log_once(x);
                } else {
                    // Mortal old object exposed to C via writable DATAPTR:
                    // clear BARRIER and keep it in `unprotected_old` so every
                    // minor GC rescans its elements without relying on a store
                    // barrier (Ruby RGenGC rule, docs/core.md §11).
                    x.set_flag_raw(flags::BARRIER, false);
                    x.mark_seen_by_c();
                    self.unprotected_old.push(x);
                }
            }
        }
    }

    /// C's first writable `DATAPTR` of a frozen vector of objects (api.c):
    /// it is logged now, so that C's raw writes into its elements are traced
    /// until the next collection, and queued to become ordinary there, so
    /// that the frozen graph no longer follows edges C may rewrite without
    /// a barrier (the pass's bar, table (b)). Nothing for another object.
    ///
    /// # Safety
    /// As for [`Core::remember`].
    pub unsafe fn exposed_to_c(&mut self, x: Sexp) {
        // SAFETY: the caller's contract.
        unsafe {
            self.remember(x);
            if self.is_frozen(x) {
                // C has its payload: once ordinary it must not move (Sol r1 S2)
                x.set_extra(x.extra() | crate::extra::SEEN_BY_C);
                self.pending_unfreeze.push(x);
                self.freeze_events.c_dataptr += 1;
            }
        }
    }

    /// Whether `x` is one of the freeze's objects: its [`flags::FROZEN`]
    /// bit (the frozen list is not searched, nor kept sorted for it).
    ///
    /// # Safety
    /// `x` is a live object of this heap.
    pub unsafe fn is_frozen(&self, x: Sexp) -> bool {
        // SAFETY: the caller's contract.
        unsafe { x.flags() & flags::FROZEN != 0 }
    }

    /// Queue a frozen object to become ordinary at the next collection (a
    /// weak reference keyed on it is being made). Nothing for any other
    /// object.
    ///
    /// # Safety
    /// `x` is null or a live object of this heap (`register_weak_ref`'s key).
    pub(super) unsafe fn request_unfreeze(&mut self, x: Sexp) {
        // a pinned lazy-load frame keyed by a weak reference is unpinned: its
        // death is observable now, so only the graph decides it (Sol step 2
        // r1 S2), frozen or not yet (a key registered between the boundary
        // and the freeze, r2 S7). Unpinned, it is an edge the frozen graph
        // may lose. (No pin, the usual case: an empty list's test.)
        // SAFETY: outside a collection, the list is not borrowed elsewhere.
        let pins = unsafe { &mut *self.remembered.2.get() };
        if !pins.is_empty() && pins.iter().any(|p| p.0 == x) {
            pins.retain(|p| p.0 != x);
            self.remembered.note(Remembered::DIRTY);
        }
        // an ordinary key pays one header test (Sol S7)
        // SAFETY: the caller's contract.
        if x.is_null() || unsafe { x.flags() } & flags::IMMORTAL == 0 {
            return;
        }
        // SAFETY: the caller's contract: `x` is live.
        if unsafe { self.is_frozen(x) } {
            self.pending_unfreeze.push(x);
            self.freeze_events.weak_keys += 1;
        }
    }

    /// The frozen environments on the search path that `roots` shows
    /// ([`Trace::trace_search_path`]), by address: the deferred search-path
    /// test's snapshot.
    ///
    /// # Safety
    /// Every edge `roots` shows is null or live.
    unsafe fn search_path_frozen<R: Trace + ?Sized>(&self, roots: &mut R) -> Option<Vec<usize>> {
        let mut envs = Vec::new();
        if !roots.trace_search_path(&mut Edges(&mut envs)) {
            // no search path to compare with: unknown (Sol r3 S11)
            return None;
        }
        // SAFETY: the caller's contract.
        Some(envs.into_iter().filter(|e| unsafe { self.is_frozen(*e) }).map(|e| e.addr()).collect())
    }

    /// The frozen-reachability pass (docs/ledger/g3/ the pass's bar), at a
    /// collection's start, before marking: when an edge into a frozen
    /// object left the frozen graph since the last pass (the heap's
    /// [`Remembered::DIRTY`] note, the search path's frozen members
    /// changed, or an object queued to unfreeze), one walk from the roots'
    /// freeze roots through frozen objects decides what stays frozen:
    /// - the queued objects become ordinary first, so the walk does not
    ///   follow them;
    /// - every frozen object the walk does not reach becomes ordinary (its
    ///   count, kept while it was frozen, stays) and leaves the log;
    /// - every frozen object it reaches that points to an ordinary one is
    ///   logged (a root), as at the freeze.
    ///
    /// Marking then runs as before: an object made ordinary that is still
    /// reachable is traced from now on, and one that is not is swept.
    ///
    /// Check whether `frozen_pass` actually needs to run a full reachability
    /// walk (and therefore requires a major collection with clean `marks`).
    /// Clears benign `PATH_WRITTEN` notes when the frozen search-path members
    /// are unchanged (or `self.frozen` is empty) without touching `marks`.
    ///
    /// # Safety
    /// As for [`Core::frozen_pass`].
    pub(super) unsafe fn has_frozen_pass_work<R: Trace + ?Sized>(&mut self, roots: &mut R) -> bool {
        let notes = self.remembered.1.get();
        if self.frozen.is_empty() {
            if notes != 0 || !self.pending_unfreeze.is_empty() {
                self.pending_unfreeze.clear();
                self.remembered.1.set(0);
            }
            return false;
        }
        if notes & Remembered::DIRTY != 0 || !self.pending_unfreeze.is_empty() {
            return true;
        }
        if notes & Remembered::PATH_WRITTEN != 0 {
            let mut envs = Vec::new();
            if !roots.trace_search_path(&mut Edges(&mut envs)) {
                return false;
            }
            // SAFETY: the caller's contract.
            let now: Vec<usize> =
                envs.into_iter().filter(|e| unsafe { self.is_frozen(*e) }).map(|e| e.addr()).collect();
            let dirty = self.path_snapshot.as_ref().is_none_or(|old| old.iter().any(|a| !now.contains(a)));
            if !dirty {
                self.path_snapshot = Some(now);
                self.remembered.1.set(notes & !Remembered::PATH_WRITTEN);
                return false;
            }
            return true;
        }
        false
    }

    /// # Safety
    /// As for [`Core::collect`]: every edge `roots` shows is null or live;
    /// outside marking.
    pub(super) unsafe fn frozen_pass<R: Trace + ?Sized>(&mut self, roots: &mut R) {
        // pinned objects leave the frozen list (they are immortal for good)
        if self.stale_frozen != 0 {
            // SAFETY: the list's members are live.
            self.frozen.retain(|f| unsafe { f.flags() } & flags::FROZEN != 0);
            self.stale_frozen = 0;
        }
        let notes = self.remembered.1.get();
        if self.frozen.is_empty() {
            self.pending_unfreeze.clear();
            self.remembered.1.set(0);
            return;
        }
        // (a root set without freeze roots, or without the search path,
        // cannot decide: it leaves every note, the snapshot and the queue to
        // a collection that can: Sol r2 S5)
        let mut dirty = notes & Remembered::DIRTY != 0 || !self.pending_unfreeze.is_empty();
        let mut snapshot = None;
        if notes & Remembered::PATH_WRITTEN != 0 {
            let mut envs = Vec::new();
            if !roots.trace_search_path(&mut Edges(&mut envs)) {
                return;
            }
            // SAFETY: the caller's contract.
            let now: Vec<usize> =
                envs.into_iter().filter(|e| unsafe { self.is_frozen(*e) }).map(|e| e.addr()).collect();
            // (no snapshot known: any write of the path counts, Sol r3 S11)
            dirty |= self.path_snapshot.as_ref().is_none_or(|old| old.iter().any(|a| !now.contains(a)));
            snapshot = Some(now);
        }
        if !dirty {
            if let Some(now) = snapshot {
                self.path_snapshot = Some(now);
            }
            self.remembered.1.set(notes & !Remembered::PATH_WRITTEN);
            return;
        }
        // SAFETY: the caller's contract: frozen objects and every edge the
        // roots show are live; outside marking, the log is not borrowed.
        unsafe {
            // The walk's reached set is the mark bitmap: a small object's
            // bit, set without its block's count (`is_marked` answers true
            // for an immortal object without reading it, the sweep clears
            // every bitmap, and an object thawed below was never reached,
            // so it carries no bit into marking); a large object's in a set.
            let mut large: HashSet<usize, BuildFx> = HashSet::default();
            let mut work = Vec::new();
            if !roots.trace_freeze(&mut Edges(&mut work)) {
                // a root set that shows no freeze roots cannot say what the
                // frozen graph reaches: nothing is thawed, and nothing is
                // consumed (Sol r1 S5, r2 S5)
                return;
            }
            // the pins' counts are this walk's
            for p in (*self.remembered.2.get()).iter_mut() {
                p.1 = 0;
            }
            self.remembered.1.set(0);
            self.frozen_passes += 1;
            for x in std::mem::take(&mut self.pending_unfreeze) {
                if self.is_frozen(x) {
                    self.freeze_events.thawed_queued += 1;
                    self.freeze_events.thawed_bytes += self.object_bytes(x) as u64;
                    self.make_mortal(x);
                }
            }
            // the walk does not follow a queued object: it was made ordinary
            // above, so the roots' edges to it are ordinary ones. Each edge
            // is decided as it is shown (step 2's direct visitor: no edge
            // list), and the reached list is the walk's queue
            let mut pw =
                PassWalk { core: self, large: &mut large, kept: Vec::with_capacity(work.len()), ordinary: false };
            for x in work {
                let n = pw.kept.len();
                pw.edge(&mut { x });
                // a promise the freeze roots show directly
                if pw.kept.len() > n {
                    pw.core.count_pin_promise(x);
                }
            }
            let mut i = 0;
            while i < pw.kept.len() {
                let x = pw.kept[i];
                pw.ordinary = false;
                x.trace_fields(&mut pw);
                // a reached object's frozen children are reached too, so
                // whether it points to an ordinary object is known here
                if pw.ordinary {
                    pw.core.remember(x);
                }
                i += 1;
            }
            let kept = pw.kept;
            for f in std::mem::take(&mut self.frozen) {
                if self.is_frozen(f) && !self.reached(f, &large) {
                    self.freeze_events.thawed_unreached += 1;
                    self.freeze_events.thawed_bytes += self.object_bytes(f) as u64;
                    self.make_mortal(f);
                }
            }
            // the walk's bits go: the pass leaves the bitmaps as it found
            // them, whether or not a sweep follows
            for &f in &kept {
                self.unreach(f);
            }
            self.frozen = kept.into();
            // a frame no counted promise uses, or thawed above (nothing reached
            // it: as GNU R frees it), is no pin from now on (Sol step 2 r5 S19)
            (*self.remembered.2.get()).retain(|p| p.1 != 0 && p.0.flags() & flags::FROZEN != 0);
            // an object made ordinary leaves the log (it is traced if it is
            // reachable, and must die if it is not); the other immortal
            // objects' entries stay
            (*self.remembered.0.get()).retain(|l| l.flags() & flags::IMMORTAL != 0);
            // (a root set without the search path keeps the old snapshot: a
            // stale one can only call a later write a loss, Sol r3 S11)
            if let Some(now) = self.search_path_frozen(roots) {
                self.path_snapshot = Some(now);
            }
        }
    }

    /// The keys a freeze stops at: each registered weak reference's key.
    /// A finalizer pass's null entries ([`Core::pop_finalizable_before`])
    /// are skipped before slot 0 is read: a finalizer may force a lazy
    /// binding and call `gc()` while its own entry is null. A null or
    /// immortal key is left out (nothing to stop). The one reader of the
    /// keys for the boundary's key set, the boot walk and the late walk.
    fn weak_keys(&self) -> impl Iterator<Item = Sexp> + '_ {
        self.weak_refs.iter().filter(|w| !w.is_null()).filter_map(|&w| {
            // SAFETY: a registered reference is live (every collection marks
            // the list's objects); element 0 is its key, null or live.
            let k = unsafe { Self::weak_field(w, 0) };
            // SAFETY: as above.
            if k.is_null() || unsafe { k.flags() } & flags::IMMORTAL != 0 {
                return None;
            }
            #[cfg(test)]
            self.late.probe.key_yields.set(self.late.probe.key_yields.get() + 1);
            Some(k)
        })
    }

    /// Turn the late freeze on (`ROBIGO_GC_LATE_FREEZE`, off by default in
    /// the heap): a value fetched after the boot boundary
    /// ([`Core::note_fetched`]) that a frozen promise holds freezes at the
    /// next collection ([`Core::freeze_late`]). Nothing when the freeze is
    /// off.
    ///
    /// # Safety
    /// The root sets given to every later collection keep the late walk's
    /// witness: every removal of an object from their logical freeze roots
    /// ([`Trace::trace_freeze`]) between two collections that can sever a
    /// frozen path (an overwritten or removed freeze-root edge whose old
    /// target is frozen) is reported to the heap before the next
    /// collection, as [`super::note_overwritten`] of the old target, and
    /// every change of the search path's members
    /// ([`Trace::trace_search_path`]) as [`Remembered::PATH_WRITTEN`]
    /// (`set_enclos`). A batch may then run in a collection whose roots show
    /// no freeze roots: it extends a frozen path the last deciding pass
    /// found, which such a removal would have cut unseen.
    ///
    /// # Panics
    /// Once anything is frozen: the witness starts at the freeze that
    /// follows (the boundary walk, which freezes what the freeze roots
    /// reach), not at one made before the contract held.
    pub unsafe fn enable_late_freeze(&mut self) {
        assert!(
            self.frozen.is_empty(),
            "robigo: the late freeze is turned on before anything is frozen (its witness starts at the next freeze)"
        );
        if self.freeze_enabled() {
            self.remembered.3.on.set(true);
        }
    }

    /// Whether the late freeze is on ([`Core::enable_late_freeze`]).
    pub fn late_freeze_enabled(&self) -> bool {
        self.remembered.3.on.get()
    }

    /// The late freeze's counts so far.
    pub fn late_freeze_stats(&self) -> LateFreezeStats {
        let q = &self.remembered.3;
        LateFreezeStats { queued: q.pushes.get(), dropped: q.drops.get(), ..self.late.stats }
    }

    /// Register `v`, a value a lazy-load database read returned
    /// (`lazyLoadDBfetch`), as one the next collection may freeze where a
    /// frozen promise holds it ([`Core::freeze_late`]). Nothing unless the
    /// late freeze is on and the boot boundary drawn, nor for a promise or
    /// an immortal object. The list keeps the address only: it is compared,
    /// never read, and the next collection drops it.
    ///
    /// # Safety
    /// `v` is a live object of this heap (as for [`Sexp::incref`]).
    pub unsafe fn note_fetched(&mut self, v: Sexp) {
        if !self.late_freeze_enabled() || !self.boundary_drawn() {
            return;
        }
        // SAFETY: the caller's contract.
        if unsafe { v.typ() == PROMSXP || v.flags() & flags::IMMORTAL != 0 } {
            return;
        }
        self.late.fetched.push(v);
        self.late.stats.registrations += 1;
    }

    /// The late freeze, at each collection's start after the pass step and
    /// before the check and marking (`collect_needing`): a value fetched
    /// since the last collection ([`Core::note_fetched`]) that a frozen
    /// promise holds, and what it reaches, are frozen, as the boot walk
    /// freezes, with every environment stopped. The candidates are the
    /// promises the store barrier queued ([`crate::heap::LateQueue`]) and
    /// the boundary walk's (b). The queue, the boundary's candidates and the
    /// fetched list are empty when it returns, whatever it decides:
    /// - **off** (the freeze or the late freeze off, or nothing frozen):
    ///   dropped;
    /// - **deferred**: the pass step left the frozen graph undecided (a
    ///   dirty or path note, or the unfreeze queue): dropped, and the notes
    ///   and the queue left to a collection that decides;
    /// - **empty**: nothing fetched, or no candidate: dropped, and no
    ///   visitor, key scan or sort made;
    /// - **a batch**: the weak keys stopped, each candidate tried once
    ///   (frozen, tag 0, a value fetched and not immortal), the frozen
    ///   queue drained, the stopped marks cleared, the new objects appended
    ///   to the frozen list. A parent with a stopped child is logged (I1).
    ///
    /// Returns whether it froze anything: that collection's check is due
    /// and full, and I2 is pending until a check runs it.
    ///
    /// A clean pass decides without the freeze roots, so a batch may run
    /// under a root set that shows none: it extends the witness the last
    /// deciding pass left, which [`Core::enable_late_freeze`]'s contract
    /// keeps.
    ///
    /// # Safety
    /// At a collection's start after the pass step, before marking: every
    /// object is live, and the bitmaps are clear.
    pub(super) unsafe fn freeze_late(&mut self) -> bool {
        // SAFETY: inside a collection before marking, nothing else borrows
        // the queue (the barrier runs only outside one).
        let queue = unsafe { &mut *self.remembered.3.list.get() };
        let st = &mut self.late.stats;
        st.max_queue = st.max_queue.max(queue.len() as u64);
        st.max_fetched = st.max_fetched.max(self.late.fetched.len() as u64);
        let drop_all = |q: &mut Vec<Sexp>, l: &mut LateFreeze| {
            q.clear();
            l.boundary.clear();
            l.fetched.clear();
        };
        if !self.late_freeze_enabled() || !self.freeze_enabled() || self.frozen.is_empty() {
            drop_all(queue, &mut self.late);
            return false;
        }
        // the pass step's state (`check_frozen_reach`'s `decided`)
        if self.remembered.1.get() & (Remembered::DIRTY | Remembered::PATH_WRITTEN) != 0
            || !self.pending_unfreeze.is_empty()
        {
            drop_all(queue, &mut self.late);
            self.late.stats.deferred_exits += 1;
            return false;
        }
        if self.late.fetched.is_empty() || (queue.is_empty() && self.late.boundary.is_empty()) {
            drop_all(queue, &mut self.late);
            self.late.stats.empty_exits += 1;
            return false;
        }
        let candidates = std::mem::take(queue);
        let boundary = std::mem::take(&mut self.late.boundary);
        let mut fetched = std::mem::take(&mut self.late.fetched);
        #[cfg(test)]
        {
            self.late.probe.visitors += 1;
            self.late.probe.key_scans += 1;
            self.late.probe.sorts += 1;
        }
        let keys: Vec<Sexp> = self.weak_keys().collect();
        fetched.sort_unstable_by_key(|v| v.addr());
        let mut tried: HashSet<usize, BuildFx> = HashSet::default();
        // SAFETY: the caller's contract: the candidates are frozen promises
        // queued since the last collection (never freed or moved since),
        // so live, and every field of a live object is null or live.
        let n = unsafe {
            let mut fz = FreezeMark {
                core: self,
                exclude: &|_: Sexp| false,
                boot: None,
                frozen: Vec::new(),
                stopped: Vec::new(),
                stopped_large: HashSet::default(),
                parent: Sexp::NULL,
                late: true,
            };
            for k in keys {
                fz.stop(k);
            }
            for &p in candidates.iter().chain(&boundary) {
                // tried once: a value that stopped logged its promise
                if !tried.insert(p.addr())
                    || p.flags() & flags::FROZEN == 0
                    || p.typ() != PROMSXP
                    || p.promise_tag() != 0
                {
                    continue;
                }
                let mut v = p.sexp_at(crate::layout::promise::OFF_VALUE);
                if v.is_null()
                    || v.flags() & flags::IMMORTAL != 0
                    || fetched.binary_search_by_key(&v.addr(), |f| f.addr()).is_err()
                {
                    continue;
                }
                fz.parent = p;
                fz.edge(&mut v);
                #[cfg(test)]
                {
                    fz.core.late.probe.tries += 1;
                    if fz.core.late.probe.fault == LateFault::CutSeed && fz.core.late.probe.tries == 1 {
                        // (the store the defect skips: no barrier, no count)
                        *(p.word(crate::layout::promise::OFF_VALUE) as *mut Sexp) = fz.core.nil;
                    }
                }
            }
            let mut i = 0;
            while i < fz.frozen.len() {
                let x = fz.frozen[i];
                fz.parent = x;
                x.trace_fields(&mut fz);
                i += 1;
            }
            let FreezeMark { frozen, stopped, .. } = fz;
            for x in stopped {
                self.unreach(x);
            }
            let n = frozen.len();
            #[cfg(test)]
            let frozen = {
                let mut frozen = frozen;
                match self.late.probe.fault {
                    LateFault::Unlisted => {
                        frozen.pop();
                    }
                    LateFault::ListedTwice if !frozen.is_empty() => frozen.push(frozen[0]),
                    _ => {}
                }
                frozen
            };
            self.frozen.extend(frozen);
            n
        };
        // (the lists keep their room for the next collection)
        let mut candidates = candidates;
        candidates.clear();
        // SAFETY: as above.
        unsafe { *self.remembered.3.list.get() = candidates };
        fetched.clear();
        self.late.fetched = fetched;
        self.late.stats.batches += 1;
        self.late.stats.frozen += n as u64;
        if n != 0 {
            self.late.i2_pending = true;
        }
        n != 0
    }

    /// `ROBIGO_GC_FREEZE_CHECK`'s I2 and I3 (the pass's bar, (d)), at a
    /// checked collection after the pass step:
    /// - **I2:** every frozen object is reachable from the roots' freeze
    ///   roots through frozen objects. A pass just ran, or no dirty event
    ///   since the last one removed a frozen edge: so an unreached frozen
    ///   object means an edge left the frozen graph without a note (a
    ///   missing row in the bar's table (b)).
    /// - **I3:** [`flags::FROZEN`] is set on exactly the frozen list's
    ///   members, each of them `IMMORTAL`.
    ///
    /// Its walks keep their sets in the pass's bits ([`Core::reach`]: a
    /// small object's mark bit, a large one's base in a set), not in hash
    /// sets of the frozen objects: O(frozen) with a bit each, at 42k frozen
    /// objects under rdb. The bits are clear when it starts (the sweep
    /// clears every bitmap and the pass clears its own, so a collection's
    /// pass step leaves them clear), and it clears every bit it set before
    /// it returns, as the pass does: neither the pass nor the marking that
    /// follows sees them (`a_check_between_two_passes_changes_neither`).
    ///
    /// A failure is reported as the check's others are (`check_failed`).
    /// Returns whether I2 ran (the roots showed freeze roots and the pass
    /// step had decided).
    ///
    /// # Safety
    /// At a collection's start, after the pass step: every edge `roots`
    /// shows is null or live.
    pub(super) unsafe fn check_frozen_reach<R: Trace + ?Sized>(&self, roots: &mut R) -> bool {
        #[cfg(test)]
        self.late.probe.reach_checks.set(self.late.probe.reach_checks.get() + 1);
        let mut work = Vec::new();
        // I2 holds only once the pass step has decided: a pass that deferred
        // (its roots could not decide) leaves its notes and queue for a
        // later collection, and a frozen object may be unreachable meanwhile
        // (Sol r3 S10)
        let decided = self.remembered.1.get() & (Remembered::DIRTY | Remembered::PATH_WRITTEN) == 0
            && self.pending_unfreeze.is_empty();
        let with_roots = roots.trace_freeze(&mut Edges(&mut work)) && decided;
        let mut large: HashSet<usize, BuildFx> = HashSet::default();
        // SAFETY: the caller's contract; frozen objects are live, and the
        // bits are the pass's, clear between pass steps (above).
        unsafe {
            // I2: the bits are "reached from the freeze roots"; the reached
            // list is the walk's queue
            let mut walk = CheckWalk { core: self, large: &mut large, reached: Vec::with_capacity(self.frozen.len()) };
            for mut x in work {
                walk.edge(&mut x);
            }
            let mut i = 0;
            while i < walk.reached.len() {
                let x = walk.reached[i];
                x.trace_fields(&mut walk);
                i += 1;
            }
            let reached = walk.reached;
            // the first unreached frozen entry, by its place in the list (the
            // order the old check reported in: each entry's own checks, then
            // the next entry's)
            let unreached = if with_roots {
                self.frozen.iter().position(|&f| f.flags() & flags::FROZEN != 0 && !self.reached(f, &large))
            } else {
                None
            };
            for &x in &reached {
                self.unreach(x);
            }
            large.clear();
            // I3: the bits are "on the frozen list". The first failure is
            // kept and reported once every bit the check set is clear again,
            // so a caller that catches the panic finds the bitmaps as the
            // pass leaves them (Sol's R5 on the check-cost PR)
            let mut failure = None;
            let mut listed = Vec::with_capacity(self.frozen.len());
            for (i, &f) in self.frozen.iter().enumerate() {
                if f.flags() & flags::IMMORTAL == 0 {
                    failure = Some(format!(
                        "robigo: ROBIGO_GC_FREEZE_CHECK: {:#x} (type {}) is on the frozen list but not IMMORTAL",
                        f.addr(),
                        f.typ()
                    ));
                    break;
                }
                // (a pinned object, IMMORTAL without FROZEN, waits on the list
                // for the next pass to drop it: Sol r1 S1)
                if f.flags() & flags::FROZEN == 0 {
                    continue;
                }
                if !self.reach(f, &mut large) {
                    failure = Some(format!(
                        "robigo: ROBIGO_GC_FREEZE_CHECK: {:#x} (type {}) is on the frozen list twice",
                        f.addr(),
                        f.typ()
                    ));
                    break;
                }
                listed.push(f);
                if unreached == Some(i) {
                    failure = Some(format!(
                        "robigo: ROBIGO_GC_FREEZE_CHECK: frozen {:#x} (type {}) is unreachable from the freeze roots, and no dirty event was noted since the last frozen-reachability pass",
                        f.addr(),
                        f.typ()
                    ));
                    break;
                }
            }
            if failure.is_none() {
                let mut stray = None;
                self.for_each_live_object(|p| {
                    if stray.is_none()
                        && *p.add(header::OFF_FLAGS) & flags::FROZEN != 0
                        && !self.reached(Sexp::of(p), &large)
                    {
                        stray = Some(p as usize);
                    }
                });
                failure = stray.map(|p| {
                    format!("robigo: ROBIGO_GC_FREEZE_CHECK: {p:#x} has FROZEN but is not on the frozen list")
                });
            }
            for &f in &listed {
                self.unreach(f);
            }
            if let Some(msg) = failure {
                check_failed(msg);
            }
        }
        with_roots
    }

    /// Mark `x` reached by the pass's walk (or stopped by the freeze's phase
    /// 1); false if it was already. A small object's mark bit (not its
    /// block's count: see [`Core::frozen_pass`]), a large one's base in
    /// `large`. The caller clears the bits before marking.
    ///
    /// # Safety
    /// `x` is a live object of this heap (frozen for the pass; not immortal
    /// for phase 1), before this collection's marking.
    unsafe fn reach(&self, x: Sexp, large: &mut HashSet<usize, BuildFx>) -> bool {
        let b = self.heap.block_of(x.0);
        // SAFETY: the caller's contract: `x`'s block (or chunk) is readable,
        // and a granule index from a live object's address is in range.
        unsafe {
            if (*b).magic == 0x524f4249474f4241 {
                let g = (x.0 as usize - Block::data_ptr(b) as usize) / GRANULE;
                let (w, bit) = (g >> 6, 1u64 << (g & 63));
                let was = (*b).marks[w] & bit != 0;
                (*b).marks[w] |= bit;
                !was
            } else {
                large.insert(b as usize)
            }
        }
    }

    /// Clear the walk's mark bit of a small reached object ([`Core::reach`]).
    ///
    /// # Safety
    /// As for [`Core::reach`].
    unsafe fn unreach(&self, x: Sexp) {
        let b = self.heap.block_of(x.0);
        // SAFETY: as for `reach`.
        unsafe {
            if (*b).magic == 0x524f4249474f4241 {
                let g = (x.0 as usize - Block::data_ptr(b) as usize) / GRANULE;
                (*b).marks[g >> 6] &= !(1u64 << (g & 63));
            }
        }
    }

    /// Whether frozen `x` was reached by the pass's walk ([`Core::reach`]).
    ///
    /// # Safety
    /// As for [`Core::reach`].
    unsafe fn reached(&self, x: Sexp, large: &HashSet<usize, BuildFx>) -> bool {
        let b = self.heap.block_of(x.0);
        // SAFETY: as for `reach`.
        unsafe {
            if (*b).magic == 0x524f4249474f4241 {
                let g = (x.0 as usize - Block::data_ptr(b) as usize) / GRANULE;
                (*b).marks[g >> 6] & (1u64 << (g & 63)) != 0
            } else {
                large.contains(&(b as usize))
            }
        }
    }

    /// Undo [`Core::make_immortal`] for a frozen object: an ordinary object
    /// again. Its reference count, kept while it was frozen, stays.
    /// The caller takes it out of the frozen set and the log.
    ///
    /// # Safety
    /// `x` is a live frozen object, outside marking.
    unsafe fn make_mortal(&mut self, x: Sexp) {
        // SAFETY: the caller's contract.
        unsafe {
            x.set_flag_raw(flags::IMMORTAL | flags::BARRIER | flags::FROZEN, false);
            // young again: the moving modes' next young collection moves it
            // (a stale pointer into the boot heap meets the move or the
            // death of what it named)
            x.set_extra(x.extra() & !crate::extra::MOVED);
            if x.typ() == CHARSXP && x.gp() & gp::charsxp::CACHED != 0 {
                self.immortal_chars -= 1;
            }
            let b = self.heap.block_of(x.0);
            if (*b).magic == 0x524f4249474f4241 {
                (*b).immortals -= 1;
            }
        }
    }

    /// The invariant outside a collection: every frozen object that points
    /// to an ordinary one is in the remembered set (checked against the log
    /// itself, not the `BARRIER` bit). Panics, naming both, otherwise.
    ///
    /// # Safety
    /// Outside marking: frozen objects and their fields are live.
    pub unsafe fn check_frozen(&self) {
        // SAFETY: outside marking, the log is not borrowed elsewhere.
        let log: HashSet<usize, BuildFx> = unsafe { &*self.remembered.0.get() }.iter().map(|r| r.addr()).collect();
        let mut kids = Vec::new();
        for &f in &self.frozen {
            if log.contains(&f.addr()) {
                continue;
            }
            kids.clear();
            // SAFETY: the caller's contract.
            unsafe {
                f.trace_fields(&mut Edges(&mut kids));
                if let Some(k) = kids.iter().find(|k| k.flags() & flags::IMMORTAL == 0) {
                    frozen_panic(f, *k, "and is not in the remembered set");
                }
            }
        }
    }

    /// `ROBIGO_GC_FREEZE_CHECK`'s independent trace (the bar's (c)), at
    /// period 1 only (its cost grows with the live set), before marking:
    /// every ordinary object reachable from the precise roots (the
    /// embedder's, the precious list, the weak references, the remembered
    /// log) when frozen objects are walked as if ordinary. The production
    /// trace's marks are compared with it after the strong trace
    /// ([`Core::check_frozen_marked`]).
    ///
    /// # Safety
    /// At a collection's start: every edge `roots` shows and every object
    /// reached is null or live.
    pub(super) unsafe fn independent_reach<R: Trace + ?Sized>(&self, roots: &mut R) -> Vec<Sexp> {
        let mut work = Vec::new();
        roots.trace(&mut Edges(&mut work));

        work.extend_from_slice(&self.precious);
        work.extend_from_slice(&self.weak_refs);
        // SAFETY: outside marking, the log is not borrowed elsewhere.
        let log = unsafe { &*self.remembered.0.get() };
        let mut kids = Vec::new();
        for &l in log {
            kids.clear();
            // SAFETY: the log's objects are live.
            unsafe { l.trace_fields(&mut Edges(&mut kids)) };
            work.extend_from_slice(&kids);
        }
        let mut seen: HashSet<usize, BuildFx> = HashSet::default();
        let mut ordinary = Vec::new();
        while let Some(x) = work.pop() {
            if x.is_null() || !seen.insert(x.addr()) {
                continue;
            }
            // SAFETY: the caller's contract.
            unsafe {
                let immortal = x.flags() & flags::IMMORTAL != 0;
                if immortal && !self.is_frozen(x) {
                    // another immortal object (a constant, a PRINTNAME): not
                    // traced by either trace; its logged fields are above
                    continue;
                }
                if !immortal {
                    ordinary.push(x);
                }
                kids.clear();
                x.trace_fields(&mut Edges(&mut kids));
                work.extend_from_slice(&kids);
            }
        }
        ordinary
    }

    /// `ROBIGO_GC_FREEZE_CHECK`, at a checked collection after marking: every
    /// ordinary object a frozen object points to is marked, which is what
    /// the invariant must give the collector (Sol S5: the marks, not the
    /// log's bookkeeping). Panics, naming both, otherwise.
    ///
    /// # Safety
    /// During a collection, after marking and before the sweep.
    // (out of line: inlined, it moved `mark_rest`'s code, step 2's
    // identity measure)
    #[inline(never)]
    pub(super) unsafe fn check_frozen_marked(&self) {
        let mut v = UnmarkedKid { core: self, found: None };
        for &f in &self.frozen {
            // SAFETY: the caller's contract.
            unsafe {
                f.trace_fields(&mut v);
                if let Some(k) = v.found {
                    frozen_panic(f, k, "unmarked after marking");
                }
            }
        }
        // then the independent trace's objects are all marked (the bar's
        // (c)); the direct check above names the frozen referrer first (r4 S5)
        for &x in &self.freeze_reach {
            // SAFETY: the caller's contract; reached at this collection's start.
            unsafe {
                if x.flags() & flags::IMMORTAL == 0 && !self.is_marked(x) {
                    check_failed(format!(
                        "robigo: ROBIGO_GC_FREEZE_CHECK: {:#x} (type {}) is reachable but the frozen-aware trace left it unmarked",
                        x.addr(),
                        x.typ()
                    ));
                }
            }
        }
    }
}

#[cold]
fn frozen_panic(f: Sexp, k: Sexp, what: &str) -> ! {
    // SAFETY: both live (the callers' contracts).
    let (ft, kt) = unsafe { (f.typ(), k.typ()) };
    check_failed(format!(
        "robigo: ROBIGO_GC_FREEZE_CHECK: frozen {:#x} (type {ft}) points to the ordinary {:#x} (type {kt}) {what}",
        f.addr(),
        k.addr()
    ))
}

/// The prefix of `ROBIGO_GC_FREEZE_CHECK_REPORT`'s tally lines, one per
/// full check (rt-ci counts them and fails a step that ran none); every
/// other line is a failure.
pub(super) const FULL_CHECK_TALLY: &str = "robigo: ROBIGO_GC_FREEZE_CHECK: full check ";

/// A full check (`Core::freeze_full`) whose last part, the comparison
/// after marking, has returned: a tally line in
/// `ROBIGO_GC_FREEZE_CHECK_REPORT`, written then, so a process that ends
/// however it ends has counted the full checks it completed.
pub(super) fn note_full_check(n: u64) {
    if let Some(path) = robigo_inputs::var_os("ROBIGO_GC_FREEZE_CHECK_REPORT").filter(|p| !p.is_empty()) {
        use std::io::Write;
        // one write of the whole line: appends from the slice's processes
        // running at once interleave whole lines only (a regular file's
        // O_APPEND write is short only on an error, and a record torn by
        // one reads as a failure line in rt-ci, which fails the step)
        let pid =
            robigo_inputs::pid(robigo_inputs::Why::process("the freeze check's report", "a line of a report file"));
        let line = format!("{FULL_CHECK_TALLY}{n} in process {pid}\n");
        if let Ok(mut f) = robigo_inputs::open_with(std::fs::OpenOptions::new().create(true).append(true), path, false)
        {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

/// The freeze's check does not run under the moving collector: it takes
/// addresses before marking, and a young collection copies while it marks
/// (the council's ruling, 2026-11-29). A mistyped check must not silently
/// not check, so the combination stops the process. Called with the
/// settings proposed, before a setter changes any of them, so a caught
/// panic leaves the heap as it was.
///
/// # Panics
/// If the freeze is on with its check and collections move objects.
pub(super) fn refuse_check_under_mover(freeze_on: bool, freeze_check: u32, gc_move: bool) {
    assert!(
        !(freeze_on && freeze_check != 0 && gc_move),
        "robigo: ROBIGO_GC_FREEZE_CHECK does not run under ROBIGO_GC_MOVE (set ROBIGO_GC_FREEZE_CHECK=0 or ROBIGO_GC_FREEZE=0)"
    );
}

/// A failed check: the message appended to `ROBIGO_GC_FREEZE_CHECK_REPORT`
/// when it names a file (scripts/rt-ci.py fails a step whose report has a
/// line, whatever the case's own output: Sol r7 S14), then a panic.
pub(super) fn check_failed(msg: String) -> ! {
    if let Some(path) = robigo_inputs::var_os("ROBIGO_GC_FREEZE_CHECK_REPORT").filter(|p| !p.is_empty()) {
        use std::io::Write;
        // (one write of the whole line, as `note_full_check`'s)
        if let Ok(mut f) = robigo_inputs::open_with(std::fs::OpenOptions::new().create(true).append(true), path, false)
        {
            let _ = f.write_all(format!("{msg}\n").as_bytes());
        }
    }
    panic!("{msg}")
}

#[cfg(test)]
mod tests {
    use super::*;

    struct One(Sexp);
    impl Trace for One {
        fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
            v.edge(&mut self.0);
        }
    }

    /// A root set whose freeze roots are a part of it, as the embedder's.
    /// A heap with the freeze on and no mover, whatever `ROBIGO_GC_MOVE`
    /// says (rt-ci's mover step runs these tests): a test of the composed
    /// modes chooses its own ([`composed`]).
    fn freeze_core() -> Box<Core> {
        let mut c = Core::new();
        // SAFETY: stopping the mover has no condition.
        unsafe { c.set_gc_move(false) };
        c.set_freeze_enabled(true);
        c
    }

    struct WithFreeze {
        all: Vec<Sexp>,
        freeze: Sexp,
    }
    impl Trace for WithFreeze {
        fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
            for x in &mut self.all {
                v.edge(x);
            }
        }
        fn trace_freeze<V: Visitor + ?Sized>(&mut self, v: &mut V) -> bool {
            v.edge(&mut self.freeze);
            true
        }
    }

    /// The freeze is on unless `ROBIGO_GC_FREEZE=0` says otherwise (step
    /// 2); off, the boundary marks nothing and no collection freezes.
    #[test]
    fn the_freeze_is_on_by_default_and_off_draws_no_boundary() {
        let mut c = Core::new();
        if robigo_inputs::var_os("ROBIGO_GC_FREEZE").is_none() {
            assert!(c.freeze_enabled(), "on by default");
        }
        c.set_freeze_enabled(false);
        assert!(!c.freeze_enabled());
        let nil = c.nil();
        // SAFETY: fresh objects of this heap; nothing collects.
        unsafe {
            let x = c.alloc_node(LISTSXP, nil, nil, nil).unwrap();
            c.freeze_boundary(nil.addr(), &[]);
            assert!(c.boot_boundary.is_none(), "no boundary drawn");
            assert_eq!((*c.heap.block_of(x.0)).boot, 0, "no block marked");
        }
    }

    /// Under Miri as well (no collection): the boot boundary marks the
    /// blocks in use, an object allocated after it lands in a block that is
    /// not one, and ending it makes the boot blocks ordinary again.
    #[test]
    fn the_boundary_puts_later_objects_outside_the_boot_blocks() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap; nothing collects.
        unsafe {
            let before = c.alloc_node(LISTSXP, nil, nil, nil).unwrap();
            let big = c.alloc_vector(REALSXP, 100_000).unwrap();
            c.freeze_boundary(nil.addr(), &[]);
            let b = c.boot_boundary.take().unwrap();
            let after = c.alloc_node(LISTSXP, nil, nil, nil).unwrap();
            let big_after = c.alloc_vector(REALSXP, 100_000).unwrap();
            assert!(c.is_boot_object(before, &b.large) && c.is_boot_object(big, &b.large));
            assert!(!c.is_boot_object(after, &b.large), "a later object is carved above the boundary's mark");
            assert!(
                !c.is_boot_object(big_after, &b.large),
                "and a later large one in a chunk the boundary did not list"
            );
            c.heap.end_boot_blocks(&b.lists);
            assert_eq!((*c.heap.block_of(before.0)).boot, 0, "the boundary ended");
        }
    }

    /// The lazy freeze: nothing is frozen at the boundary; the next
    /// collection freezes what the freeze roots reach of the boot objects,
    /// and a later object they reach stays ordinary, its frozen referrer
    /// logged (the boundary's `options(x = <1e8 doubles>)` case).
    #[test]
    #[cfg(not(miri))]
    fn the_first_collection_after_the_boundary_freezes_the_boot_objects_only() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap, rooted by `roots`.
        unsafe {
            let leaf = c.alloc_vector(INTSXP, 3).unwrap();
            let cell = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
            let head = c.alloc_node(LISTSXP, cell, nil, nil).unwrap();
            c.freeze_boundary(nil.addr(), &[]);
            assert_eq!(c.frozen_count(), 0, "nothing frozen at the boundary");
            // the session stores a later object under the freeze roots
            let later = c.alloc_vector(REALSXP, 1_000).unwrap();
            head.store(
                head.as_ptr().add(crate::layout::node::OFF_CDR) as *mut Sexp,
                c.alloc_node(LISTSXP, later, nil, nil).unwrap(),
            );
            let mut roots = WithFreeze { all: vec![head], freeze: head };
            c.collect(&mut roots);
            assert!(c.is_frozen(head) && c.is_frozen(cell) && c.is_frozen(leaf), "the boot objects froze");
            let spine = head.cdr();
            assert!(!c.is_frozen(spine) && !c.is_frozen(spine.car()), "the later ones did not");
            assert_eq!(head.flags() & flags::BARRIER, 0, "their frozen referrer is logged");
            assert!(c.boot_boundary.is_none(), "the boundary ended");
            c.check_frozen();
            // the later objects die when the session drops them
            head.store(head.as_ptr().add(crate::layout::node::OFF_CDR) as *mut Sexp, nil);
            c.collect(&mut roots);
            c.check_frozen();
            assert!(c.is_frozen(head));
        }
    }

    /// Sol step 2 r2 S9: a boundary whose freeze froze nothing is not
    /// drawn again, and its pins stay; S6: no mover starts after it.
    #[test]
    #[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
    #[cfg(not(miri))]
    fn the_boundary_is_drawn_once_and_no_mover_starts_after_it() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap, rooted by `roots`.
        unsafe {
            let pin = c.alloc_node(LISTSXP, nil, nil, nil).unwrap();
            // the pin is the excluded object: nothing is frozen
            assert!(c.freeze_boundary(pin.addr(), &[pin]));
            let mut roots = WithFreeze { all: vec![pin], freeze: pin };
            c.collect(&mut roots);
            assert_eq!(c.frozen_count(), 0, "nothing froze");
            let pins = (*c.remembered.2.get()).clone();
            assert!(!c.freeze_boundary(nil.addr(), &[nil]), "refused: the boundary was drawn");
            assert_eq!(*c.remembered.2.get(), pins, "and the pins are as they were");
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.set_gc_move_young(2)));
            assert!(r.is_err(), "no mover after the boundary");
        }
    }

    /// A heap that moves objects as `young` says (`ROBIGO_GC_MOVE=young:16`,
    /// else `=1`) with the freeze on, both chosen before the boundary (the
    /// composed modes, 2026-11-29), and a boot graph `head -> cell -> leaf`
    /// drawn behind the boundary: `head` is the freeze root. With `premove`
    /// a collection before the boundary moves the graph once, so its
    /// objects carry OLD when they freeze.
    ///
    /// # Safety
    /// Nothing; the heap is fresh.
    unsafe fn composed(young: bool, premove: bool) -> Option<(Box<Core>, Sexp, Sexp, Sexp)> {
        let mut c = freeze_core();
        if !c.freeze_enabled() || c.freeze_check != 0 {
            return None;
        }
        // SAFETY: nothing has been handed to C; fresh objects of this heap.
        unsafe {
            if young {
                c.set_gc_move_young(16)
            } else {
                c.set_gc_move(true)
            }
            c.set_torture(false);
            let nil = c.nil();
            let leaf = c.alloc_vector(INTSXP, 3).unwrap();
            let cell = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
            let mut head = c.alloc_node(LISTSXP, cell, nil, nil).unwrap();
            if premove {
                let mut roots = WithFreeze { all: vec![head], freeze: head };
                c.collect(&mut roots);
                head = roots.all[0];
            }
            let (cell, leaf) = (head.car(), head.car().car());
            c.freeze_boundary(nil.addr(), &[]);
            Some((c, head, cell, leaf))
        }
    }

    /// The first collection after the boundary, young and full: the boot
    /// objects freeze where they are, a later object only a frozen parent
    /// reaches moves, the parent (logged) names the copy, and the old copy
    /// is poison. Stopping the mover then keeps every FROZEN bit (Sol r1 on
    /// #1072).
    #[test]
    #[cfg(not(miri))]
    fn the_first_collection_after_the_boundary_freezes_and_moves() {
        for young in [true, false] {
            // SAFETY: fresh objects of this heap, rooted by `roots` or the
            // frozen head.
            unsafe {
                let Some((mut c, head, cell, leaf)) = composed(young, false) else { return };
                let nil = c.nil();
                let later = c.alloc_vector(REALSXP, 4).unwrap();
                let spine = c.alloc_node(LISTSXP, later, nil, nil).unwrap();
                head.store(head.as_ptr().add(crate::layout::node::OFF_CDR) as *mut Sexp, spine);
                let mut roots = WithFreeze { all: vec![head], freeze: head };
                c.collect(&mut roots);
                assert!(c.is_frozen(head) && c.is_frozen(cell) && c.is_frozen(leaf), "young {young}: frozen");
                assert_eq!((roots.all[0], head.car(), cell.car()), (head, cell, leaf), "young {young}: in place");
                assert_ne!(head.cdr(), spine, "young {young}: the later spine moved");
                assert_eq!(spine.typ(), crate::gc::mover::POISON_TYPE, "young {young}: its old copy is poison");
                assert_eq!(head.flags() & flags::BARRIER, 0, "young {young}: its frozen parent is logged");
                assert_eq!(head.cdr().car().typ(), REALSXP);
                c.check_frozen();
                c.set_gc_move(false);
                assert!(c.is_frozen(head) && c.is_frozen(cell) && c.is_frozen(leaf), "stopping keeps FROZEN");
            }
        }
    }

    /// A thaw makes a frozen object ordinary and young: the collection
    /// that thaws it moves it, a young-only one too though the object was
    /// a copy (OLD) when it froze, and every edge, the frozen referrer's
    /// too, follows the copy; one C was handed (SEEN_BY_C) stays where it
    /// is.
    #[test]
    #[cfg(not(miri))]
    fn a_thawed_object_moves_unless_c_has_it() {
        for (young, seen) in [(true, false), (false, false), (true, true), (false, true)] {
            // SAFETY: fresh objects of this heap, rooted by `roots`.
            unsafe {
                let Some((mut c, head, cell, _)) = composed(young, true) else { return };
                let mut roots = WithFreeze { all: vec![head, cell], freeze: head };
                c.collect(&mut roots);
                assert!(c.is_frozen(cell));
                assert_ne!(cell.extra() & crate::extra::MOVED, 0, "({young}, {seen}): a copy (OLD) froze");
                if seen {
                    cell.mark_seen_by_c();
                    assert!(cell.seen_by_c(), "a frozen object handed to C is marked under the mover");
                }
                c.request_unfreeze(cell);
                c.collect(&mut roots);
                let now = roots.all[1];
                assert!(!c.is_frozen(now), "({young}, {seen}): thawed");
                assert_eq!(head.car(), now, "({young}, {seen}): the frozen referrer follows");
                assert_eq!(now != cell, !seen, "({young}, {seen}): moved unless C has it");
                assert_eq!(now.extra() & crate::extra::MOVED != 0, !seen, "({young}, {seen}): OLD only on a copy");
                c.check_frozen();
            }
        }
    }

    /// The forwarding pass checks I1: a frozen object not in the log that
    /// names an object the collection moved is a failed check, not a
    /// silent repair (a raw store that skipped the barrier).
    #[test]
    #[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
    #[cfg(not(miri))]
    fn an_unlogged_frozen_parent_of_a_moved_object_fails_the_check() {
        // SAFETY: fresh objects of this heap; the raw store is the planted
        // defect.
        unsafe {
            let Some((mut c, head, _, _)) = composed(false, false) else { return };
            let mut roots = WithFreeze { all: vec![head], freeze: head };
            c.collect(&mut roots);
            assert_ne!(head.flags() & flags::BARRIER, 0, "head is not logged");
            let x = c.alloc_vector(INTSXP, 1).unwrap();
            *(head.as_ptr().add(crate::layout::node::OFF_CDR) as *mut Sexp) = x;
            roots.all.push(x);
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.collect(&mut roots)));
            let msg = r.expect_err("the check fails");
            let msg = msg.downcast_ref::<String>().cloned().unwrap_or_default();
            assert!(msg.contains("(I1)") && msg.contains("not in the log"), "{msg}");
        }
    }

    /// The freeze's check does not run under a mover: the combination stops
    /// the process, whichever is set last, through the public setters, and
    /// a caught panic leaves the settings as they were.
    #[test]
    #[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
    fn the_freeze_check_is_refused_under_a_mover() {
        let mut c = Core::new();
        // (not the mover the environment may have chosen: rt-ci's mover
        // step runs these tests with ROBIGO_GC_MOVE=1)
        // SAFETY: stopping the mover has no condition.
        unsafe { c.set_gc_move(false) };
        c.set_freeze_enabled(true);
        c.freeze_check = 1;
        // SAFETY: nothing has been handed to C.
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { c.set_gc_move(true) }));
        assert!(r.is_err(), "a mover after the check");
        assert!(!c.gc_move(), "and no mover was installed");
        // SAFETY: as above.
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { c.set_gc_move_young(4) }));
        assert!(r.is_err() && !c.gc_move(), "nor a young one");
        // (`set_freeze_enabled` reads the check from the environment:
        // tests/freeze_check_env.rs, a binary of its own)
    }

    /// Sol step 2 r3 S13: an eager freeze that froze nothing draws no
    /// boundary, so a mover may still start (as on main).
    #[test]
    fn an_empty_eager_freeze_leaves_the_mover_free() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        // (the freeze's check is refused under a mover: rt-ci's check step
        // runs these tests with ROBIGO_GC_FREEZE_CHECK=1)
        c.freeze_check = 0;
        let nil = c.nil();
        // SAFETY: the heap's own immortal nil; nothing collects.
        unsafe {
            let mut roots = WithFreeze { all: vec![nil], freeze: nil };
            assert_eq!(c.freeze(&mut roots, |_| false), 0);
            assert!(!c.boundary_drawn());
            c.set_gc_move_young(2);
        }
    }

    /// A root set whose walk panics after it showed an edge (Sol step 2 r1
    /// S1).
    struct PanicAfter(Sexp);
    impl Trace for PanicAfter {
        fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
            v.edge(&mut self.0);
            panic!("a root walk that panics");
        }
        fn trace_freeze<V: Visitor + ?Sized>(&mut self, v: &mut V) -> bool {
            self.trace(v);
            true
        }
    }

    /// Sol step 2 r1 S1: a panic out of the eager freeze's walk (after it
    /// flagged an object) leaves the heap poisoned, so it is never
    /// collected with a half-frozen graph. Under Miri as well.
    #[test]
    #[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
    fn a_panic_in_the_eager_freeze_poisons_the_heap() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: a fresh object of this heap; nothing collects.
        unsafe {
            let x = c.alloc_node(LISTSXP, nil, nil, nil).unwrap();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                c.freeze(&mut PanicAfter(x), |_| false);
            }));
            assert!(r.is_err());
            assert!(c.poisoned, "poisoned: the walk flagged objects it never finished");
        }
    }

    /// Sol step 2 r1 S1: the same out of the lazy freeze, inside its
    /// collection: poisoned before the freeze begins, so the next
    /// collection refuses.
    #[test]
    #[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
    #[cfg(not(miri))]
    fn a_panic_in_the_lazy_freeze_poisons_the_heap() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: a fresh object of this heap, rooted by the roots below.
        unsafe {
            let x = c.alloc_node(LISTSXP, nil, nil, nil).unwrap();
            c.freeze_boundary(nil.addr(), &[]);
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                c.collect(&mut PanicAfter(x));
            }));
            assert!(r.is_err());
            assert!(c.poisoned, "poisoned before the freeze ran");
        }
    }

    /// Sol step 2 r1 S4: a pinned leaf leaves the frozen count at once and
    /// the frozen list at the next collection, with no pass.
    #[test]
    #[cfg(not(miri))]
    fn a_pinned_leaf_leaves_the_frozen_list_without_a_pass() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap, rooted by `roots`.
        unsafe {
            let leaf = c.alloc_vector(INTSXP, 1).unwrap();
            let head = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
            let mut roots = WithFreeze { all: vec![head], freeze: head };
            c.freeze(&mut roots, |_| false);
            let n = c.frozen_count();
            c.make_immortal(leaf);
            assert_eq!(c.frozen_count(), n - 1, "the pinned leaf is not counted");
            let passes = c.frozen_passes();
            c.collect(&mut roots);
            assert_eq!(c.frozen_passes(), passes, "no pass");
            assert_eq!(c.frozen.len(), n - 1, "and it left the list");
            c.check_frozen_reach(&mut roots);
        }
    }

    /// Under Miri as well (no collection): what a root reaches is frozen,
    /// an excluded object is not, the invariant holds, and a store of an
    /// ordinary object into a frozen one logs it.
    #[test]
    fn a_frozen_graph_keeps_the_invariant_through_a_store() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap; nothing collects.
        unsafe {
            let leaf = c.alloc_vector(INTSXP, 3).unwrap();
            let keep = c.alloc_vector(REALSXP, 1).unwrap();
            let cell = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
            let head = c.alloc_node(LISTSXP, keep, cell, nil).unwrap();
            let before = [head.refcnt(), cell.refcnt(), leaf.refcnt()];
            assert_eq!(before, [0, 1, 1], "a root, and two objects one cell each holds");
            let n = c.freeze(&mut One(head), |x| x == keep);
            assert_eq!(n, 3, "head, cell and leaf");
            assert!(c.is_frozen(head) && c.is_frozen(cell) && c.is_frozen(leaf));
            assert!(!c.is_frozen(keep) && keep.flags() & flags::IMMORTAL == 0, "excluded");
            // head points to the excluded `keep`: logged at the freeze
            assert_eq!(head.flags() & flags::BARRIER, 0, "a frozen object with an ordinary child is logged");
            assert_ne!(cell.flags() & flags::BARRIER, 0, "one with frozen children only is not");
            // the freeze keeps the counts, and they go on (GNU R's: no
            // saturation, which made `comment<-` write into a copy)
            assert_eq!([head.refcnt(), cell.refcnt(), leaf.refcnt()], before, "the freeze keeps the counts");
            c.check_frozen();
            // a store of an ordinary object into a frozen one passes the
            // barrier, and counts both: the frozen leaf it replaces drops to
            // 0 (as GNU R's would), the ordinary one gains one
            let young = c.alloc_vector(INTSXP, 1).unwrap();
            cell.store(cell.as_ptr().add(crate::layout::node::OFF_CAR) as *mut Sexp, young);
            assert_eq!(cell.flags() & flags::BARRIER, 0, "the store logged it");
            assert_eq!((leaf.refcnt(), young.refcnt()), (0, 1), "the store counts the frozen value it drops");
            // a second reference to a frozen object counts it: MAYBE_SHARED
            let other = c.alloc_node(LISTSXP, cell, nil, nil).unwrap();
            assert_eq!(cell.refcnt(), 2, "a frozen object gains a reference");
            other.store(other.as_ptr().add(crate::layout::node::OFF_CAR) as *mut Sexp, nil);
            assert_eq!(cell.refcnt(), 1, "and loses it");
            c.check_frozen();
            // a second freeze does nothing
            assert_eq!(c.freeze(&mut One(young), |_| false), 0);
        }
    }

    /// Cut `head`'s CAR (a frozen cell's), through the barrier.
    ///
    /// # Safety
    /// `head` is a live cell; `nil` is R_NilValue.
    unsafe fn cut_car(head: Sexp, nil: Sexp) {
        // SAFETY: the caller's contract.
        unsafe { head.store(head.as_ptr().add(crate::layout::node::OFF_CAR) as *mut Sexp, nil) }
    }

    /// The check keeps its sets in the pass's bits (`check_frozen_reach`):
    /// run between two passes, it leaves every bit clear, and each pass
    /// thaws what it thaws without it.
    #[test]
    fn a_check_between_two_passes_changes_neither() {
        // (frozen after the first pass, after the second, the passes run)
        fn run(check: bool) -> Option<(Vec<bool>, Vec<bool>, u64)> {
            let mut c = freeze_core();
            if !c.freeze_enabled() {
                return None;
            }
            let nil = c.nil();
            // SAFETY: fresh objects of this heap; nothing collects.
            unsafe {
                let l1 = c.alloc_vector(INTSXP, 1).unwrap();
                let l2 = c.alloc_vector(INTSXP, 2).unwrap();
                let big = c.alloc_vector(REALSXP, 100_000).unwrap();
                // `big` (a large object: its bit is a set of the check's own)
                // stays frozen through the first check
                let a = c.alloc_node(LISTSXP, l1, nil, nil).unwrap();
                let b = c.alloc_node(LISTSXP, l2, big, nil).unwrap();
                let head = c.alloc_node(LISTSXP, a, b, nil).unwrap();
                let all = [head, a, b, l1, l2, big];
                let mut roots = WithFreeze { all: vec![head], freeze: head };
                assert_eq!(c.freeze(&mut roots, |_| false), all.len());
                let state = |c: &Core| all.iter().map(|&x| c.is_frozen(x)).collect::<Vec<_>>();
                let clear = |c: &Core| {
                    let none = HashSet::default();
                    all.iter().all(|&x| !c.reached(x, &none))
                };
                assert!(clear(&c));
                cut_car(head, nil);
                c.frozen_pass(&mut roots);
                let first = state(&c);
                if check {
                    c.check_frozen_reach(&mut roots);
                    assert!(clear(&c), "the check left a bit set");
                    assert_eq!(state(&c), first, "the check thawed nothing");
                }
                head.store(head.as_ptr().add(crate::layout::node::OFF_CDR) as *mut Sexp, nil);
                c.frozen_pass(&mut roots);
                if check {
                    c.check_frozen_reach(&mut roots);
                    assert!(clear(&c));
                }
                Some((first, state(&c), c.frozen_passes()))
            }
        }
        let Some(without) = run(false) else { return };
        assert_eq!(
            without,
            (vec![true, false, true, false, true, true], vec![true, false, false, false, false, false], 2),
            "each pass thaws what its cut left unreached"
        );
        assert_eq!(run(true), Some(without));
    }

    /// A failing check reports once the bits it set are clear again (Sol's
    /// R5 on the check-cost PR): a caller that catches the panic finds the
    /// bitmaps as the pass leaves them.
    #[test]
    #[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
    #[cfg(not(miri))]
    fn a_failing_check_leaves_no_bit_set() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap; nothing collects; the barrier
        // is bypassed on purpose.
        unsafe {
            let l1 = c.alloc_vector(INTSXP, 1).unwrap();
            let l2 = c.alloc_vector(INTSXP, 2).unwrap();
            let b = c.alloc_node(LISTSXP, l2, nil, nil).unwrap();
            let head = c.alloc_node(LISTSXP, l1, b, nil).unwrap();
            let mut roots = WithFreeze { all: vec![head], freeze: head };
            c.freeze(&mut roots, |_| false);
            // l1 cut off without a note, after b and l2 on the list
            *(head.as_ptr().add(crate::layout::node::OFF_CAR) as *mut Sexp) = nil;
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.check_frozen_reach(&mut roots)));
            let msg = r.unwrap_err().downcast_ref::<String>().cloned().unwrap_or_default();
            assert!(msg.contains("is unreachable from the freeze roots"), "{msg}");
            let none = HashSet::default();
            for x in [head, b, l1, l2] {
                assert!(!c.reached(x, &none), "a bit left set");
            }
        }
    }

    /// The check at a period (`ROBIGO_GC_FREEZE_CHECK=16,16`) names a frozen
    /// object whose ordinary child is not in the remembered set at a checked
    /// collection that is not a full one: the direct loop after marking
    /// (`check_frozen_marked`), whose defect is transient.
    #[test]
    #[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
    #[cfg(not(miri))]
    #[should_panic(expected = "unmarked after marking")]
    fn the_periodic_check_reports_a_missing_remembered_entry() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            panic!("unmarked after marking (a moving mode: the freeze is off)");
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap, rooted by `roots`.
        unsafe {
            let leaf = c.alloc_vector(INTSXP, 1).unwrap();
            let head = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
            let mut roots = WithFreeze { all: vec![head], freeze: head };
            c.freeze(&mut roots, |_| false);
            let young = c.alloc_vector(INTSXP, 1).unwrap();
            head.store(head.as_ptr().add(crate::layout::node::OFF_CDR) as *mut Sexp, young);
            // the entry lost (a store that bypassed the barrier)
            (*c.remembered.0.get()).retain(|&l| l != head);
            // the next collection is checked, and not a full check
            (c.freeze_check, c.freeze_full, c.freeze_grow, c.freeze_check_count, c.freeze_checks_frozen) =
                (16, 16, 0, 15, 1);
            c.collect(&mut roots);
        }
    }

    /// `ROBIGO_GC_FREEZE_CHECK=N,M`: the full check (I2, I3 and the
    /// comparison with the independent trace) at the first collection with
    /// a frozen set, then at every M-th checked one; the checks before the
    /// freeze do not count.
    #[test]
    #[cfg(not(miri))]
    fn the_full_check_runs_at_the_first_check_and_every_mth_after() {
        assert_eq!(crate::gc::parse_freeze_check("0"), Some((0, 1, 0)));
        assert_eq!(crate::gc::parse_freeze_check("16"), Some((16, 1, 0)));
        assert_eq!(crate::gc::parse_freeze_check("16,16"), Some((16, 16, 0)));
        assert_eq!(crate::gc::parse_freeze_check("16,16,524288"), Some((16, 16, 524_288)));
        for bad in [
            "0,1",
            "0,16",
            "0,1,524288",
            "16,0",
            "16,",
            ",16",
            "x",
            "16,x",
            "-1",
            "16,16,0",
            "16,16,",
            "16,16,x",
            "16,16,1,2",
        ] {
            assert_eq!(crate::gc::parse_freeze_check(bad), None, "{bad}");
        }
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        (c.freeze_check, c.freeze_full, c.freeze_grow) = (1, 3, 0);
        let nil = c.nil();
        // SAFETY: fresh objects of this heap, rooted by `roots`.
        unsafe {
            let leaf = c.alloc_vector(INTSXP, 1).unwrap();
            let head = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
            let mut roots = WithFreeze { all: vec![head], freeze: head };
            // checked, no frozen set yet: no comparison, and not counted
            c.collect(&mut roots);
            assert_eq!((c.freeze_checks, c.freeze_checks_frozen, c.freeze_full_checks), (1, 0, 0));
            c.freeze(&mut roots, |_| false);
            let mut ran = Vec::new();
            for _ in 0..7 {
                let n = c.freeze_full_checks;
                c.collect(&mut roots);
                ran.push(c.freeze_full_checks > n);
            }
            assert_eq!(ran, [true, false, false, true, false, false, true]);
            assert!(c.stats_report().contains(
                "robigo gc: the freeze's check (ROBIGO_GC_FREEZE_CHECK=1,3): 8 checked collections, 7 with a frozen set (the direct loop), 3 full checks (I2, I3 and the comparison with the independent trace)"
            ));
        }
    }

    /// The lazy freeze's collection is checked in full whatever the period
    /// (`ROBIGO_GC_FREEZE_CHECK=16,16`): a marking defect is caught where it
    /// first runs, before unchecked collections free what it missed.
    #[test]
    #[cfg(not(miri))]
    fn the_freezing_collection_is_a_full_check() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap, rooted by `roots`.
        unsafe {
            let leaf = c.alloc_vector(INTSXP, 1).unwrap();
            let head = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
            (c.freeze_check, c.freeze_full, c.freeze_grow) = (16, 16, 0);
            let mut roots = WithFreeze { all: vec![head], freeze: head };
            c.collect(&mut roots);
            assert_eq!((c.freeze_checks, c.freeze_full_checks), (0, 0), "the first of 16 collections: unchecked");
            c.freeze_boundary(nil.addr(), &[]);
            c.collect(&mut roots);
            assert!(c.is_frozen(head), "this collection froze");
            assert_eq!((c.freeze_checks, c.freeze_full_checks), (1, 1), "and was checked in full");
            for _ in 0..15 {
                c.collect(&mut roots);
            }
            assert_eq!((c.freeze_checks, c.freeze_full_checks), (1, 1), "then every 16th collection");
            c.collect(&mut roots);
            assert_eq!((c.freeze_checks, c.freeze_full_checks), (2, 1), "a direct loop only");
        }
    }

    /// `ROBIGO_GC_FREEZE_CHECK=N,M,K`: period `N` holds for the process's
    /// first `K` collections (`stats.collections < K`), then widens to `4N`
    /// while full checks stay at every `M`-th checked collection. Freezing
    /// after `K` still forces a full check on the freezing collection.
    #[test]
    #[cfg(not(miri))]
    fn the_period_widens_fourfold_after_k_collections() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap, rooted by `roots`.
        unsafe {
            let leaf = c.alloc_vector(INTSXP, 1).unwrap();
            let head = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
            let mut roots = WithFreeze { all: vec![head], freeze: head };
            (c.freeze_check, c.freeze_full, c.freeze_grow) = (2, 2, 6);
            c.freeze_boundary(nil.addr(), &[]);
            // Collections 1..=21 (1-indexed):
            // 1 (stats=0 < 6, freezing): checked, full (checks=1, full=1)
            // 2 (stats=1 < 6): count=1 < 2
            // 3 (stats=2 < 6): count=2 >= 2 -> checked (checks=2, full=1)
            // 4 (stats=3 < 6): count=1 < 2
            // 5 (stats=4 < 6): count=2 >= 2 -> checked, full (checks=3, full=2)
            // 6 (stats=5 < 6): count=1 < 2
            // 7..=12 (stats=6..=11 >= 6): period=8, count=2..=7 < 8
            // 13 (stats=12 >= 6): count=8 >= 8 -> checked (checks=4, full=2)
            // 14..=20: count=1..=7 < 8
            // 21 (stats=20 >= 6): count=8 >= 8 -> checked, full (checks=5, full=3)
            let mut checked_at = Vec::new();
            let mut full_at = Vec::new();
            for i in 1..=21 {
                let (prev_c, prev_f) = (c.freeze_checks, c.freeze_full_checks);
                c.collect(&mut roots);
                if c.freeze_checks > prev_c {
                    checked_at.push(i);
                }
                if c.freeze_full_checks > prev_f {
                    full_at.push(i);
                }
            }
            assert_eq!(checked_at, [1, 3, 5, 13, 21]);
            assert_eq!(full_at, [1, 5, 21]);
            assert!(c.stats_report().contains(
                "robigo gc: the freeze's check (ROBIGO_GC_FREEZE_CHECK=2,2,6): 5 checked collections, 5 with a frozen set (the direct loop), 3 full checks (I2, I3 and the comparison with the independent trace)"
            ));
        }

        // Freezing after K collections still forces the freezing collection in full.
        let mut c2 = freeze_core();
        if !c2.freeze_enabled() {
            return;
        }
        let nil2 = c2.nil();
        // SAFETY: fresh objects of this heap, rooted by `roots`.
        unsafe {
            let leaf = c2.alloc_vector(INTSXP, 1).unwrap();
            let head = c2.alloc_node(LISTSXP, leaf, nil2, nil2).unwrap();
            let mut roots = WithFreeze { all: vec![head], freeze: head };
            (c2.freeze_check, c2.freeze_full, c2.freeze_grow) = (4, 2, 2);
            for _ in 0..3 {
                c2.collect(&mut roots);
            }
            assert_eq!((c2.freeze_checks, c2.freeze_full_checks), (0, 0));
            c2.freeze_boundary(nil2.addr(), &[]);
            c2.collect(&mut roots);
            assert!(c2.is_frozen(head));
            assert_eq!((c2.freeze_checks, c2.freeze_full_checks), (1, 1));
            for _ in 0..15 {
                c2.collect(&mut roots);
            }
            assert_eq!((c2.freeze_checks, c2.freeze_full_checks), (1, 1), "period is 16 after K");
            c2.collect(&mut roots);
            assert_eq!((c2.freeze_checks, c2.freeze_full_checks), (2, 1), "16th collection after freeze checked");
        }
    }

    /// Under `ROBIGO_GC_FREEZE_CHECK=16,16`, `collect` until the next full
    /// check has run (`plant` changes the heap after the first one): the
    /// checked collections it took, or the panic's message.
    unsafe fn checks_until_full(plant: impl FnOnce(&mut Core, Sexp, Sexp)) -> Result<u64, String> {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return Err("a moving mode: the freeze is off".into());
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap, rooted by `roots`.
        unsafe {
            let leaf = c.alloc_vector(INTSXP, 1).unwrap();
            let head = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
            let mut roots = WithFreeze { all: vec![head], freeze: head };
            c.freeze(&mut roots, |_| false);
            (c.freeze_check, c.freeze_full, c.freeze_grow) = (16, 16, 0);
            while c.freeze_full_checks == 0 {
                c.collect(&mut roots);
            }
            plant(&mut c, head, leaf);
            let (full, checks) = (c.freeze_full_checks, c.freeze_checks);
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                while c.freeze_full_checks == full {
                    c.collect(&mut roots);
                }
            }));
            r.map(|()| c.freeze_checks - checks).map_err(|e| {
                let checks = c.freeze_checks - checks;
                let msg = e.downcast_ref::<String>().cloned().unwrap_or_default();
                format!("after {checks} checks: {msg}")
            })
        }
    }

    /// A stray FROZEN bit planted after a process's first full check is
    /// named by I3 at the next full check, the 16th checked collection after
    /// it, and by none of the 15 before (the persistent-state parts' rate).
    #[test]
    #[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
    #[cfg(not(miri))]
    fn a_stray_frozen_bit_is_named_at_the_next_full_check() {
        // SAFETY: the stray is a fresh object of this heap, rooted by the
        // log (its frozen holder's field) until the check panics.
        let r = unsafe {
            checks_until_full(|c, head, _| {
                let stray = c.alloc_vector(INTSXP, 1).unwrap();
                head.store(head.as_ptr().add(crate::layout::node::OFF_CDR) as *mut Sexp, stray);
                stray.set_flag_raw(flags::FROZEN, true);
            })
        };
        if r.as_ref().is_err_and(|e| e.contains("the freeze is off")) {
            return;
        }
        let e = r.unwrap_err();
        assert!(e.starts_with("after 16 checks: ") && e.contains("has FROZEN but is not on the frozen list"), "{e}");
    }

    /// A frozen edge cut without a note after a process's first full check
    /// is named by I2 at the next full check.
    #[test]
    #[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
    #[cfg(not(miri))]
    fn a_frozen_edge_cut_without_a_note_is_named_at_the_next_full_check() {
        // SAFETY: `head` and `nil` are live; the barrier is bypassed on
        // purpose.
        let r = unsafe {
            checks_until_full(|c, head, _| {
                let nil = c.nil();
                *(head.as_ptr().add(crate::layout::node::OFF_CAR) as *mut Sexp) = nil;
            })
        };
        if r.as_ref().is_err_and(|e| e.contains("the freeze is off")) {
            return;
        }
        let e = r.unwrap_err();
        assert!(e.starts_with("after 16 checks: ") && e.contains("is unreachable from the freeze roots"), "{e}");
    }

    /// The check at a period still names a FROZEN bit off the frozen list
    /// (I3).
    #[test]
    #[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
    #[cfg(not(miri))]
    #[should_panic(expected = "has FROZEN but is not on the frozen list")]
    fn the_periodic_check_reports_a_stray_frozen_bit() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            panic!("has FROZEN but is not on the frozen list (a moving mode: the freeze is off)");
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap, rooted by `roots`.
        unsafe {
            let leaf = c.alloc_vector(INTSXP, 1).unwrap();
            let head = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
            let stray = c.alloc_vector(INTSXP, 1).unwrap();
            let mut roots = WithFreeze { all: vec![head, stray], freeze: head };
            c.freeze(&mut roots, |x| x == stray);
            stray.set_flag_raw(flags::FROZEN, true);
            (c.freeze_check, c.freeze_grow, c.freeze_check_count) = (16, 0, 15);
            c.collect(&mut roots);
        }
    }

    /// A weak reference made after the freeze on a key that a frozen
    /// container reaches through an ordinary object (Sol r2 S3): the pass
    /// thaws the key; the container stays frozen and logged while it is
    /// reachable (the key is then reachable in GNU R too), and once its last
    /// edge is cut the next pass thaws it and drops it from the log, so only
    /// reachability decides.
    #[test]
    fn a_weak_key_after_the_freeze_thaws_and_its_container_thaws_when_cut_off() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap; nothing collects.
        unsafe {
            let key = c.alloc_node(ENVSXP, nil, nil, nil).unwrap();
            let mid = c.alloc_node(LISTSXP, key, nil, nil).unwrap();
            let container = c.alloc_node(LISTSXP, mid, nil, nil).unwrap();
            let rest = c.alloc_node(LISTSXP, key, nil, nil).unwrap();
            let root = c.alloc_node(LISTSXP, container, rest, nil).unwrap();
            let mut roots = WithFreeze { all: vec![root], freeze: root };
            c.freeze(&mut roots, |x| x == mid);
            assert!(c.is_frozen(key) && c.is_frozen(container) && !c.is_frozen(mid));
            assert_eq!(container.flags() & flags::BARRIER, 0, "the container reaches the ordinary `mid`: logged");
            let w = c.alloc_vector(WEAKREFSXP, 4).unwrap();
            w.set_elt(0, key);
            w.set_elt(1, nil);
            w.set_elt(2, nil);
            c.register_weak_ref(w);
            c.frozen_pass(&mut roots);
            assert!(!c.is_frozen(key) && key.flags() & flags::IMMORTAL == 0, "the key thawed");
            assert!(c.is_frozen(container) && c.is_frozen(rest), "its referrers stay frozen");
            assert_eq!(rest.flags() & flags::BARRIER, 0, "and the one that now points to an ordinary key is logged");
            c.check_frozen();
            // the container's last edge cut: dirty, and the next pass thaws it
            cut_car(root, nil);
            assert_ne!(c.remembered.1.get() & Remembered::DIRTY, 0, "a frozen value overwritten in a frozen object");
            c.frozen_pass(&mut roots);
            assert!(
                !c.is_frozen(container) && container.flags() & flags::IMMORTAL == 0,
                "the cut-off container thawed"
            );
            assert!(!(*c.remembered.0.get()).contains(&container), "and left the log");
            assert!(c.is_frozen(root) && c.is_frozen(rest), "what the roots still reach stays frozen");
            c.check_frozen();
        }
    }

    /// A weak reference registered before the freeze on a key that a frozen
    /// container reaches through an excluded ordinary object (Sol r3 S3):
    /// the key stays ordinary and the container is logged; cut off, the
    /// container thaws at the next pass.
    #[test]
    fn an_earlier_weak_key_stays_ordinary_and_its_cut_off_container_thaws() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap; nothing collects.
        unsafe {
            let key = c.alloc_node(ENVSXP, nil, nil, nil).unwrap();
            let w = c.alloc_vector(WEAKREFSXP, 4).unwrap();
            w.set_elt(0, key);
            w.set_elt(1, nil);
            w.set_elt(2, nil);
            c.register_weak_ref(w);
            let mid = c.alloc_node(LISTSXP, key, nil, nil).unwrap();
            let container = c.alloc_node(LISTSXP, mid, nil, nil).unwrap();
            let other = c.alloc_vector(INTSXP, 1).unwrap();
            let rest = c.alloc_node(LISTSXP, other, nil, nil).unwrap();
            let root = c.alloc_node(LISTSXP, container, rest, nil).unwrap();
            let mut roots = WithFreeze { all: vec![root], freeze: root };
            c.freeze(&mut roots, |x| x == mid);
            assert!(!c.is_frozen(key), "the weak key is never frozen");
            assert!(c.is_frozen(container) && (*c.remembered.0.get()).contains(&container), "the container is logged");
            assert!(c.is_frozen(other));
            c.check_frozen();
            cut_car(root, nil);
            c.frozen_pass(&mut roots);
            assert!(!c.is_frozen(container) && !(*c.remembered.0.get()).contains(&container));
            assert!(c.is_frozen(other), "the rest stays frozen");
            c.check_frozen();
        }
    }

    /// An external-data vector that a frozen container reaches through an
    /// excluded ordinary object, with no weak reference anywhere (Sol r4
    /// S3): the vector stays ordinary and the container is logged; cut off,
    /// the container thaws at the next pass, so the vector's release waits
    /// only for its reachability.
    #[test]
    fn external_data_stays_ordinary_and_its_cut_off_container_thaws() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        let mut buf = [0.0f64; 2];
        // SAFETY: fresh objects of this heap; `buf` outlives the heap's use
        // of it (no release callback; nothing collects).
        unsafe {
            let ext = c.alloc_extdata(REALSXP, buf.as_mut_ptr() as *mut u8, 2, 0, None).unwrap();
            let mid = c.alloc_node(LISTSXP, ext, nil, nil).unwrap();
            let container = c.alloc_node(LISTSXP, mid, nil, nil).unwrap();
            let other = c.alloc_vector(INTSXP, 1).unwrap();
            let rest = c.alloc_node(LISTSXP, other, nil, nil).unwrap();
            let root = c.alloc_node(LISTSXP, container, rest, nil).unwrap();
            let mut roots = WithFreeze { all: vec![root], freeze: root };
            c.freeze(&mut roots, |x| x == mid);
            assert!(!c.is_frozen(ext), "external data is never frozen");
            assert!(c.is_frozen(container) && (*c.remembered.0.get()).contains(&container));
            cut_car(root, nil);
            c.frozen_pass(&mut roots);
            assert!(!c.is_frozen(container) && !(*c.remembered.0.get()).contains(&container));
            assert!(c.is_frozen(other));
            c.check_frozen();
        }
    }

    /// A weak reference's key at the freeze is never frozen, so its death
    /// stays observable; the frozen objects on the path to it are logged,
    /// and its reachability through them is the key's, as in GNU R.
    #[test]
    fn a_weak_key_stays_ordinary_and_its_referrers_are_logged() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap; nothing collects.
        unsafe {
            let key = c.alloc_node(ENVSXP, nil, nil, nil).unwrap();
            let w = c.alloc_vector(WEAKREFSXP, 4).unwrap();
            w.set_elt(0, key);
            w.set_elt(1, nil);
            w.set_elt(2, nil);
            c.register_weak_ref(w);
            let mid = c.alloc_node(LISTSXP, key, nil, nil).unwrap();
            let top = c.alloc_node(LISTSXP, mid, nil, nil).unwrap();
            let other = c.alloc_vector(INTSXP, 1).unwrap();
            let rest = c.alloc_node(LISTSXP, other, nil, nil).unwrap();
            let root = c.alloc_node(LISTSXP, top, rest, nil).unwrap();
            c.freeze(&mut One(root), |_| false);
            assert!(!c.is_frozen(key) && key.flags() & flags::IMMORTAL == 0, "the key is ordinary");
            assert!(c.is_frozen(mid) && c.is_frozen(top) && c.is_frozen(other));
            assert!((*c.remembered.0.get()).contains(&mid), "the key's frozen referrer is logged");
            c.check_frozen();
        }
    }

    /// A store into a frozen object over an ordinary value, and a store into
    /// an ordinary object over a frozen value, note nothing: neither removes
    /// an edge of the frozen graph. A frozen value overwritten in a frozen
    /// object does (the pass's bar, table (b)).
    #[test]
    fn only_a_frozen_value_overwritten_in_a_frozen_object_is_dirty() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap; nothing collects.
        unsafe {
            let leaf = c.alloc_vector(INTSXP, 1).unwrap();
            let cell = c.alloc_node(LISTSXP, nil, nil, nil).unwrap();
            let head = c.alloc_node(LISTSXP, leaf, cell, nil).unwrap();
            c.freeze(&mut One(head), |_| false);
            assert_eq!(c.remembered.1.get(), 0);
            let young = c.alloc_vector(INTSXP, 1).unwrap();
            cell.store(cell.as_ptr().add(crate::layout::node::OFF_CAR) as *mut Sexp, young);
            assert_eq!(c.remembered.1.get() & Remembered::DIRTY, 0, "over nil (not frozen): no note");
            let other = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
            other.store(other.as_ptr().add(crate::layout::node::OFF_CAR) as *mut Sexp, nil);
            assert_eq!(c.remembered.1.get() & Remembered::DIRTY, 0, "in an ordinary object: no note");
            head.store(head.as_ptr().add(crate::layout::node::OFF_CAR) as *mut Sexp, young);
            assert_ne!(c.remembered.1.get() & Remembered::DIRTY, 0, "a frozen value overwritten in a frozen object");
        }
    }

    /// I2 catches an edge cut without a note (a write that bypasses the
    /// barrier, as a missing row of the bar's table (b) would): the cut-off
    /// frozen object is reported unreachable.
    #[test]
    #[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
    #[should_panic(expected = "is unreachable from the freeze roots")]
    fn the_check_reports_a_frozen_edge_cut_without_a_note() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            panic!("is unreachable from the freeze roots (a moving mode: the freeze is off)");
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap; nothing collects.
        unsafe {
            let leaf = c.alloc_vector(INTSXP, 1).unwrap();
            let head = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
            let mut roots = WithFreeze { all: vec![head], freeze: head };
            c.freeze(&mut roots, |_| false);
            c.check_frozen_reach(&mut roots);
            // the barrier bypassed: no note
            *(head.as_ptr().add(crate::layout::node::OFF_CAR) as *mut Sexp) = nil;
            c.check_frozen_reach(&mut roots);
        }
    }

    /// A RAWSXP marked `NO_FREEZE` (C1's translation-cache stub) stays
    /// ordinary, and its frozen holder is logged; replacing it is no dirty
    /// event (an ordinary value overwritten). Another RAWSXP is frozen.
    #[test]
    fn a_no_freeze_raw_vector_stays_ordinary_and_its_replacement_is_not_dirty() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap; nothing collects.
        unsafe {
            let stub = c.alloc_vector(RAWSXP, 16).unwrap();
            stub.set_extra(stub.extra() | crate::extra::vector::NO_FREEZE);
            let plain = c.alloc_vector(RAWSXP, 16).unwrap();
            let holder = c.alloc_node(LISTSXP, stub, nil, nil).unwrap();
            let head = c.alloc_node(LISTSXP, plain, holder, nil).unwrap();
            c.freeze(&mut One(head), |_| false);
            assert!(!c.is_frozen(stub) && stub.flags() & flags::IMMORTAL == 0, "the marked stub stays ordinary");
            assert!(c.is_frozen(plain), "an unmarked RAWSXP is frozen");
            assert!(c.is_frozen(holder) && (*c.remembered.0.get()).contains(&holder), "its holder is logged");
            let code = c.alloc_vector(VECSXP, 1).unwrap();
            holder.store(holder.as_ptr().add(crate::layout::node::OFF_CAR) as *mut Sexp, code);
            assert_eq!(c.remembered.1.get() & Remembered::DIRTY, 0, "the stub's replacement is not dirty");
            c.check_frozen();
        }
    }

    /// A frozen object made immortal for good (a symbol's PRINTNAME: Sol r1
    /// S1) is pinned: no pass thaws it, even cut off from the freeze roots.
    #[test]
    fn a_frozen_object_made_immortal_is_pinned() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap; nothing collects.
        unsafe {
            let leaf = c.alloc_vector(INTSXP, 1).unwrap();
            let head = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
            let mut roots = WithFreeze { all: vec![head], freeze: head };
            c.freeze(&mut roots, |_| false);
            assert_eq!(leaf.refcnt(), 1, "a frozen object keeps its count");
            c.make_immortal(leaf);
            assert!(!c.is_frozen(leaf) && leaf.flags() & flags::IMMORTAL != 0, "pinned");
            // pinned, it keeps its count, and the counts go on
            assert_eq!(leaf.refcnt(), 1, "a pinned object keeps its count");
            leaf.incref();
            assert_eq!(leaf.refcnt(), 2, "and is counted");
            leaf.decref();
            // a pinned object without a frozen child leaves no frozen edge
            // behind: no note (step 2; one with one is dirty, below)
            assert_eq!(c.remembered.1.get() & Remembered::DIRTY, 0, "pinning a leaf is not dirty");
            cut_car(head, nil);
            c.frozen_pass(&mut roots);
            assert!(leaf.flags() & flags::IMMORTAL != 0, "a pinned object is never thawed");
            c.check_frozen_reach(&mut roots);
        }
    }

    /// A thaw keeps the count the object had while frozen, which the counts
    /// kept moving (docs/ledger/g3/2026-12-03-h-frozen-counts.md): no
    /// saturation left behind.
    #[test]
    fn a_thawed_object_keeps_the_count_it_was_given_while_frozen() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap; nothing collects.
        unsafe {
            let leaf = c.alloc_vector(INTSXP, 1).unwrap();
            let head = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
            let mut roots = WithFreeze { all: vec![head], freeze: head };
            c.freeze(&mut roots, |_| false);
            assert!(c.is_frozen(leaf) && leaf.refcnt() == 1, "frozen, its count kept");
            // a second holder while frozen, then the frozen edge cut: 2, then 1
            let holder = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
            assert_eq!(leaf.refcnt(), 2);
            cut_car(head, nil);
            assert_eq!(leaf.refcnt(), 1, "the cut drops the frozen edge's count");
            c.frozen_pass(&mut roots);
            assert!(!c.is_frozen(leaf) && leaf.flags() & flags::IMMORTAL == 0, "thawed");
            assert_eq!(leaf.refcnt(), 1, "the thaw keeps the count: the holder's");
            holder.store(holder.as_ptr().add(crate::layout::node::OFF_CAR) as *mut Sexp, nil);
            assert_eq!(leaf.refcnt(), 0, "an ordinary object again, counted as one");
        }
    }

    /// Shortening a frozen vector notes dirty (Sol r1 S4); a pass given no
    /// freeze roots thaws nothing (Sol r1 S5).
    #[test]
    fn a_shortened_frozen_vector_is_dirty_and_a_pass_without_freeze_roots_thaws_nothing() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap; nothing collects.
        unsafe {
            let leaf = c.alloc_vector(INTSXP, 1).unwrap();
            let v = c.alloc_vector(VECSXP, 2).unwrap();
            v.set_elt(0, nil);
            v.set_elt(1, leaf);
            c.freeze(&mut One(v), |_| false);
            assert!(c.is_frozen(leaf));
            // (in place, through the heap: its cells change)
            c.recharge(v, |v| v.set_std_len(1));
            assert_ne!(c.remembered.1.get() & Remembered::DIRTY, 0, "a frozen vector shortened");
            c.frozen_pass(&mut One(v));
            assert!(c.is_frozen(v) && c.is_frozen(leaf), "no freeze roots: nothing thawed");
        }
    }

    /// The mover's OLD (`extra::MOVED`) is cleared when the heap stops
    /// moving (Sol r1 S3), and is not the freeze's FROZEN.
    #[test]
    #[cfg(not(miri))]
    fn stopping_the_mover_clears_its_old_bit() {
        let mut c = Core::new();
        // (as in `an_empty_eager_freeze_leaves_the_mover_free`)
        c.freeze_check = 0;
        let nil = c.nil();
        // SAFETY: fresh objects of this heap, rooted by `roots`.
        unsafe {
            c.set_gc_move(true);
            let head = c.alloc_node(LISTSXP, nil, nil, nil).unwrap();
            let mut roots = One(head);
            c.collect(&mut roots);
            let count = |c: &Core, bit: &dyn Fn(*mut u8) -> bool| {
                let mut n = 0usize;
                c.for_each_live_object(|p| n += bit(p) as usize);
                n
            };
            let old = |p: *mut u8| *(p.add(header::OFF_EXTRA) as *const u16) & crate::extra::MOVED != 0;
            let frozen = |p: *mut u8| *p.add(header::OFF_FLAGS) & flags::FROZEN != 0;
            assert!(count(&c, &old) > 0, "the moving collection marked its copies OLD");
            assert_eq!(count(&c, &frozen), 0, "OLD is not FROZEN");
            c.set_gc_move(false);
            assert_eq!(count(&c, &old), 0, "no object keeps the mover's OLD");
        }
    }

    /// A collection whose roots show no freeze roots consumes nothing: the
    /// dirty note survives it, and the next collection with freeze roots
    /// runs the pass (Sol r2 S5).
    #[test]
    fn a_pass_without_freeze_roots_leaves_the_dirty_note() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap; nothing collects.
        unsafe {
            let leaf = c.alloc_vector(INTSXP, 1).unwrap();
            let head = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
            let mut roots = WithFreeze { all: vec![head], freeze: head };
            c.freeze(&mut roots, |_| false);
            cut_car(head, nil);
            let passes = c.frozen_passes();
            c.frozen_pass(&mut One(head));
            assert_eq!(c.frozen_passes(), passes, "no freeze roots: no pass");
            assert_ne!(c.remembered.1.get() & Remembered::DIRTY, 0, "and the note survives");
            c.frozen_pass(&mut roots);
            assert_eq!(c.frozen_passes(), passes + 1);
            assert!(!c.is_frozen(leaf), "the cut-off object thawed at the next pass that could decide");
            c.check_frozen_reach(&mut roots);
        }
    }

    /// An object made immortal while it holds a frozen one is logged, so
    /// that once a pass thaws that child, ordinary marking still traces it
    /// through the holder (Sol r2 S8).
    #[test]
    fn a_new_immortal_holder_of_a_frozen_object_is_logged() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap; nothing collects.
        unsafe {
            let leaf = c.alloc_vector(INTSXP, 1).unwrap();
            let head = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
            let mut roots = WithFreeze { all: vec![head], freeze: head };
            c.freeze(&mut roots, |_| false);
            let holder = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
            c.make_immortal(holder);
            assert!((*c.remembered.0.get()).contains(&holder), "logged: it holds a frozen object");
            cut_car(head, nil);
            c.frozen_pass(&mut roots);
            assert!(!c.is_frozen(leaf), "the child thawed");
            assert!((*c.remembered.0.get()).contains(&holder), "and its immortal holder stays logged: a root");
        }
    }

    /// Pinning a frozen container (made immortal for good) takes it out of
    /// the frozen graph: a dirty note, and it is logged, so that a pass that
    /// thaws its child leaves the child traced through it (Sol r2 S8).
    #[test]
    fn pinning_a_frozen_container_is_dirty_and_logs_it() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap; nothing collects.
        unsafe {
            let leaf = c.alloc_vector(INTSXP, 1).unwrap();
            let container = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
            let head = c.alloc_node(LISTSXP, container, nil, nil).unwrap();
            let mut roots = WithFreeze { all: vec![head], freeze: head };
            c.freeze(&mut roots, |_| false);
            assert_eq!(c.remembered.1.get(), 0);
            c.make_immortal(container);
            assert!(!c.is_frozen(container), "pinned");
            assert_ne!(c.remembered.1.get() & Remembered::DIRTY, 0, "pinning is a dirty event");
            assert!((*c.remembered.0.get()).contains(&container), "and the pinned container is logged");
            c.frozen_pass(&mut roots);
            assert!(!c.is_frozen(leaf), "its child, no longer frozen-reachable, thawed");
            assert!(container.flags() & flags::IMMORTAL != 0, "the pinned container stays immortal");
            c.check_frozen_reach(&mut roots);
        }
    }

    /// A root set with a search path too (`trace_search_path`).
    struct WithPath {
        all: Vec<Sexp>,
        freeze: Sexp,
        path: Vec<Sexp>,
    }
    impl Trace for WithPath {
        fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
            for x in &mut self.all {
                v.edge(x);
            }
        }
        fn trace_freeze<V: Visitor + ?Sized>(&mut self, v: &mut V) -> bool {
            v.edge(&mut self.freeze);
            for x in &mut self.path {
                v.edge(x);
            }
            true
        }
        fn trace_search_path<V: Visitor + ?Sized>(&mut self, v: &mut V) -> bool {
            for x in &mut self.path {
                v.edge(x);
            }
            true
        }
    }

    /// With no snapshot known (the freeze's roots showed no search path), a
    /// path write alone is a loss: the next pass whose roots show the search
    /// path runs (Sol r4 S13: the comparison, not the cut's own note).
    #[test]
    fn an_unknown_snapshot_makes_a_path_write_alone_run_the_pass() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap; nothing collects.
        unsafe {
            let env = c.alloc_node(ENVSXP, nil, nil, nil).unwrap();
            let head = c.alloc_node(LISTSXP, nil, nil, nil).unwrap();
            c.freeze(&mut WithFreeze { all: vec![head, env], freeze: head }, |_| false);
            assert!(c.path_snapshot.is_none());
            let mut roots = WithPath { all: vec![head, env], freeze: head, path: vec![] };
            c.remembered.note(Remembered::PATH_WRITTEN);
            assert_eq!(c.remembered.1.get() & Remembered::DIRTY, 0, "a path write only");
            let passes = c.frozen_passes();
            c.frozen_pass(&mut roots);
            assert_eq!(c.frozen_passes(), passes + 1, "an unknown snapshot: the write counts as a loss");
            assert!(c.path_snapshot.is_some(), "and the snapshot is known from then on");
            // known now: a path write that loses nothing runs no pass
            c.remembered.note(Remembered::PATH_WRITTEN);
            c.frozen_pass(&mut roots);
            assert_eq!(c.frozen_passes(), passes + 1);
        }
    }

    /// A path write with roots that show no search path defers the pass,
    /// and the check does not count the deferred cut as missing (Sol r3
    /// S10); with no snapshot known, the next path write is a loss, so the
    /// pass runs (Sol r3 S11).
    #[test]
    fn a_deferred_pass_is_not_a_check_failure_and_an_unknown_snapshot_counts_a_path_write() {
        let mut c = freeze_core();
        if !c.freeze_enabled() {
            return;
        }
        let nil = c.nil();
        // SAFETY: fresh objects of this heap; nothing collects.
        unsafe {
            let leaf = c.alloc_vector(INTSXP, 1).unwrap();
            let head = c.alloc_node(LISTSXP, leaf, nil, nil).unwrap();
            // freeze roots, no search path: the snapshot is unknown
            let mut roots = WithFreeze { all: vec![head], freeze: head };
            c.freeze(&mut roots, |_| false);
            assert!(c.path_snapshot.is_none(), "no search path: no snapshot");
            c.remembered.note(Remembered::PATH_WRITTEN);
            cut_car(head, nil);
            c.frozen_pass(&mut roots);
            assert!(c.is_frozen(leaf), "deferred: the roots cannot compare the search path");
            c.check_frozen_reach(&mut roots);
            assert_ne!(c.remembered.1.get() & Remembered::DIRTY, 0, "the notes wait");
        }
    }

    /// The late freeze's tests (`Core::freeze_late`).
    mod late;
}
