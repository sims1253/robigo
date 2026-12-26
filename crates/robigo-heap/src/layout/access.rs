//! Where each field of an object lives: `Sexp`'s accessors for the
//! header, vector, node, symbol, promise and CHARSXP words, over
//! [`super::defs`]' offsets. With the definitions, the one place that knows
//! the layout: a layout variant (D8's vector header, D13's node sizes)
//! changes these two files and the allocator's size classes.
use super::*;
use crate::Sexp;
use crate::types::*;

/// Sortedness metadata recorded on a standard atomic vector by
/// `.Internal(wrap_meta)`.
///
/// Maps 1-to-1 with GNU R 4.6.2's `Rinternals.h` enum (`KNOWN_UNSORTED = 0`,
/// `SORTED_INCR = 1`, `SORTED_INCR_NA_1ST = 2`, `SORTED_DECR = -1`,
/// `SORTED_DECR_NA_1ST = -2`; `UNKNOWN_SORTEDNESS = INT_MIN` is represented
/// as `None`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sortedness {
    KnownUnsorted,
    SortedIncr,
    SortedIncrNa1st,
    SortedDecr,
    SortedDecrNa1st,
}

impl Sortedness {
    /// 3-bit header code stored in `extra::vector::SORTED_MASK` (0 = unknown).
    #[inline(always)]
    pub const fn code(self) -> u16 {
        match self {
            Self::KnownUnsorted => 1,
            Self::SortedIncr => 2,
            Self::SortedIncrNa1st => 3,
            Self::SortedDecr => 4,
            Self::SortedDecrNa1st => 5,
        }
    }

    /// Decode the 3-bit header code from `extra::vector::SORTED_MASK`.
    #[inline(always)]
    pub const fn from_code(code: u16) -> Option<Self> {
        Some(match code {
            1 => Self::KnownUnsorted,
            2 => Self::SortedIncr,
            3 => Self::SortedIncrNa1st,
            4 => Self::SortedDecr,
            5 => Self::SortedDecrNa1st,
            _ => return None,
        })
    }

    /// Convert to GNU R 4.6.2's `Rinternals.h` `SORTED_*` constant.
    #[inline(always)]
    pub const fn to_gnur(self) -> i32 {
        match self {
            Self::KnownUnsorted => 0,
            Self::SortedIncr => 1,
            Self::SortedIncrNa1st => 2,
            Self::SortedDecr => -1,
            Self::SortedDecrNa1st => -2,
        }
    }

    /// Convert from GNU R 4.6.2's `Rinternals.h` `SORTED_*` constant (`None`
    /// for `UNKNOWN_SORTEDNESS` / any out-of-range value).
    #[inline(always)]
    pub const fn from_gnur(v: i32) -> Option<Self> {
        Some(match v {
            0 => Self::KnownUnsorted,
            1 => Self::SortedIncr,
            2 => Self::SortedIncrNa1st,
            -1 => Self::SortedDecr,
            -2 => Self::SortedDecrNa1st,
            _ => return None,
        })
    }
}

