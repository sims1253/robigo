//! robigo-rtapi: GNU R's C API over `robigo-rt` (`docs/g3.md` §3 item 6,
//! §6.5, §11, §13's C-boundary row), with no host table, and the
//! `robigo-rt` binary (`main.rs`), which links it so that the packages it
//! loads find the API.
//!
//! # What an export does
//!
//! - **Allocation parity** (L8): an export may collect only where GNU R's
//!   same function allocates, and then collects on entry when a collection
//!   is due (`Safepoint::Export`), before it allocates. Paths GNU R serves
//!   without allocating allocate nothing here either: `install` of a name
//!   the isolate has, `mkChar` of a cached string, `setAttrib` with an
//!   interned name.
//! - **Rooted arguments** (§3 item 6): an export's `SEXP` arguments are
//!   precise roots for its whole duration ([`entry::CArg`]), so an object
//!   only a C local holds is not finalized during the call (experiment A's
//!   `pin_premature` probe).
//! - **Exits** (§6.5): a Rust `Err` reaching an export runs `R_run_onexits`
//!   semantics, then the export `longjmp`s to the innermost native entry
//!   ([`robigo_rtcore::Landing`]).
//! - **C segments** (§3): an export that may collect is entered through a
//!   machine entry generated per argument-count class ([`entry!`]): the
//!   stub pushes the callee-saved registers C left in place and passes the
//!   lowest one's address, where the export closes its caller's C segment;
//!   no Rust frame is ever scanned. The exports that cannot collect or exit
//!   are plain functions, or C (`api.c`) where their error paths need a
//!   machine entry of their own. [`EXPORTS`] lists every export with its
//!   kind; a test checks that every allocating one is entered through a
//!   stub.
//!
//! The per-isolate C globals (`R_NilValue`, the protect stack, ...) are
//! robigo-rtcore's (`capi.rs`), reached through the C API's one
//! thread-local; robigo's `include/Rinternals.h` makes GNU R's names macros
//! over it, on top of GNU R 4.6.2's public headers.

#![allow(unsafe_code)]

pub mod boot;
pub mod entry;
pub mod renviron;

mod altrep;
mod connections;
mod dotcode;
mod errors;
mod eval;
mod gram;
mod internet;
mod memory;
mod rdynload;
mod sysutils;
mod trycatch;
mod unwind;

pub use rdynload::{DllInfo, loaded_dlls};

use robigo_rtcore::Cx;

/// How an export is entered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Through a machine entry of argument-count class `n` ([`entry!`]): it
    /// may collect or exit.
    Entry(u8),
    /// A plain function that neither collects nor exits (an accessor, a
    /// print), Rust or C.
    Leaf,
    /// C whose only collecting or exiting paths call entries (`api.c`).
    C,
}

/// One export: its C name, its address, how it is entered, and whether
/// GNU R's function of that name may allocate (L8: then it must be an
/// [`Kind::Entry`] or C over entries).
#[derive(Clone, Copy, Debug)]
pub struct Export {
    pub name: &'static str,
    pub addr: *const (),
    pub kind: Kind,
    pub gnu_allocates: bool,
}

// SAFETY: an export's address is a function's: immutable code, shared
// freely between threads (the table is a static).
unsafe impl Sync for Export {}

macro_rules! exports {
    ($($kind:tt, $alloc:expr => $($f:ident)*;)*) => {
        /// Every export of the C API, so that the linker keeps them all in
        /// the binaries that link this crate (and `-rdynamic` exports them),
        /// and the tests can check each one's entry.
        pub static EXPORTS: &[Export] = &[
            $($(Export { name: stringify!($f), addr: $f as *const (), kind: exports!(@kind $kind), gnu_allocates: $alloc },)*)*
        ];
        // an entry's class here is the one its `entry!` gave its stub
        $($(exports!(@check $f $kind);)*)*
    };
    (@kind (entry $n:literal)) => { Kind::Entry($n) };
    (@kind (leaf)) => { Kind::Leaf };
    (@kind (c)) => { Kind::C };
    (@check $f:ident (entry $n:literal)) => {
        const _: () = assert!($f::CLASS == $n, concat!("robigo-rtapi: EXPORTS gives ", stringify!($f),
            " class ", stringify!($n), ", which its entry! does not"));
    };
    (@check $f:ident ($other:ident)) => {};
}

