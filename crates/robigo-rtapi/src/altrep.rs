//! altrep.c's class API (docs/g3.md §8, §15.3 E6): the class constructors
//! (`R_make_alt*_class`, with GNU R's class registry), `R_new_altrep`, the
//! method setters and `R_altrep_inherits`. The tables and the dispatch of
//! their methods are robigo-rtcore's (`altrep`); data1, data2 and the class
//! are read by api.c.

#![allow(unsafe_code)]

use crate::entry;
use crate::memory::{alloc, safepoint};
use robigo_rtcore::altrep::*;
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, RResult, Ref, Root, Scope, Sexp};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::offset_of;

/// `R_reinit_altrep_classes(dll)`: delegates to `robigo-rtcore`'s registry.
// R: altrep.c:R_reinit_altrep_classes, reinit_altrep_class
pub(crate) fn reinit_classes(cx: &mut Cx, dll: *mut c_void) -> RResult<()> {
    cx.reinit_altrep_classes(dll)
}

/// `install(name)` of a C string.
fn install<'s>(cx: &mut Cx, s: Scope<'s>, name: *const c_char) -> RResult<Root<'s>> {
    // SAFETY: C's contract: a NUL-terminated string.
    let bytes = unsafe { CStr::from_ptr(name) }.to_bytes().to_vec();
    s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(&bytes)?.into())))
}

/// A list cell `CONS(car, cdr)`, tagged `tag`.
fn cons<'s>(cx: &mut Cx, s: Scope<'s>, car: Root<'_>, cdr: Root<'_>, tag: Root<'_>) -> RResult<Root<'s>> {
    s.capture(cx, |cx, o| {
        cx.build(o, |cx| {
            let (a, d, t) = (car.bind(cx).sexp(), cdr.bind(cx).sexp(), tag.bind(cx).sexp());
            // SAFETY: rooted objects of this isolate.
            unsafe { Ok(Ref::from_sexp(cx.alloc_node_raw(LISTSXP, a, d, t)?, cx)) }
        })
    })
}

/// `RegisterClass(class, type, cname, pname, dll)`: the class entered in
/// the registry (an entry of the same names updated), and its ATTRIB set
/// to `list3(csym, psym, stype)`.
// R: altrep.c:RegisterClass
fn register_class(
    cx: &mut Cx,
    s: Scope<'_>,
    class: Root<'_>,
    t: u8,
    cname: *const c_char,
    pname: *const c_char,
    dll: *mut c_void,
) -> RResult<()> {
    let head = cx.altrep_registry(s)?;
    let csym = install(cx, s, cname)?;
    let psym = install(cx, s, pname)?;
    let stype = s.capture(cx, |cx, o| cx.build_scalar(o, t as i32))?;
    let nil = s.root(cx, cx.nil());
    let iptr = s.capture(cx, |cx, o| {
        cx.build(o, |cx| {
            let nil = cx.nil().sexp();
            // SAFETY: an EXTPTRSXP's car is its address (untraced).
            unsafe {
                let x = cx.alloc_node_raw(EXTPTRSXP, nil, nil, nil)?;
                x.set_extptr_addr(dll.cast());
                Ok(Ref::from_sexp(x, cx))
            }
        })
    })?;
    // LookupClassEntry(csym, psym)
    let found = {
        let (c, p) = (csym.bind(cx), psym.bind(cx));
        let mut chain = head.bind(cx).as_cons().unwrap().cdr();
        let mut found = None;
        while let Some(cell) = chain.as_cons() {
            let entry = cell.car().as_cons().unwrap();
            if entry.tag() == c && entry.cdr().as_cons().is_some_and(|e| e.car() == p) {
                found = Some(entry.as_ref());
                break;
            }
            chain = cell.cdr();
        }
        found.map(|e| s.root(cx, e))
    };
    match found {
        None => {
            let l4 = cons(cx, s, iptr, nil, nil)?;
            let l3 = cons(cx, s, stype, l4, nil)?;
            let l2 = cons(cx, s, psym, l3, nil)?;
            let entry = cons(cx, s, class, l2, csym)?;
            let rest = s.root(cx, head.bind(cx).as_cons().unwrap().cdr());
            let cell = cons(cx, s, entry, rest, nil)?;
            cx.set_cdr(head, cell);
        }
        Some(entry) => {
            cx.set_car(entry, class);
            let c3 = s.root(cx, entry.bind(cx).as_cons().unwrap().cdr().as_cons().unwrap().cdr());
            cx.set_car(c3, stype);
            let c4 = s.root(cx, c3.bind(cx).as_cons().unwrap().cdr());
            cx.set_car(c4, iptr);
        }
    }
    // SET_ALTREP_CLASS_SERIALIZED_CLASS(class, csym, psym, stype)
    let a3 = cons(cx, s, stype, nil, nil)?;
    let a2 = cons(cx, s, psym, a3, nil)?;
    let a1 = cons(cx, s, csym, a2, nil)?;
    cx.set_attrib_list(class, a1);
    Ok(())
}