impl Sexp {
    // -- header
    /// # Safety
    /// `self` must be live.
    #[inline(always)]
    pub unsafe fn typ(self) -> u8 {
        // SAFETY: the first byte of every live object's header.
        unsafe { *self.0.add(header::OFF_TYPE) }
    }
    /// # Safety
    /// `self` must be live, and its allocation and contents must be valid
    /// for `t`: the collector and every accessor read the body by type. So
    /// a change stays within one body shape (LISTSXP to LANGSXP, one atomic
    /// vector type to another of the same element size or a smaller one). A
    /// vector made a node would have its length traced as a car; a CHARSXP
    /// made anything else would leave the cache containing it.
    #[inline(always)]
    pub unsafe fn set_typ(self, t: u8) {
        // SAFETY: the first header byte of a live object.
        unsafe {
            debug_assert!(
                self.retype_keeps_body(t),
                "robigo: SET_TYPEOF from {} to {t} outside one body shape",
                self.typ()
            );
            *self.0.add(header::OFF_TYPE) = t
        }
    }
    /// [`Sexp::set_typ`]'s contract, for its debug assertion: a standard
    /// vector becomes a vector type of the same element size or a smaller
    /// one, and neither is a CHARSXP; a node (or an ALTREP instance, a node
    /// whatever its type) becomes a node type of the same size, or a vector
    /// type when it has a full node's words (an ALTREP instance in the
    /// making: data1, data2, class and the 4th word).
    ///
    /// # Safety
    /// `self` must be live.
    unsafe fn retype_keeps_body(self, t: u8) -> bool {
        // SAFETY: the caller's contract: a live header.
        let (old, altrep) = unsafe { (self.typ(), self.has_flag(flags::ALTREP)) };
        if t == old {
            true
        } else if crate::is_vector_type(old) && !altrep {
            crate::is_vector_type(t) && old != CHARSXP && t != CHARSXP && elt_size(t) <= elt_size(old)
        } else if crate::is_vector_type(t) {
            node::size(old) == node::SIZE
        } else {
            node::same_body(old, t)
        }
    }
    /// # Safety
    /// `self` must be live.
    #[inline(always)]
    pub unsafe fn flags(self) -> u8 {
        // SAFETY: the flags byte of a live object.
        unsafe { *self.0.add(header::OFF_FLAGS) }
    }
    /// # Safety
    /// `self` must be live, and the new flags must describe its body:
    /// ALTREP, EXTDATA and SLOTS change how it is read, by accessors and by
    /// the collector. IMMORTAL, BARRIER and FROZEN are the heap's and must
    /// not change: IMMORTAL goes through [`Core::make_immortal`], which also
    /// counts it for the sweep, BARRIER is the store barrier's state
    /// (clearing it on an immortal object skips the remembered set, and
    /// what is stored into it next is not kept alive), and FROZEN is the
    /// freeze's (`gc/freeze.rs`: only its walks set it, on this heap's own
    /// objects). Debug builds check all three.
    #[inline(always)]
    pub unsafe fn set_flags(self, f: u8) {
        // SAFETY: the flags byte of a live object.
        unsafe {
            debug_assert_eq!(
                (self.flags() ^ f) & (flags::IMMORTAL | flags::BARRIER | flags::FROZEN),
                0,
                "robigo: set_flags changes IMMORTAL, BARRIER or FROZEN (the heap's bits)"
            );
            self.set_flags_raw(f)
        }
    }
    /// # Safety
    /// As for [`Sexp::set_flags`], and the heap's bookkeeping follows the
    /// change (the immortal count, the remembered set).
    #[inline(always)]
    pub(crate) unsafe fn set_flags_raw(self, f: u8) {
        // SAFETY: the flags byte of a live object.
        unsafe { *self.0.add(header::OFF_FLAGS) = f }
    }
    /// # Safety
    /// As for [`Sexp::set_flags_raw`].
    #[inline(always)]
    pub(crate) unsafe fn set_flag_raw(self, f: u8, on: bool) {
        // SAFETY: the caller's contract.
        unsafe {
            let v = self.flags();
            self.set_flags_raw(if on { v | f } else { v & !f });
        }
    }
    /// # Safety
    /// `self` must be live.
    #[inline(always)]
    pub unsafe fn has_flag(self, f: u8) -> bool {
        // SAFETY: `self` is live, all `flags` needs.
        unsafe { self.flags() & f != 0 }
    }
    /// # Safety
    /// As for [`Sexp::set_flags`].
    #[inline(always)]
    pub unsafe fn set_flag(self, f: u8, on: bool) {
        // SAFETY: `self` is live, and the caller vouches for the new flags.
        unsafe {
            let v = self.flags();
            self.set_flags(if on { v | f } else { v & !f });
        }
    }
    /// # Safety
    /// `self` must be live.
    #[inline(always)]
    pub unsafe fn is_object(self) -> bool {
        // SAFETY: `self` is live, all `has_flag` needs.
        unsafe { self.has_flag(flags::OBJECT) }
    }
    /// # Safety
    /// `self` must be live.
    #[inline(always)]
    pub unsafe fn set_object(self, on: bool) {
        // SAFETY: `self` is live, and OBJECT does not change how it is read.
        unsafe { self.set_flag(flags::OBJECT, on) }
    }
    /// # Safety
    /// `self` must be live.
    #[inline(always)]
    pub unsafe fn tracks_refs(self) -> bool {
        // SAFETY: `self` is live, all these header reads need.
        unsafe { self.typ() == CLOSXP || !self.has_flag(flags::NO_TRACKREFS) }
    }
    /// # Safety
    /// `self` must be live.
    #[inline(always)]
    pub unsafe fn gp(self) -> u16 {
        // SAFETY: the gp word of a live, aligned object.
        unsafe { *(self.0.add(header::OFF_GP) as *const u16) }
    }
    /// # Safety
    /// `self` must be live. On a CHARSXP the bits are part of the cache's
    /// bookkeeping: CACHED must stay true of the object (every cached
    /// CHARSXP is in the table, and the prune counts on it), and the encoding
    /// bits must stay the ones it was interned under.
    #[inline(always)]
    pub unsafe fn set_gp(self, v: u16) {
        // SAFETY: the gp word of a live, aligned object.
        unsafe { *(self.0.add(header::OFF_GP) as *mut u16) = v }
    }
    /// # Safety
    /// `self` must be live, and an object of the calling thread's heap (its
    /// owning thread writes its count) or one of the process's shared
    /// objects (whose count, the maximum, no one writes).
    #[inline(always)]
    pub unsafe fn refcnt(self) -> u16 {
        // SAFETY: the count word of a live, aligned object.
        unsafe { *(self.0.add(header::OFF_REFCNT) as *const u16) }
    }
    /// Overwrite the count.
    ///
    /// The heap's own: outside it, [`Sexp::incref`], [`Sexp::decref`] and
    /// [`Sexp::mark_not_mutable`] write counts, and never a count at the
    /// maximum, which the process's shared objects hold.
    ///
    /// # Safety
    /// `self` must be live, and an object of the calling thread's heap, or
    /// one of the process's shared objects (`shared.rs`, `arena.rs`) before
    /// it is published: once published, no one writes its header. Too low a
    /// count is
    /// a logic error with teeth: code that trusts `MAYBE_SHARED` then
    /// modifies a shared object in place.
    #[inline(always)]
    pub(crate) unsafe fn set_refcnt(self, v: u16) {
        // SAFETY: the count word of a live, aligned object.
        unsafe { *(self.0.add(header::OFF_REFCNT) as *mut u16) = v }
    }
    /// # Safety
    /// `self` must be live.
    #[inline(always)]
    pub unsafe fn extra(self) -> u16 {
        // SAFETY: the `extra` word of a live, aligned object.
        unsafe { *(self.0.add(header::OFF_EXTRA) as *const u16) }
    }
    /// # Safety
    /// `self` must be live, and `v` must keep two kinds of bit as they are:
    /// [`extra::SEEN_BY_C`], which is sticky once set (a moving collection
    /// must never move what C may hold: [`Sexp::mark_seen_by_c`] sets it);
    /// and a promise's `PROMISE_TAG`, which says whether the collector reads
    /// PRVALUE as an object ([`Sexp::set_promise_unboxed`] and
    /// [`Sexp::set_promise_value`] change it with PRVALUE). Debug builds
    /// check both.
    #[inline(always)]
    pub unsafe fn set_extra(self, v: u16) {
        // SAFETY: the `extra` word of a live, aligned object.
        unsafe {
            let old = self.extra();
            debug_assert!(
                old & extra::SEEN_BY_C == 0 || v & extra::SEEN_BY_C != 0,
                "robigo: set_extra clears SEEN_BY_C (sticky)"
            );
            debug_assert!(
                self.typ() != PROMSXP || (old ^ v) & extra::promise::TAG_MASK == 0,
                "robigo: set_extra changes a promise's tag (set_promise_unboxed, set_promise_value)"
            );
            self.set_extra_raw(v)
        }
    }
    /// [`Sexp::set_extra`] for the bits the heap keeps in step with PRVALUE.
    ///
    /// # Safety
    /// `self` must be live; a promise's PRVALUE matches the tag written.
    #[inline(always)]
    pub(crate) unsafe fn set_extra_raw(self, v: u16) {
        // SAFETY: the `extra` word of a live, aligned object.
        unsafe { *(self.0.add(header::OFF_EXTRA) as *mut u16) = v }
    }
    /// # Safety
    /// `self` must be live.
    #[inline(always)]
    pub unsafe fn rdebug(self) -> bool {
        // SAFETY: live.
        unsafe {
            let t = self.typ();
            matches!(t, CLOSXP | ENVSXP | BUILTINSXP | SPECIALSXP) && self.extra() & extra::closure::DEBUG != 0
        }
    }
    /// # Safety
    /// `self` must be live.
    #[inline(always)]
    pub unsafe fn set_rdebug(self, on: bool) -> bool {
        // SAFETY: live.
        unsafe {
            if matches!(self.typ(), CLOSXP | ENVSXP | BUILTINSXP | SPECIALSXP) {
                let x = self.extra();
                self.set_extra(if on { x | extra::closure::DEBUG } else { x & !extra::closure::DEBUG });
                true
            } else {
                false
            }
        }
    }
    /// # Safety
    /// `self` must be live.
    #[inline(always)]
    pub unsafe fn rstep(self) -> bool {
        // SAFETY: live.
        unsafe { matches!(self.typ(), CLOSXP | BUILTINSXP | SPECIALSXP) && self.extra() & extra::closure::STEP != 0 }
    }
    /// # Safety
    /// `self` must be live.
    #[inline(always)]
    pub unsafe fn set_rstep(self, on: bool) -> bool {
        // SAFETY: live.
        unsafe {
            if matches!(self.typ(), CLOSXP | BUILTINSXP | SPECIALSXP) {
                let x = self.extra();
                self.set_extra(if on { x | extra::closure::STEP } else { x & !extra::closure::STEP });
                true
            } else {
                false
            }
        }
    }
    /// # Safety
    /// `self` must be live.
    #[inline(always)]
    pub unsafe fn rtrace(self) -> bool {
        // SAFETY: live.
        unsafe {
            let bit = if self.typ() == SYMSXP { extra::sym::TRACE } else { extra::vector::TRACE };
            self.extra() & bit != 0
        }
    }
    /// GNU R's `SET_RTRACE(x, v)`. Returns whether the bit was written.
    ///
    /// Process-shared symbols (`SYMSXP`) are immutable after publication (H5)
    /// and never duplicated, so `set_rtrace` refuses to mutate their header
    /// and returns `false`.
    ///
    /// When turning tracing on, also marks [`extra::SEEN_BY_C`] so a moving GC
    /// (`ROBIGO_GC_MOVE=1`) never relocates an object whose address was exposed
    /// by `tracemem()` / `retracemem()` / `memtrace_report()`.
    ///
    /// # Safety
    /// `self` must be live.
    #[inline(always)]
    pub unsafe fn set_rtrace(self, on: bool) -> bool {
        // SAFETY: live.
        unsafe {
            if self.typ() == SYMSXP {
                return false;
            }
            let x = self.extra();
            let v = if on { x | extra::vector::TRACE | extra::SEEN_BY_C } else { x & !extra::vector::TRACE };
            self.set_extra(v);
            true
        }
    }
    /// GNU R's `PROMISE_TAG` of a promise (`IMMEDIATE_PROMISE_VALUES`,
    /// `Defn.h:34-39, 1268-1275`): 0, or the type (REALSXP, INTSXP, LGLSXP)
    /// of the unboxed value whose raw bits PRVALUE (`promise::OFF_VALUE`) holds. A tagged
    /// promise is evaluated, and the collector does not trace it
    /// ([`Sexp::trace_fields`]).
    ///
    /// # Safety
    /// `self` must be a live PROMSXP.
    #[inline(always)]
    pub unsafe fn promise_tag(self) -> u8 {
        // SAFETY: the caller's contract.
        unsafe { ((self.extra() & extra::promise::TAG_MASK) >> extra::promise::TAG_SHIFT) as u8 }
    }
    /// Set `PROMISE_TAG`. The caller writes PRVALUE to match in the same
    /// interval: raw bits for a tag, an object (its count dropped from the
    /// raw bits it replaces: none) for 0.
    ///
    /// # Safety
    /// `self` must be a live PROMSXP; `t` is 0, REALSXP, INTSXP or LGLSXP;
    /// when the tag goes from 0 to a type, PRVALUE holds no object whose count
    /// is still needed (the caller dropped it).
    #[inline(always)]
    pub(crate) unsafe fn set_promise_tag(self, t: u8) {
        debug_assert!(matches!(t, 0 | REALSXP | INTSXP | LGLSXP));
        // SAFETY: the caller's contract.
        unsafe {
            let e = self.extra() & !extra::promise::TAG_MASK;
            self.set_extra_raw(e | ((t as u16) << extra::promise::TAG_SHIFT));
        }
    }
    /// Make PRVALUE the unboxed value `bits` of type `t` (REALSXP, INTSXP
    /// or LGLSXP): the tag and the bits in one step, so that the collector
    /// never sees a tag that disagrees with PRVALUE. GNU R's
    /// `SET_BNDCELL_DVAL`/`IVAL`/`LVAL` on a promise, with its tag.
    ///
    /// # Safety
    /// `self` must be a live PROMSXP whose PRVALUE holds no object whose
    /// count is still needed (an unboxed value, R_UnboundValue, or an
    /// object whose count the caller dropped); `t` is one of the three.
    // R: Defn.h:SET_BNDCELL_DVAL, SET_BNDCELL_IVAL, SET_BNDCELL_LVAL
    #[inline(always)]
    pub unsafe fn set_promise_unboxed(self, t: u8, bits: u64) {
        debug_assert!(matches!(t, REALSXP | INTSXP | LGLSXP));
        // SAFETY: the caller's contract.
        unsafe {
            // a boxed value replaced in a frozen promise leaves the frozen
            // graph (Sol r1 S4): PRVALUE untagged is an object or unbound
            if self.flags() & flags::FROZEN != 0 && self.promise_tag() == 0 {
                crate::gc::note_overwritten(self.sexp_at(promise::OFF_VALUE));
            }
            self.set_promise_bits(bits);
            self.set_promise_tag(t);
        }
    }
    /// # Safety
    /// `self` must be a live PROMSXP.
    #[inline(always)]
    pub unsafe fn promise_bits(self) -> u64 {
        // SAFETY: PRVALUE is a node word.
        unsafe { *self.word(promise::OFF_VALUE) }
    }
    /// Make PRVALUE (`promise::OFF_VALUE`) the object `v` (or R_UnboundValue), whatever it
    /// held: GNU R's `SET_PRVALUE` on a promise, with `CLEAR_BNDCELL_TAG`
    /// first when the value was unboxed (`PROMISE_TAG`). Raw bits are no
    /// object, so no count is dropped for them (and they are never read as
    /// a pointer); an object it held loses its count as any store's does.
    /// `v` is counted and the store takes the barrier.
    ///
    /// # Safety
    /// `self` must be a live PROMSXP and `v` a live object of its heap.
    // R: memory.c:SET_PRVALUE, Defn.h:CLEAR_BNDCELL_TAG
    #[inline]
    pub unsafe fn set_promise_value(self, v: Sexp) {
        // SAFETY: the caller's contract; PRVALUE is a node field.
        unsafe {
            if self.promise_tag() != 0 {
                self.set_promise_tag(0);
                // a null word: the store below drops no count for it
                self.set_sexp_at(promise::OFF_VALUE, Sexp::NULL);
            }
            self.store(self.field(promise::OFF_VALUE), v);
        }
    }
    /// Write raw bits into PRVALUE (`promise::OFF_VALUE`), touching no count: the store of
    /// GNU R's `SET_BNDCELL_DVAL`/`IVAL`/`LVAL` on a promise.
    ///
    /// # Safety
    /// `self` must be a live PROMSXP whose tag is (or is being set to) a
    /// type, and whose PRVALUE held no counted object (or the caller dropped it).
    #[inline(always)]
    pub(crate) unsafe fn set_promise_bits(self, bits: u64) {
        // SAFETY: the caller's contract.
        unsafe { *self.word(promise::OFF_VALUE) = bits }
    }
    /// Mark the object as handed to C ([`extra::SEEN_BY_C`]): from now on a
    /// moving collection leaves it where it is.
    ///
    /// # Safety
    /// `self` must be live.
    #[inline(always)]
    pub unsafe fn mark_seen_by_c(self) {
        // SAFETY: the caller's contract. An immortal object never moves, so
        // it needs no mark, and is not written (H5: shared objects are
        // immutable); a frozen one is the isolate's own, and may become
        // ordinary later (a thaw), when it must not move under C.
        unsafe {
            if self.flags() & (flags::IMMORTAL | flags::FROZEN) != flags::IMMORTAL {
                self.set_extra(self.extra() | extra::SEEN_BY_C)
            }
        }
    }
    /// # Safety
    /// `self` must be live.
    #[inline(always)]
    pub unsafe fn seen_by_c(self) -> bool {
        // SAFETY: the caller's contract.
        unsafe { self.extra() & extra::SEEN_BY_C != 0 }
    }
    /// # Safety
    /// `self` must be live. On a CHARSXP the result is the hash, not an
    /// object, and must not be dereferenced or stored as one.
    #[inline(always)]
    pub unsafe fn attrib_raw(self) -> Sexp {
        // SAFETY: ATTRIB is part of every object's header.
        unsafe { self.sexp_at(header::OFF_ATTRIB) }
    }
    /// Store the attribute pairlist, with no reference count and no barrier.
    ///
    /// # Safety
    /// `self` must be live and not a CHARSXP: this would overwrite its hash,
    /// and the cache could no longer find it or place it when it grows. `v`
    /// must be live (a pairlist or R_NilValue): every collection traces
    /// it. On an immortal `self` the store also needs the barrier
    /// ([`Sexp::store`]), or nothing keeps `v` alive.
    #[inline(always)]
    pub(crate) unsafe fn set_attrib_raw(self, v: Sexp) {
        // SAFETY: ATTRIB is part of every object's header; what `v` must
        // be is the caller's contract.
        unsafe { self.set_sexp_at(header::OFF_ATTRIB, v) }
    }
    /// # Safety
    /// `self` must be live.
    #[inline(always)]
    pub unsafe fn is_altrep(self) -> bool {
        // SAFETY: `self` is live, all `has_flag` needs.
        unsafe { self.has_flag(flags::ALTREP) }
    }