use altrep::*;
use connections::*;
use errors::*;
use eval::*;
use gram::*;
use internet::*;
use memory::*;
use rdynload::*;
use sysutils::*;
use trycatch::*;
use unwind::*;

unsafe extern "C" {
    // api.c
    fn TYPEOF();
    fn XLENGTH();
    fn LENGTH();
    fn Rf_XLENGTH();
    fn Rf_length();
    fn Rf_xlength();
    fn ATTRIB();
    fn OBJECT();
    fn LOGICAL();
    fn LOGICAL_RO();
    fn INTEGER();
    fn INTEGER_RO();
    fn REAL();
    fn REAL_RO();
    fn DATAPTR();
    fn DATAPTR_RO();
    fn DATAPTR_OR_NULL();
    fn INTEGER_ELT();
    fn REAL_ELT();
    fn COMPLEX();
    fn COMPLEX_RO();
    fn RAW();
    fn RAW_RO();
    fn R_CHAR();
    fn STRING_ELT();
    fn VECTOR_ELT();
    fn SET_STRING_ELT();
    fn SET_VECTOR_ELT();
    fn CAR();
    fn CDR();
    fn TAG();
    fn CAAR();
    fn CDAR();
    fn CADR();
    fn CDDR();
    fn CDDDR();
    fn CADDR();
    fn CADDDR();
    fn CAD4R();
    fn CAD5R();
    fn ALTREP();
    fn ALTREP_CLASS();
    fn R_altrep_data1();
    fn R_altrep_data2();
    fn R_set_altrep_data1();
    fn R_set_altrep_data2();
    fn R_ClosureFormals();
    fn R_ClosureBody();
    fn R_ClosureEnv();
    fn R_ClosureExpr();
    fn SETCAR();
    fn SETCDR();
    fn SET_TAG();
    fn SETCADR();
    fn SETCADDR();
    fn PRINTNAME();
    fn R_ExternalPtrAddr();
    fn R_ExternalPtrTag();
    fn R_ExternalPtrProtected();
    fn R_ClearExternalPtr();
    fn R_SetExternalPtrAddr();
    fn R_SetExternalPtrTag();
    fn R_SetExternalPtrProtected();
    fn R_ExternalPtrAddrFn();
    fn R_WeakRefKey();
    fn R_WeakRefValue();
    fn Rf_protect();
    fn Rf_unprotect();
    fn R_ProtectWithIndex();
    fn R_Reprotect();
    fn Rf_unprotect_ptr();
    fn Rf_error();
    fn Rf_errorcall();
    fn Rf_warning();
    fn Rf_warningcall();
    fn Rprintf();
    fn REprintf();
    fn Rvprintf();
    fn REvprintf();
    fn R_UnwindProtect();
    fn R_tryCatch();
    fn R_tryCatchError();
    fn R_withCallingErrorHandler();
    fn R_chk_calloc();
    fn R_chk_realloc();
    fn R_chk_free();
    fn Rf_isNull();
    fn Rf_isLogical();
    fn Rf_isEnvironment();
    fn Rf_isString();
    fn Rf_imax2();
    fn Rf_strchr();
    fn Rf_strchr_const();
    fn R_opendir();
    fn R_readdir();
    fn R_closedir();
    fn R_NewPreciousMSet();
    fn R_PreserveInMSet();
    fn R_ReleaseFromMSet();
}

