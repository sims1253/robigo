//! robigo-rt's own ALTREP classes (GNU R's `altclasses.c`; docs/g3.md
//! §2.4, §8): base's compact integer and real sequences, which `:`,
//! `seq_len` and `seq_along` make, as GNU R's `R_compact_intrange` does.
//!
//! An instance is laid out as every ALTREP object is (robigo-heap): a node
//! of the class's base type with the ALTREP flag, data1 (CAR) the state,
//! data2 (CDR) the expanded vector or R_NilValue, the class (TAG). The
//! class is a class object made here once per isolate: a RAWSXP that holds
//! [`MAGIC`] and the class's number, its ATTRIB GNU R's
//! `list3(class symbol, package symbol, base type)` so that `serialize`
//! and `inspect` read it as GNU R's. An instance carries the header bit
//! `extra::vector::OWN_ALTREP`, which only this module sets: the hot
//! accessors tell robigo's classes from a package's with one more bit test
//! and no call ([`Ref::own_class`]), and the base type names the class.
//! The class object's content (a package class's object is a method table,
//! far longer and starting with function pointers) is checked against it
//! in debug builds.
//!
//! The methods are Rust and run no R code. The reads (length, element,
//! region, sortedness, NA, sum) allocate nothing and are token-free on a
//! `Ref` ([`crate::handle`]'s views); materializing ([`Cx::materialize`],
//! GNU R's `Dataptr`) and duplicating allocate, under `&mut Cx`.
//!
//! As GNU R builds them (`COMPACT_INTSEQ_MUTABLE` undefined), a compact
//! sequence is marked not mutable when made, so every write copies it
//! first, and its serialized state is its info whether it has been
//! expanded or not.
#![allow(unsafe_code)]

use crate::{Cx, Global, Out, RResult, Ref, Root, View};
use robigo_heap::extra::vector::OWN_ALTREP;
use robigo_heap::own_seq;
use robigo_heap::types::*;
use robigo_heap::{AltrepStorage, NA_INTEGER, Sexp};
use std::cell::RefCell;

pub(crate) const MAGIC: [u8; 16] = *b"robigo-altclass\0";
const CLASS_LEN: usize = 24;

/// robigo-rt's own ALTREP classes.
///
/// Class ownership (`extra::vector::OWN_ALTREP`) is decoupled from storage
/// representation ([`AltrepStorage`], `#1273`): `CompactIntseq` and
/// `CompactRealseq` use non-allocating `AltrepStorage::CompactSeq`, whereas
/// `DeferredString` uses allocating `AltrepStorage::DeferredString` and routes
/// through the rooted fallible `&mut Cx` ALTREP tier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnClass {
    CompactIntseq,
    CompactRealseq,
    /// `deferred_string` (base): lazily formatted character vector backed by
    /// a source vector (`data1`) and optional materialized `STRSXP` (`data2`).
    DeferredString,
}

impl OwnClass {
    const ALL: [OwnClass; 3] = [OwnClass::CompactIntseq, OwnClass::CompactRealseq, OwnClass::DeferredString];

    fn index(self) -> usize {
        self as usize
    }

    fn names(self) -> (&'static [u8], &'static [u8]) {
        match self {
            OwnClass::CompactIntseq => (b"compact_intseq", b"base"),
            OwnClass::CompactRealseq => (b"compact_realseq", b"base"),
            OwnClass::DeferredString => (b"deferred_string", b"base"),
        }
    }

    pub fn base_type(self) -> u8 {
        match self {
            OwnClass::CompactIntseq => INTSXP,
            OwnClass::CompactRealseq => REALSXP,
            OwnClass::DeferredString => STRSXP,
        }
    }

    /// The storage representation carried by instances of this own ALTREP
    /// class (`#1273`). Fast paths across Rust, Tier 1 JIT, and C branch on
    /// this layout-generated discriminator rather than `OWN_ALTREP` alone.
    pub const fn storage(self) -> AltrepStorage {
        match self {
            OwnClass::CompactIntseq | OwnClass::CompactRealseq => AltrepStorage::CompactSeq,
            OwnClass::DeferredString => AltrepStorage::DeferredString,
        }
    }

    pub const fn is_compact_seq(self) -> bool {
        matches!(self.storage(), AltrepStorage::CompactSeq)
    }

    pub fn from_names(class: &[u8], package: &[u8], t: u8) -> Option<OwnClass> {
        OwnClass::ALL.into_iter().find(|c| c.names() == (class, package) && c.base_type() == t)
    }
}

/// # Safety
/// `class` is live.
#[inline]
pub(crate) unsafe fn class_of_object(class: Sexp) -> Option<OwnClass> {
    // SAFETY: the caller's contract; a RAWSXP that is not ALTREP has a
    // length word and `len` bytes of data.
    unsafe {
        if class.typ() != RAWSXP || class.is_altrep() || class.std_len() != CLASS_LEN as isize {
            return None;
        }
        let b = std::slice::from_raw_parts(class.std_data() as *const u8, CLASS_LEN);
        if b[..MAGIC.len()] != MAGIC {
            return None;
        }
        OwnClass::ALL.get(b[MAGIC.len()] as usize).copied()
    }
}

// Compact sequence info layout matches `robigo_heap::own_seq`.
const _: () = {
    assert!(own_seq::INFO_LENGTH == 0 && own_seq::INFO_FIRST == 1 && own_seq::INFO_INCREMENT == 2);
    assert!(own_seq::INFO_FIELDS == 3);
};

/// # Safety
/// `x` is live.
#[inline(always)]
pub unsafe fn own_class(x: Sexp) -> Option<OwnClass> {
    // SAFETY: the caller's contract: the header of a live object. `OWN_ALTREP`
    // indicates class ownership (TAG is robigo's RAWSXP class object); storage
    // discriminator selects the representation without dereferencing TAG on hot
    // compact sequences.
    unsafe {
        if !x.is_own_altrep() {
            return None;
        }
        let c = match x.altrep_storage() {
            AltrepStorage::CompactSeq => {
                if x.typ() == INTSXP {
                    OwnClass::CompactIntseq
                } else {
                    OwnClass::CompactRealseq
                }
            }
            AltrepStorage::DeferredString => OwnClass::DeferredString,
            AltrepStorage::Contiguous | AltrepStorage::PackageAltrep => return class_of_object(x.tag()),
        };
        debug_assert_eq!(class_of_object(x.tag()), Some(c), "robigo: an own ALTREP instance of another class");
        Some(c)
    }
}

/// # Safety
/// `x` is a fresh ALTREP node of this module's making, its TAG the class
/// object of `c`.
#[inline]
unsafe fn mark_own(x: Sexp, c: OwnClass) {
    // SAFETY: the caller's contract; `extra` is header state.
    unsafe {
        x.set_extra(x.extra() | OWN_ALTREP);
        x.set_altrep_storage(c.storage());
    }
}

/// A compact sequence's info: length, first element, increment (`REAL0(info)`
/// of data1, a REALSXP of three).
///
/// # Safety
/// `x` is a live compact sequence.
#[inline]
pub unsafe fn compact_info(x: Sexp) -> (usize, f64, f64) {
    // SAFETY: the caller's contract: data1 is the info, a standard REALSXP
    // of three that `new_compact` or `coerce_compact` made with `alloc_copy`,
    // its payload inline.
    unsafe {
        let info = x.car();
        let p = info.inline_data() as *const f64;
        (*p.add(own_seq::INFO_LENGTH) as usize, *p.add(own_seq::INFO_FIRST), *p.add(own_seq::INFO_INCREMENT))
    }
}