    /// Whether `self` is an ALTREP vector owned by robigo's runtime
    /// (`extra::vector::OWN_ALTREP`: TAG is robigo's RAWSXP class object, not a
    /// package C method table). Does not imply compact-sequence storage (`#1273`).
    ///
    /// # Safety
    /// `self` must be a live vector.
    #[inline(always)]
    pub unsafe fn is_own_altrep(self) -> bool {
        // SAFETY: `self` is a live vector; `flags` and `extra` are header fields.
        unsafe { self.is_altrep() && (self.extra() & extra::vector::OWN_ALTREP) != 0 }
    }

    /// # Safety
    /// `self` must be a live vector.
    #[inline(always)]
    pub unsafe fn altrep_storage(self) -> super::AltrepStorage {
        // SAFETY: `self` is a live vector; `flags` and `extra` are header fields.
        unsafe { super::AltrepStorage::decode(self.is_altrep(), self.extra()) }
    }

    /// # Safety
    /// `self` must be a live vector.
    #[inline(always)]
    pub unsafe fn is_compact_seq(self) -> bool {
        // SAFETY: `self` is a live vector; `flags` and `extra` are header fields.
        // `ALTREP_STORAGE_COMPACT_SEQ` is a single bit disjoint from every other
        // emitted `AltrepStorage` value (checked by const asserts in `defs.rs`).
        unsafe { self.is_altrep() && (self.extra() & extra::vector::ALTREP_STORAGE_COMPACT_SEQ) != 0 }
    }