exports! {
    // the hot accessors, C over the layout (errors through entries)
    (c), false =>
        TYPEOF XLENGTH LENGTH Rf_XLENGTH Rf_length Rf_xlength ATTRIB OBJECT LOGICAL LOGICAL_RO INTEGER
        INTEGER_RO REAL REAL_RO COMPLEX COMPLEX_RO RAW RAW_RO R_CHAR STRING_ELT VECTOR_ELT SET_STRING_ELT
        SET_VECTOR_ELT CAR CDR TAG CAAR CDAR CADR CDDR CDDDR CADDR CADDDR CAD4R CAD5R SETCAR SETCDR SET_TAG
        SETCADR SETCADDR PRINTNAME R_ExternalPtrAddr R_ExternalPtrTag R_ExternalPtrProtected R_ClearExternalPtr
        R_SetExternalPtrAddr R_SetExternalPtrTag R_SetExternalPtrProtected R_ExternalPtrAddrFn R_WeakRefKey
        R_WeakRefValue Rf_protect Rf_unprotect R_ProtectWithIndex R_Reprotect Rf_unprotect_ptr Rprintf REprintf
        Rvprintf REvprintf R_ClosureFormals R_ClosureBody R_ClosureEnv R_ClosureExpr ALTREP ALTREP_CLASS
        R_altrep_data1 R_altrep_data2 R_set_altrep_data1 R_set_altrep_data2 INTEGER_ELT REAL_ELT DATAPTR_OR_NULL;
    // C over entries that allocate (DATAPTR: an ALTREP class's Dataptr)
    (c), true => DATAPTR DATAPTR_RO;
    // C over entries that allocate (the error's condition, the cleanup's
    // continuation)
    (c), true => Rf_error Rf_errorcall Rf_warning Rf_warningcall R_UnwindProtect R_tryCatch R_tryCatchError
        R_withCallingErrorHandler;
    // Rust leaves: no collection, no exit
    (leaf), false =>
        robigo_rtapi_store robigo_rtapi_remember robigo_rtapi_print robigo_rtapi_warn_length R_ReleaseObject vmaxget vmaxset
        R_altrep_inherits
        R_set_altrep_UnserializeEX_method R_set_altrep_Unserialize_method R_set_altrep_Serialized_state_method
        R_set_altrep_DuplicateEX_method R_set_altrep_Duplicate_method R_set_altrep_Coerce_method
        R_set_altrep_Inspect_method R_set_altrep_Length_method R_set_altvec_Dataptr_method
        R_set_altvec_Dataptr_or_null_method R_set_altvec_Extract_subset_method R_set_altinteger_Elt_method
        R_set_altinteger_Get_region_method R_set_altinteger_Is_sorted_method R_set_altinteger_No_NA_method
        R_set_altinteger_Sum_method R_set_altinteger_Min_method R_set_altinteger_Max_method R_set_altreal_Elt_method
        R_set_altreal_Get_region_method R_set_altreal_Is_sorted_method R_set_altreal_No_NA_method
        R_set_altreal_Sum_method R_set_altreal_Min_method R_set_altreal_Max_method R_set_altlogical_Elt_method
        R_set_altlogical_Get_region_method R_set_altlogical_Is_sorted_method R_set_altlogical_No_NA_method
        R_set_altlogical_Sum_method R_set_altraw_Elt_method R_set_altraw_Get_region_method R_set_altcomplex_Elt_method
        R_set_altcomplex_Get_region_method R_set_altstring_Elt_method R_set_altstring_Set_elt_method
        R_set_altstring_Is_sorted_method R_set_altstring_No_NA_method R_set_altlist_Elt_method
        R_set_altlist_Set_elt_method;
    // altrep.c
    (entry 3), true => R_make_altinteger_class R_make_altreal_class R_make_altlogical_class
        R_make_altraw_class R_make_altcomplex_class R_make_altstring_class R_make_altlist_class R_new_altrep;
    // errors and warnings (the entries api.c calls)
    (entry 1), true =>
        robigo_rtapi_error robigo_rtapi_not_yet robigo_rtapi_warning robigo_rtapi_reprotect_error
        robigo_rtapi_charsxp_error;
    (entry 2), true => robigo_rtapi_errorcall robigo_rtapi_warningcall robigo_rtapi_extptr_error;
    (entry 3), true => robigo_rtapi_type_error robigo_rtapi_index_error robigo_rtapi_set_index_error;
    (entry 1), true => robigo_rtapi_dataptr_type_error robigo_rtapi_altvec_dataptr
        robigo_rtapi_altvec_dataptr_or_null;
    (entry 2), true => robigo_rtapi_altinteger_elt robigo_rtapi_altreal_elt;
    (entry 0), true => robigo_rtapi_protect_error robigo_rtapi_unprotect_error;
    // memory.c
    (entry 2), true => Rf_allocVector Rf_cons Rf_lcons Rf_list2 Rf_lang2 Rf_mkCharLen Rf_mkCharCE
        Rf_lengthgets Rf_xlengthgets R_RegisterCFinalizer R_RegisterFinalizer R_alloc;
    (entry 1), true => Rf_allocList Rf_list1 Rf_lang1 Rf_mkChar Rf_mkString Rf_ScalarInteger
        Rf_ScalarLogical Rf_ScalarString Rf_install Rf_duplicate Rf_shallow_duplicate
        Rf_PairToVectorList Rf_VectorToPairList R_PreserveObject;
    (entry 0), true => Rf_ScalarReal R_gc R_RunPendingFinalizers;
    (entry 3), true => Rf_list3 Rf_lang3 Rf_mkCharLenCE R_MakeExternalPtr R_RegisterCFinalizerEx
        R_RegisterFinalizerEx;
    (entry 4), true => Rf_list4 Rf_lang4 R_MakeWeakRef R_MakeWeakRefC;
    // eval.c, envir.c, attrib.c, coerce.c, util.c, source.c, options.c
    (entry 2), true => Rf_eval Rf_nthcdr Rf_getAttrib Rf_coerceVector Rf_findVar R_NewHashedEnv;
    (entry 1), true => Rf_asBool;
    (leaf), false => Rf_isInteger;
    (entry 3), true => R_tryEval R_NewEnv Rf_defineVar Rf_setAttrib R_getVar;
    (entry 4), true => R_getVarEx;
    (entry 4), true => R_ParseVector;
    (entry 1), true => Rf_GetOption1 Rf_asInteger Rf_asLogical Rf_asReal robigo_rtapi_length_slow;
    // context.c
    (entry 2), true => R_ToplevelExec;
    (leaf), false => Rf_begincontext;
    (entry 1), true => Rf_endcontext;
    (entry 4), true => robigo_rtapi_unwind_protect R_ExecWithCleanup;
    (entry 1), true => R_ContinueUnwind;
    (entry 0), true => R_MakeUnwindCont R_CheckUserInterrupt;
    // errors.c's C-level tryCatch (api.c's, over these)
    (entry 3), true => robigo_rtapi_try_catch;
    (entry 1), true => robigo_rtapi_push_error_handler robigo_rtapi_set_handler_stack;
    // what GNU R's base-package natives use (api.c): libc wrappers and
    // predicates that cannot collect, and the allocators and multi-sets,
    // composed of entries as GNU R composes them
    (c), false => Rf_isNull Rf_isLogical Rf_isEnvironment Rf_isString Rf_imax2 Rf_strchr Rf_strchr_const R_opendir
        R_readdir R_closedir R_chk_free;
    (c), true => R_chk_calloc R_chk_realloc R_NewPreciousMSet R_PreserveInMSet R_ReleaseFromMSet;
    // sysutils.c, util.c (sysutils.rs)
    (entry 1), true => Rf_translateChar Rf_translateCharUTF8 Rf_getCharCE Rf_installTrChar R_FileExists;
    (entry 3), true => RC_fopen;
    (entry 4), true => Rf_mbrtowc;
    // connections.c's C view (connections.rs): getConnection and the
    // methods every connection's struct Rconn points at
    (entry 1), true => getConnection R_GetConnection Rconn_fgetc robigo_rtapi_conn_open robigo_rtapi_conn_close
        robigo_rtapi_conn_destroy robigo_rtapi_conn_fgetc robigo_rtapi_conn_fgetc_internal robigo_rtapi_conn_truncate
        robigo_rtapi_conn_fflush;
    (entry 3), true => robigo_rtapi_conn_vfprintf robigo_rtapi_conn_seek;
    (entry 4), true => robigo_rtapi_conn_read robigo_rtapi_conn_write;
    // source.c (gram.rs)
    (entry 2), true => parseError;
    // the internet module's help server (internet.rs): not implemented yet
    (entry 2), true => extR_HTTPDCreate;
    (entry 0), true => extR_HTTPDStop;
    // Rdynload.c's registration API (rdynload.rs): R_registerRoutines may
    // raise its error; the setters touch only the record
    (entry 5), true => R_registerRoutines;
    (leaf), false => R_useDynamicSymbols R_forceSymbols;
    // registration.c: base's routines (rdynload.rs)
    (entry 4), true => robigo_rtapi_base_R_addTaskCallback;
    (entry 1), true => robigo_rtapi_base_R_removeTaskCallback;
    (entry 0), true => robigo_rtapi_base_R_getTaskCallbackNames;
}