/// `make_altrep_class(type, cname, pname, dll)`: a method table of GNU R's
/// defaults (all null here: robigo runs them itself), registered.
// R: altrep.c:make_altrep_class
fn make_class(
    cx: &mut Cx,
    s: Scope<'_>,
    t: u8,
    cname: *const c_char,
    pname: *const c_char,
    dll: *mut c_void,
) -> RResult<Sexp> {
    let Some(size) = methods_size(t) else {
        return Err(cx.error("unsupported ALTREP class"));
    };
    safepoint(cx)?;
    // a RAWSXP with every entry null
    let class = s.capture(cx, |cx, o| {
        cx.build(o, |cx| {
            let v = cx.alloc_vector_raw(RAWSXP, size)?;
            // SAFETY: a fresh vector of this isolate, `size` bytes of plain
            // data the heap left uninitialized.
            unsafe {
                std::ptr::write_bytes(v.std_data(), 0, size);
                Ok(Ref::from_sexp(v, cx))
            }
        })
    })?;
    register_class(cx, s, class, t, cname, pname, dll)?;
    Ok(class.bind(cx).sexp())
}

entry! {
    /// `R_make_altinteger_class(cname, pname, dll)`: an `R_altrep_class_t`
    /// is a struct of one SEXP, returned as the SEXP.
    // R: altrep.c:R_make_altinteger_class
    [3] fn R_make_altinteger_class(cname: *const c_char, pname: *const c_char, dll: *mut c_void) -> Sexp => |cx, s| {
        make_class(cx, s, INTSXP, cname, pname, dll)
    }
    // R: altrep.c:R_make_altreal_class
    [3] fn R_make_altreal_class(cname: *const c_char, pname: *const c_char, dll: *mut c_void) -> Sexp => |cx, s| {
        make_class(cx, s, REALSXP, cname, pname, dll)
    }
    // R: altrep.c:R_make_altlogical_class
    [3] fn R_make_altlogical_class(cname: *const c_char, pname: *const c_char, dll: *mut c_void) -> Sexp => |cx, s| {
        make_class(cx, s, LGLSXP, cname, pname, dll)
    }
    // R: altrep.c:R_make_altraw_class
    [3] fn R_make_altraw_class(cname: *const c_char, pname: *const c_char, dll: *mut c_void) -> Sexp => |cx, s| {
        make_class(cx, s, RAWSXP, cname, pname, dll)
    }
    // R: altrep.c:R_make_altcomplex_class
    [3] fn R_make_altcomplex_class(cname: *const c_char, pname: *const c_char, dll: *mut c_void) -> Sexp => |cx, s| {
        make_class(cx, s, CPLXSXP, cname, pname, dll)
    }
    // R: altrep.c:R_make_altstring_class
    [3] fn R_make_altstring_class(cname: *const c_char, pname: *const c_char, dll: *mut c_void) -> Sexp => |cx, s| {
        make_class(cx, s, STRSXP, cname, pname, dll)
    }
    // R: altrep.c:R_make_altlist_class
    [3] fn R_make_altlist_class(cname: *const c_char, pname: *const c_char, dll: *mut c_void) -> Sexp => |cx, s| {
        make_class(cx, s, VECSXP, cname, pname, dll)
    }

    /// `R_new_altrep(class, data1, data2)`: `CONS(data1, data2)` of the
    /// class's base type, the ALTREP bit set and the class its TAG.
    // R: altrep.c:R_new_altrep
    [3] fn R_new_altrep(class: Sexp, data1: Sexp, data2: Sexp) -> Sexp => |cx, s| {
        // SAFETY: a class R_make_alt*_class made (C's contract).
        let t = unsafe { class_base_type(class.bind(cx).sexp()) };
        alloc(cx, s, |cx| {
            let (c, a, d) = (class.bind(cx).sexp(), data1.bind(cx).sexp(), data2.bind(cx).sexp());
            // SAFETY: rooted objects of this isolate; the flag is set before
            // anything can collect, so every collection reads the object as
            // ALTREP (data1, data2, class).
            unsafe {
                let x = cx.alloc_node_raw(t, a, d, c)?;
                x.set_flag(robigo_heap::flags::ALTREP, true);
                Ok(Ref::from_sexp(x, cx))
            }
        })
    }
}