    /// Set the 2-bit ALTREP storage representation discriminator in `extra`
    /// while preserving all other header bits.
    ///
    /// Nonzero storage discriminators (`CompactSeq`, `DeferredString`) require
    /// both `flags::ALTREP` and `extra::vector::OWN_ALTREP` to already be set
    /// on `self`. Zero-storage kinds (`Contiguous`, `PackageAltrep`) share bit
    /// pattern `0`: on an ALTREP vector this reads back as `PackageAltrep`
    /// (clearing `flags::ALTREP` is separate), and on a non-ALTREP vector as
    /// `Contiguous`.
    ///
    /// # Safety
    /// `self` must be a live vector, and if `storage.extra_bits() != 0`, both
    /// `flags::ALTREP` and `extra::vector::OWN_ALTREP` must be set on `self`.
    #[inline(always)]
    pub unsafe fn set_altrep_storage(self, storage: super::AltrepStorage) {
        // SAFETY: `self` is a live vector; `extra::vector::ALTREP_STORAGE_MASK`
        // is disjoint from `SEEN_BY_C` and promise tags.
        unsafe {
            debug_assert!(
                storage.extra_bits() == 0 || self.is_altrep(),
                "robigo: storage bits on a vector without the ALTREP flag"
            );
            debug_assert!(
                storage.extra_bits() == 0 || self.is_own_altrep(),
                "robigo: own-storage bits on a vector that is not an own-class ALTREP"
            );
            let cur = self.extra() & !extra::vector::ALTREP_STORAGE_MASK;
            self.set_extra(cur | storage.extra_bits());
        }
    }

