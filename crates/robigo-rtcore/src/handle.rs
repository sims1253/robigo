//! The branded layer (docs/g3.md §2.1, §2.4): `Ref<'g>`, its one match
//! point `View<'g>`, and the typed views.
//!
//! Every read here is token-free: a header or node field of an object, or
//! a slice of standard storage. They are sound because of the minting
//! rule (lib.rs): during `'g` the object is live, does not move, and
//! nothing writes the fields or storage read here, since every such write
//! takes `&mut Cx`, which ends `'g`, or goes through a `FreshVec` whose
//! object no `Ref` can name yet.
//!
//! ALTREP: non-allocating runtime-owned classes (`AltrepStorage::CompactSeq`)
//! appear as their typed views: their length and elements are read token-free,
//! and a slice of their data exists once materialized ([`Cx::materialize`];
//! [`Vector::elements`] reads either). Every allocating ALTREP object
//! (`AltrepStorage::DeferredString` and `AltrepStorage::PackageAltrep`) appears
//! as [`View::Alt`], whose length and data need `&mut Cx` (R1b, T2).
#![allow(unsafe_code)]

use crate::isolate::Cx;
use robigo_heap::types::*;
use robigo_heap::{AltrepStorage, Rcomplex, Sexp, gp};
use std::fmt;
use std::marker::PhantomData;
use std::ptr::NonNull;

/// A live object, readable for `'g`: an 8-byte `Copy` pointer branded by a
/// shared borrow `&'g Cx`. Minted only by this crate, from a root, `Args`,
/// a `Global`, a field of an object so reached, or a fresh allocation, all
/// within one `&Cx` interval.
///
/// A `Ref` has the shape of an object field, a [`Sexp`]: one pointer on a
/// 64-bit target, the pointer and a high half of 0 (8 bytes, 8-aligned) on
/// a 32-bit one (G5's D1), so a list's elements read as `Ref`s.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(target_pointer_width = "64", repr(transparent))]
#[cfg_attr(target_pointer_width = "32", repr(C, align(8)))]
pub struct Ref<'g> {
    p: NonNull<u8>,
    /// The word's high half on a 32-bit target: 0.
    #[cfg(target_pointer_width = "32")]
    hi: u32,
    /// the brand: covariant in `'g`, a `fn` type so that only the lifetime
    /// matters (`p` makes `Ref` `!Send` and `!Sync`)
    _g: PhantomData<fn() -> &'g Cx>,
}