/// # Safety
/// `x` is a live instance of one of robigo's classes.
#[inline(always)]
pub unsafe fn expanded(x: Sexp) -> Option<Sexp> {
    // SAFETY: the caller's contract: data2 is R_NilValue or a standard
    // vector of the base type, both live.
    unsafe {
        let e = x.cdr();
        (e.typ() != NILSXP).then_some(e)
    }
}

/// # Safety
/// `x` is a live compact sequence (`x.is_compact_seq()`).
#[inline(always)]
pub unsafe fn own_len(x: Sexp) -> usize {
    // SAFETY: the caller's contract; `x` has `AltrepStorage::CompactSeq`,
    // whose info (inline, as `compact_info` says) has the length first, a
    // whole number below R_XLEN_T_MAX (`compact_intrange`), so it converts
    // exactly.
    unsafe {
        debug_assert!(x.is_compact_seq(), "robigo: own_len called on non-CompactSeq ALTREP");
        (*(x.car().inline_data() as *const f64).add(own_seq::INFO_LENGTH)).to_int_unchecked::<usize>()
    }
}

/// # Safety
/// `x` is a live compact integer sequence, `i` below its length.
#[inline(always)]
pub unsafe fn intseq_elt(x: Sexp, i: usize) -> i32 {
    // SAFETY: the caller's contract.
    unsafe {
        if let Some(e) = expanded(x) {
            return *(e.std_data() as *const i32).add(i);
        }
        // the info's first element and increment, as doubles: an integer
        // sequence's first element is an int and its increment 1 or -1, so
        // each converts exactly (`(int) (n1 + inc * i)`)
        let p = x.car().inline_data() as *const f64;
        let (n1, inc): (i32, i32) =
            ((*p.add(own_seq::INFO_FIRST)).to_int_unchecked(), (*p.add(own_seq::INFO_INCREMENT)).to_int_unchecked());
        n1.wrapping_add(inc.wrapping_mul(i as i32))
    }
}

/// # Safety
/// `x` is a live compact real sequence, `i` below its length.
#[inline(always)]
pub unsafe fn realseq_elt(x: Sexp, i: usize) -> f64 {
    // SAFETY: the caller's contract.
    unsafe {
        if let Some(e) = expanded(x) {
            return *(e.std_data() as *const f64).add(i);
        }
        let (_, n1, inc) = compact_info(x);
        n1 + inc * i as f64
    }
}

pub const SORTED_DECR: i32 = -1;
pub const SORTED_INCR: i32 = 1;

impl<'g> Ref<'g> {
    #[inline]
    pub fn own_class(self) -> Option<OwnClass> {
        // SAFETY: live.
        unsafe { own_class(self.sexp()) }
    }

    /// GNU R's `DATAPTR_OR_NULL(x) != NULL` for an instance of one of
    /// robigo's classes: whether it has been expanded (`Dataptr` ran).
    #[inline]
    pub fn own_is_expanded(self) -> bool {
        assert!(self.own_class().is_some(), "robigo: own_is_expanded of a vector that is not one of robigo's");
        // SAFETY: a live instance.
        unsafe { expanded(self.sexp()).is_some() }
    }

    /// A compact sequence's info, `(length, first, increment)` (data1).
    /// Panics unless this is a `CompactSeq`.
    pub fn compact_info(self) -> (usize, f64, f64) {
        assert!(self.is_compact_seq(), "robigo: compact_info of a vector that is not a compact sequence");
        // SAFETY: a live compact sequence.
        unsafe { compact_info(self.sexp()) }
    }

    pub fn own_is_sorted(self) -> Option<i32> {
        if !self.is_compact_seq() {
            return None;
        }
        let (_, _, inc) = self.compact_info();
        Some(if inc < 0.0 { SORTED_DECR } else { SORTED_INCR })
    }

    pub fn own_no_na(self) -> Option<bool> {
        self.is_compact_seq().then_some(true)
    }

    /// The class's `Sum` (`compact_intseq_Sum`, `compact_realseq_Sum`):
    /// the integer sum when it fits (`Ok(Some(i))`), else the double one
    /// (`Err(d)`); None for any other object.
    // R: altclasses.c:compact_intseq_Sum, compact_realseq_Sum
    pub fn own_sum(self) -> Option<Result<i32, f64>> {
        if !self.is_compact_seq() {
            return None;
        }
        let c = self.own_class()?;
        let (size, n1, inc) = self.compact_info();
        match c {
            OwnClass::CompactIntseq => {
                let (n1, inc) = (n1 as i64 as f64, inc as i32 as f64);
                let size = size as f64;
                let tmp = (size / 2.0) * (n1 + n1 + inc * (size - 1.0));
                // R_INT_MIN is 1 + INT_MIN
                if tmp > i32::MAX as f64 || tmp < (1 + i32::MIN) as f64 { Some(Err(tmp)) } else { Some(Ok(tmp as i32)) }
            }
            OwnClass::CompactRealseq => {
                let size = size as f64;
                Some(Err((size / 2.0) * (n1 + n1 + inc * (size - 1.0))))
            }
            OwnClass::DeferredString => None,
        }
    }
}

// the views of the compact-sequence base types test for `CompactSeq` (`Elt::COMPACT_SEQ`)
const _: () = assert!(<i32 as crate::Elt<'static>>::COMPACT_SEQ && <f64 as crate::Elt<'static>>::COMPACT_SEQ);

#[derive(robigo_heap::Persist)]
struct OwnClasses(RefCell<[Option<Global>; 3]>);
crate::impl_persist_ext!(OwnClasses, "rtcore::OwnClasses");

pub(super) fn restore_after_load(
    cx: &mut Cx,
    restored: &mut crate::persist::RestoredExts,
) -> Result<(), robigo_heap::PersistError> {
    if let Some(classes) = restored.take_tagged::<OwnClasses>()? {
        cx.set_ext(classes);
    }
    Ok(())
}

impl Cx {
    /// The class object of `c`, which [`Cx::make_own_class_object`] has
    /// made. Its global is a root the moving collector updates: read it
    /// after any collection, never keep it across one.
    fn own_class_object(&self, c: OwnClass) -> Sexp {
        let g = self.ext::<OwnClasses>().expect("robigo: the classes are made").0.borrow();
        g[c.index()].as_ref().expect("robigo: the class is made").bind(self).sexp()
    }

    /// Make the class objects of this isolate the first time: all of them
    /// at once, so that a method under `&Cx` can make an instance of
    /// another class ([`Cx::coerce_compact`]).
    #[cold]
    #[inline(never)]
    fn make_own_classes(&mut self) -> RResult<()> {
        if self.ext::<OwnClasses>().is_some_and(|c| c.0.borrow().iter().all(Option::is_some)) {
            self.iso().own_classes_ready.set(true);
            return Ok(());
        }
        for c in OwnClass::ALL {
            self.make_own_class_object(c)?;
        }
        self.iso().own_classes_ready.set(true);
        Ok(())
    }