    /// Whether `self` is an ALTREP vector that requires rooted `&mut Cx`
    /// access (package ALTREP or unexpanded `DeferredString`). Compact
    /// sequences and materialized `DeferredString`s (`ALTREP_EXPANDED`) are
    /// readable directly under `&Cx`.
    ///
    /// # Safety
    /// `self` must be a live object.
    #[inline(always)]
    pub unsafe fn needs_rooted_altrep(self) -> bool {
        // SAFETY: `flags` and `extra` are header fields on every live object.
        unsafe {
            self.is_altrep()
                && (self.extra() & (extra::vector::ALTREP_STORAGE_COMPACT_SEQ | extra::vector::ALTREP_EXPANDED)) == 0
        }
    }

    /// Whether `self` is a materialized `DeferredString` whose `cdr()` holds
    /// the complete standard `STRSXP`.
    ///
    /// # Safety
    /// `self` must be a live object.
    #[inline(always)]
    pub unsafe fn is_expanded_deferred_string(self) -> bool {
        // SAFETY: `flags` and `extra` are header fields on every live object.
        unsafe { self.is_altrep() && (self.extra() & extra::vector::ALTREP_EXPANDED) != 0 }
    }

    /// Mark a materialized `DeferredString` ALTREP once its `cdr()` holds the
    /// complete standard `STRSXP`.
    ///
    /// # Safety
    /// `self` must be a live `DeferredString` ALTREP whose `cdr()` is already
    /// populated with its standard `STRSXP` expansion.
    #[inline(always)]
    pub unsafe fn mark_altrep_expanded(self) {
        // SAFETY: live ALTREP vector; `ALTREP_EXPANDED` is disjoint from all
        // other `extra::vector` bits.
        unsafe { self.set_extra(self.extra() | extra::vector::ALTREP_EXPANDED) }
    }

    /// Whether `self` is a non-ALTREP atomic vector whose `extra` bits 9..=12
    /// store `wrap_meta` sortedness/`NO_NA` metadata (disjoint from the
    /// type-specific meanings of those bits on `ENVSXP`/`SYMSXP`/`PROMSXP`).
    ///
    /// # Safety
    /// `self` must be a live object.
    #[inline(always)]
    unsafe fn may_carry_wrap_meta(self) -> bool {
        // SAFETY: `self` is a live object; `flags` and `typ` are header fields.
        unsafe { !self.is_altrep() && matches!(self.typ(), LGLSXP | INTSXP | REALSXP | STRSXP) }
    }

    /// Encoded sortedness metadata from `wrap_meta` on a standard atomic vector
    /// (`None` if unknown, ALTREP, or a non-atomic-vector type whose `extra`
    /// bits have type-specific meanings).
    ///
    /// # Safety
    /// `self` must be a live object.
    #[inline(always)]
    pub unsafe fn sorted_meta(self) -> Option<Sortedness> {
        // SAFETY: `self` is a live object; `typ`, `flags`, and `extra` are header fields.
        unsafe {
            if !self.may_carry_wrap_meta() {
                return None;
            }
            Sortedness::from_code((self.extra() & extra::vector::SORTED_MASK) >> extra::vector::SORTED_SHIFT)
        }
    }

    /// Whether `self` is a standard atomic vector marked `NO_NA` by `wrap_meta`
    /// (`false` for ALTREP or any non-atomic-vector type whose `extra` bit 12
    /// aliases type-specific flags such as `ENVSXP`/`SYMSXP`/`PROMSXP`).
    ///
    /// # Safety
    /// `self` must be a live object.
    #[inline(always)]
    pub unsafe fn no_na_meta(self) -> bool {
        // SAFETY: `self` is a live object; `typ`, `flags`, and `extra` are header fields.
        unsafe { self.may_carry_wrap_meta() && (self.extra() & extra::vector::NO_NA) != 0 }
    }

    /// Record `wrap_meta` sortedness and `no_na` metadata on a non-ALTREP,
    /// non-immortal, non-frozen standard atomic vector (`LGLSXP`, `INTSXP`,
    /// `REALSXP`, or `STRSXP`) of two elements or more.
    ///
    /// # Safety
    /// `self` must be a live standard vector.
    #[cold]
    #[inline(never)]
    pub unsafe fn set_sorted_meta(self, srt: Option<Sortedness>, no_na: bool) {
        // SAFETY: `self` is a live standard vector; `SORT_META_MASK` is disjoint
        // from all other `extra::vector` and `TYPE_BLIND` bits.
        unsafe {
            if !self.may_carry_wrap_meta() || (self.flags() & (flags::IMMORTAL | flags::FROZEN)) != 0 {
                return;
            }
            // (nothing to gain for one element, and the code that writes a
            // variable's scalar anew in place need not reset it)
            if self.std_len() < 2 {
                return;
            }
            let code = srt.map_or(0, Sortedness::code);
            let bits = (code << extra::vector::SORTED_SHIFT) | if no_na { extra::vector::NO_NA } else { 0 };
            let cur = self.extra() & !extra::vector::SORT_META_MASK;
            self.set_extra(cur | bits);
        }
    }

    /// Clear `wrap_meta` sortedness and `no_na` metadata before an in-place
    /// mutation of a standard vector.
    ///
    /// # Safety
    /// `self` must be a live vector.
    #[inline(always)]
    pub unsafe fn clear_sorted_meta(self) {
        // SAFETY: `self` is a live vector; clearing `SORT_META_MASK` leaves all
        // other header bits intact.
        unsafe {
            debug_assert!(crate::is_vector_type(self.typ()), "clear_sorted_meta called on non-vector");
            if (self.extra() & extra::vector::SORT_META_MASK) != 0 {
                self.clear_sorted_meta_slow();
            }
        }
    }