/// GNU R's numeric constants (`R_ext/Arith.h`): immutable process data,
/// the same in every isolate (L6 allows them: nothing writes them).
#[unsafe(no_mangle)]
pub static R_NaReal: f64 = robigo_heap::NA_REAL;
#[unsafe(no_mangle)]
pub static R_NaInt: i32 = robigo_heap::NA_INTEGER;
#[unsafe(no_mangle)]
pub static R_NaN: f64 = f64::NAN;
#[unsafe(no_mangle)]
pub static R_PosInf: f64 = f64::INFINITY;
#[unsafe(no_mangle)]
pub static R_NegInf: f64 = f64::NEG_INFINITY;

/// Make `cx`'s isolate one that runs package C code: `.Call` and
/// `dyn.load` bound (run after [`robigo_rt::install`], before
/// `robigo_rt::base::load`, which binds stubs only where nothing is
/// defined), the base DLL in the table, and the export table touched so
/// that every export is linked.
pub fn install(cx: &mut Cx) {
    // api.c was compiled with a robigo_layout.h: a stale or mixed build (an
    // archive of another checkout's, a reused OUT_DIR) fails here, before
    // api.c reads a word of any object
    check_layout();
    std::hint::black_box(EXPORTS.as_ptr());
    std::hint::black_box([
        &R_NaReal as *const f64 as usize,
        &R_NaInt as *const i32 as usize,
        &R_NaN as *const f64 as usize,
        &R_PosInf as *const f64 as usize,
        &R_NegInf as *const f64 as usize,
        // GNU R's locale globals as data (robigo-rtcore's capi.rs)
        &robigo_rtcore::mbcslocale as *const _ as usize,
        &robigo_rtcore::R_MB_CUR_MAX as *const _ as usize,
    ]);
    rdynload::install(cx);
    dotcode::install(cx);
    connections::install(cx);
    trycatch::install(cx);
}

/// The layout `api.c` was compiled with (the table of its
/// `robigo_layout.h`), and the heap's (`robigo_heap::layout::TABLE`): equal,
/// or `api.c` reads the wrong words. The header is written from the same
/// table, so a difference is a stale build. [`install`] checks it once per
/// process start.
pub fn check_layout() {
    unsafe extern "C" {
        static robigo_rtapi_layout: [u64; 0];
        static robigo_rtapi_layout_len: usize;
    }
    let want = robigo_heap::layout::TABLE;
    // SAFETY: a constant of api.c.
    let n = unsafe { robigo_rtapi_layout_len };
    assert_eq!(n, want.len(), "robigo-rtapi: api.c's layout table has another length");
    // SAFETY: api.c's table has `n` entries (`robigo_rtapi_layout_len`).
    let c = unsafe { std::slice::from_raw_parts((&raw const robigo_rtapi_layout).cast::<u64>(), n) };
    for (&(name, v), &got) in want.iter().zip(c) {
        assert_eq!(got, v, "robigo-rtapi: api.c was compiled with ROBIGO_{name} {got}, robigo-heap's is {v}");
    }
}
