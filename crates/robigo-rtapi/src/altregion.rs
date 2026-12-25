//! The ALTREP dispatch behind altrep.c's typed region, sortedness and NA
//! accessors (`REAL_GET_REGION`, `LOGICAL_GET_REGION`, `RAW_GET_REGION`,
//! `COMPLEX_GET_REGION`, `*_IS_SORTED`, `*_NO_NA`): api.c reads a standard
//! vector itself, as GNU R's accessors do, and calls these for an ALTREP
//! one. robigo's own classes answer as altclasses.c's compact sequences do,
//! a package's through its class's methods (robigo-rtcore's `altrep`).
#![allow(unsafe_code)]

use robigo_rtcore::altrep::UNKNOWN_SORTEDNESS;
use robigo_rtcore::altrep::own::OwnClass;
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, RResult, Sexp};
use std::ffi::{c_int, c_void};

/// `compact_intseq_Get_region` / `compact_realseq_Get_region` of an
/// instance not expanded whose increment is not +-1: altclasses.c's error.
/// `INTEGER_GET_REGION` and `REAL_GET_REGION` read a +-1 sequence's region
/// in api.c (`own_intseq_region`, `own_realseq_region`). A
/// `LOGICAL_GET_REGION`, `RAW_GET_REGION` or `COMPLEX_GET_REGION` of an own
/// sequence (GNU R dispatches it through the sequence's own method table,
/// undefined there) gets this error for a +-1 increment too.
// R: altclasses.c:compact_intseq_Get_region, compact_realseq_Get_region
fn compact_get_region(cx: &mut Cx, c: OwnClass, inc: f64) -> RResult<isize> {
    Err(cx.error(&match c {
        OwnClass::CompactIntseq => format!("compact sequences with increment {} not supported yet", inc as i32),
        OwnClass::CompactRealseq => format!("compact sequences with increment {inc:.6} not supported yet"),
        OwnClass::DeferredString => unreachable!("robigo: compact_get_region on non-compact ALTREP"),
    }))
}

crate::entry_internal! {
    /// `ALT<type>_GET_REGION(x, i, n, buf)` of an ALTREP vector whose
    /// `DATAPTR_OR_NULL` is NULL (api.c's `*_GET_REGION`, which return 0
    /// for `i < 0 || n <= 0` and never call this then).
    // R: altrep.c:ALTREAL_GET_REGION, ALTLOGICAL_GET_REGION, ALTRAW_GET_REGION,
    // ALTCOMPLEX_GET_REGION
    [4] fn robigo_rtapi_alt_get_region(x: Sexp, i: isize, n: isize, buf: *mut c_void) -> isize => |cx, _s| {
        let r = x.bind(cx);
        if r.is_compact_seq()
            && let Some(c) = r.own_class()
        {
            return compact_get_region(cx, c, r.compact_info().2);
        }
        let t = r.sexptype();
        if !matches!(t, INTSXP | LGLSXP | REALSXP | RAWSXP | CPLXSXP) {
            let t = robigo_rtbuiltins::util::sexptype2char(t);
            return Err(cx.error(&format!("cannot get a region of an ALTREP '{t}' vector")));
        }
        // SAFETY: C's contract: `buf` holds `n` elements of `x`'s type;
        // `i >= 0 && n > 0` (api.c).
        unsafe { cx.altvec_get_region(x, i, n, buf) }
    }

    // R: altrep.c:INTEGER_IS_SORTED, REAL_IS_SORTED, LOGICAL_IS_SORTED,
    // STRING_IS_SORTED, altclasses.c:compact_intseq_Is_sorted
    [1] fn robigo_rtapi_alt_is_sorted(x: Sexp) -> c_int => |cx, _s| {
        // Pin the wrap_meta bit layout shared with `api.c`'s `std_is_sorted` and `NO_NA`.
        const _: () = {
            use robigo_heap::extra::vector as v;
            use robigo_heap::layout::Sortedness;
            assert!(v::SORTED_SHIFT == 9);
            assert!(v::SORTED_MASK == 0x0e00);
            assert!(v::NO_NA == 0x1000);
            assert!(v::SORT_META_MASK == 0x1e00);
            assert!(Sortedness::KnownUnsorted.code() == 1 && Sortedness::KnownUnsorted.to_gnur() == 0);
            assert!(Sortedness::SortedIncr.code() == 2 && Sortedness::SortedIncr.to_gnur() == 1);
            assert!(Sortedness::SortedIncrNa1st.code() == 3 && Sortedness::SortedIncrNa1st.to_gnur() == 2);
            assert!(Sortedness::SortedDecr.code() == 4 && Sortedness::SortedDecr.to_gnur() == -1);
            assert!(Sortedness::SortedDecrNa1st.code() == 5 && Sortedness::SortedDecrNa1st.to_gnur() == -2);
        };
        let r = x.bind(cx);
        if let Some(v) = r.known_sorted() {
            return Ok(v);
        }
        if !r.altrep_storage().needs_rooted_access() {
            return Ok(UNKNOWN_SORTEDNESS);
        }
        cx.altrep_is_sorted(x)
    }

    // R: altrep.c:INTEGER_NO_NA, REAL_NO_NA, LOGICAL_NO_NA, STRING_NO_NA,
    // altclasses.c:compact_intseq_No_NA
    [1] fn robigo_rtapi_alt_no_na(x: Sexp) -> c_int => |cx, _s| {
        let r = x.bind(cx);
        if r.known_no_na() {
            return Ok(1);
        }
        if !r.altrep_storage().needs_rooted_access() {
            return Ok(0);
        }
        Ok(cx.altrep_no_na(x)? as c_int)
    }
}