    #[cold]
    #[inline(never)]
    unsafe fn clear_sorted_meta_slow(self) {
        // SAFETY: caller upholds `self` is a live object.
        unsafe {
            if self.may_carry_wrap_meta() {
                self.set_extra(self.extra() & !extra::vector::SORT_META_MASK);
            }
        }
    }

    // -- vectors
    /// # Safety
    /// `self` must be a live vector or CHARSXP that is not ALTREP. On an
    /// ALTREP object the length word is `data1`, a pointer that reads as a nonsense
    /// length.
    #[inline(always)]
    pub unsafe fn std_len(self) -> isize {
        // SAFETY: the caller's contract puts a length at `vector::OFF_LEN`.
        unsafe { *(self.word(vector::OFF_LEN) as *const i64) as isize }
    }
    /// # Safety
    /// As for [`Sexp::std_len`], and `n` must not exceed the capacity of the
    /// payload: the collector and every reader trust it, and a STRSXP or
    /// VECSXP has its first `n` elements traced as objects.
    #[inline(always)]
    pub unsafe fn set_std_len(self, n: isize) {
        // SAFETY: the caller's contract puts a length at `vector::OFF_LEN`.
        unsafe {
            // a frozen vector shortened drops its tail from tracing: a
            // possible frozen edge gone (Sol r1 S4)
            if self.flags() & flags::FROZEN != 0 && n < self.std_len() {
                (*crate::heap::remembered_of(self.0)).note(crate::heap::Remembered::DIRTY);
            }
            *(self.word(vector::OFF_LEN) as *mut i64) = n as i64
        }
    }
    /// # Safety
    /// As for [`Sexp::std_len`]: the true length's word is `data2` or a node field otherwise.
    #[inline(always)]
    pub unsafe fn truelen(self) -> isize {
        // SAFETY: the caller's contract puts a true length at `vector::OFF_TRUELEN`.
        unsafe { *(self.word(vector::OFF_TRUELEN) as *const i64) as isize }
    }
    /// # Safety
    /// As for [`Sexp::std_len`].
    #[inline(always)]
    pub unsafe fn set_truelen(self, n: isize) {
        // SAFETY: the caller's contract puts a true length at `vector::OFF_TRUELEN`.
        unsafe { *(self.word(vector::OFF_TRUELEN) as *mut i64) = n as i64 }
    }
    /// # Safety
    /// As for [`Sexp::std_len`]: an ALTREP object's payload word is its class, and a
    /// node has no payload. The pointer stays valid while the object is
    /// live and until the next collection, which may move the object
    /// ([`Sexp`]'s address rule) unless it is immortal or handed to C; an
    /// EXTDATA pointer is as good as its owner's promise to
    /// [`Core::alloc_extdata`].
    #[inline(always)]
    pub unsafe fn std_data(self) -> *mut u8 {
        // SAFETY: the caller's contract makes this a standard vector, whose
        // payload starts at `data_off` or, for EXTDATA, is stored there.
        unsafe {
            if self.has_flag(flags::EXTDATA) {
                *(self.word(extdata::OFF_PTR) as *const *mut u8)
            } else {
                self.0.add(data_off(self.typ()))
            }
        }
    }

    /// The payload of a vector that keeps it inline: [`Sexp::std_data`]
    /// without the EXTDATA test, for an object whose maker is known (only
    /// [`Core::alloc_extdata`] makes EXTDATA vectors, for the C API).
    ///
    /// # Safety
    /// As for [`Sexp::std_data`], and `self` was not made by
    /// [`Core::alloc_extdata`].
    #[inline(always)]
    pub unsafe fn inline_data(self) -> *mut u8 {
        // SAFETY: the caller's contract: a standard vector with its payload
        // at `data_off`.
        unsafe {
            debug_assert!(!self.has_flag(flags::EXTDATA), "robigo: inline_data of an EXTDATA vector");
            self.0.add(data_off(self.typ()))
        }
    }

    // -- nodes
    /// # Safety
    /// `self` must be a live object with node fields: a node or an ALTREP
    /// object. Not a vector, where the car's word is the length. The car of
    /// an EXTPTRSXP or a primitive is not an object.
    #[inline(always)]
    pub unsafe fn car(self) -> Sexp {
        // A symbol's CAR is the arena's copy of its name, which no R value
        // may hold: its PRINTNAME is the isolate's (`Core::printname`), its
        // bytes `sym_name_bytes`.
        // SAFETY: the caller's contract (a live object).
        debug_assert!(!unsafe { self.is_symbol() }, "robigo: the CAR of a symbol (its PRINTNAME is the isolate's)");
        // SAFETY: the caller's contract puts a field at `node::OFF_CAR`.
        unsafe { self.sexp_at(node::OFF_CAR) }
    }
    /// # Safety
    /// As for [`Sexp::car`]: on a vector the cdr's word is the true length.
    #[inline(always)]
    pub unsafe fn cdr(self) -> Sexp {
        // SAFETY: the caller's contract puts a field at `node::OFF_CDR`.
        unsafe { self.sexp_at(node::OFF_CDR) }
    }
    /// # Safety
    /// As for [`Sexp::car`]: on a vector the tag's word is payload.
    #[inline(always)]
    pub unsafe fn tag(self) -> Sexp {
        // A symbol has no TAG: INTERNAL is per isolate (rtcore's `SymCell`).
        // SAFETY: the caller's contract (a live object).
        debug_assert!(!unsafe { self.is_symbol() }, "robigo: the TAG of a symbol");
        // SAFETY: the caller's contract puts a field at `node::OFF_TAG`.
        unsafe { self.sexp_at(node::OFF_TAG) }
    }
    /// Store the car, with no reference count and no barrier.
    ///
    /// # Safety
    /// As for [`Sexp::car`]. `v` must be live unless `self`'s car is not an
    /// object (EXTPTRSXP, BUILTINSXP, SPECIALSXP), and a live `v` needs the
    /// barrier ([`Sexp::store`]) if `self` is immortal, or nothing keeps it
    /// alive. Reference counts are the caller's to keep.
    #[inline(always)]
    pub(crate) unsafe fn set_car_raw(self, v: Sexp) {
        // SAFETY: the caller's contract puts a field at `node::OFF_CAR` and vouches for `v`.
        unsafe { self.set_sexp_at(node::OFF_CAR, v) }
    }
    /// Store the cdr, with no reference count and no barrier.
    ///
    /// # Safety
    /// As for [`Sexp::set_car_raw`], except that `v` must always be live.
    #[inline(always)]
    pub(crate) unsafe fn set_cdr_raw(self, v: Sexp) {
        // SAFETY: the caller's contract puts a field at `node::OFF_CDR` and vouches for `v`.
        unsafe { self.set_sexp_at(node::OFF_CDR, v) }
    }
    /// Store the tag, with no reference count and no barrier.
    ///
    /// # Safety
    /// As for [`Sexp::set_car_raw`], except that `v` must always be live.
    #[inline(always)]
    pub(crate) unsafe fn set_tag_raw(self, v: Sexp) {
        // SAFETY: the caller's contract puts a field at `node::OFF_TAG` and vouches for `v`.
        unsafe { self.set_sexp_at(node::OFF_TAG, v) }
    }