    fn make_own_class_object(&mut self, c: OwnClass) -> RResult<()> {
        if self.ext::<OwnClasses>().is_none() {
            self.set_ext(OwnClasses(RefCell::new([None, None, None])));
        }
        if self.ext::<OwnClasses>().unwrap().0.borrow()[c.index()].is_some() {
            return Ok(());
        }
        let (cname, pname) = c.names();
        let t = c.base_type();
        let class = self.scope(|cx, s| {
            let o = s.out(cx);
            let r = o.root();
            cx.build(o, |cx| {
                let v = cx.alloc_vector_raw(RAWSXP, CLASS_LEN)?;
                // SAFETY: a fresh RAWSXP of CLASS_LEN bytes, nothing reads it
                // before it is filled.
                unsafe {
                    let b = std::slice::from_raw_parts_mut(v.std_data(), CLASS_LEN);
                    b.fill(0);
                    b[..MAGIC.len()].copy_from_slice(&MAGIC);
                    b[MAGIC.len()] = c.index() as u8;
                }
                // SAFETY: fresh.
                let v = unsafe { Ref::from_sexp(v, cx) };
                let stype: Ref<'_> = cx.alloc_copy(&[t as i32])?.finish().into();
                let l = cx.cons(stype, cx.nil())?;
                let l = cx.cons(cx.install(pname)?.as_ref(), l)?;
                let l = cx.cons(cx.install(cname)?.as_ref(), l)?;
                // SAFETY: the fresh vector and its fresh attribute list.
                unsafe { v.sexp().set_attrib(l.sexp()) };
                Ok(v)
            })?;
            let g = cx.global(r.bind(cx));
            Ok::<_, crate::RError>(g)
        })?;
        self.ext::<OwnClasses>().unwrap().0.borrow_mut()[c.index()] = Some(class);
        Ok(())
    }

    /// `new_compact_intseq(n, n1, inc)` / `new_compact_realseq`: the
    /// scalar for `n == 1`, else a compact sequence marked not mutable.
    // R: altclasses.c:new_compact_intseq, new_compact_realseq
    fn new_compact(&mut self, c: OwnClass, n: usize, n1: f64, inc: f64, out: Out<'_>) -> RResult<()> {
        debug_assert!(c.is_compact_seq(), "new_compact called with non-CompactSeq class {c:?}");
        if n == 1 {
            return match c {
                OwnClass::CompactIntseq => self.build(out, |cx| Ok(cx.alloc_copy(&[n1 as i32])?.finish().into())),
                OwnClass::CompactRealseq => self.build(out, |cx| Ok(cx.alloc_copy(&[n1])?.finish().into())),
                OwnClass::DeferredString => unreachable!(),
            };
        }
        self.make_own_classes()?;
        let t = c.base_type();
        let res = out.root();
        self.build(out, |cx| {
            let info: Ref<'_> = cx.alloc_copy(&[n as f64, n1, inc])?.finish().into();
            // (read in the closure: a retry follows a collection, which may
            // have moved the class object)
            let class = cx.own_class_object(c);
            // SAFETY: the class object is held by a global (immortal for
            // this isolate's life) and `info` is fresh; the flag is set
            // before anything can collect, so every collection reads the
            // object as ALTREP (data1, data2, class).
            unsafe {
                let x = cx.alloc_node_raw(t, info.sexp(), cx.nil().sexp(), class)?;
                x.set_flag(robigo_heap::flags::ALTREP, true);
                mark_own(x, c);
                Ok(Ref::from_sexp(x, cx))
            }
        })?;
        // MARK_NOT_MUTABLE: force duplicate on modify
        // SAFETY: the fresh, rooted instance.
        unsafe { crate::env::chain::mark_not_mutable(res.bind(self).sexp()) };
        Ok(())
    }

    /// Ensure all runtime-owned ALTREP class objects exist in this isolate
    /// so `&Cx` paths (like `attrib::get_attrib` returning compact `row.names`)
    /// can allocate compact sequences without `&mut Cx`.
    #[inline(always)]
    pub fn ensure_own_classes(&mut self) -> RResult<()> {
        if self.iso().own_classes_ready.get() {
            return Ok(());
        }
        self.make_own_classes()
    }