/// `R_altrep_inherits(x, class)`: `x` is an ALTREP object of `class`.
// R: altrep.c:R_altrep_inherits
///
/// # Safety
/// C's contract: `x` is a live object of the calling isolate; `class` is
/// only compared (by address), so any word will do.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_altrep_inherits(x: Sexp, class: Sexp) -> c_int {
    // SAFETY: the caller's contract: a live object; an ALTREP object's TAG
    // is its class.
    unsafe { (x.is_altrep() && x.tag() == class) as c_int }
}

/// Write entry `off` of the method table of `class` (GNU R's
/// `DEFINE_METHOD_SETTER`: no check of the class).
///
/// # Safety
/// `class` is a class object whose table has an entry at `off`.
unsafe fn set_method(class: Sexp, off: usize, fun: *const c_void) {
    // SAFETY: the caller's contract: a RAWSXP of at least `off + 8` bytes,
    // 16-aligned data; a function pointer is plain data (not traced).
    unsafe { (class.std_data().add(off) as *mut *const c_void).write(fun) }
}

macro_rules! setters {
    ($($name:ident => $ty:ident . $($field:ident).+;)*) => {$(
        // R: altrep.c:DEFINE_METHOD_SETTER
        ///
        /// # Safety
        /// C's contract: `class` is a class object of a type whose method
        /// table has this entry (GNU R casts the table the same way), and
        /// `fun` is null or a function of the entry's signature, which
        /// ALTREP dispatch calls as one (GNU R's dispatch skips a null
        /// method).
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(class: Sexp, fun: *const c_void) {
            // SAFETY: the caller's contract.
            unsafe { set_method(class, offset_of!($ty, $($field).+), fun) }
        }
    )*};
}

setters! {
    R_set_altrep_UnserializeEX_method => AltrepMethods.unserialize_ex;
    R_set_altrep_Unserialize_method => AltrepMethods.unserialize;
    R_set_altrep_Serialized_state_method => AltrepMethods.serialized_state;
    R_set_altrep_DuplicateEX_method => AltrepMethods.duplicate_ex;
    R_set_altrep_Duplicate_method => AltrepMethods.duplicate;
    R_set_altrep_Coerce_method => AltrepMethods.coerce;
    R_set_altrep_Inspect_method => AltrepMethods.inspect;
    R_set_altrep_Length_method => AltrepMethods.length;
    R_set_altvec_Dataptr_method => AltvecMethods.dataptr;
    R_set_altvec_Dataptr_or_null_method => AltvecMethods.dataptr_or_null;
    R_set_altvec_Extract_subset_method => AltvecMethods.extract_subset;
    R_set_altinteger_Elt_method => AltnumMethods.elt;
    R_set_altinteger_Get_region_method => AltnumMethods.get_region;
    R_set_altinteger_Is_sorted_method => AltnumMethods.is_sorted;
    R_set_altinteger_No_NA_method => AltnumMethods.no_na;
    R_set_altinteger_Sum_method => AltnumMethods.sum;
    R_set_altinteger_Min_method => AltnumMethods.min;
    R_set_altinteger_Max_method => AltnumMethods.max;
    R_set_altreal_Elt_method => AltnumMethods.elt;
    R_set_altreal_Get_region_method => AltnumMethods.get_region;
    R_set_altreal_Is_sorted_method => AltnumMethods.is_sorted;
    R_set_altreal_No_NA_method => AltnumMethods.no_na;
    R_set_altreal_Sum_method => AltnumMethods.sum;
    R_set_altreal_Min_method => AltnumMethods.min;
    R_set_altreal_Max_method => AltnumMethods.max;
    R_set_altlogical_Elt_method => AltlogicalMethods.elt;
    R_set_altlogical_Get_region_method => AltlogicalMethods.get_region;
    R_set_altlogical_Is_sorted_method => AltlogicalMethods.is_sorted;
    R_set_altlogical_No_NA_method => AltlogicalMethods.no_na;
    R_set_altlogical_Sum_method => AltlogicalMethods.sum;
    R_set_altraw_Elt_method => AltrawMethods.elt;
    R_set_altraw_Get_region_method => AltrawMethods.get_region;
    R_set_altcomplex_Elt_method => AltrawMethods.elt;
    R_set_altcomplex_Get_region_method => AltrawMethods.get_region;
    R_set_altstring_Elt_method => AltstringMethods.elt;
    R_set_altstring_Set_elt_method => AltstringMethods.set_elt;
    R_set_altstring_Is_sorted_method => AltstringMethods.is_sorted;
    R_set_altstring_No_NA_method => AltstringMethods.no_na;
    R_set_altlist_Elt_method => AltlistMethods.elt;
    R_set_altlist_Set_elt_method => AltlistMethods.set_elt;
}