    /// # Safety
    /// `self` must be a live node made by [`Core::alloc_node`] (not a vector).
    #[inline(always)]
    pub unsafe fn aux(self) -> Sexp {
        // SAFETY: the caller's contract puts the 4th word at `node::OFF_AUX`.
        unsafe { self.sexp_at(node::OFF_AUX) }
    }

    /// A symbol's name, as bytes: the arena's own copy (H5), which no R value
    /// holds. A PRINTNAME (a CHARSXP R code may see) is an isolate's
    /// (`Core::printname`).
    ///
    /// # Safety
    /// `self` must be a live SYMSXP, and the bytes are read while it is (a
    /// symbol is immortal).
    #[inline(always)]
    pub unsafe fn sym_name_bytes<'a>(self) -> &'a [u8] {
        // SAFETY: the caller's contract: a symbol's CAR is a CHARSXP (the
        // arena's name, or the shared "").
        unsafe { self.sexp_at(sym::OFF_PRINTNAME).char_bytes() }
    }
    /// The hash of a symbol's name, [`crate::hash_bytes`] of its bytes, as
    /// the arena wrote it in its name record before publishing the symbol:
    /// the symbol tables' key (`symtab.rs`).
    ///
    /// # Safety
    /// `self` must be a live SYMSXP.
    #[inline(always)]
    pub unsafe fn sym_name_hash(self) -> u32 {
        // SAFETY: as for `sym_name_bytes`: a symbol's CAR is a CHARSXP-shaped
        // record whose header has the hash word.
        unsafe { self.sexp_at(sym::OFF_PRINTNAME).char_hash() }
    }
    /// Whether a symbol's name is ASCII: the ASCII bit of its PRINTNAME in
    /// every isolate (each makes it from the same bytes), read from the
    /// arena's name (one load less than the isolate's PRINTNAME).
    ///
    /// # Safety
    /// `self` must be a live SYMSXP.
    #[inline(always)]
    pub unsafe fn sym_name_is_ascii(self) -> bool {
        // SAFETY: as for `sym_name_bytes`.
        unsafe { self.sexp_at(sym::OFF_PRINTNAME).gp() & crate::gp::charsxp::ASCII != 0 }
    }
    /// # Safety
    /// `self` must be a live SYMSXP.
    #[inline(always)]
    pub unsafe fn sym_id(self) -> u32 {
        // SAFETY: the caller's contract: a symbol's 4th word holds its id in
        // the low half (little or big endian, read as a whole word).
        unsafe { *self.word(sym::OFF_ID) as u32 }
    }
    /// # Safety
    /// `self` must be a live SYMSXP.
    #[inline(always)]
    pub unsafe fn sym_hash(self) -> u32 {
        // SAFETY: as for `sym_id`: the high half of the same word.
        unsafe { (*self.word(sym::OFF_ID) >> 32) as u32 }
    }

    /// # Safety
    /// `self` must be live and `off` inside its allocation.
    #[inline(always)]
    pub(crate) unsafe fn field(self, off: usize) -> *mut Sexp {
        // SAFETY: the caller's contract.
        unsafe { self.word(off) as *mut Sexp }
    }
    /// GNU R's SET_ATTRIB store (without its checks).
    ///
    /// # Safety
    /// As for [`Sexp::store`]; `self` is not a CHARSXP and `v` is a
    /// pairlist or R_NilValue.
    #[inline(always)]
    pub unsafe fn set_attrib(self, v: Sexp) {
        // SAFETY: the caller's contract (a live object).
        debug_assert!(!unsafe { self.is_symbol() }, "robigo: a store into a symbol");
        // SAFETY: the attribute slot of every non-CHARSXP header.
        unsafe { self.store(self.field(header::OFF_ATTRIB), v) }
    }