const _: () = {
    assert!(std::mem::size_of::<Ref<'static>>() == std::mem::size_of::<Sexp>());
    assert!(std::mem::align_of::<Ref<'static>>() == std::mem::align_of::<Sexp>());
    assert!(std::mem::offset_of!(Ref<'static>, p) == 0);
    #[cfg(target_pointer_width = "32")]
    assert!(std::mem::offset_of!(Ref<'static>, hi) == 4);
};

impl fmt::Debug for Ref<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Ref({:p}, type {})", self.p, self.sexptype())
    }
}

impl<'g> Ref<'g> {
    /// # Safety
    /// `x` is a live object of `cx`'s isolate that stays reachable from a
    /// precise root, or is fresh, for `'g` (the minting rule).
    #[inline(always)]
    pub unsafe fn from_sexp(x: Sexp, cx: &'g Cx) -> Ref<'g> {
        let _ = cx;
        debug_assert!(!x.is_null());
        // SAFETY: the caller's contract: a live object is not null.
        Ref::of(unsafe { NonNull::new_unchecked(x.as_ptr()) })
    }

    #[inline(always)]
    fn of(p: NonNull<u8>) -> Ref<'g> {
        Ref {
            p,
            #[cfg(target_pointer_width = "32")]
            hi: 0,
            _g: PhantomData,
        }
    }

    /// # Safety
    /// `x` is a live object (not null), the value of a traced field of
    /// `self`'s object.
    #[inline(always)]
    unsafe fn child(self, x: Sexp) -> Ref<'g> {
        // SAFETY: the caller's contract; nothing collects or moves during
        // 'g, so the child, live now, stays live at this address for 'g even
        // if a `&Cx` write clears the field (the crate docs, "Minting").
        Ref::of(unsafe { NonNull::new_unchecked(x.as_ptr()) })
    }

    #[inline(always)]
    pub fn sexp(self) -> Sexp {
        // SAFETY: a `Ref` holds a live object of its isolate for 'g.
        unsafe { Sexp::from_ptr(self.p.as_ptr()) }
    }

    #[inline(always)]
    pub fn sexptype(self) -> u8 {
        // SAFETY: a `Ref`'s object is live for 'g.
        unsafe { self.sexp().typ() }
    }

    /// GNU R's ATTRIB; `None` for a CHARSXP, whose slot is its hash.
    #[inline(always)]
    pub fn attrib(self) -> Option<Ref<'g>> {
        if self.sexptype() == CHARSXP {
            return None;
        }
        // SAFETY: live, not a CHARSXP: the attribute slot holds a pairlist
        // or R_NilValue, a traced field.
        Some(unsafe { self.child(self.sexp().attrib_raw()) })
    }

    #[inline(always)]
    pub fn is_object(self) -> bool {
        // SAFETY: live.
        unsafe { self.sexp().is_object() }
    }

    #[inline(always)]
    pub fn is_s4(self) -> bool {
        // SAFETY: live.
        unsafe { self.sexp().gp() & gp::S4 != 0 }
    }

    #[inline(always)]
    pub fn is_altrep(self) -> bool {
        // SAFETY: live.
        unsafe { self.sexp().is_altrep() }
    }

    #[inline]
    pub fn altrep_class(self) -> Ref<'g> {
        assert!(self.is_altrep(), "robigo: ALTREP_CLASS of a non-ALTREP object");
        // SAFETY: an ALTREP object's TAG is its class, a traced field.
        unsafe { self.child(self.sexp().tag()) }
    }

    /// Whether this ALTREP vector's class is runtime-owned (`extra::vector::OWN_ALTREP`:
    /// TAG is robigo's RAWSXP class object, not a package C method table).
    ///
    /// Ownership does not imply compact-sequence storage (`#1273`): check
    /// [`Ref::altrep_storage`], [`Ref::is_compact_seq`], or
    /// [`Ref::needs_rooted_altrep`] to branch on representation.
    #[inline(always)]
    pub fn is_own_altrep(self) -> bool {
        // SAFETY: live; `flags` and `extra` are header fields.
        unsafe { self.sexp().is_own_altrep() }
    }

    #[inline(always)]
    pub fn altrep_storage(self) -> AltrepStorage {
        // SAFETY: live; `flags` and `extra` are header fields.
        unsafe { self.sexp().altrep_storage() }
    }

    #[inline(always)]
    pub fn is_compact_seq(self) -> bool {
        // SAFETY: live; `flags` and `extra` are header fields.
        unsafe { self.sexp().is_compact_seq() }
    }

    /// Whether this object is an already-materialized `DeferredString` ALTREP
    /// whose `data2` (`cdr`) is a complete standard `STRSXP` readable without
    /// allocation.
    #[inline(always)]
    pub fn is_expanded_deferred_string(self) -> bool {
        // SAFETY: live; `flags` and `extra` are header fields.
        unsafe { self.sexp().is_expanded_deferred_string() }
    }

    #[inline(always)]
    pub fn needs_rooted_altrep(self) -> bool {
        // SAFETY: live; `flags` and `extra` are header fields.
        unsafe { self.sexp().needs_rooted_altrep() }
    }

    /// Known sortedness metadata (`SORTED_INCR`, `SORTED_DECR`, etc.) from a
    /// compact sequence or a standard vector's `wrap_meta` header bits.
    #[inline(always)]
    pub fn known_sorted(self) -> Option<i32> {
        if self.is_compact_seq() {
            return self.own_is_sorted();
        }
        if !self.is_altrep() {
            // SAFETY: live vector header.
            return unsafe { self.sexp().sorted_meta() }.map(robigo_heap::layout::Sortedness::to_gnur);
        }
        None
    }

    /// Whether this vector is known to contain no `NA`/`NaN` values from a
    /// compact sequence or a standard vector's `wrap_meta` header bits.
    #[inline(always)]
    pub fn known_no_na(self) -> bool {
        if self.is_compact_seq() {
            return true;
        }
        if !self.is_altrep() {
            // SAFETY: live vector header.
            return unsafe { self.sexp().no_na_meta() };
        }
        false
    }

    /// Whether this object is a package-defined C ALTREP vector
    /// (`AltrepStorage::PackageAltrep`).
    ///
    /// Kernel dispatch that guards non-allocating `Vector<T>` access should
    /// use [`Ref::needs_rooted_altrep`], which covers both package ALTREP and
    /// runtime-owned allocating ALTREP representations (`DeferredString`).
    #[inline(always)]
    pub fn is_package_altrep(self) -> bool {
        self.altrep_storage() == AltrepStorage::PackageAltrep
    }

    #[inline(always)]
    pub fn refcnt(self) -> u16 {
        // SAFETY: live.
        unsafe { self.sexp().refcnt() }
    }

    #[inline(always)]
    pub fn maybe_shared(self) -> bool {
        self.refcnt() > 1
    }

    #[inline(always)]
    pub fn rdebug(self) -> bool {
        // SAFETY: live.
        unsafe { self.sexp().rdebug() }
    }

    #[inline(always)]
    pub fn rstep(self) -> bool {
        // SAFETY: live.
        unsafe { self.sexp().rstep() }
    }

    #[inline(always)]
    pub fn rtrace(self) -> bool {
        // SAFETY: live.
        unsafe { self.sexp().rtrace() }
    }

    #[inline(always)]
    pub fn addr_ptr(self) -> *const () {
        self.p.as_ptr() as *const ()
    }

    #[inline(always)]
    pub fn maybe_referenced(self) -> bool {
        self.refcnt() > 0
    }

    #[inline(always)]
    pub fn is_growable(self) -> bool {
        let t = self.sexptype();
        // SAFETY: live; gp is a header field.
        robigo_heap::is_vector_type(t)
            && t != CHARSXP
            && !self.is_altrep()
            && unsafe { self.sexp().gp() } & gp::vector::GROWABLE != 0
    }

    /// GNU R's XTRUELENGTH of a standard vector (0 when unset).
    #[inline(always)]
    pub fn truelength(self) -> usize {
        let t = self.sexptype();
        assert!(robigo_heap::is_vector_type(t) && !self.is_altrep(), "robigo: TRUELENGTH of a non-vector");
        // SAFETY: a live standard vector, which has a true length.
        unsafe { self.sexp().truelen() }.max(0) as usize
    }

    #[inline(always)]
    pub fn is_assignment_call(self) -> bool {
        // SAFETY: live; gp is a header field.
        self.sexptype() == LANGSXP && unsafe { self.sexp().gp() } & crate::sym::ASSIGNMENT_PENDING != 0
    }

    /// The length when it can be read without running code: `Some` for a
    /// vector in standard storage (and a CHARSXP: its bytes) or a compact
    /// sequence, NULL (0) and the pairlist types (their nodes); `None` for
    /// any other ALTREP object, an environment and the other types, where
    /// GNU R's `xlength` needs a method ([`Cx::altrep_length`]) or a
    /// frame.
    pub fn len(self) -> Option<usize> {
        let t = self.sexptype();
        if robigo_heap::is_vector_type(t) {
            if self.is_altrep() {
                if self.is_compact_seq() {
                    return Some(compact_seq_len(self));
                }
                if self.is_expanded_deferred_string() {
                    // SAFETY: `ALTREP_EXPANDED` is set iff `cdr()` holds the materialized STRSXP.
                    return Some(unsafe { self.sexp().cdr().std_len() as usize });
                }
                return None;
            }
            // SAFETY: a live vector; not ALTREP, so it has a length word.
            return Some(unsafe { self.sexp().std_len() } as usize);
        }
        match t {
            NILSXP => Some(0),
            LISTSXP | LANGSXP | DOTSXP => {
                let mut n = 0;
                let mut x = self;
                while matches!(x.sexptype(), LISTSXP | LANGSXP | DOTSXP) {
                    n += 1;
                    // SAFETY: a live node: its cdr is a traced field.
                    x = unsafe { x.child(x.sexp().cdr()) };
                }
                Some(n)
            }
            _ => None,
        }
    }

    #[inline]
    pub fn view(self) -> View<'g> {
        let t = self.sexptype();
        if robigo_heap::is_vector_type(t) && t != CHARSXP && self.needs_rooted_altrep() {
            return View::Alt(AltVec(self));
        }
        let v = Vector::<()> { r: self, _t: PhantomData };
        match t {
            NILSXP => View::Null,
            SYMSXP => View::Sym(Sym(self)),
            CHARSXP => View::Char(Char(self)),
            LGLSXP => View::Lgl(v.cast()),
            INTSXP => View::Int(v.cast()),
            REALSXP => View::Real(v.cast()),
            CPLXSXP => View::Cplx(v.cast()),
            RAWSXP => View::Raw(v.cast()),
            STRSXP => View::Str(v.cast()),
            VECSXP => View::List(v.cast()),
            EXPRSXP => View::Expr(v.cast()),
            LISTSXP => View::Pairlist(Cons(self)),
            LANGSXP => View::Lang(Cons(self)),
            DOTSXP => View::Dots(Cons(self)),
            CLOSXP => View::Closure(Clo(self)),
            ENVSXP => View::Env(EnvRef(self)),
            PROMSXP => View::Promise(Prom(self)),
            BUILTINSXP => View::Builtin(self),
            SPECIALSXP => View::Special(self),
            EXTPTRSXP => View::ExtPtr(ExtPtr(self)),
            WEAKREFSXP => View::WeakRef(self),
            BCODESXP => View::Bytecode(Bytecode(self)),
            _ => View::Obj(self),
        }
    }

    #[inline(always)]
    pub fn as_vector<T: Elt<'g>>(self) -> Option<Vector<'g, T>> {
        let alt_ok = if T::COMPACT_SEQ || T::OWN_EXPANDABLE { !self.needs_rooted_altrep() } else { !self.is_altrep() };
        (T::accepts(self.sexptype()) && alt_ok).then_some(Vector { r: self, _t: PhantomData })
    }

    #[inline(always)]
    pub fn as_scalar<T: Elt<'g>>(self) -> Option<T> {
        if !T::accepts(self.sexptype()) {
            return None;
        }
        let x = if self.is_altrep() {
            if !(T::OWN_EXPANDABLE && self.is_expanded_deferred_string()) {
                return None;
            }
            // SAFETY: `ALTREP_EXPANDED` is set iff `cdr()` holds the materialized STRSXP.
            unsafe { self.sexp().cdr() }
        } else {
            self.sexp()
        };
        // SAFETY: a live vector of `T` elements in standard storage, read at
        // index 0 when its length word says 1.
        unsafe { (x.std_len() == 1).then(|| *(x.std_data() as *const T)) }
    }

    /// The elements of a logical or integer vector as integers: GNU R's
    /// `INTEGER_RO`, which reads both (a logical is an int that is 0, 1 or
    /// NA). An instance of one of robigo's classes must be materialized
    /// first ([`Vector::as_slice`]); None for another type or a package
    /// ALTREP vector.
    #[inline]
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn as_ints(self) -> Option<&'g [i32]> {
        if !matches!(self.sexptype(), LGLSXP | INTSXP) || self.needs_rooted_altrep() {
            return None;
        }
        Vector::<i32> { r: self, _t: PhantomData }.as_slice()
    }

    #[inline(always)]
    pub fn as_std_ints(self) -> Option<&'g [i32]> {
        if self.sexptype() != INTSXP || self.is_altrep() {
            return None;
        }
        let x = self.sexp();
        // SAFETY: a live INTSXP in standard storage: its length word and its
        // elements, valid and unwritten for 'g (module docs).
        Some(unsafe { std::slice::from_raw_parts(x.std_data() as *const i32, x.std_len() as usize) })
    }

    #[inline(always)]
    pub fn std_or_expanded_ints(self) -> Option<&'g [i32]> {
        if self.sexptype() != INTSXP {
            return None;
        }
        let x = if self.is_altrep() {
            if !self.is_compact_seq() {
                return None;
            }
            own_expansion(self)?
        } else {
            self.sexp()
        };
        // SAFETY: a live INTSXP in standard storage (this one, or the
        // expansion an instance keeps as its data2): its length word and
        // its elements, valid and unwritten for 'g (module docs).
        Some(unsafe { std::slice::from_raw_parts(x.std_data() as *const i32, x.std_len() as usize) })
    }

    #[inline]
    pub fn std_vector(self) -> Option<StdVec<'g>> {
        let ok = matches!(
            self.sexptype(),
            NILSXP | LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP | VECSXP | EXPRSXP
        );
        (ok && !self.needs_rooted_altrep()).then_some(StdVec(self))
    }

    #[inline]
    pub fn as_char(self) -> Option<Char<'g>> {
        (self.sexptype() == CHARSXP).then_some(Char(self))
    }

    #[inline]
    pub fn as_sym(self) -> Option<Sym<'g>> {
        (self.sexptype() == SYMSXP).then_some(Sym(self))
    }

    #[inline]
    pub fn as_bytecode(self) -> Option<Bytecode<'g>> {
        (self.sexptype() == BCODESXP).then_some(Bytecode(self))
    }

    #[inline]
    pub fn as_cons(self) -> Option<Cons<'g>> {
        matches!(self.sexptype(), LISTSXP | LANGSXP | DOTSXP).then_some(Cons(self))
    }
}