// The class methods api.c reaches for an ALTREP vector: `DATAPTR` (and
// `INTEGER`, `REAL`, ... over it), `DATAPTR_OR_NULL` and the elements.
entry! {
    /// `ALTVEC_DATAPTR(x)` (writable).
    // R: altrep.c:ALTVEC_DATAPTR, ALTVEC_DATAPTR_EX
    [1] fn ALTVEC_DATAPTR(x: Sexp) -> *mut c_void => |cx, s| {
        if x.bind(cx).own_class().is_none() {
            return cx.altvec_dataptr(x, true);
        }
        let x = s.root(cx, x.bind(cx));
        cx.materialize(x)?;
        let e = x.bind(cx).sexp();
        // SAFETY: a materialized instance: data2 is its expansion, handed to C.
        unsafe {
            let e = e.cdr();
            cx.hand_to_c(e);
            Ok(e.std_data().cast())
        }
    }

    /// `ALTVEC_DATAPTR_RO(x)` (read-only).
    // R: altrep.c:ALTVEC_DATAPTR_RO, ALTVEC_DATAPTR_EX
    [1] fn ALTVEC_DATAPTR_RO(x: Sexp) -> *mut c_void => |cx, s| {
        if x.bind(cx).own_class().is_none() {
            return cx.altvec_dataptr(x, false);
        }
        let x = s.root(cx, x.bind(cx));
        cx.materialize(x)?;
        let e = x.bind(cx).sexp();
        // SAFETY: a materialized instance: data2 is its expansion, handed to C.
        unsafe {
            let e = e.cdr();
            cx.hand_to_c(e);
            Ok(e.std_data().cast())
        }
    }

    /// `ALTREP_LENGTH(x)`.
    // R: altrep.c:ALTREP_LENGTH
    [1] fn ALTREP_LENGTH(x: Sexp) -> isize => |cx, _s| {
        let r = x.bind(cx);
        if let Some(n) = r.len() {
            return Ok(n as isize);
        }
        Ok(cx.altrep_length(x)? as isize)
    }

    /// `ALTSTRING_ELT(x, i)`.
    // R: altrep.c:ALTSTRING_ELT
    [2] fn ALTSTRING_ELT(x: Sexp, i: isize) -> Sexp => |cx, _s| {
        if i < 0 {
            return Err(cx.error("negative index in ALTSTRING_ELT"));
        }
        cx.altstring_elt(x, i as usize)
    }

    /// `INTEGER_GET_REGION(x, i, n, buf)`.
    // R: altrep.c:INTEGER_GET_REGION
    [4] fn INTEGER_GET_REGION(x: Sexp, i: isize, n: isize, buf: *mut c_int) -> isize => |cx, _s| {
        if i < 0 || n <= 0 {
            return Ok(0);
        }
        let r = x.bind(cx);
        if r.sexptype() != INTSXP {
            return Err(cx.error("INTEGER_GET_REGION can only be applied to an 'integer'"));
        }
        let start = i as usize;
        if !r.is_altrep() {
            let len = r.len().unwrap_or(0);
            if start >= len {
                return Ok(0);
            }
            let count = (n as usize).min(len - start);
            // SAFETY: standard INTSXP vector, `start..start+count` in bounds; `std::ptr::copy`
            // is overlap-safe in case `buf` aliases `x`'s payload.
            unsafe {
                let src = (r.sexp().std_data() as *const c_int).add(start);
                std::ptr::copy(src, buf, count);
            }
            return Ok(count as isize);
        }
        if r.own_class() == Some(robigo_rtcore::altrep::own::OwnClass::CompactIntseq) {
            let (len, n1, inc) = r.compact_info();
            if start >= len {
                return Ok(0);
            }
            let count = (n as usize).min(len - start);
            if r.own_is_expanded() {
                // SAFETY: expanded compact_intseq holds a standard INTSXP in `cdr()`.
                unsafe {
                    let src = (r.sexp().cdr().std_data() as *const c_int).add(start);
                    std::ptr::copy(src, buf, count);
                }
            } else {
                for k in 0..count {
                    // SAFETY: `buf` has room for `n` ints.
                    unsafe { *buf.add(k) = (n1 as i64 + inc as i64 * (start + k) as i64) as c_int };
                }
            }
            return Ok(count as isize);
        }
        // Package ALTREP: GNU R checks `DATAPTR_OR_NULL` before `Get_region`.
        let p = cx.altvec_dataptr_or_null(x)?;
        if !p.is_null() {
            let len = cx.altrep_length(x)?;
            if start >= len {
                return Ok(0);
            }
            let count = (n as usize).min(len - start);
            // SAFETY: `p` is the non-null materialized INTSXP buffer; `std::ptr::copy` is overlap-safe.
            unsafe {
                std::ptr::copy((p as *const c_int).add(start), buf, count);
            }
            return Ok(count as isize);
        }
        // SAFETY: C's contract: `buf` is writable for `n` ints (possibly uninitialized).
        let slice = unsafe { std::slice::from_raw_parts_mut(buf.cast::<std::mem::MaybeUninit<i32>>(), n as usize) };
        Ok(cx.altinteger_get_region(x, start, slice)? as isize)
    }

    /// `ALTVEC_DATAPTR_OR_NULL(x)`: the expansion's data, or NULL before
    /// one is made (`compact_intseq_Dataptr_or_null`).
    // R: altrep.c:ALTVEC_DATAPTR_OR_NULL, altclasses.c:compact_intseq_Dataptr_or_null
    [1] fn robigo_rtapi_altvec_dataptr_or_null(x: Sexp) -> *mut c_void => |cx, _s| {
        let r = x.bind(cx);
        if r.own_class().is_none() {
            return Ok(cx.altvec_dataptr_or_null(x)?.cast_mut());
        }
        if !r.own_is_expanded() {
            return Ok(std::ptr::null_mut());
        }
        // SAFETY: an expanded instance: data2 is a live standard vector,
        // handed to C.
        unsafe {
            let e = r.sexp().cdr();
            cx.hand_to_c(e);
            Ok(e.std_data().cast())
        }
    }

    /// `ALTINTEGER_ELT(x, i)` (`compact_intseq_Elt`); api.c has checked the
    /// type and the bounds as `CHECK_VECTOR_INT_ELT` does.
    // R: altrep.c:ALTINTEGER_ELT, altclasses.c:compact_intseq_Elt
    [2] fn robigo_rtapi_altinteger_elt(x: Sexp, i: isize) -> c_int => |cx, _s| {
        let r = x.bind(cx);
        if r.own_class() != Some(robigo_rtcore::altrep::own::OwnClass::CompactIntseq) {
            return cx.altinteger_elt(x, i as usize);
        }
        Ok(match in_range(r, i) {
            // SAFETY: a live compact integer sequence, `k` below its length.
            Ok(k) => unsafe { robigo_rtcore::altrep::own::intseq_elt(r.sexp(), k) },
            Err((n1, inc)) => (n1 as i64 + inc as i64 * i as i64) as i32,
        })
    }

    /// `ALTREAL_ELT(x, i)` (`compact_realseq_Elt`); api.c has checked the
    /// type and the bounds as `CHECK_VECTOR_REAL_ELT` does.
    // R: altrep.c:ALTREAL_ELT, altclasses.c:compact_realseq_Elt
    [2] fn robigo_rtapi_altreal_elt(x: Sexp, i: isize) -> f64 => |cx, _s| {
        let r = x.bind(cx);
        if r.own_class() != Some(robigo_rtcore::altrep::own::OwnClass::CompactRealseq) {
            return cx.altreal_elt(x, i as usize);
        }
        Ok(match in_range(r, i) {
            // SAFETY: a live compact real sequence, `k` below its length.
            Ok(k) => unsafe { robigo_rtcore::altrep::own::realseq_elt(r.sexp(), k) },
            Err((n1, inc)) => n1 + inc * i as f64,
        })
    }

    /// `ALTLOGICAL_ELT(x, i)`.
    // R: altrep.c:ALTLOGICAL_ELT
    [2] fn robigo_rtapi_altlogical_elt(x: Sexp, i: isize) -> c_int => |cx, _s| {
        if i < 0 {
            return Err(cx.error("robigo_rtapi_altlogical_elt: negative index"));
        }
        cx.altlogical_elt(x, i as usize)
    }

    /// `ALTRAW_ELT(x, i)`.
    // R: altrep.c:ALTRAW_ELT
    [2] fn robigo_rtapi_altraw_elt(x: Sexp, i: isize) -> c_int => |cx, _s| {
        if i < 0 {
            return Err(cx.error("robigo_rtapi_altraw_elt: negative index"));
        }
        Ok(cx.altraw_elt(x, i as usize)? as c_int)
    }

    /// `ALTCOMPLEX_ELT(x, i)` (returned via out-pointer for C ABI simplicity).
    // R: altrep.c:ALTCOMPLEX_ELT
    [3] fn robigo_rtapi_altcomplex_elt(x: Sexp, i: isize, out: *mut c_void) -> c_int => |cx, _s| {
        if out.is_null() {
            return Err(cx.error("robigo_rtapi_altcomplex_elt: output pointer is NULL"));
        }
        if i < 0 {
            return Err(cx.error("robigo_rtapi_altcomplex_elt: negative index"));
        }
        let v = cx.altcomplex_elt(x, i as usize)?;
        // SAFETY: `out` is non-null and points to `Rcomplex` storage supplied by the caller.
        unsafe { out.cast::<robigo_rtcore::Rcomplex>().write(v) };
        Ok(0)
    }

    /// `ALTSTRING_SET_ELT(x, i, v)`.
    // R: altrep.c:ALTSTRING_SET_ELT
    [3] fn robigo_rtapi_altstring_set_elt(x: Sexp, i: isize, v: Sexp) -> c_int => |cx, _s| {
        if i < 0 {
            return Err(cx.error("robigo_rtapi_altstring_set_elt: negative index"));
        }
        cx.altstring_set_elt(x, i as usize, v)?;
        Ok(0)
    }

    /// `ALTLIST_ELT(x, i)`.
    // R: altrep.c:ALTLIST_ELT
    [2] fn robigo_rtapi_altlist_elt(x: Sexp, i: isize) -> Sexp => |cx, s| {
        if i < 0 {
            return Err(cx.error("robigo_rtapi_altlist_elt: negative index"));
        }
        let el = s.capture(cx, |cx, o| cx.altlist_elt(x, i as usize, o))?;
        Ok(el.bind(cx).sexp())
    }

    /// `ALTLIST_SET_ELT(x, i, v)`.
    // R: altrep.c:ALTLIST_SET_ELT
    [3] fn robigo_rtapi_altlist_set_elt(x: Sexp, i: isize, v: Sexp) -> c_int => |cx, _s| {
        if i < 0 {
            return Err(cx.error("robigo_rtapi_altlist_set_elt: negative index"));
        }
        cx.altlist_set_elt(x, i as usize, v)?;
        Ok(0)
    }

    /// `inspect_subtree(x, pre, deep, pvec)` trampoline for `ALTREP_INSPECT`.
    // R: inspect.c:inspect_subtree
    [4] fn robigo_rtapi_inspect_subtree(x: Sexp, pre: c_int, deep: c_int, pvec: c_int) -> () => |cx, _s| {
        robigo_rt::inspect::inspect_subtree_entry(cx, x, pre, deep, pvec)
    }
}

/// Index `i` of one of robigo's compact sequences when it is below the
/// length, for the class's `Elt`; past the end, the first element and the
/// increment, for the formula. GNU R's bounds check lets `i == XLENGTH(x)` through
/// (`CHECK_BOUNDS_ELT` tests `i > XLENGTH(x)`), where `Elt` computes the
/// formula one step past the end, or reads past an expansion's end; here
/// that element is the formula's either way.
// R: Rinlinedfuns.h:CHECK_BOUNDS_ELT, altclasses.c:compact_intseq_Elt
fn in_range(r: Ref<'_>, i: isize) -> Result<usize, (f64, f64)> {
    let (n, n1, inc) = r.compact_info();
    if (i as usize) < n { Ok(i as usize) } else { Err((n1, inc)) }
}