    /// # Safety
    /// `self` is a live object.
    #[inline(always)]
    pub unsafe fn is_attrib_slot(self, slot: *const Sexp) -> bool {
        // SAFETY: header attribute slot address comparison only.
        std::ptr::eq(slot, unsafe { self.field(header::OFF_ATTRIB) })
    }
    /// A symbol is immutable once installed (H5): the barriered node stores
    /// never take one.
    ///
    /// # Safety
    /// `self` is a live object.
    #[inline(always)]
    unsafe fn is_symbol(self) -> bool {
        // SAFETY: the caller's contract.
        unsafe { self.typ() == crate::types::SYMSXP }
    }
    /// # Safety
    /// As for [`Sexp::store`]; `self` has node fields and its car is an
    /// object (not an EXTPTRSXP, BUILTINSXP or SPECIALSXP).
    #[inline(always)]
    pub unsafe fn set_car(self, v: Sexp) {
        // SAFETY: the caller's contract (a live object).
        debug_assert!(!unsafe { self.is_symbol() }, "robigo: a store into a symbol");
        // SAFETY: the caller's contract puts a traced field at `node::OFF_CAR`.
        unsafe { self.store(self.field(node::OFF_CAR), v) }
    }
    /// # Safety
    /// As for [`Sexp::store`]; `self` has node fields.
    #[inline(always)]
    pub unsafe fn set_cdr(self, v: Sexp) {
        // SAFETY: the caller's contract (a live object).
        debug_assert!(!unsafe { self.is_symbol() }, "robigo: a store into a symbol");
        // SAFETY: the caller's contract puts a traced field at `node::OFF_CDR`.
        unsafe { self.store(self.field(node::OFF_CDR), v) }
    }
    /// # Safety
    /// As for [`Sexp::store`]; `self` has node fields.
    #[inline(always)]
    pub unsafe fn set_tag(self, v: Sexp) {
        // SAFETY: the caller's contract (a live object).
        debug_assert!(!unsafe { self.is_symbol() }, "robigo: a store into a symbol");
        // SAFETY: the caller's contract puts a traced field at `node::OFF_TAG`.
        unsafe { self.store(self.field(node::OFF_TAG), v) }
    }
    /// # Safety
    /// As for [`Sexp::store`]; `self` is as for [`Sexp::aux`].
    #[inline(always)]
    pub unsafe fn set_aux(self, v: Sexp) {
        // SAFETY: the caller's contract puts the traced 4th word at `node::OFF_AUX`.
        unsafe { self.store(self.field(node::OFF_AUX), v) }
    }
    /// # Safety
    /// As for [`Sexp::store`]; `self` is a standard (not ALTREP) STRSXP,
    /// VECSXP, EXPRSXP or WEAKREFSXP and `i` is below its length.
    #[inline(always)]
    pub unsafe fn set_elt(self, i: usize, v: Sexp) {
        // SAFETY: the caller's contract: element `i` of a pointer payload.
        unsafe { self.store((self.std_data() as *mut Sexp).add(i), v) }
    }
    /// Store an external pointer's address (its car, which is not an
    /// object): no count and no barrier, as GNU R's R_SetExternalPtrAddr.
    /// The word is an address again: [`extra::extptr::EPOCH_TAG`] cleared.
    ///
    /// # Safety
    /// `self` must be a live EXTPTRSXP.
    ///
    /// Every external pointer's address is set here, so a start's record
    /// names each one made before its boundary ([`robigo_inputs::note_extptr`]:
    /// one relaxed load when no start is recorded).
    #[inline(always)]
    #[track_caller]
    pub unsafe fn set_extptr_addr(self, p: *mut u8) {
        robigo_inputs::note_extptr(p as usize);
        // SAFETY: an EXTPTRSXP's address is an untraced word; its extra
        // bits are the extptr map's.
        unsafe {
            self.set_sexp_at(extptr::OFF_ADDR, Sexp::of(p));
            let e = self.extra();
            if e & extra::extptr::EPOCH_TAG != 0 {
                self.set_extra(e & !extra::extptr::EPOCH_TAG);
            }
        }
    }

    /// [`Self::set_extptr_addr`] for a maker that says what its pointer is
    /// to a start's input record (`why`), where the address alone cannot
    /// (a count, a copy on the C heap, a handle).
    ///
    /// # Safety
    /// `self` must be a live EXTPTRSXP.
    #[inline(always)]
    #[track_caller]
    pub unsafe fn set_extptr_addr_for(self, p: *mut u8, why: robigo_inputs::Why) {
        if !p.is_null() {
            robigo_inputs::volatile(robigo_inputs::Kind::ExtPtr, why);
        }
        // SAFETY: an EXTPTRSXP's address is an untraced word; its extra
        // bits are the extptr map's.
        unsafe {
            self.set_sexp_at(extptr::OFF_ADDR, Sexp::of(p));
            let e = self.extra();
            if e & extra::extptr::EPOCH_TAG != 0 {
                self.set_extra(e & !extra::extptr::EPOCH_TAG);
            }
        }
    }

    /// Store a move epoch in an external pointer's address word, as a tag
    /// ([`extra::extptr::EPOCH_TAG`]): the odd word `(epoch << 1) | 1`,
    /// which no object's address is. The C API's `R_hashtab` stamps its
    /// table with the epoch it hashed under (`HT_VALIDATE`).
    ///
    /// The word keeps the epoch's low `usize::BITS - 1` bits. An epoch counts
    /// moving collections (plus one per image load), so it stays far below
    /// 2^63 on a 64-bit target; a 32-bit target wraps after 2^31, and a
    /// stale table could then read as current (debug builds assert it).
    ///
    /// # Safety
    /// `self` must be a live EXTPTRSXP.
    #[inline(always)]
    pub unsafe fn set_extptr_epoch(self, epoch: u64) {
        debug_assert!(epoch <= (usize::MAX >> 1) as u64, "move epoch {epoch} past the tag's payload");
        let tag = ((epoch as usize) << 1) | 1;
        // SAFETY: as `set_extptr_addr`'s; the tag is a plain word, no
        // address (`without_provenance`).
        unsafe {
            self.set_sexp_at(extptr::OFF_ADDR, Sexp::of(std::ptr::without_provenance_mut(tag)));
            self.set_extra(self.extra() | extra::extptr::EPOCH_TAG);
        }
    }
    /// # Safety
    /// `self` must be a live EXTPTRSXP.
    #[inline(always)]
    pub unsafe fn extptr_epoch(self) -> Option<u64> {
        // SAFETY: as `set_extptr_addr`'s.
        unsafe {
            let w = self.sexp_at(extptr::OFF_ADDR).addr();
            (self.extra() & extra::extptr::EPOCH_TAG != 0 && w & 1 == 1).then_some((w >> 1) as u64)
        }
    }

    // -- CHARSXP
    /// # Safety
    /// `self` must be a live CHARSXP. On anything else this reads the low
    /// half of the attribute pointer.
    #[inline(always)]
    pub unsafe fn char_hash(self) -> u32 {
        // SAFETY: the hash word is in the header of every object, and 8-byte aligned.
        // (written as a u64 word: read as one, so the low half is the hash
        // whatever the byte order; Sol S1)
        unsafe { *(self.0.add(charsxp::OFF_HASH) as *const u64) as u32 }
    }
    /// The bytes of a CHARSXP (without the terminating NUL).
    ///
    /// # Safety
    /// `self` must be a live CHARSXP that stays live and in place for `'a`.
    /// Nothing ties `'a` to the object: the caller picks it, and the slice
    /// dangles as soon as the CHARSXP is swept, or moved by a collection
    /// ([`Sexp`]'s address rule: a CHARSXP that is immortal or handed to C
    /// stays put). If it is not rooted, that is the next allocation. The
    /// bytes must not change for `'a` either.
    #[inline(always)]
    pub unsafe fn char_bytes<'a>(self) -> &'a [u8] {
        // SAFETY: a CHARSXP has `std_len` initialized bytes at `charsxp::OFF_DATA`, and
        // the caller keeps them there for `'a`.
        unsafe { std::slice::from_raw_parts(self.0.add(charsxp::OFF_DATA), self.std_len() as usize) }
    }
}