#[derive(Clone, Copy, Debug)]
pub enum View<'g> {
    Null,
    Sym(Sym<'g>),
    Char(Char<'g>),
    Lgl(Vector<'g, Lgl>),
    Int(Vector<'g, i32>),
    Real(Vector<'g, f64>),
    Cplx(Vector<'g, Rcomplex>),
    Raw(Vector<'g, u8>),
    Str(Vector<'g, Char<'g>>),
    List(Vector<'g, Ref<'g>>),
    Expr(Vector<'g, Ref<'g>>),
    Alt(AltVec<'g>),
    Pairlist(Cons<'g>),
    Lang(Cons<'g>),
    Dots(Cons<'g>),
    Closure(Clo<'g>),
    Env(EnvRef<'g>),
    Promise(Prom<'g>),
    Builtin(Ref<'g>),
    Special(Ref<'g>),
    ExtPtr(ExtPtr<'g>),
    WeakRef(Ref<'g>),
    Bytecode(Bytecode<'g>),
    Obj(Ref<'g>),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[repr(transparent)]
pub struct Lgl(pub i32);

impl Lgl {
    pub const FALSE: Lgl = Lgl(0);
    pub const TRUE: Lgl = Lgl(1);
    pub const NA: Lgl = Lgl(robigo_heap::NA_LOGICAL);
}

/// # Safety
/// `Self` has the size and alignment of the elements of every type
/// `accepts` admits, and every element of a live vector of such a type is a
/// valid `Self` (for the handle types: a live, non-null object).
pub unsafe trait Elt<'g>: Copy + 'g {
    const SEXPTYPE: u8;
    const COMPACT_SEQ: bool = false;
    const OWN_EXPANDABLE: bool = false;
    fn accepts(t: u8) -> bool {
        t == Self::SEXPTYPE
    }
}

/// Plain-data elements: every bit pattern is a valid value, zero included,
/// so a fresh vector can be zeroed and handed out as a `&mut [Self]`.
///
/// # Safety
/// As for [`Elt`], and any bit pattern of `Self`'s size is a valid `Self`.
pub unsafe trait Plain: Copy + 'static {
    const SEXPTYPE: u8;
}

// SAFETY: f64, i32 and Lgl (transparent over i32), u8 and Rcomplex
// (repr(C) of two f64) have the layout of GNU R's REALSXP, INTSXP, LGLSXP,
// RAWSXP and CPLXSXP elements, and any bits are a value of each.
unsafe impl Plain for f64 {
    const SEXPTYPE: u8 = REALSXP;
}
// SAFETY: as above.
unsafe impl Plain for i32 {
    const SEXPTYPE: u8 = INTSXP;
}
// SAFETY: as above.
unsafe impl Plain for Lgl {
    const SEXPTYPE: u8 = LGLSXP;
}
// SAFETY: as above.
unsafe impl Plain for u8 {
    const SEXPTYPE: u8 = RAWSXP;
}
// SAFETY: as above.
unsafe impl Plain for Rcomplex {
    const SEXPTYPE: u8 = CPLXSXP;
}
// SAFETY: a `Plain` type is an `Elt` of its own SEXPTYPE by `Plain`'s
// contract.
unsafe impl<'g, T: Plain> Elt<'g> for T {
    const SEXPTYPE: u8 = <T as Plain>::SEXPTYPE;
    const COMPACT_SEQ: bool = matches!(<T as Plain>::SEXPTYPE, INTSXP | REALSXP);
}
// SAFETY: a STRSXP's elements are live CHARSXPs (the heap fills a new one
// with R_BlankString, and every store takes a live object), one object
// word each (a `Sexp`), and `Char` is a transparent `Ref`, which has a
// word's shape (a non-null pointer, and on 32-bit a high half of 0, as
// every store writes it: robigo-heap's `put_ptr_word`).
unsafe impl<'g> Elt<'g> for Char<'g> {
    const SEXPTYPE: u8 = STRSXP;
    const OWN_EXPANDABLE: bool = true;
}
// SAFETY: a VECSXP's or EXPRSXP's elements are live objects (filled with
// R_NilValue, stores take live objects), one object word each; `Ref` has a
// word's shape (as for `Char`).
unsafe impl<'g> Elt<'g> for Ref<'g> {
    const SEXPTYPE: u8 = VECSXP;
    fn accepts(t: u8) -> bool {
        t == VECSXP || t == EXPRSXP
    }
}

#[derive(Clone, Copy)]
pub struct Vector<'g, T> {
    r: Ref<'g>,
    _t: PhantomData<T>,
}

impl<T> fmt::Debug for Vector<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.r.fmt(f)
    }
}

impl<'g, T> Vector<'g, T> {
    #[inline(always)]
    fn cast<U>(self) -> Vector<'g, U> {
        Vector { r: self.r, _t: PhantomData }
    }

    #[inline(always)]
    pub fn as_ref(self) -> Ref<'g> {
        self.r
    }
}

impl<'g, T: Elt<'g>> Vector<'g, T> {
    #[inline(always)]
    pub fn len(self) -> usize {
        if T::COMPACT_SEQ && self.r.is_altrep() {
            return compact_seq_len(self.r);
        }
        let x = if T::OWN_EXPANDABLE && self.r.is_altrep() {
            // SAFETY: `Vector<Char>` is only constructed when `!needs_rooted_altrep()`,
            // so an ALTREP `Char` vector always has `ALTREP_EXPANDED` set and its
            // materialized standard `STRSXP` in `cdr()`.
            unsafe { self.r.sexp().cdr() }
        } else {
            self.r.sexp()
        };
        // SAFETY: a live vector in standard storage, which has a length word.
        unsafe { x.std_len() as usize }
    }

    #[inline(always)]
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    /// Tier 1 kernel access: borrowed contiguous slice (`&[T]`) for standard
    /// contiguous storage or an already-materialized `CompactSeq`; `None` for
    /// an unexpanded `CompactSeq` (use Tier 2 [`Vector::get`] / [`Vector::read_region`]).
    #[inline(always)]
    pub fn as_contiguous_slice(self) -> Option<&'g [T]> {
        self.dataptr_or_null()
    }

    /// The elements, for storage no method will write again: standard
    /// storage, or the expansion of an instance of one of robigo's own
    /// ALTREP classes, which must be materialized first ([`Cx::materialize`],
    /// GNU R's `DATAPTR`: the builtins' entry does it for their arguments,
    /// and robigo's stores into containers for what they store). `Some`
    /// always; panics on an instance that is not materialized, a bug in the
    /// caller, which reads it with [`Vector::get`] or materializes it.
    /// [`Vector::dataptr_or_null`] is GNU R's `DATAPTR_OR_NULL`.
    #[inline(always)]
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn as_slice(self) -> Option<&'g [T]> {
        match self.dataptr_or_null() {
            Some(s) => Some(s),
            None => unexpanded(self.r),
        }
    }

    /// GNU R's `DATAPTR_OR_NULL`: the elements of standard storage or of an
    /// expanded `CompactSeq`; None for an unexpanded `CompactSeq`.
    #[inline(always)]
    pub fn dataptr_or_null(self) -> Option<&'g [T]> {
        let x = if T::COMPACT_SEQ && self.r.is_altrep() {
            own_expansion(self.r)?
        } else if T::OWN_EXPANDABLE && self.r.is_altrep() {
            // SAFETY: materialized `DeferredString` holds its standard `STRSXP` in `cdr()`.
            unsafe { self.r.sexp().cdr() }
        } else {
            self.r.sexp()
        };
        // SAFETY: a live vector of `T` elements (`Elt`'s contract) in
        // standard storage, `len` of them at its data pointer, which stays
        // valid and unwritten for 'g (module docs).
        Some(unsafe { std::slice::from_raw_parts(x.std_data() as *const T, x.std_len() as usize) })
    }

    #[inline(always)]
    pub fn get(self, i: usize) -> T {
        if T::COMPACT_SEQ && self.r.is_altrep() {
            return self.compact_get(i);
        }
        let x = if T::OWN_EXPANDABLE && self.r.is_altrep() {
            // SAFETY: materialized `DeferredString` holds its standard `STRSXP` in `cdr()`.
            unsafe { self.r.sexp().cdr() }
        } else {
            self.r.sexp()
        };
        // SAFETY: as in `as_slice`: standard storage (or materialized expansion),
        // its length word read directly.
        let s = unsafe { std::slice::from_raw_parts(x.std_data() as *const T, x.std_len() as usize) };
        s[i]
    }

    #[inline]
    pub fn read_region(self, start: usize, dst: &mut [T]) -> usize {
        if let Some(s) = self.dataptr_or_null() {
            if start >= s.len() || dst.is_empty() {
                return 0;
            }
            let n = dst.len().min(s.len() - start);
            dst[..n].copy_from_slice(&s[start..start + n]);
            return n;
        }
        let len = self.len();
        if start >= len || dst.is_empty() {
            return 0;
        }
        let n = dst.len().min(len - start);
        for (k, slot) in dst[..n].iter_mut().enumerate() {
            *slot = self.compact_get(start + k);
        }
        n
    }

    /// [`Vector::get`] of a `CompactSeq` instance. Out of line: the formula is
    /// larger than the standard read, and the hot callers (the VM's) make calls
    /// anyway, so a call costs them no prologue, where the inline formula costs
    /// their register use.
    #[inline(never)]
    fn compact_get(self, i: usize) -> T {
        let n = self.len();
        assert!(i < n, "robigo: element {i} of {n}");
        let x = self.r.sexp();
        // SAFETY: a live `CompactSeq`, `i` below its length; `T` is the element
        // type of its base type (`Elt`'s contract: i32 for INTSXP, f64 for
        // REALSXP), so the value is copied bit for bit as one.
        unsafe {
            debug_assert!(x.is_compact_seq(), "robigo: compact_get on non-CompactSeq ALTREP");
            match x.typ() {
                INTSXP => {
                    let v = crate::altrep::own::intseq_elt(x, i);
                    std::mem::transmute_copy::<i32, T>(&v)
                }
                REALSXP => {
                    let v = crate::altrep::own::realseq_elt(x, i);
                    std::mem::transmute_copy::<f64, T>(&v)
                }
                t => unreachable!("robigo: a CompactSeq ALTREP of base type {t}"),
            }
        }
    }

    #[inline]
    pub fn elements(self) -> std::borrow::Cow<'g, [T]> {
        match self.dataptr_or_null() {
            Some(s) => std::borrow::Cow::Borrowed(s),
            None => std::borrow::Cow::Owned((0..self.len()).map(|i| self.compact_get(i)).collect()),
        }
    }
}

#[inline(always)]
fn compact_seq_len(r: Ref<'_>) -> usize {
    // SAFETY: a live `CompactSeq` instance.
    unsafe { crate::altrep::own::own_len(r.sexp()) }
}

#[inline(always)]
fn own_expansion(r: Ref<'_>) -> Option<Sexp> {
    // SAFETY: a live instance of one of robigo's classes: its data2 is its
    // expansion, a standard vector of the base type, or nil.
    unsafe { crate::altrep::own::expanded(r.sexp()) }
}

#[cold]
#[inline(never)]
#[cfg_attr(debug_assertions, track_caller)]
fn unexpanded<T>(r: Ref<'_>) -> T {
    panic!(
        "robigo: the data of an unexpanded {:?} (SEXPTYPE {}) was read as a slice: materialize it first (Cx::materialize) or read it with Vector::get",
        r.own_class(),
        r.sexptype()
    )
}

impl<'g, T> From<Vector<'g, T>> for Ref<'g> {
    fn from(v: Vector<'g, T>) -> Ref<'g> {
        v.r
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(transparent)]
pub struct StdVec<'g>(Ref<'g>);

impl<'g> StdVec<'g> {
    /// GNU R's `XLENGTH` (0 for NULL).
    #[inline(always)]
    pub fn len(self) -> usize {
        if self.0.sexptype() == NILSXP {
            return 0;
        }
        if self.0.is_altrep() {
            return if self.0.is_compact_seq() {
                compact_seq_len(self.0)
            } else {
                // SAFETY: `StdVec` is only constructed when `!needs_rooted_altrep()`,
                // so a non-`CompactSeq` ALTREP here is an expanded `DeferredString`.
                unsafe { self.0.sexp().cdr().std_len() as usize }
            };
        }
        // SAFETY: a live vector in standard storage, which has a length word.
        unsafe { self.0.sexp().std_len() as usize }
    }

    #[inline(always)]
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    #[inline(always)]
    pub fn sexptype(self) -> u8 {
        self.0.sexptype()
    }

    #[inline(always)]
    pub fn as_ref(self) -> Ref<'g> {
        self.0
    }
}

impl<'g> From<StdVec<'g>> for Ref<'g> {
    fn from(v: StdVec<'g>) -> Ref<'g> {
        v.0
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(transparent)]
pub struct Char<'g>(Ref<'g>);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Encoding {
    Native,
    Utf8,
    Latin1,
    Bytes,
}

impl Encoding {
    pub(crate) fn gp_bits(self) -> u16 {
        match self {
            Encoding::Native => 0,
            Encoding::Utf8 => gp::charsxp::UTF8,
            Encoding::Latin1 => gp::charsxp::LATIN1,
            Encoding::Bytes => gp::charsxp::BYTES,
        }
    }
}

impl<'g> Char<'g> {
    #[inline(always)]
    pub fn bytes(self) -> &'g [u8] {
        // SAFETY: a live CHARSXP: its bytes never change, and stay for 'g.
        unsafe { self.0.sexp().char_bytes() }
    }

    #[inline(always)]
    fn gp(self) -> u16 {
        // SAFETY: live.
        unsafe { self.0.sexp().gp() }
    }

    pub fn enc(self) -> Encoding {
        let g = self.gp();
        if g & gp::charsxp::UTF8 != 0 {
            Encoding::Utf8
        } else if g & gp::charsxp::LATIN1 != 0 {
            Encoding::Latin1
        } else if g & gp::charsxp::BYTES != 0 {
            Encoding::Bytes
        } else {
            Encoding::Native
        }
    }

    #[inline(always)]
    pub fn is_ascii(self) -> bool {
        self.gp() & gp::charsxp::ASCII != 0
    }

    #[inline(always)]
    pub fn as_ref(self) -> Ref<'g> {
        self.0
    }
}

impl<'g> From<Char<'g>> for Ref<'g> {
    fn from(c: Char<'g>) -> Ref<'g> {
        c.0
    }
}

/// A symbol. Immortal in its heap (M2's shared symbol arena makes symbols
/// unbranded).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(transparent)]
pub struct Sym<'g>(Ref<'g>);

impl<'g> Sym<'g> {
    #[inline(always)]
    pub fn id(self) -> crate::SymId {
        // SAFETY: a live symbol.
        unsafe { crate::sym::id_of(self.0.sexp()) }
    }

    /// GNU R's PRINTNAME: the isolate's CHARSXP of the name (symbols are
    /// the process's, H5; a PRINTNAME is what R code sees of a name, so it
    /// is each isolate's own, from its CHARSXP cache).
    ///
    /// # Panics
    /// If `cx`'s isolate has not taken the symbol: it did not install its
    /// name and did not adopt it ([`crate::Cx::adopt_symbol`]). Only a
    /// handle of another isolate can carry such a symbol here.
    #[inline]
    pub fn name(self, cx: &'g crate::Cx) -> Char<'g> {
        // SAFETY: one read of the core, which calls nothing of ours. The
        // core answers only with a PRINTNAME it keeps (immortal, so live
        // for 'g, and never null) or refuses.
        unsafe {
            let c = cx.iso().core().printname(self.0.sexp());
            Char(self.0.child(c))
        }
    }

    #[inline(always)]
    pub fn name_is_ascii(self) -> bool {
        // SAFETY: a live symbol.
        unsafe { self.0.sexp().sym_name_is_ascii() }
    }

    #[inline(always)]
    pub fn name_bytes(self) -> &'g [u8] {
        // SAFETY: a live symbol, immortal: its name lives for 'g.
        unsafe { self.0.sexp().sym_name_bytes() }
    }

    #[inline(always)]
    pub fn as_ref(self) -> Ref<'g> {
        self.0
    }
}

impl<'g> From<Sym<'g>> for Ref<'g> {
    fn from(s: Sym<'g>) -> Ref<'g> {
        s.0
    }
}

macro_rules! node_view {
    ($(#[$m:meta])* $name:ident { $($(#[$fm:meta])* $field:ident: $read:ident),* }) => {
        $(#[$m])*
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        #[repr(transparent)]
        pub struct $name<'g>(Ref<'g>);

        impl<'g> $name<'g> {
            $(
                $(#[$fm])*
                #[inline(always)]
                pub fn $field(self) -> Ref<'g> {
                    // SAFETY: a live node of this type, whose field is an object.
                    unsafe { self.0.child(self.0.sexp().$read()) }
                }
            )*

            #[inline(always)]
            pub fn as_ref(self) -> Ref<'g> {
                self.0
            }
        }

        impl<'g> From<$name<'g>> for Ref<'g> {
            fn from(v: $name<'g>) -> Ref<'g> {
                v.0
            }
        }
    };
}

node_view!(Cons { car: car, cdr: cdr, tag: tag });
node_view!(
    /// Byte code: GNU R's BCODESXP, `CONS(code, consts)` given that type
    /// (`do_mkcode`). robigo keeps the code decoded, as `R_bcDecode` gives it
    /// back: GNU R's threaded encoding is never observable (`inspect`
    /// prints a BCODESXP's header alone; `disassemble` and `serialize`
    /// decode it). Made by `robigo_rtbuiltins::bytecode::mk_code`, which
    /// applies `R_bcEncode`'s checks.
    Bytecode {
        /// GNU R's BCODE_CODE: an INTSXP, the version and then each
        /// opcode followed by its operands.
        code: car,
        /// BCODE_CONSTS: the constant pool (a list; cmp.R puts the source
        /// expression first).
        consts: cdr,
        /// BCODE_EXPR (the TAG): R_NilValue unless a loader set it.
        expr: tag
    }
);
node_view!(Clo { formals: car, body: cdr, env: tag });
impl<'g> Clo<'g> {
    /// Whether this closure was JIT-compiled by robigo-rt (keeping its AST
    /// body with `extra::closure::BYTECODE` set, where GNU R replaces BODY
    /// with a BCODESXP).
    #[inline]
    pub fn is_bytecode(self) -> bool {
        // SAFETY: `self.0` is a live CLOSXP bound to the capability.
        unsafe { self.0.sexp().extra() & robigo_heap::extra::closure::BYTECODE != 0 }
    }
}
node_view!(
    /// A promise.
    Prom {
        /// GNU R's PRCODE.
        code: cdr,
        /// GNU R's PRENV: R_NilValue once forced.
        env: tag
    }
);

impl<'g> Prom<'g> {
    /// GNU R's PRVALUE: R_UnboundValue until forced. Panics if the value
    /// is unboxed (`PROMISE_TAG`, [`Prom::is_unboxed`]): that one is read
    /// through `Cx::promise_value`, which boxes it once.
    #[inline]
    pub fn value(self) -> Ref<'g> {
        assert!(!self.is_unboxed(), "robigo: an unboxed promise value is read through Cx::promise_value");
        // SAFETY: a live promise whose PRVALUE is an object (checked above).
        unsafe { self.0.child(self.0.sexp().car()) }
    }

    #[inline]
    pub fn is_unboxed(self) -> bool {
        // SAFETY: a live promise.
        unsafe { self.0.sexp().promise_tag() != 0 }
    }
}
node_view!(EnvRef { enclos: cdr });

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(transparent)]
pub struct ExtPtr<'g>(Ref<'g>);

impl<'g> ExtPtr<'g> {
    #[inline(always)]
    pub fn addr(self) -> *mut std::ffi::c_void {
        // SAFETY: a live EXTPTRSXP: its car is an untraced word.
        unsafe { self.0.sexp().car().as_ptr().cast() }
    }
    #[inline(always)]
    pub fn prot(self) -> Ref<'g> {
        // SAFETY: a live EXTPTRSXP: its cdr is a traced object.
        unsafe { self.0.child(self.0.sexp().cdr()) }
    }
    #[inline(always)]
    pub fn tag(self) -> Ref<'g> {
        // SAFETY: a live EXTPTRSXP: its tag is a traced object.
        unsafe { self.0.child(self.0.sexp().tag()) }
    }
    #[inline(always)]
    pub fn as_ref(self) -> Ref<'g> {
        self.0
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(transparent)]
pub struct AltVec<'g>(Ref<'g>);

impl<'g> AltVec<'g> {
    #[inline(always)]
    pub fn as_ref(self) -> Ref<'g> {
        self.0
    }
}