    /// Construct a compact `n1:n2` sequence under `&Cx` (for `get_attrib` of
    /// compact `row.names`). Returns a standard scalar when `n == 1` and an
    /// empty integer vector when `n == 0`. Falls back to a standard vector if
    /// `OwnClasses` has not been initialized yet in this isolate.
    // R: altclasses.c:R_compact_intrange
    #[cold]
    #[inline(never)]
    pub fn compact_intrange_ref<'g>(&'g self, n1: i64, n2: i64) -> Result<Ref<'g>, crate::NeedGc> {
        let n = if n1 <= n2 { n2 - n1 + 1 } else { n1 - n2 + 1 } as usize;
        if n == 0 {
            return Ok(self.alloc_vector::<i32>(0)?.finish().into());
        }
        let inc = if n1 <= n2 { 1.0 } else { -1.0 };
        let (min, max) = (i32::MIN as i64, i32::MAX as i64);
        let is_real = n1 <= min || n1 > max || n2 <= min || n2 > max;
        if n == 1 {
            return if is_real {
                Ok(self.alloc_copy(&[n1 as f64])?.finish().into())
            } else {
                Ok(self.alloc_copy(&[n1 as i32])?.finish().into())
            };
        }
        let c = if is_real { OwnClass::CompactRealseq } else { OwnClass::CompactIntseq };
        let class =
            self.ext::<OwnClasses>().and_then(|oc| oc.0.borrow()[c.index()].as_ref().map(|g| g.bind(self).sexp()));
        let Some(class) = class else {
            return if is_real {
                Ok(self.alloc_with(n, |i| n1 as f64 + inc * i as f64)?.finish().into())
            } else {
                let inc_i = inc as i64;
                Ok(self.alloc_with(n, |i| (n1 + inc_i * i as i64) as i32)?.finish().into())
            };
        };
        let info: Ref<'g> = self.alloc_copy(&[n as f64, n1 as f64, inc])?.finish().into();
        // SAFETY: `info` is fresh, `class` is held by a global of this isolate,
        // and ALTREP + OWN_ALTREP + CompactSeq storage are set before any GC.
        unsafe {
            let x = self.alloc_node_raw(c.base_type(), info.sexp(), self.nil().sexp(), class)?;
            x.set_flag(robigo_heap::flags::ALTREP, true);
            mark_own(x, c);
            crate::env::chain::mark_not_mutable(x);
            Ok(Ref::from_sexp(x, self))
        }
    }

    /// Construct a runtime-owned allocating `deferred_string` ALTREP (`STRSXP`,
    /// `OWN_ALTREP` + `AltrepStorage::DeferredString`, `#1273`) backed by an
    /// `INTSXP` or `REALSXP` source vector `src` (standard or `CompactSeq`),
    /// capturing current `scipen` and `OutDec` options in `data1 = CONS(src, info)`
    /// matching GNU R 4.6.2's `R_deferred_coerceToString`.
    // R: altclasses.c:R_deferred_coerceToString
    pub fn new_deferred_string(&mut self, src: Root<'_>, out: Out<'_>) -> RResult<()> {
        self.new_deferred_string_with_info(src, None, out)
    }

    /// Construct a `deferred_string` ALTREP with an optional pre-built `info`
    /// (`ScalarInteger(scipen)` with optional `"OutDec"` attribute), matching
    /// GNU R's `R_deferred_coerceToString(v, info)` used by `unserialize` and
    /// `deferred_string_Extract_subset`.
    // R: altclasses.c:R_deferred_coerceToString
    #[cold]
    #[inline(never)]
    pub fn new_deferred_string_with_info(
        &mut self,
        src: Root<'_>,
        info: Option<Root<'_>>,
        out: Out<'_>,
    ) -> RResult<()> {
        let st = src.bind(self).sexptype();
        if !matches!(st, INTSXP | REALSXP) {
            return Err(self.error("unsupported type for deferred string coercion"));
        }
        // R: altclasses.c:R_deferred_coerceToString — capture must make `src`
        // immutable so subsequent writes copy `src` rather than mutating our
        // backing data1 underneath the wrapper.
        // SAFETY: `src` is a live rooted vector of this isolate.
        unsafe { crate::env::chain::mark_not_mutable(src.bind(self).sexp()) };
        self.make_own_classes()?;
        let res = out.root();
        let scipen = self.scipen();
        let out_dec = self.out_dec();
        self.build(out, |cx| {
            let info_ref: Ref<'_> = match info {
                Some(ir) => ir.bind(cx),
                None => {
                    let mut iv = cx.alloc_copy(&[scipen])?;
                    if &*out_dec != b"." {
                        let enc = if out_dec.is_ascii() { crate::Encoding::Native } else { crate::Encoding::Utf8 };
                        let dec_str = cx.mk_string(&out_dec, enc)?;
                        let sym = cx.install(b"OutDec")?;
                        let al = cx.cons_tagged(dec_str, cx.nil(), sym)?;
                        iv.set_attrib(al);
                    }
                    iv.finish().into()
                }
            };
            let state = cx.cons(src.bind(cx), info_ref)?;
            let class = cx.own_class_object(OwnClass::DeferredString);
            // SAFETY: `state` is fresh (`CONS(src, info)`), `class` is held by
            // a global, and ALTREP + OWN_ALTREP + DeferredString storage are
            // set before any safepoint.
            unsafe {
                let x = cx.alloc_node_raw(STRSXP, state.sexp(), cx.nil().sexp(), class)?;
                x.set_flag(robigo_heap::flags::ALTREP, true);
                mark_own(x, OwnClass::DeferredString);
                Ok(Ref::from_sexp(x, cx))
            }
        })?;
        let _ = res;
        Ok(())
    }

    /// Return `(arg, info)` for an unexpanded `DeferredString` ALTREP (`data1 = CONS(arg, info)`),
    /// or `None` if `x` is not a `DeferredString` or is already fully expanded.
    #[inline]
    pub fn deferred_string_arg_and_info<'g>(&'g self, x: Ref<'g>) -> Option<(Ref<'g>, Ref<'g>)> {
        if x.own_class() != Some(OwnClass::DeferredString) {
            return None;
        }
        // SAFETY: `x` is a live `DeferredString`; `car()` is either `R_NilValue`
        // (fully expanded) or `CONS(arg, info)`.
        let state = unsafe { Ref::from_sexp(x.sexp().car(), self) };
        let c = state.as_cons()?;
        Some((c.car(), c.cdr()))
    }

    /// GNU R's `DEFERRED_STRING_FIXUP_ARG_ATTRIBS(state)` + return `state` for
    /// `Serialized_state` and `Inspect`. Returns `Ok(true)` and writes `state`
    /// to `out` when unexpanded, or `Ok(false)` when already fully expanded.
    // R: altclasses.c:deferred_string_Serialized_state, DEFERRED_STRING_FIXUP_ARG_ATTRIBS
    #[cold]
    #[inline(never)]
    pub fn deferred_string_fixup_and_state(&mut self, x: Root<'_>, out: Out<'_>) -> RResult<bool> {
        let Some((arg_has_attr, state_is_cons)) = ({
            let xv = x.bind(self);
            // SAFETY: `x` is a live `DeferredString`.
            let state = unsafe { Ref::from_sexp(xv.sexp().car(), self) };
            state.as_cons().map(|c| (c.car().attrib().is_some_and(|a| a.sexptype() != NILSXP), true))
        }) else {
            return Ok(false);
        };
        debug_assert!(state_is_cons);
        if arg_has_attr {
            self.scope(|cx, s| {
                // SAFETY: `x` is a live unexpanded `DeferredString`.
                let state = s.root(cx, unsafe { Ref::from_sexp(x.bind(cx).sexp().car(), cx) });
                let arg = s.root(cx, state.bind(cx).as_cons().unwrap().car());
                let dup = s.capture(cx, |cx, o| cx.shallow_duplicate(arg, o))?;
                let nil = s.root(cx, cx.nil());
                cx.set_attrib_list(dup, nil);
                cx.set_car(state, dup);
                Ok(())
            })?;
        }
        // SAFETY: `x` is a live unexpanded `DeferredString`.
        let state = unsafe { Ref::from_sexp(x.bind(self).sexp().car(), self) };
        out.set(self, state);
        Ok(true)
    }

    /// Length of a `DeferredString` ALTREP: `data2`'s length once materialized
    /// (since `data1` is released on materialization), else `CAR(data1)`'s length.
    pub(crate) fn deferred_string_len(&mut self, x: Root<'_>) -> RResult<usize> {
        {
            let xv = x.bind(self);
            debug_assert_eq!(xv.altrep_storage(), AltrepStorage::DeferredString);
            // SAFETY: `x` is a live `DeferredString` ALTREP; once expanded,
            // `data2` (`cdr`) is a standard STRSXP holding the authoritative length.
            if let Some(exp) = unsafe { expanded(xv.sexp()) } {
                // SAFETY: `exp` is a live standard STRSXP vector of this isolate.
                return Ok(unsafe { exp.std_len() as usize });
            }
            // SAFETY: unexpanded `DeferredString` holds `CONS(arg, info)` in `car()`.
            let state = unsafe { Ref::from_sexp(xv.sexp().car(), self) };
            let arg = state.as_cons().expect("robigo: unexpanded deferred_string state is a cons cell").car();
            if let Some(n) = arg.len() {
                return Ok(n);
            }
        }
        self.scope(|cx, s| {
            // SAFETY: `x` is rooted; re-read `CAR(data1)` under `cx`.
            let state = unsafe { Ref::from_sexp(x.bind(cx).sexp().car(), cx) };
            let arg = s.root(cx, state.as_cons().unwrap().car());
            cx.altrep_length(arg)
        })
    }

    // R: altclasses.c:deferred_string_No_NA
    pub(crate) fn deferred_string_no_na(&mut self, x: Root<'_>) -> RResult<bool> {
        let Some((arg, _)) = self.deferred_string_arg_and_info(x.bind(self)) else {
            return Ok(false);
        };
        if arg.known_no_na() {
            return Ok(true);
        }
        if arg.needs_rooted_altrep() {
            return self.scope(|cx, s| {
                let (arg_r, _) = cx.deferred_string_arg_and_info(x.bind(cx)).unwrap();
                let ar = s.root(cx, arg_r);
                cx.altrep_no_na(ar)
            });
        }
        Ok(false)
    }

    /// Format element `i` of a `DeferredString` ALTREP whose length `len` the
    /// caller has already resolved (avoiding repeated `deferred_string_len`
    /// calls in materialization/duplication loops).
    ///
    /// The returned `CHARSXP` is unrooted: it stays valid only until the next
    /// allocation (the collector moves), so callers must root it (`s.root` /
    /// `s.capture`, or route through [`Cx::altstring_elt_root`]) before
    /// anything else allocates.
    pub(crate) fn deferred_string_elt_of_len(&mut self, x: Root<'_>, i: usize, len: usize) -> RResult<Sexp> {
        debug_assert!(i < len);
        // Fast path if already materialized into data2.
        {
            let xv = x.bind(self);
            // SAFETY: `x` is a live `DeferredString` ALTREP.
            if let Some(exp) = unsafe { expanded(xv.sexp()) } {
                // SAFETY: `exp` is a live standard STRSXP of length `len`, `i < len`.
                return Ok(unsafe { *(exp.std_data() as *const Sexp).add(i) });
            }
        }
        self.scope(|cx, s| {
            // SAFETY: `x` is a live unexpanded `DeferredString`; `car()` is `CONS(arg, info)`.
            let state = unsafe { Ref::from_sexp(x.bind(cx).sexp().car(), cx) };
            let cell = state.as_cons().expect("robigo: unexpanded deferred_string state is a cons cell");
            let arg_ref = cell.car();
            let info_ref = cell.cdr();
            let st = arg_ref.sexptype();
            match st {
                INTSXP => {
                    let v = if arg_ref.needs_rooted_altrep() {
                        let d1 = s.root(cx, arg_ref);
                        cx.altinteger_elt(d1, i)?
                    } else {
                        arg_ref.as_vector::<i32>().expect("INTSXP source").get(i)
                    };
                    if v == NA_INTEGER {
                        return Ok(cx.na_string().as_ref().sexp());
                    }
                    let mut tmp = [0u8; 12];
                    let bytes = format_i32_bytes(v, &mut tmp);
                    let o = s.out(cx);
                    let r = o.root();
                    cx.build(o, |cx| Ok(cx.mk_char(bytes, crate::Encoding::Native)?.into()))?;
                    Ok(r.bind(cx).sexp())
                }
                REALSXP => {
                    let scipen = info_ref.as_vector::<i32>().filter(|v| !v.is_empty()).map_or(0, |v| v.get(0));
                    let dec = deferred_info_outdec(info_ref);
                    let v = if arg_ref.needs_rooted_altrep() {
                        let d1 = s.root(cx, arg_ref);
                        cx.altreal_elt(d1, i)?
                    } else {
                        arg_ref.as_vector::<f64>().expect("REALSXP source").get(i)
                    };
                    if robigo_text::is_na(v) {
                        return Ok(cx.na_string().as_ref().sexp());
                    }
                    if let Some(m) = cx.decimal_mark_warning(&dec) {
                        cx.warning(m)?;
                    }
                    let mut buf = Vec::with_capacity(32);
                    format_real_scipen(&mut buf, v, &dec, scipen);
                    let enc = if buf.is_ascii() { crate::Encoding::Native } else { crate::Encoding::Utf8 };
                    let o = s.out(cx);
                    let r = o.root();
                    cx.build(o, |cx| Ok(cx.mk_char(&buf, enc)?.into()))?;
                    Ok(r.bind(cx).sexp())
                }
                _ => Err(cx.error("unsupported type for deferred string coercion")),
            }
        })
    }

    /// Format element `i` of a `DeferredString` ALTREP as a `CHARSXP` (allocating
    /// under `&mut Cx`, or reading the materialized `data2` cache).
    ///
    /// The returned `CHARSXP` is unrooted: it stays valid only until the next
    /// allocation (the collector moves), so callers must root it (`s.root` /
    /// `s.capture`, or route through [`Cx::altstring_elt_root`]) before
    /// anything else allocates.
    pub(crate) fn deferred_string_elt(&mut self, x: Root<'_>, i: usize) -> RResult<Sexp> {
        let len = self.deferred_string_len(x)?;
        if i >= len {
            return Err(self.error("subscript out of bounds"));
        }
        self.deferred_string_elt_of_len(x, i, len)
    }

    #[cold]
    #[inline(never)]
    fn materialize_deferred_string_vec<'s>(&mut self, s: crate::Scope<'s>, x: Root<'_>, n: usize) -> RResult<Root<'s>> {
        let (arg_rooted, arg_ty, scipen, dec) = {
            let Some((arg, info)) = self.deferred_string_arg_and_info(x.bind(self)) else {
                return Err(self.error("robigo: deferred_string state missing during materialization"));
            };
            let scipen = info.as_vector::<i32>().filter(|v| !v.is_empty()).map_or(0, |v| v.get(0));
            let dec = deferred_info_outdec(info);
            (arg.needs_rooted_altrep(), arg.sexptype(), scipen, dec)
        };
        if arg_rooted || (arg_ty == REALSXP && self.decimal_mark_warning(&dec).is_some()) {
            let ans =
                s.capture(self, |cx, o| cx.build(o, |cx| Ok(cx.alloc_vector::<crate::Char<'_>>(n)?.finish().into())))?;
            self.fill_deferred_string(x, n, ans)?;
            return Ok(ans);
        }
        let o = s.out(self);
        let ans = o.root();
        let mut buf = if arg_ty == REALSXP { Vec::with_capacity(32) } else { Vec::new() };
        self.fill_strings(o, n, |cx, fill| {
            let (arg, _) = cx
                .deferred_string_arg_and_info(x.bind(cx))
                .expect("robigo: unexpanded deferred_string during fill_strings");
            let na = cx.na_string();
            match arg_ty {
                INTSXP => {
                    let mut tmp = [0u8; 12];
                    if arg.is_compact_seq() {
                        let (_, n1, inc) = arg.compact_info();
                        let (n1, inc) = (n1 as i64, inc as i64);
                        for i in fill.start()..n {
                            let v = (n1 + (i as i64) * inc) as i32;
                            let ch = if v == NA_INTEGER {
                                Ok(na)
                            } else {
                                cx.mk_char(format_i32_bytes(v, &mut tmp), crate::Encoding::Native)
                            };
                            if fill.put(i, ch)? {
                                return Ok(Ok(()));
                            }
                        }
                    } else if let Some(xs) = arg.as_vector::<i32>().and_then(|v| v.dataptr_or_null()) {
                        for i in fill.start()..n {
                            let v = xs[i];
                            let ch = if v == NA_INTEGER {
                                Ok(na)
                            } else {
                                cx.mk_char(format_i32_bytes(v, &mut tmp), crate::Encoding::Native)
                            };
                            if fill.put(i, ch)? {
                                return Ok(Ok(()));
                            }
                        }
                    } else {
                        let iv = arg.as_vector::<i32>().expect("INTSXP source");
                        for i in fill.start()..n {
                            let v = iv.get(i);
                            let ch = if v == NA_INTEGER {
                                Ok(na)
                            } else {
                                cx.mk_char(format_i32_bytes(v, &mut tmp), crate::Encoding::Native)
                            };
                            if fill.put(i, ch)? {
                                return Ok(Ok(()));
                            }
                        }
                    }
                }
                REALSXP => {
                    if arg.is_compact_seq() {
                        let (_, n1, inc) = arg.compact_info();
                        for i in fill.start()..n {
                            let v = n1 + (i as f64) * inc;
                            let ch = if robigo_text::is_na(v) {
                                Ok(na)
                            } else {
                                buf.clear();
                                format_real_scipen(&mut buf, v, &dec, scipen);
                                let enc = if buf.is_ascii() { crate::Encoding::Native } else { crate::Encoding::Utf8 };
                                cx.mk_char(&buf, enc)
                            };
                            if fill.put(i, ch)? {
                                return Ok(Ok(()));
                            }
                        }
                    } else if let Some(xs) = arg.as_vector::<f64>().and_then(|v| v.dataptr_or_null()) {
                        for i in fill.start()..n {
                            let v = xs[i];
                            let ch = if robigo_text::is_na(v) {
                                Ok(na)
                            } else {
                                buf.clear();
                                format_real_scipen(&mut buf, v, &dec, scipen);
                                let enc = if buf.is_ascii() { crate::Encoding::Native } else { crate::Encoding::Utf8 };
                                cx.mk_char(&buf, enc)
                            };
                            if fill.put(i, ch)? {
                                return Ok(Ok(()));
                            }
                        }
                    } else {
                        let rv = arg.as_vector::<f64>().expect("REALSXP source");
                        for i in fill.start()..n {
                            let v = rv.get(i);
                            let ch = if robigo_text::is_na(v) {
                                Ok(na)
                            } else {
                                buf.clear();
                                format_real_scipen(&mut buf, v, &dec, scipen);
                                let enc = if buf.is_ascii() { crate::Encoding::Native } else { crate::Encoding::Utf8 };
                                cx.mk_char(&buf, enc)
                            };
                            if fill.put(i, ch)? {
                                return Ok(Ok(()));
                            }
                        }
                    }
                }
                _ => return Ok(Err(crate::Diag::error("unsupported type for deferred string coercion"))),
            }
            Ok(Ok(()))
        })?;
        Ok(ans)
    }

    #[cold]
    #[inline(never)]
    fn fill_deferred_string(&mut self, x: Root<'_>, n: usize, ans: Root<'_>) -> RResult<()> {
        for i in 0..n {
            self.scope(|cx, t| {
                let ch = cx.deferred_string_elt_of_len(x, i, n)?;
                // SAFETY: `ch` is a freshly returned live CHARSXP of this isolate.
                let ch_root = t.root(cx, unsafe { Ref::from_sexp(ch, cx) });
                cx.owned_list(ans)?.set(i, ch_root);
                Ok(())
            })?;
        }
        Ok(())
    }

    pub(crate) fn deferred_string_set_elt(&mut self, x: Root<'_>, i: usize, v: Root<'_>) -> RResult<()> {
        let len = self.deferred_string_len(x)?;
        if i >= len {
            return Err(self.error("subscript out of bounds"));
        }
        self.materialize(x)?;
        self.scope(|cx, s| {
            // SAFETY: materialized `DeferredString` holds a standard STRSXP in `cdr()`.
            let exp_ref = unsafe { Ref::from_sexp(x.bind(cx).sexp().cdr(), cx) };
            let exp = s.root(cx, exp_ref);
            cx.owned_list(exp)?.set(i, v);
            Ok(())
        })
    }

    // R: altclasses.c:R_compact_intrange
    pub fn compact_intrange(&mut self, n1: i64, n2: i64, out: Out<'_>) -> RResult<()> {
        let n = if n1 <= n2 { n2 - n1 + 1 } else { n1 - n2 + 1 };
        if n >= crate::R_XLEN_T_MAX {
            return Err(self.error("result would be too long a vector"));
        }
        let inc = if n1 <= n2 { 1.0 } else { -1.0 };
        let (min, max) = (i32::MIN as i64, i32::MAX as i64);
        if n1 <= min || n1 > max || n2 <= min || n2 > max {
            self.new_compact(OwnClass::CompactRealseq, n as usize, n1 as f64, inc, out)
        } else {
            self.new_compact(OwnClass::CompactIntseq, n as usize, n1 as f64, inc, out)
        }
    }

    // R: altclasses.c:compact_intseq_Unserialize, compact_realseq_Unserialize
    pub fn compact_unserialize(&mut self, c: OwnClass, n: usize, n1: f64, inc: f64, out: Out<'_>) -> RResult<()> {
        if inc != 1.0 && inc != -1.0 {
            let msg = match c {
                OwnClass::CompactIntseq => {
                    format!("compact sequences with increment {} not supported yet", inc as i32)
                }
                OwnClass::CompactRealseq => format!("compact sequences with increment {inc:.6} not supported yet"),
                OwnClass::DeferredString => return Err(self.error("cannot unserialize deferred_string as compact")),
            };
            return Err(self.error(&msg));
        }
        let n1 = match c {
            OwnClass::CompactIntseq => n1 as i32 as f64,
            OwnClass::CompactRealseq => n1,
            OwnClass::DeferredString => return Err(self.error("cannot unserialize deferred_string as compact")),
        };
        self.new_compact(c, n, n1, inc, out)
    }

    /// `coerceVector`'s `ALTREP_COERCE` under `&Cx`: the class's `Coerce`
    /// of a compact integer sequence to double, returning a `CompactRealseq`
    /// (or scalar `REALSXP` for `n == 1`) computed from `(n, n1, inc)`, marked
    /// not mutable.
    ///
    /// When `x` is unexpanded, returns an **unexpanded** `CompactRealseq` in
    /// O(1) without allocating `8*n` bytes. When `x` was already expanded
    /// (e.g. a non-ALTREP-aware builtin whose `materialize_args` expanded `x`
    /// and now expects `as_slice()`), keeps it expanded so `&Cx` slice readers
    /// never panic, computing elements from `(n, n1, inc)` to match GNU R 4.6.2
    /// (ignoring `data2`).
    // R: coerce.c:coerceVector, altclasses.c:compact_intseq_Coerce
    pub fn coerce_compact<'g>(&'g self, x: Ref<'g>, t: u8) -> Result<Option<Ref<'g>>, crate::NeedGc> {
        if x.own_class() != Some(OwnClass::CompactIntseq)
            || t != REALSXP
            || x.attrib().is_some_and(|a| a.sexptype() != NILSXP)
        {
            return Ok(None);
        }
        let (n, n1, inc) = x.compact_info();
        if n != 1 && inc != 1.0 && inc != -1.0 {
            return Ok(None);
        }
        let (n1, inc) = (n1 as i32 as f64, inc as i32 as f64);
        if n == 1 {
            return Ok(Some(self.alloc_copy(&[n1])?.finish().into()));
        }
        let info: Ref<'g> = self.alloc_copy(&[n as f64, n1, inc])?.finish().into();
        let exp: Sexp = if x.own_is_expanded() {
            let e: Ref<'g> = self.alloc_with(n, |i| n1 + inc * i as f64)?.finish().into();
            e.sexp()
        } else {
            self.nil().sexp()
        };
        // (made with the integer class, which `x` is an instance of)
        let class = self.own_class_object(OwnClass::CompactRealseq);
        // SAFETY: fresh `info`, optional expansion, and the immortal class
        // object of this heap; the flag is set before anything can collect.
        unsafe {
            let y = self.alloc_node_raw(REALSXP, info.sexp(), exp, class)?;
            y.set_flag(robigo_heap::flags::ALTREP, true);
            mark_own(y, OwnClass::CompactRealseq);
            crate::env::chain::mark_not_mutable(y);
            Ok(Some(Ref::from_sexp(y, self)))
        }
    }

    /// Rooted `compact_intseq_Coerce` to `CompactRealseq` for attribute-free
    /// `CompactIntseq` → `REALSXP` coercion in `coerce_vector_with`.
    ///
    /// When `x` is unexpanded, returns an **unexpanded** `CompactRealseq` (or
    /// scalar `REALSXP` for `n == 1`) in O(1) without allocating `8*n` bytes.
    /// When `x` was already expanded (e.g. a non-ALTREP-aware builtin whose
    /// `materialize_args` expanded `x` and now expects `as_slice()`), allocates
    /// the `n`-element `REALSXP` expansion via [`Cx::alloc_rooted`] so due
    /// collections run before any large allocation (preventing
    /// `large_while_due` overshoot), filling elements from `(n, n1, inc)` to
    /// match GNU R 4.6.2 (ignoring `data2`).
    // R: coerce.c:coerceVector, altclasses.c:compact_intseq_Coerce
    pub fn coerce_compact_to_real(&mut self, x: Root<'_>, out: Out<'_>) -> RResult<()> {
        let (expanded, n, n1_raw, inc_raw) = {
            let r = x.bind(self);
            let (n, n1, inc) = r.compact_info();
            (r.own_is_expanded(), n, n1, inc)
        };
        if n == 1 {
            let n1 = n1_raw as i32 as f64;
            return self.build(out, |cx| Ok(cx.alloc_copy(&[n1])?.finish().into()));
        }
        if inc_raw != 1.0 && inc_raw != -1.0 {
            return Err(self.error(&format!("compact sequences with increment {inc_raw:.6} not supported yet")));
        }
        let (n1, inc) = (n1_raw as i32 as f64, inc_raw as i32 as f64);
        if !expanded {
            return self.new_compact(OwnClass::CompactRealseq, n, n1, inc, out);
        }
        self.ensure_own_classes()?;
        self.scope(|cx, s| {
            let o = s.out(cx);
            let v = o.root();
            let mut e = cx.alloc_rooted::<f64>(n)?;
            for (i, d) in e.as_mut_slice().iter_mut().enumerate() {
                *d = n1 + inc * i as f64;
            }
            let c = e.cx();
            o.set(c, e.finish());
            cx.build(out, |cx| {
                let info: Ref<'_> = cx.alloc_copy(&[n as f64, n1, inc])?.finish().into();
                let class = cx.own_class_object(OwnClass::CompactRealseq);
                // SAFETY: fresh `info`, rooted `v` (`data2`), and the immortal
                // class object of this heap; flags are set before any GC.
                unsafe {
                    let y = cx.alloc_node_raw(REALSXP, info.sexp(), v.bind(cx).sexp(), class)?;
                    y.set_flag(robigo_heap::flags::ALTREP, true);
                    mark_own(y, OwnClass::CompactRealseq);
                    crate::env::chain::mark_not_mutable(y);
                    Ok(Ref::from_sexp(y, cx))
                }
            })
        })
    }

    /// Always-lazy `compact_intseq_Coerce` to `CompactRealseq` (for
    /// `as.double` / `as.numeric`), returning an unexpanded `CompactRealseq`
    /// (or scalar `REALSXP` for `n == 1`) directly from `(n, n1, inc)` even if
    /// the source `CompactIntseq` was previously expanded. Matches GNU R 4.6.2
    /// (where `COMPACT_INTSEQ_MUTABLE` is undefined).
    // R: altclasses.c:compact_intseq_Coerce, altclasses.c:new_compact_realseq
    pub fn coerce_compact_to_real_lazy(&mut self, x: Root<'_>, out: Out<'_>) -> RResult<()> {
        let (n, n1, inc) = x.bind(self).compact_info();
        if n != 1 && inc != 1.0 && inc != -1.0 {
            return Err(self.error(&format!("compact sequences with increment {inc:.6} not supported yet")));
        }
        let (n1, inc) = (n1 as i32 as f64, inc as i32 as f64);
        self.new_compact(OwnClass::CompactRealseq, n, n1, inc, out)
    }

    /// GNU R's `DATAPTR(x)` of an instance of one of robigo's classes: its
    /// expanded vector, made (and kept as data2) the first time, as the
    /// class's `Dataptr` does. Anything else is left alone. Afterwards
    /// `as_slice` of the view reads the expansion.
    // R: altclasses.c:compact_intseq_Dataptr, compact_realseq_Dataptr, deferred_string_Dataptr
    pub fn materialize(&mut self, x: Root<'_>) -> RResult<()> {
        let r = x.bind(self);
        let Some(c) = r.own_class() else { return Ok(()) };
        if r.own_is_expanded() {
            return Ok(());
        }
        if c == OwnClass::DeferredString {
            let n = self.deferred_string_len(x)?;
            return self.scope(|cx, s| {
                let ans = cx.materialize_deferred_string_vec(s, x, n)?;
                // SAFETY: the rooted instance and its rooted expansion, of this
                // heap; store expansion in `data2` (`cdr`) and release `data1`
                // (`car`) matching GNU R's `deferred_string_Dataptr`.
                unsafe {
                    let sx = x.bind(cx).sexp();
                    sx.set_cdr(ans.bind(cx).sexp());
                    sx.set_car(cx.nil().sexp());
                    sx.mark_altrep_expanded();
                }
                Ok(())
            });
        }
        let (n, n1, inc) = r.compact_info();
        self.scope(|cx, s| {
            let o = s.out(cx);
            let v = o.root();
            // allocVector, which may collect first (docs/g3.md §3 item 3:
            // a large `&Cx` request while a collection is due is a bug)
            match c {
                OwnClass::CompactIntseq => {
                    let (n1, inc) = (n1 as i64, inc as i64);
                    let mut e = cx.alloc_rooted::<i32>(n)?;
                    for (i, d) in e.as_mut_slice().iter_mut().enumerate() {
                        *d = (n1 + inc * i as i64) as i32;
                    }
                    let c = e.cx();
                    o.set(c, e.finish());
                }
                OwnClass::CompactRealseq => {
                    let mut e = cx.alloc_rooted::<f64>(n)?;
                    for (i, d) in e.as_mut_slice().iter_mut().enumerate() {
                        *d = n1 + inc * i as f64;
                    }
                    let c = e.cx();
                    o.set(c, e.finish());
                }
                OwnClass::DeferredString => unreachable!(),
            }
            // SET_COMPACT_SEQ_EXPANDED(x, val)
            // SAFETY: the rooted instance and its rooted expansion, of this
            // heap; the store keeps the barrier and the counts.
            unsafe { x.bind(cx).sexp().set_cdr(v.bind(cx).sexp()) };
            Ok(())
        })
    }

    /// [`Cx::materialize`] of each instance of robigo's classes among the
    /// elements of the lists (VECSXP, EXPRSXP), pairlists and calls under
    /// `x`, to `depth` levels (`None`: all): what a builtin whose GNU R
    /// counterpart walks into list elements and reads them through
    /// `INTEGER` and `REAL` does first (bind.c's answers, deparse.c's
    /// vectors). Its entry has already materialized `x` itself. Nothing is
    /// rooted or allocated when there is nothing to expand.
    // R: bind.c:IntegerAnswer, RealAnswer, ...; deparse.c:vector2buff
    pub fn materialize_nested(&mut self, x: Root<'_>, depth: Option<usize>) -> RResult<()> {
        if !has_unexpanded(x.bind(self), depth) {
            return Ok(());
        }
        self.materialize_nested_slow(x, depth)
    }

    #[cold]
    fn materialize_nested_slow(&mut self, x: Root<'_>, depth: Option<usize>) -> RResult<()> {
        if depth == Some(0) {
            return Ok(());
        }
        let below = depth.map(|d| d - 1);
        self.scope(|cx, s| {
            match x.bind(cx).view() {
                View::List(_) | View::Expr(_) => {
                    let n = x.bind(cx).len().unwrap_or(0);
                    for i in 0..n {
                        // (bound afresh: a materialization may move the list)
                        let e = match x.bind(cx).view() {
                            View::List(v) | View::Expr(v) => v.get(i),
                            _ => unreachable!(),
                        };
                        if has_unexpanded_here(e, below) {
                            let e = s.root(cx, e);
                            cx.materialize(e)?;
                            cx.materialize_nested(e, below)?;
                        }
                    }
                }
                View::Pairlist(_) | View::Lang(_) | View::Dots(_) => {
                    let mut cell = s.root(cx, x.bind(cx));
                    while let Some(c) = cell.bind(cx).as_cons() {
                        let e = c.car();
                        if has_unexpanded_here(e, below) {
                            let e = s.root(cx, e);
                            cx.materialize(e)?;
                            cx.materialize_nested(e, below)?;
                        }
                        let next = cell.bind(cx).as_cons().unwrap().cdr();
                        cell = s.root(cx, next);
                    }
                }
                _ => {}
            }
            Ok(())
        })
    }

    /// [`Cx::materialize`] of each of `args` that is a runtime-owned ALTREP
    /// (`CompactSeq` or `DeferredString`): what a builtin whose GNU R
    /// counterpart reads its arguments through `DATAPTR` (`INTEGER`, `REAL`,
    /// `STRING_PTR_RO`, ...) does first.
    #[inline(always)]
    pub fn materialize_args(&mut self, args: crate::Args<'_>) -> RResult<()> {
        if args.any_altrep() { self.materialize_each(args) } else { Ok(()) }
    }

    /// Materialize only unexpanded `DeferredString` arguments in `args`,
    /// leaving `CompactSeq` arguments unexpanded. Used for builtins that read
    /// `CompactSeq` by element/metadata but need a materialized `STRSXP` for
    /// character inputs.
    #[cold]
    #[inline(never)]
    pub fn materialize_deferred_args(&mut self, args: crate::Args<'_>) -> RResult<()> {
        if args.any_altrep() { self.materialize_deferred_each(args) } else { Ok(()) }
    }

    /// [`Cx::materialize_args`] for the subset and subassign defaults
    /// (`[`, `[[`, `[<-`, `[[<-`), which read `x`, the first argument, by
    /// element (`ExtractSubset`'s `*_ELT` / `deferred_string_Extract_subset`)
    /// or copy it (`Duplicate`'s `Get_region`) and expand only the subscripts
    /// and the value they read through `INTEGER` and `REAL`. One of robigo's
    /// compact sequences with attributes (as only `unserialize` makes one: a
    /// `dim`, say) is expanded all the same, for the matrix and array paths.
    // R: subset.c:ExtractSubset, subscript.c:integerSubscript
    #[inline(always)]
    pub fn materialize_subset_args(&mut self, args: crate::Args<'_>) -> RResult<()> {
        if args.any_altrep() { self.materialize_subset_args_slow(args) } else { Ok(()) }
    }

    #[cold]
    #[inline(never)]
    fn materialize_subset_args_slow(&mut self, args: crate::Args<'_>) -> RResult<()> {
        let first = (!args.is_empty() && {
            let x = args.get(self, 0);
            (x.is_compact_seq() && x.attrib().is_none_or(|a| a.sexptype() == NILSXP))
                || x.altrep_storage() == AltrepStorage::DeferredString
        }) as usize;
        for i in first..args.len() {
            if args.get(self, i).own_class().is_some() {
                self.materialize(args.root(i))?;
            }
        }
        Ok(())
    }

    #[cold]
    fn materialize_each(&mut self, args: crate::Args<'_>) -> RResult<()> {
        for i in 0..args.len() {
            if args.get(self, i).own_class().is_some() {
                self.materialize(args.root(i))?;
            }
        }
        Ok(())
    }

    #[cold]
    fn materialize_deferred_each(&mut self, args: crate::Args<'_>) -> RResult<()> {
        for i in 0..args.len() {
            if args.get(self, i).altrep_storage() == AltrepStorage::DeferredString {
                self.materialize(args.root(i))?;
            }
        }
        Ok(())
    }

    // R: altclasses.c:compact_intseq_Duplicate, altrep.c:altrep_DuplicateEX_default
    pub(crate) fn own_duplicate(&mut self, x: Root<'_>, deep: bool, out: Out<'_>) -> RResult<()> {
        let c = x.bind(self).own_class().expect("robigo: own_duplicate of a vector that is not one of robigo's");
        let res = out.root();
        // allocVector (may collect first), then fill elements
        match c {
            OwnClass::CompactIntseq => {
                let n = x.bind(self).compact_info().0;
                let mut e = self.alloc_rooted::<i32>(n)?;
                // (bound after the allocation, which may have moved it)
                let s = x.bind(e.cx()).sexp();
                for (i, d) in e.as_mut_slice().iter_mut().enumerate() {
                    // SAFETY: a live compact integer sequence, `i` below its length.
                    *d = unsafe { intseq_elt(s, i) };
                }
                let c = e.cx();
                out.set(c, e.finish());
            }
            OwnClass::CompactRealseq => {
                let n = x.bind(self).compact_info().0;
                let mut e = self.alloc_rooted::<f64>(n)?;
                let s = x.bind(e.cx()).sexp();
                for (i, d) in e.as_mut_slice().iter_mut().enumerate() {
                    // SAFETY: a live compact real sequence, `i` below its length.
                    *d = unsafe { realseq_elt(s, i) };
                }
                let c = e.cx();
                out.set(c, e.finish());
            }
            OwnClass::DeferredString => {
                let n = self.deferred_string_len(x)?;
                self.scope(|cx, s| {
                    let ans = s.capture(cx, |cx, o| {
                        cx.build(o, |cx| Ok(cx.alloc_vector::<crate::Char<'_>>(n)?.finish().into()))
                    })?;
                    cx.fill_deferred_string(x, n, ans)?;
                    out.set(cx, ans.bind(cx));
                    Ok(())
                })?;
            }
        }
        let has_attr = x.bind(self).attrib().is_some_and(|a| a.sexptype() != NILSXP);
        if has_attr {
            self.scope(|cx, s| {
                let a = s.root(cx, x.bind(cx).attrib().unwrap());
                let o = s.out(cx);
                let d = o.root();
                if deep {
                    cx.duplicate(a, o)?;
                } else {
                    cx.shallow_duplicate(a, o)?;
                }
                let (src, dst) = (x.bind(cx).sexp(), res.bind(cx).sexp());
                // SAFETY: the rooted copy and attribute copy; the store keeps
                // the barrier and the counts; the bits are header fields.
                unsafe {
                    dst.set_attrib(d.bind(cx).sexp());
                    dst.set_object(src.is_object());
                    dst.set_gp((dst.gp() & !robigo_heap::gp::S4) | (src.gp() & robigo_heap::gp::S4));
                }
                Ok(())
            })?;
        }
        Ok(())
    }
}

fn format_i32_bytes(x: i32, buf: &mut [u8; 12]) -> &[u8] {
    let mut idx = buf.len();
    let neg = x < 0;
    let mut n = x.unsigned_abs();
    loop {
        idx -= 1;
        buf[idx] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    if neg {
        idx -= 1;
        buf[idx] = b'-';
    }
    &buf[idx..]
}

fn format_real_scipen(out: &mut Vec<u8>, x: f64, dec: &[u8], scipen: i32) {
    if scipen >= 0
        && x.is_finite()
        && x.trunc() == x
        && (-99_999.0..=99_999.0).contains(&x)
        && (x != 0.0 || x.is_sign_positive())
    {
        let mut tmp = [0u8; 12];
        out.extend_from_slice(format_i32_bytes(x as i32, &mut tmp));
        return;
    }
    let pp = robigo_text::PrintParams { digits: 15, scipen, ..robigo_text::PrintParams::DEFAULT };
    let f = robigo_text::num::format_real(&[x], 0, &pp);
    robigo_text::num::encode_real_drop0(out, x, f, dec, &pp);
}

fn deferred_info_outdec(info: Ref<'_>) -> crate::isolate::OutDec {
    let mut c = info.attrib().and_then(|a| a.as_cons());
    while let Some(cell) = c {
        if cell.tag().as_sym().is_some_and(|s| s.name_bytes() == b"OutDec") {
            if let Some(v) = cell.car().as_vector::<crate::Char<'_>>()
                && v.len() == 1
            {
                return crate::isolate::OutDec::from_bytes(v.get(0).bytes());
            }
            break;
        }
        c = cell.cdr().as_cons();
    }
    crate::isolate::OutDec::from_bytes(b".")
}

fn has_unexpanded_here(e: Ref<'_>, depth: Option<usize>) -> bool {
    (e.own_class().is_some() && !e.own_is_expanded()) || has_unexpanded(e, depth)
}

fn has_unexpanded(x: Ref<'_>, depth: Option<usize>) -> bool {
    if depth == Some(0) {
        return false;
    }
    let below = depth.map(|d| d - 1);
    match x.view() {
        View::List(v) | View::Expr(v) => (0..v.len()).any(|i| has_unexpanded_here(v.get(i), below)),
        View::Pairlist(c) | View::Lang(c) | View::Dots(c) => {
            let mut c = Some(c);
            while let Some(cell) = c {
                if has_unexpanded_here(cell.car(), below) {
                    return true;
                }
                c = cell.cdr().as_cons();
            }
            false
        }
        _ => false,
    }
}
