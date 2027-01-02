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
#![cfg_attr(test, allow(clippy::disallowed_methods))] // inputs: unit tests read the machine directly, no start
#![cfg_attr(robigo_no_c, allow(dead_code))] // api.c hooks & Unix start_image helpers are unused without C
#![allow(unsafe_code)]

pub mod boot;
pub mod cli;
pub mod entry;
pub mod renviron;
#[cfg(unix)]
pub mod start_image;
#[cfg(not(unix))]
pub mod start_image {
    use crate::boot::Engine;
    use robigo_rtcore::{Cx, NumericPolicy, OwnedIsolate};
    use std::path::Path;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Boundary {
        Methods,
        Start,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Mode {
        Off,
        On,
        WriteTree,
        Verify,
    }

    #[derive(Clone, Debug)]
    pub struct Config {
        pub mode: Mode,
        pub received_env: std::sync::Arc<robigo_inputs::ReceivedEnv>,
    }

    #[derive(Clone, Debug)]
    pub struct ConfigBox(Box<Config>);

    impl std::ops::Deref for ConfigBox {
        type Target = Config;
        fn deref(&self) -> &Config {
            &self.0
        }
    }

    pub fn mode_from_env() -> Result<Mode, String> {
        match robigo_inputs::start_image_env() {
            None => Ok(Mode::Off),
            Some(v) => match robigo_rtcore::clib::os_bytes(&v) {
                b"" | b"0" => Ok(Mode::Off),
                b"1" => {
                    if robigo_inputs::start_image_write_tree_env() {
                        Ok(Mode::WriteTree)
                    } else {
                        Ok(Mode::On)
                    }
                }
                b"verify" => Ok(Mode::Verify),
                _ => Err(format!("ROBIGO_START_IMAGE={:?} must be \"0\", \"1\", or \"verify\"", v.to_string_lossy())),
            },
        }
    }

    pub(crate) fn build_config(
        _mode: Mode,
        _build_id: &str,
        _inputs: &robigo_inputs::StartInputs,
        _given: Vec<(String, Vec<u8>)>,
    ) -> Option<ConfigBox> {
        eprintln!("robigo: ROBIGO_START_IMAGE is only enabled on glibc Linux (ignoring)");
        None
    }

    pub(crate) fn check_mover_refusal(_mode: Mode) -> Result<(), String> {
        Ok(())
    }

    pub(crate) fn is_eligible(_has_custom_heap: bool, _received_env: &robigo_inputs::ReceivedEnv) -> bool {
        false
    }

    pub(crate) fn has_startup_profile_or_rdata(
        _home: &Path,
        _site_file: bool,
        _init_file: bool,
        _restore: bool,
    ) -> bool {
        false
    }

    pub(crate) fn debug_enabled() -> bool {
        false
    }

    pub fn is_single_threaded() -> bool {
        false
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_load_any(
        _boundaries: &[Boundary],
        _cfg: &Config,
        _home: &Path,
        _numeric: NumericPolicy,
        _engine: Engine,
        _no_echo: bool,
        _quiet: bool,
        _interactive: bool,
        _loc_utf8: bool,
        _loc_names: &robigo_rtcore::clib::LocaleNames,
    ) -> Option<(Boundary, OwnedIsolate)> {
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn capture_forked(
        _boundary: Boundary,
        _cx: &mut Cx,
        _cfg: &Config,
        _home: &Path,
        _numeric: NumericPolicy,
        _engine: Engine,
        _no_echo: bool,
        _quiet: bool,
        _interactive: bool,
        _loc_utf8: bool,
        _loc_names: &robigo_rtcore::clib::LocaleNames,
    ) {
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn write_tree_at_boundary(
        _boundary: Boundary,
        _cx: &mut Cx,
        _cfg: &Config,
        _home: &Path,
        _numeric: NumericPolicy,
        _engine: Engine,
        _no_echo: bool,
        _quiet: bool,
        _interactive: bool,
        _loc_utf8: bool,
        _loc_names: &robigo_rtcore::clib::LocaleNames,
    ) -> Result<(), String> {
        Err("robigo: ROBIGO_START_IMAGE is only enabled on glibc Linux".into())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn verify_at_boundary(
        _boundary: Boundary,
        _cx: &mut Cx,
        _cfg: &Config,
        _home: &Path,
        _numeric: NumericPolicy,
        _engine: Engine,
        _no_echo: bool,
        _quiet: bool,
        _interactive: bool,
        _command_args: Option<&[Vec<u8>]>,
        _loc_utf8: bool,
        _loc_names: &robigo_rtcore::clib::LocaleNames,
    ) -> Result<(), String> {
        Err("robigo: ROBIGO_START_IMAGE is only enabled on glibc Linux".into())
    }

    pub fn verify_round_trip_for_test(_cx: &mut Cx, _mutate_loaded: impl FnOnce(&mut Cx)) -> Result<(), String> {
        Err("robigo: ROBIGO_START_IMAGE is only enabled on glibc Linux".into())
    }
}
pub use robigo_stdpkgs::stats_kernels;

mod altregion;
mod altrep;
#[cfg(not(robigo_no_c))]
mod appl;
mod attrib;
mod connections;
mod dotcode;
mod envir;
mod errors;
mod eval;
mod gram;
mod graphics;
mod hashtab;
mod internet;
mod linpack;
mod memory;
mod native_trace;
mod nmath;
mod pkgs;
mod pstream;
mod rdynload;
mod s4;
mod sort;
mod support;
mod sysutils;
mod trycatch;
mod unwind;

pub use pkgs::stats::call_rcont2_stub_for_test as call_stats_rcont2_stub_for_test;
pub use rdynload::{DllInfo, loaded_dlls, native_dll_hooks};

#[doc(hidden)]
pub fn stats_part2_tables() -> (
    &'static [(&'static [u8], *const std::ffi::c_void, i32)],
    &'static [(&'static [u8], *const std::ffi::c_void, i32)],
    &'static [(&'static [u8], *const std::ffi::c_void, i32)],
    &'static [(&'static [u8], *const std::ffi::c_void, i32)],
) {
    (
        pkgs::stats_part2::PART2_C_ENTRIES,
        pkgs::stats_part2::PART2_CALL_ENTRIES,
        pkgs::stats_part2::PART2_FORTRAN_ENTRIES,
        pkgs::stats_part2::PART2_EXT_ENTRIES,
    )
}

use robigo_rtcore::Cx;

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

#[cfg(not(robigo_no_c))]
macro_rules! exports_table {
    ($(#[$doc:meta])* $static_name:ident; $($kind:tt, $alloc:expr => $($f:ident)*;)*) => {
        $(#[$doc])*
        pub static $static_name: &[Export] = &[
            $($(Export { name: stringify!($f), addr: $f as *const (), kind: exports_table!(@kind $kind), gnu_allocates: $alloc },)*)*
        ];
        // an entry's class here is the one its `entry!` gave its stub
        $($(exports_table!(@check $f $kind);)*)*
    };
    (@kind (entry $n:literal)) => { Kind::Entry($n) };
    (@kind (leaf)) => { Kind::Leaf };
    (@kind (c)) => { Kind::C };
    (@check $f:ident (entry $n:literal)) => {
        const _: () = assert!($f::CLASS == $n, concat!("robigo-rtapi: export table gives ", stringify!($f),
            " class ", stringify!($n), ", which its entry! does not"));
    };
    (@check $f:ident ($other:ident)) => {};
}

#[cfg(not(robigo_no_c))]
macro_rules! exports {
    ($($body:tt)*) => {
        exports_table! {
            /// Every public function export of the C API, so that the linker keeps
            /// them all in the binaries that link this crate and `scripts/gen-exports.py`
            /// generates the exact platform export allowlists (`rtapi-exports.{ver,exp,def}`).
            EXPORTS;
            $($body)*
        }
    };
}

#[cfg(not(robigo_no_c))]
macro_rules! internal_entries {
    ($($body:tt)*) => {
        exports_table! {
            /// Internal C-boundary entries and leaves called only by `api.c` /
            /// `rdynload.rs` (checked by `every_allocating_export_has_a_machine_entry`,
            /// but hidden from the dynamic symbol table by `rtapi-exports.ver`).
            INTERNAL_ENTRIES;
            $($body)*
        }
    };
}

#[cfg(not(robigo_no_c))]
use altregion::*;
#[cfg(not(robigo_no_c))]
use altrep::*;
#[cfg(not(robigo_no_c))]
use appl::*;
#[cfg(not(robigo_no_c))]
use attrib::*;
#[cfg(not(robigo_no_c))]
use connections::*;
#[cfg(not(robigo_no_c))]
use envir::*;
#[cfg(not(robigo_no_c))]
use errors::*;
#[cfg(not(robigo_no_c))]
use eval::*;
#[cfg(not(robigo_no_c))]
use gram::*;
#[cfg(not(robigo_no_c))]
use graphics::*;
#[cfg(not(robigo_no_c))]
use hashtab::*;
#[cfg(not(robigo_no_c))]
use internet::*;
#[cfg(not(robigo_no_c))]
use linpack::*;
#[cfg(not(robigo_no_c))]
use memory::*;
#[cfg(not(robigo_no_c))]
use nmath::*;
#[cfg(not(robigo_no_c))]
use pstream::*;
#[cfg(not(robigo_no_c))]
use rdynload::*;
#[cfg(not(robigo_no_c))]
use robigo_rtcore::{can_read_for_c, find_char_for_c, find_symbol_for_c, interrupt_quiet_for_c};
#[cfg(not(robigo_no_c))]
use s4::*;
#[cfg(not(robigo_no_c))]
use sort::*;
#[cfg(not(robigo_no_c))]
use support::*;
#[cfg(not(robigo_no_c))]
use sysutils::*;
#[cfg(not(robigo_no_c))]
use trycatch::*;
#[cfg(not(robigo_no_c))]
use unwind::*;

#[cfg(not(robigo_no_c))]
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    // api.c
    fn TYPEOF();
    fn XLENGTH();
    fn LENGTH();
    fn IS_LONG_VEC();
    fn Rf_XLENGTH();
    fn Rf_length();
    fn Rf_xlength();
    fn ATTRIB();
    fn OBJECT();
    fn SET_OBJECT();
    fn IS_S4_OBJECT();
    fn SET_S4_OBJECT();
    fn UNSET_S4_OBJECT();
    fn NO_REFERENCES();
    fn MAYBE_SHARED();
    fn MARK_NOT_MUTABLE();
    fn ANY_ATTRIB();
    fn SET_ATTRIB();
    fn CLEAR_ATTRIB();
    fn LOGICAL();
    fn LOGICAL_RO();
    fn INTEGER();
    fn INTEGER_RO();
    fn REAL();
    fn REAL_RO();
    fn DATAPTR();
    fn DATAPTR_RO();
    fn DATAPTR_OR_NULL();
    fn INTEGER_GET_REGION();
    fn REAL_GET_REGION();
    fn LOGICAL_GET_REGION();
    fn RAW_GET_REGION();
    fn COMPLEX_GET_REGION();
    fn INTEGER_IS_SORTED();
    fn REAL_IS_SORTED();
    fn STRING_IS_SORTED();
    fn INTEGER_NO_NA();
    fn REAL_NO_NA();
    fn LOGICAL_NO_NA();
    fn STRING_NO_NA();
    fn R_altrep_class_name();
    fn R_altrep_class_package();
    fn DATAPTR_RW();
    fn IS_SCALAR();
    fn R_strtod();
    fn R_atof();
    fn INTEGER_ELT();
    fn REAL_ELT();
    fn LOGICAL_ELT();
    fn RAW_ELT();
    fn COMPLEX_ELT();
    fn SET_LOGICAL_ELT();
    fn SET_INTEGER_ELT();
    fn SET_REAL_ELT();
    fn SET_COMPLEX_ELT();
    fn SET_RAW_ELT();
    fn STRING_PTR_RO();
    fn VECTOR_PTR_RO();
    fn LOGICAL_OR_NULL();
    fn INTEGER_OR_NULL();
    fn REAL_OR_NULL();
    fn COMPLEX_OR_NULL();
    fn RAW_OR_NULL();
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
    fn SETCADDDR();
    fn SETCAD4R();
    fn Rf_mkFalse();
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
    fn Rf_warningcall_immediate();
    fn R_signal_protect_error();
    fn R_signal_reprotect_error();
    fn R_BadLongVector();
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
    fn R_chk_memcpy();
    fn R_chk_memset();
    fn Rf_isNull();
    fn Rf_isSymbol();
    fn Rf_isLogical();
    fn Rf_isReal();
    fn Rf_isComplex();
    fn Rf_isExpression();
    fn Rf_isEnvironment();
    fn Rf_isString();
    fn Rf_isObject();
    fn Rf_isS4();
    fn Rf_isFunction();
    fn Rf_isPrimitive();
    fn Rf_isList();
    fn Rf_isNewList();
    fn Rf_isPairList();
    fn Rf_isLanguage();
    fn Rf_isVectorAtomic();
    fn Rf_isVectorList();
    fn Rf_isVector();
    fn Rf_isVectorizable();
    fn Rf_isValidString();
    fn Rf_isValidStringF();
    fn Rf_isScalarString();
    fn R_IsNA();
    fn R_IsNaN();
    fn R_finite();
    fn R_isnancpp();
    fn Rf_imax2();
    fn Rf_imin2();
    fn Rf_fmin2();
    fn Rf_fmax2();
    fn Rf_list6();
    fn Rf_lang6();
    fn Rf_ScalarComplex();
    fn Rf_allocVector3();
    fn R_CheckUserInterrupt();
    fn Rf_getAttrib();
    fn Rf_asInteger();
    fn Rf_asLogical();
    fn Rf_asReal();
    fn Rf_asBool();
    fn Rf_install();
    fn Rf_mkCharLenCE();
    fn Rf_allocVector();
    fn Rf_ScalarInteger();
    fn Rf_ScalarReal();
    fn Rf_ScalarLogical();
    fn S_alloc();
    fn S_realloc();
    fn R_mapAttrib();
    fn R_getAttribCount();
    fn Rf_elt();
    fn Rf_lastElt();
    fn R_getAttribNames();
    fn R_hasAttrib();
    fn R_nrow();
    fn R_ncol();
    fn Rf_strchr();
    fn Rf_strchr_const();
    fn R_opendir();
    fn R_readdir();
    fn R_closedir();
    fn R_NewPreciousMSet();
    fn R_PreserveInMSet();
    fn R_ReleaseFromMSet();
    fn IS_ASCII();
    fn IS_UTF8();
    fn ENC_KNOWN();
    fn IS_CACHED();
    fn DDVAL();
    fn Rf_getCharCE();
    fn Rf_charIsASCII();
    fn SET_TYPEOF();
    fn Rf_listAppend();
    fn Rf_StringBlank();
    fn Rf_isBlankString();
    fn Rf_acopy_string();
    fn R_AllocStringBuffer();
    fn R_FreeStringBuffer();
    fn robigo_rtcore_cg();
    fn Rconn_printf();
    fn robigo_rtapi_conn_vfprintf();
    fn GEXspline();
    fn addInputHandler();
    fn removeInputHandler();
    fn getInputHandler();
    fn R_SelectEx();
    fn R_checkActivity();
    fn R_runHandlers();
    fn getSelectedHandler();
    fn R_setStartTime();
    static ptr_do_dataentry: *const std::ffi::c_void;
    static ptr_do_dataviewer: *const std::ffi::c_void;
    static ptr_do_selectlist: *const std::ffi::c_void;
    static ptr_R_addhistory: *const std::ffi::c_void;
    static ptr_R_loadhistory: *const std::ffi::c_void;
    static ptr_R_savehistory: *const std::ffi::c_void;
    static R_InputHandlers: *const std::ffi::c_void;
    static R_PolledEvents: *const std::ffi::c_void;
    static R_wait_usec: std::ffi::c_int;
    static Rg_PolledEvents: *const std::ffi::c_void;
    static Rg_wait_usec: std::ffi::c_int;
}

#[cfg(not(robigo_no_c))]
exports! {
    // the hot accessors, C over the layout (errors through entries)
    (c), false =>
        TYPEOF XLENGTH LENGTH IS_LONG_VEC Rf_XLENGTH Rf_length Rf_xlength ATTRIB OBJECT SET_OBJECT IS_S4_OBJECT SET_S4_OBJECT
        UNSET_S4_OBJECT NO_REFERENCES MAYBE_SHARED MARK_NOT_MUTABLE ANY_ATTRIB SET_ATTRIB CLEAR_ATTRIB LOGICAL LOGICAL_RO INTEGER
        INTEGER_RO REAL REAL_RO COMPLEX COMPLEX_RO RAW RAW_RO R_CHAR STRING_ELT VECTOR_ELT SET_STRING_ELT
        SET_VECTOR_ELT CAR CDR TAG CAAR CDAR CADR CDDR CDDDR CADDR CADDDR CAD4R CAD5R SETCAR SETCDR SET_TAG
        SETCADR SETCADDR SETCADDDR SETCAD4R PRINTNAME R_ExternalPtrAddr R_ExternalPtrTag R_ExternalPtrProtected R_ClearExternalPtr
        R_SetExternalPtrAddr R_SetExternalPtrTag R_SetExternalPtrProtected R_ExternalPtrAddrFn R_WeakRefKey
        R_WeakRefValue Rf_protect Rf_unprotect R_ProtectWithIndex R_Reprotect Rf_unprotect_ptr Rprintf REprintf
        Rvprintf REvprintf R_ClosureFormals R_ClosureBody R_ClosureEnv R_ClosureExpr ALTREP ALTREP_CLASS
        R_altrep_data1 R_altrep_data2 R_set_altrep_data1 R_set_altrep_data2 INTEGER_ELT REAL_ELT LOGICAL_ELT RAW_ELT
        COMPLEX_ELT SET_LOGICAL_ELT SET_INTEGER_ELT SET_REAL_ELT SET_COMPLEX_ELT SET_RAW_ELT STRING_PTR_RO
        VECTOR_PTR_RO LOGICAL_OR_NULL INTEGER_OR_NULL REAL_OR_NULL COMPLEX_OR_NULL RAW_OR_NULL DATAPTR_OR_NULL
        R_getAttribCount Rf_ScalarLogical R_altrep_class_name R_altrep_class_package IS_SCALAR Rf_elt Rf_lastElt;
    // C over entries that allocate (DATAPTR: an ALTREP class's Dataptr)
    (c), true => R_strtod R_atof DATAPTR DATAPTR_RO DATAPTR_RW INTEGER_GET_REGION REAL_GET_REGION LOGICAL_GET_REGION RAW_GET_REGION COMPLEX_GET_REGION
        INTEGER_IS_SORTED REAL_IS_SORTED STRING_IS_SORTED INTEGER_NO_NA REAL_NO_NA LOGICAL_NO_NA
        STRING_NO_NA Rf_list6 Rf_lang6 Rf_ScalarComplex Rf_mkFalse Rf_allocVector3 S_alloc S_realloc
        R_CheckUserInterrupt Rf_getAttrib Rf_asInteger Rf_asReal Rf_asLogical Rf_asBool Rf_install Rf_mkCharLenCE
        Rf_allocVector Rf_ScalarInteger Rf_ScalarReal
        R_mapAttrib R_getAttribNames R_hasAttrib R_nrow R_ncol;
    (c), true => Rf_error Rf_errorcall Rf_warning Rf_warningcall Rf_warningcall_immediate
        R_signal_protect_error R_signal_reprotect_error R_BadLongVector R_UnwindProtect R_tryCatch R_tryCatchError
        R_withCallingErrorHandler;
    // Rust leaves: no collection, no exit
    (leaf), false =>
        R_ReleaseObject vmaxget vmaxset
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
    (entry 1), true => ALTREP_LENGTH ALTVEC_DATAPTR ALTVEC_DATAPTR_RO;
    (entry 2), true => ALTSTRING_ELT;
    (entry 3), true => R_make_altinteger_class R_make_altreal_class R_make_altlogical_class
        R_make_altraw_class R_make_altcomplex_class R_make_altstring_class R_make_altlist_class R_new_altrep;
    // errors and warnings
    (entry 2), true => UNIMPLEMENTED_TYPE;
    (leaf), false => R_typeToChar;
    (entry 0), true => Rf_onintr;
    // memory.c
    (entry 2), true => Rf_cons Rf_lcons Rf_list2 Rf_lang2 Rf_mkCharLen Rf_mkCharCE
        Rf_lengthgets Rf_xlengthgets R_RegisterCFinalizer R_RegisterFinalizer R_alloc Rf_allocArray Rf_mkNamed;
    (entry 1), true => Rf_allocList Rf_allocLang Rf_list1 Rf_lang1 Rf_mkChar Rf_mkString
        Rf_ScalarString Rf_ScalarRaw Rf_duplicate Rf_shallow_duplicate
        Rf_PairToVectorList Rf_VectorToPairList R_PreserveObject;
    (entry 0), true => Rf_allocS4Object R_gc R_RunPendingFinalizers;
    (entry 3), true => Rf_list3 Rf_lang3 R_MakeExternalPtr R_MakeExternalPtrFn
        R_RegisterCFinalizerEx R_RegisterFinalizerEx Rf_allocMatrix;
    (entry 4), true => Rf_list4 Rf_lang4 R_MakeWeakRef R_MakeWeakRefC Rf_alloc3DArray;
    (entry 1), true => R_RunWeakRefFinalizer;
    (entry 5), true => Rf_list5 Rf_lang5;
    // attrib.rs (attrib.c, objects.c, coerce.c, util.c, identical.c, unique.c, sort.c)
    (entry 1), true => Rf_type2char Rf_type2str Rf_type2rstr Rf_asChar Rf_asCharacterFactor
        Rf_nrows Rf_ncols Rf_nlevels Rf_csduplicated;
    (entry 2), true => Rf_namesgets Rf_classgets Rf_dimgets Rf_dimnamesgets Rf_copyMostAttrib
        Rf_copyMostAttribNoTs Rf_duplicated Rf_any_duplicated SHALLOW_DUPLICATE_ATTRIB DUPLICATE_ATTRIB R_data_class
        R_check_class_etc Rf_copyVector Rf_sortVector;
    (entry 3), true => Rf_copyMatrix;
    (entry 3), true => R_compute_identical Rf_any_duplicated3 Rf_match;
    (entry 4), true => Rf_matchE;
    // hashtab.rs (unique.c)
    (entry 1), true => R_asHashtable R_HashtabSEXP R_isHashtable R_numhash R_typhash R_clrhash;
    (entry 2), true => R_mkhashtab R_remhash R_maphash;
    (entry 3), true => R_gethash R_sethash;
    (leaf), false => Rf_str2type Rf_inherits Rf_isFactor Rf_isOrdered Rf_isUnordered Rf_isNumeric Rf_isNumber
        Rf_isMatrix Rf_isArray Rf_isDataFrame R_pow R_pow_di;
    // envir.rs (envir.c, dstruct.c, R 4.6 resizable vectors & bindings & dots)
    (leaf), false => R_isResizable R_maxLength R_GetVarLocMISSING;
    (entry 1), true => R_duplicateAsResizable R_EnvironmentIsLocked Rf_envlength Rf_envxlength R_DotsExist R_DotsLength
        R_DotsNames R_envSymbols R_IsPackageEnv R_PackageEnvName R_IsNamespaceEnv R_NamespaceEnvSpec
        R_getRegisteredNamespace R_FindNamespace R_ParentEnv;
    (entry 2), true => R_allocResizableVector R_resizeVector R_GetBindingType R_MakeMissingBinding
        R_ActiveBindingFunction R_DelayedBindingExpression R_DelayedBindingEnvironment R_ForcedBindingExpression
        R_BindingIsActive R_BindingIsLocked R_LockBinding R_unLockBinding R_LockEnvironment
        R_existsVarInFrame R_removeVarFromFrame Rf_findFun R_DotsElt R_GetDotType R_DotDelayedExpression
        R_DotDelayedEnvironment R_DotForcedExpression Rf_findVarInFrame R_findVarLocInFrame;
    (entry 1), true => SYMVALUE INTERNAL;
    (entry 3), true => R_MakeActiveBinding R_lsInternal3 R_mkClosure Rf_NewEnvironment;
    (entry 4), true => R_MakeDelayedBinding R_MakeForcedBinding;
    // eval.c, envir.c, attrib.c, coerce.c, util.c, source.c, options.c
    (entry 2), true => Rf_eval Rf_nthcdr Rf_coerceVector Rf_findVar R_NewHashedEnv
        Rf_substitute R_execMethod;
    (entry 4), true => R_subassign3_dflt;
    (leaf), false => Rf_isInteger;
    (entry 3), true => R_tryEval R_tryEvalSilent R_NewEnv Rf_defineVar Rf_setAttrib R_getVar R_forceAndCall Rf_setVar;
    (entry 1), true => R_getAttributes;
    (entry 0), true => Rf_GetOptionWidth;
    (entry 4), true => R_getVarEx;
    (entry 4), true => R_ParseVector;
    (entry 1), true => Rf_GetOption1;
    // context.c
    (entry 2), true => R_ToplevelExec;
    (leaf), false => Rf_begincontext;
    (entry 1), true => Rf_endcontext;
    (entry 4), true => R_ExecWithCleanup;
    (entry 1), true => R_ContinueUnwind;
    (entry 0), true => R_MakeUnwindCont;
    (c), false => Rf_isNull Rf_isSymbol Rf_isLogical Rf_isReal Rf_isComplex Rf_isExpression Rf_isEnvironment
        Rf_isString Rf_isObject Rf_isS4 Rf_isFunction Rf_isPrimitive Rf_isList Rf_isNewList Rf_isPairList
        Rf_isLanguage Rf_isVectorAtomic Rf_isVectorList Rf_isVector Rf_isVectorizable Rf_isValidString
        Rf_isValidStringF Rf_isScalarString R_IsNA R_IsNaN R_finite R_isnancpp Rf_imax2 Rf_imin2 Rf_fmin2 Rf_fmax2
        Rf_strchr Rf_strchr_const R_opendir R_readdir R_closedir R_chk_free R_chk_memcpy R_chk_memset
        IS_ASCII IS_UTF8 ENC_KNOWN IS_CACHED DDVAL Rf_getCharCE Rf_charIsASCII SET_TYPEOF Rf_listAppend R_FreeStringBuffer
        robigo_rtcore_cg;
    (leaf), false => Rf_StringBlank;
    (c), true => R_chk_calloc R_chk_realloc R_NewPreciousMSet R_PreserveInMSet R_ReleaseFromMSet
        Rf_isBlankString Rf_acopy_string R_AllocStringBuffer Rconn_printf GEXspline;
    // sysutils.c, util.c, print.c (sysutils.rs)
    (leaf), false => robigo_rtapi_r_print Ri18n_wctype Ri18n_iswctype Rf_AdobeSymbol2ucs2 Rf_AdobeSymbol2utf8;
    (c), false => R_FlushConsole R_ProcessEvents R_Busy R_ClearerrConsole;
    (entry 0), true => R_CheckStack Rf_PrintDefaults;
    (entry 1), true => Rf_translateChar Rf_translateCharUTF8 Rf_installTrChar Rf_installChar
        Rstrdup Rf_PrintValue R_ExpandFileName R_CheckStack2 R_FileExists Rf_EncodeChar Rf_wtransChar;
    (entry 2), true => Rf_deparse1line Rf_utf8ToLatin1AdobeSymbol2utf8;
    (entry 3), true => RC_fopen Rf_deparse1;
    (entry 4), true => Rf_mbrtowc R_ReadConsole Rf_EncodeElement0 Rf_reEnc;
    (entry 5), true => R_strtod5;
    // connections.c's C view (connections.rs)
    (leaf), false => R_InitOutPStream R_InitInPStream;
    (entry 1), true => R_Unserialize;
    (entry 1), true => getConnection R_GetConnection Rconn_fgetc;
    (entry 2), true => R_Serialize;
    (entry 3), true => Rf_con_pushback R_ReadConnection R_WriteConnection;
    (entry 4), true => R_new_custom_connection;
    // source.c (gram.rs)
    (entry 2), true => parseError;
    // eventloop.c (R_ext/eventloop.h, unix/sys-std.c, unix/sys-unix.c)
    (c), false => removeInputHandler getInputHandler getSelectedHandler R_setStartTime;
    (c), true => addInputHandler R_SelectEx R_checkActivity R_runHandlers;
    // the internet module, unzip, edit, Rprof (internet.rs): not implemented yet
    (entry 0), true => extR_HTTPDStop;
    (entry 1), true => Rdownload Rsockopen Rsocklisten Rsockclose Runzip do_Rprof do_Rprofmem;
    (entry 2), true => extR_HTTPDCreate Rsockconnect Rsockread Rsockwrite;
    (entry 4), true => do_edit R_EditFiles;
    // Rdynload.c's registration API (rdynload.rs): R_registerRoutines may
    // raise its error; the setters touch only the record
    (entry 5), true => R_registerRoutines;
    (entry 3), true => R_RegisterCCallable R_FindSymbol;
    (entry 2), true => R_GetCCallable;
    (entry 1), true => R_getDllInfo;
    (entry 0), true => R_getEmbeddingDllInfo;
    (leaf), false => R_useDynamicSymbols R_forceSymbols;
    // objects.c, attrib.c: S4 C API (s4.rs)
    (leaf), false => isMethodsDispatchOn R_set_quick_method_check R_primitive_methods
        R_primitive_generic R_deferred_default_method robigo_rtapi_methods_namespace;
    (entry 1), true => R_getClassDef_R R_getClassDef R_do_MAKE_CLASS R_do_new_object getPRIMNAME;
    (entry 2), true => R_set_standardGeneric_ptr R_has_slot R_do_slot R_isVirtualClass R_S4_extends R_getS4DataSlot;
    (entry 3), true => Rf_asS4 R_do_slot_assign R_extends;
    (entry 4), true => do_set_prim_method;
    (entry 5), true => R_set_prim_method;
    // nmath.rs (Rmath.h + RNG.c)
    (leaf), false => unif_rand norm_rand exp_rand R_unif_index Rf_sign Rf_fsign Rf_fround Rf_fprec Rf_ftrunc
        Rf_pythag R_log1pexp Rf_log1pexp R_log1pmx Rf_log1pmx R_lgamma1p Rf_lgamma1p signrank_free wilcox_free
        Rf_logspace_add Rf_logspace_sub Rf_log1mexp Rf_pow1p Rf_dpois_raw Rf_dpsifn
        robigo_rtapi_num_math_threads;
    (entry 0), true => Rtanpi GetRNGstate PutRNGstate Rf_choose Rf_lchoose Rf_beta Rf_lbeta Rf_gammafn Rf_lgammafn
        Rf_digamma Rf_trigamma Rf_tetragamma Rf_pentagamma Rf_psigamma Rf_bessel_i Rf_bessel_j Rf_bessel_k Rf_bessel_y
        Rf_rbeta Rf_rbinom Rf_rcauchy Rf_rchisq Rf_rexp Rf_rf Rf_rgamma Rf_rgeom Rf_rhyper Rf_rlnorm Rf_rlogis
        Rf_rnbinom Rf_rnbinom_mu Rf_rnchisq Rf_rnorm Rf_rpois Rf_rsignrank Rf_rt Rf_runif Rf_rweibull Rf_rwilcox;
    (entry 1), true => Rf_lgammafn_sign Rf_bessel_i_ex Rf_bessel_j_ex Rf_bessel_k_ex Rf_bessel_y_ex
        Rf_dbeta Rf_dbinom Rf_dbinom_raw Rf_dcauchy Rf_dchisq Rf_dexp Rf_df Rf_dgamma Rf_dgeom Rf_dhyper
        Rf_dlnorm Rf_dlogis Rf_dnbeta Rf_dnbinom Rf_dnbinom_mu Rf_dnchisq Rf_dnf Rf_dnorm4 Rf_dnt Rf_dpois
        Rf_dsignrank Rf_dt Rf_dunif Rf_dweibull Rf_dwilcox;
    (entry 2), true => Rf_pbeta Rf_pbinom Rf_pcauchy Rf_pchisq Rf_pexp Rf_pf Rf_pgamma Rf_pgeom Rf_phyper
        Rf_plnorm Rf_plogis Rf_pnbeta Rf_pnbinom Rf_pnbinom_mu Rf_pnchisq Rf_pnf Rf_pnorm5 Rf_pnt Rf_ppois
        Rf_psignrank Rf_pt Rf_ptukey Rf_punif Rf_pweibull Rf_pwilcox
        Rf_qbeta Rf_qbinom Rf_qcauchy Rf_qchisq Rf_qexp Rf_qf Rf_qgamma Rf_qgeom Rf_qhyper Rf_qlnorm Rf_qlogis
        Rf_qnbeta Rf_qnbinom Rf_qnbinom_mu Rf_qnchisq Rf_qnf Rf_qnorm5 Rf_qnt Rf_qpois Rf_qsignrank Rf_qt
        Rf_qtukey Rf_qunif Rf_qweibull Rf_qwilcox;
    (entry 4), true => Rf_pnorm_both Rf_rmultinom;
    // linpack.rs (LINPACK, d1mach, interv, Fortran helpers)
    (leaf), false => dqrdc2_ dqrsl_ dqrls_ dqrcf_ dqrqty_ dqrqy_ dqrrsd_ dqrxb_ dqrdc_ dpofa_ dtrsl_ dpbfa_
        dpbsl_ dsvdc_ Rf_d1mach d1mach_ findInterval2 findInterval interv_;
    (entry 0), true => rchkusr_;
    (entry 2), true => rexit_ rwarn_;
    (entry 3), true => rexitc_ rwarnc_ labelpr_;
    (entry 4), true => intpr1_ dblepr1_ realpr1_;
    (entry 5), true => intpr_ dblepr_ realpr_;
    // appl/ (optim.c, lbfgsb.c, uncmin.c, integrate.c): pure-Rust in C mode (calling entries for alloc/errors/callbacks)
    (c), true => vmmin nmmin cgmin lbfgsb samin optif9 fdhess Rdqagi Rdqags;
    // sort.rs (sort.c, qsort.c)
    (leaf), false => R_isort R_rsort R_csort rsort_with_index revsort Rf_revsort iPsort Rf_iPsort rPsort
        Rf_rPsort cPsort Rf_cPsort R_qsort R_qsort_int R_qsort_I R_qsort_int_I;
    // support.rs: per-isolate globals (internal/Defn.h L6 getters), file/gz/iconv/mbcs/format, headless stubs
    (leaf), false => robigo_rtapi_R_Home robigo_rtapi_R_TempDir robigo_rtapi_R_Visible robigo_rtapi_utf8locale
        robigo_rtapi_known_to_be_latin1 robigo_rtapi_OutDec robigo_rtapi_R_interrupts_suspended
        robigo_rtapi_R_interrupts_pending robigo_rtapi_max_contour_segments
        R_fopen R_popen R_system R_tmpnam R_gzopen R_gzgets R_gzclose Riconv_open Riconv Riconv_close
        locale2charset Rf_strIsASCII Rf_utf8clen Rf_utf8toucs Rf_utf8towcs Rf_mbcsToUcs2 Rf_mbcsValid Rf_utf8Valid
        Rf_utf8Toutf8NoPUA
        Ri18n_wcwidth Rf_formatReal Rf_formatComplex Rf_EncodeLogical Rf_EncodeInteger
        Rf_EncodeReal0 Rf_EncodeComplex
        gettext dgettext __dgettext dcgettext __dcgettext ngettext dngettext dcngettext
        bindtextdomain bind_textdomain_codeset textdomain;
    (entry 0), true => do_bmVersion;
    (entry 1), true => Rf_asRboolean Rf_translateCharFP R_ShowMessage;
    (entry 2), true => Rf_ucstoutf8 R_cairoCdynload;
    (entry 4), true => do_X11 do_saveplot;
    // graphics/: pure-Rust GNU R 4.6.2 Graphics Engine
    (leaf), false => robigo_rtapi_baseRegisterIndex Rg_set_col_ptrs Rf_NoDevices Rf_NumDevices Rf_curDevice
        Rf_nextDevice Rf_prevDevice GEgetDevice GEdeviceNumber GEsystemState GEfreeDD
        R_CheckDeviceAvailableBool R_GE_getVersion R_GE_checkVersionOrDie GEdirtyDevice GErecording
        GEMode GENewPage GESetClip GECircle GELine GERect GEPolygon GEPolyline GEPath GERaster GECap
        GEStrWidth GEStrHeight GEText GESymbol R_GE_rasterInterpolate
        GEExpressionWidth GEExpressionHeight GEMathText GEExpressionMetric GEStrMetric GEGlyph GEdeviceDirty;
    (entry 0), true => R_CheckDeviceAvailable GEcreateDD GEcurrentDevice;
    (entry 1), true => GEcreateDevDesc GEdestroyDevDesc GEaddDevice Rf_selectDevice Rf_killDevice GEkillDevice
        Rf_NewFrameConfirm GEunregisterSystem GEinitDisplayList GEcopyDisplayList GE_LENDget GE_LJOINget
        GE_LTYget GEstring_to_pch Rf_col2name R_GE_str2col R_GE_patternType R_GE_linearGradientX1
        R_GE_linearGradientY1 R_GE_linearGradientX2 R_GE_linearGradientY2 R_GE_linearGradientNumStops
        R_GE_linearGradientExtend R_GE_radialGradientCX1 R_GE_radialGradientCY1 R_GE_radialGradientR1
        R_GE_radialGradientCX2 R_GE_radialGradientCY2 R_GE_radialGradientR2 R_GE_radialGradientNumStops
        R_GE_radialGradientExtend R_GE_tilingPatternFunction R_GE_tilingPatternX R_GE_tilingPatternY
        R_GE_tilingPatternWidth R_GE_tilingPatternHeight R_GE_tilingPatternExtend R_GE_clipPathFillRule
        R_GE_maskType R_GE_glyphInfoGlyphs R_GE_glyphInfoFonts R_GE_glyphID R_GE_glyphX R_GE_glyphY
        R_GE_glyphFont R_GE_glyphSize R_GE_glyphColour R_GE_glyphRotation R_GE_hasGlyphRotation
        R_GE_glyphFontFile R_GE_glyphFontIndex R_GE_glyphFontFamily R_GE_glyphFontWeight
        R_GE_glyphFontStyle R_GE_glyphFontPSname R_GE_glyphFontNumVar;
    (entry 2), true => GEaddDevice2 GEregisterSystem GE_LENDpar GE_LJOINpar GE_LTYpar R_GE_linearGradientStop
        R_GE_linearGradientColour R_GE_radialGradientStop R_GE_radialGradientColour
        Rf_RGBpar R_GE_glyphFontVarAxis R_GE_glyphFontVarValue R_GE_glyphFontVarFormatted;
    (entry 3), true => GEaddDevice2f GErecordGraphicOperation Rf_eval_with_gd Rf_RGBpar3 Rf_GPretty;
    (entry 4), true => do_getGraphicsEvent do_getGraphicsEventEnv do_setGraphicsEventEnv
        do_getSnapshot do_playSnapshot Rf_CreateAtVector do_contourLines;
    (entry 5), true => Rf_GAxisPars;
}

#[cfg(not(robigo_no_c))]
internal_entries! {
    // api.c internal leaves & C helpers (never called directly by packages)
    (leaf), false =>
        robigo_rtapi_store robigo_rtapi_remember robigo_rtapi_print robigo_rtapi_warn_length
        robigo_rtapi_alloc_vector_quiet robigo_rtapi_scalar_logical robigo_rtapi_is_shared
        can_read_for_c interrupt_quiet_for_c find_symbol_for_c find_char_for_c
        base_fortran_dtrco;
    (c), false => robigo_rtapi_conn_vfprintf_ptr;
    (c), true => robigo_rtapi_conn_vfprintf;
    (entry 0), true => robigo_rtapi_check_interrupt;
    (entry 2), true => robigo_rtapi_get_attrib;
    (entry 1), true => robigo_rtapi_as_integer robigo_rtapi_as_logical robigo_rtapi_as_real
        robigo_rtapi_as_bool robigo_rtapi_install;
    (entry 3), true => robigo_rtapi_mk_char_len_ce;
    // api.c internal ALTREP entries
    (entry 4), true => robigo_rtapi_alt_get_region robigo_rtapi_inspect_subtree;
    (entry 1), true => robigo_rtapi_alt_is_sorted robigo_rtapi_alt_no_na robigo_rtapi_altvec_dataptr_or_null;
    (entry 2), true => robigo_rtapi_altinteger_elt robigo_rtapi_altreal_elt robigo_rtapi_altlogical_elt
        robigo_rtapi_altraw_elt robigo_rtapi_altlist_elt;
    (entry 3), true => robigo_rtapi_altcomplex_elt robigo_rtapi_altstring_set_elt robigo_rtapi_altlist_set_elt;
    // api.c internal error/warning entries
    (entry 0), true => robigo_rtapi_protect_error robigo_rtapi_unprotect_error;
    (entry 1), true => robigo_rtapi_error robigo_rtapi_not_yet robigo_rtapi_warning robigo_rtapi_reprotect_error
        robigo_rtapi_charsxp_error robigo_rtapi_dataptr_type_error;
    (entry 2), true => robigo_rtapi_errorcall robigo_rtapi_warningcall robigo_rtapi_warningcall_immediate
        robigo_rtapi_extptr_error;
    (entry 3), true => robigo_rtapi_type_error robigo_rtapi_index_error robigo_rtapi_set_index_error;
    // api.c internal allocation / env / length / unwind / tryCatch entries
    (entry 0), true => robigo_rtapi_scalar_real robigo_rtapi_scalar_complex;
    (entry 1), true => robigo_rtapi_scalar_integer robigo_rtapi_env_frame robigo_rtapi_length_slow
        robigo_rtapi_push_error_handler robigo_rtapi_set_handler_stack;
    (entry 2), true => robigo_rtapi_alloc_vector robigo_rtapi_env_set_enclos;
    (entry 3), true => robigo_rtapi_try_catch;
    (entry 4), true => robigo_rtapi_unwind_protect;
    // api.c front-end host-transition entries
    (entry 0), true => robigo_rtapi_fe_flush_console robigo_rtapi_fe_clearerr_console robigo_rtapi_fe_process_events;
    (entry 1), true => robigo_rtapi_fe_busy;
    // connections.rs internal method pointers (stored in RconnC, not dlsym'd)
    (entry 1), true => robigo_rtapi_conn_open robigo_rtapi_conn_close robigo_rtapi_conn_destroy
        robigo_rtapi_conn_fgetc robigo_rtapi_conn_fgetc_internal robigo_rtapi_conn_truncate
        robigo_rtapi_conn_fflush robigo_rtapi_conn_finalizer;
    (entry 3), true => robigo_rtapi_conn_write_formatted robigo_rtapi_conn_seek;
    (entry 4), true => robigo_rtapi_conn_read robigo_rtapi_conn_write;
    // rdynload.rs base-package routines (registered by function pointer)
    (entry 0), true => robigo_rtapi_base_R_getTaskCallbackNames;
    (entry 1), true => robigo_rtapi_base_R_removeTaskCallback;
    (entry 4), true => robigo_rtapi_base_R_addTaskCallback;
    // graphics internal trampoline behind api.c:GEXspline
    (entry 1), true => robigo_rtapi_ge_xspline;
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
/// GNU R's shared immutable sentinel `R_NilValue` (`Rinternals.h`):
/// identical in every isolate (`robigo-heap`'s `shared.rs`), written once
/// during `install()` before any C code runs (L6-compliant).
#[unsafe(no_mangle)]
pub static R_NilValue: std::sync::atomic::AtomicPtr<std::ffi::c_void> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

/// C data globals exported by `robigo` / `robigo-rt` (and `libR.so`),
/// paired with `install()`'s linker retention and parsed by
/// `scripts/gen-exports.py` (`DATA` in Windows `.def`).
#[cfg(not(robigo_no_c))]
macro_rules! data_exports {
    ($($name:ident => $expr:expr;)*) => {
        pub static DATA_EXPORTS: &[&str] = &[$(stringify!($name),)*];
        fn keep_data_exports() {
            std::hint::black_box([$($expr as usize,)*]);
        }
    };
}

#[cfg(not(robigo_no_c))]
data_exports! {
    // GNU R's numeric constants and immutable nil sentinel (above)
    R_NaReal => &R_NaReal as *const f64;
    R_NaInt => &R_NaInt as *const i32;
    R_NaN => &R_NaN as *const f64;
    R_PosInf => &R_PosInf as *const f64;
    R_NegInf => &R_NegInf as *const f64;
    R_NilValue => &R_NilValue as *const _;
    // GNU R's locale and interrupt globals as data (robigo-rtcore)
    mbcslocale => &robigo_rtcore::mbcslocale as *const _;
    R_MB_CUR_MAX => &robigo_rtcore::R_MB_CUR_MAX as *const _;
    utf8locale => &robigo_rtcore::utf8locale as *const _;
    R_interrupts_suspended => &robigo_rtcore::R_interrupts_suspended as *const _;
    R_interrupts_pending => &robigo_rtcore::R_interrupts_pending as *const _;
    // Rinterface.h's C stack words (robigo-rtcore's limits.rs)
    R_CStackStart => &robigo_rtcore::R_CStackStart as *const _;
    R_CStackLimit => &robigo_rtcore::R_CStackLimit as *const _;
    R_CStackDir => &robigo_rtcore::R_CStackDir as *const _;
    // Rinterface.h function pointers (api.c)
    ptr_do_dataentry => &raw const ptr_do_dataentry;
    ptr_do_dataviewer => &raw const ptr_do_dataviewer;
    ptr_do_selectlist => &raw const ptr_do_selectlist;
    ptr_R_addhistory => &raw const ptr_R_addhistory;
    ptr_R_loadhistory => &raw const ptr_R_loadhistory;
    ptr_R_savehistory => &raw const ptr_R_savehistory;
    // R_ext/eventloop.h globals (eventloop.c)
    R_InputHandlers => &raw const R_InputHandlers;
    R_PolledEvents => &raw const R_PolledEvents;
    R_wait_usec => &raw const R_wait_usec;
    Rg_PolledEvents => &raw const Rg_PolledEvents;
    Rg_wait_usec => &raw const Rg_wait_usec;
}

/// C thread-local globals exported by `robigo` / `robigo-rt` and `libR.so`:
/// `robigo_cg` (`crates/robigo-rtcore/include/robigo_capi.h`), parsed by
/// `scripts/gen-exports.py`.
pub static TLS_EXPORTS: &[&str] = &["robigo_cg"];

/// Internal Rust callbacks handed to `api.c` via `robigo_rtapi_set_rust_hooks`
/// so none of these 49 internal helpers needs `#[unsafe(no_mangle)]` (keeping
/// `robigo-libr`'s `cdylib` dynamic symbol table free of internal leaks).
#[cfg(not(robigo_no_c))]
#[repr(C)]
struct ApiRustHooks {
    store: unsafe extern "C" fn(robigo_rtcore::Sexp, *mut robigo_rtcore::Sexp, robigo_rtcore::Sexp),
    remember: unsafe extern "C" fn(robigo_rtcore::Sexp),
    is_shared: unsafe extern "C" fn(robigo_rtcore::Sexp) -> std::ffi::c_int,
    error: unsafe extern "C" fn(*const std::ffi::c_char),
    errorcall: unsafe extern "C" fn(robigo_rtcore::CSexp, *const std::ffi::c_char),
    type_error: unsafe extern "C" fn(*const std::ffi::c_char, *const std::ffi::c_char, robigo_rtcore::CSexp),
    dataptr_type_error: unsafe extern "C" fn(robigo_rtcore::CSexp),
    index_error: unsafe extern "C" fn(*const std::ffi::c_char, isize, isize),
    set_index_error: unsafe extern "C" fn(*const std::ffi::c_char, isize, isize),
    charsxp_error: unsafe extern "C" fn(robigo_rtcore::CSexp),
    extptr_error: unsafe extern "C" fn(*const std::ffi::c_char, robigo_rtcore::CSexp),
    protect_error: unsafe extern "C" fn(),
    unprotect_error: unsafe extern "C" fn(),
    reprotect_error: unsafe extern "C" fn(std::ffi::c_int),
    not_yet: unsafe extern "C" fn(*const std::ffi::c_char),
    warning: unsafe extern "C" fn(*const std::ffi::c_char),
    warningcall: unsafe extern "C" fn(robigo_rtcore::CSexp, *const std::ffi::c_char),
    warningcall_immediate: unsafe extern "C" fn(robigo_rtcore::CSexp, *const std::ffi::c_char),
    print: unsafe extern "C" fn(std::ffi::c_int, *const std::ffi::c_char, usize),
    warn_length: unsafe extern "C" fn() -> std::ffi::c_int,
    length_slow: unsafe extern "C" fn(robigo_rtcore::CSexp) -> isize,
    altvec_dataptr_or_null: unsafe extern "C" fn(robigo_rtcore::CSexp) -> *mut std::ffi::c_void,
    altinteger_elt: unsafe extern "C" fn(robigo_rtcore::CSexp, isize) -> std::ffi::c_int,
    altreal_elt: unsafe extern "C" fn(robigo_rtcore::CSexp, isize) -> f64,
    altlogical_elt: unsafe extern "C" fn(robigo_rtcore::CSexp, isize) -> std::ffi::c_int,
    altraw_elt: unsafe extern "C" fn(robigo_rtcore::CSexp, isize) -> std::ffi::c_int,
    altcomplex_elt: unsafe extern "C" fn(robigo_rtcore::CSexp, isize, *mut std::ffi::c_void) -> std::ffi::c_int,
    altstring_set_elt: unsafe extern "C" fn(robigo_rtcore::CSexp, isize, robigo_rtcore::CSexp) -> std::ffi::c_int,
    altlist_elt: unsafe extern "C" fn(robigo_rtcore::CSexp, isize) -> robigo_rtcore::CSexp,
    altlist_set_elt: unsafe extern "C" fn(robigo_rtcore::CSexp, isize, robigo_rtcore::CSexp) -> std::ffi::c_int,
    unwind_protect: unsafe extern "C" fn(
        *const std::ffi::c_void,
        *mut std::ffi::c_void,
        robigo_rtcore::CSexp,
        *mut robigo_rtcore::Sexp,
    ) -> std::ffi::c_int,
    alt_get_region: unsafe extern "C" fn(robigo_rtcore::CSexp, isize, isize, *mut std::ffi::c_void) -> isize,
    alt_is_sorted: unsafe extern "C" fn(robigo_rtcore::CSexp) -> std::ffi::c_int,
    alt_no_na: unsafe extern "C" fn(robigo_rtcore::CSexp) -> std::ffi::c_int,
    scalar_complex: unsafe extern "C" fn(f64, f64) -> robigo_rtcore::CSexp,
    check_interrupt: unsafe extern "C" fn(),
    get_attrib: unsafe extern "C" fn(robigo_rtcore::CSexp, robigo_rtcore::CSexp) -> robigo_rtcore::CSexp,
    as_integer: unsafe extern "C" fn(robigo_rtcore::CSexp) -> std::ffi::c_int,
    as_logical: unsafe extern "C" fn(robigo_rtcore::CSexp) -> std::ffi::c_int,
    as_real: unsafe extern "C" fn(robigo_rtcore::CSexp) -> f64,
    as_bool: unsafe extern "C" fn(robigo_rtcore::CSexp) -> bool,
    install: unsafe extern "C" fn(*const std::ffi::c_char) -> robigo_rtcore::CSexp,
    mk_char_len_ce:
        unsafe extern "C" fn(*const std::ffi::c_char, std::ffi::c_int, std::ffi::c_int) -> robigo_rtcore::CSexp,
    can_read: unsafe extern "C" fn(*mut robigo_rtcore::CGlobals, robigo_rtcore::Sexp, robigo_rtcore::Sexp) -> bool,
    interrupt_quiet: unsafe extern "C" fn(*mut robigo_rtcore::CGlobals) -> bool,
    find_symbol: unsafe extern "C" fn(*mut robigo_rtcore::CGlobals, *const std::ffi::c_char) -> robigo_rtcore::Sexp,
    find_char: unsafe extern "C" fn(*mut robigo_rtcore::CGlobals, *const u8, usize) -> robigo_rtcore::Sexp,
    alloc_vector_quiet:
        unsafe extern "C" fn(*mut robigo_rtcore::CGlobals, std::ffi::c_uint, isize) -> robigo_rtcore::Sexp,
    alloc_vector: unsafe extern "C" fn(std::ffi::c_uint, isize) -> robigo_rtcore::CSexp,
    scalar_integer: unsafe extern "C" fn(std::ffi::c_int) -> robigo_rtcore::CSexp,
    scalar_real: unsafe extern "C" fn(f64) -> robigo_rtcore::CSexp,
    scalar_logical: unsafe extern "C" fn(*mut robigo_rtcore::CGlobals, std::ffi::c_int) -> robigo_rtcore::Sexp,
    printname: unsafe extern "C" fn(robigo_rtcore::Sexp) -> robigo_rtcore::Sexp,
    env_frame: unsafe extern "C" fn(robigo_rtcore::CSexp) -> robigo_rtcore::CSexp,
    env_set_enclos: unsafe extern "C" fn(robigo_rtcore::CSexp, robigo_rtcore::CSexp),
    try_catch:
        unsafe extern "C" fn(*mut std::ffi::c_void, robigo_rtcore::CSexp, std::ffi::c_int) -> robigo_rtcore::CSexp,
    push_error_handler: unsafe extern "C" fn(*mut std::ffi::c_void) -> robigo_rtcore::CSexp,
    set_handler_stack: unsafe extern "C" fn(robigo_rtcore::CSexp),
    note_dir_listed: unsafe extern "C" fn(*const std::ffi::c_char),
    conn_write_formatted:
        unsafe extern "C" fn(*mut robigo_rt::rconn::RconnC, *const std::ffi::c_char, usize) -> std::ffi::c_int,
    ge_xspline: unsafe extern "C" fn(*const std::ffi::c_void) -> robigo_rtcore::CSexp,
}

#[cfg(not(robigo_no_c))]
fn init_api_hooks() {
    unsafe extern "C" {
        fn robigo_rtapi_set_rust_hooks(h: *const ApiRustHooks);
    }
    let hooks = ApiRustHooks {
        store: errors::robigo_rtapi_store,
        remember: errors::robigo_rtapi_remember,
        is_shared: support::robigo_rtapi_is_shared,
        error: errors::robigo_rtapi_error,
        errorcall: errors::robigo_rtapi_errorcall,
        type_error: errors::robigo_rtapi_type_error,
        dataptr_type_error: errors::robigo_rtapi_dataptr_type_error,
        index_error: errors::robigo_rtapi_index_error,
        set_index_error: errors::robigo_rtapi_set_index_error,
        charsxp_error: errors::robigo_rtapi_charsxp_error,
        extptr_error: errors::robigo_rtapi_extptr_error,
        protect_error: errors::robigo_rtapi_protect_error,
        unprotect_error: errors::robigo_rtapi_unprotect_error,
        reprotect_error: errors::robigo_rtapi_reprotect_error,
        not_yet: errors::robigo_rtapi_not_yet,
        warning: errors::robigo_rtapi_warning,
        warningcall: errors::robigo_rtapi_warningcall,
        warningcall_immediate: errors::robigo_rtapi_warningcall_immediate,
        print: errors::robigo_rtapi_print,
        warn_length: errors::robigo_rtapi_warn_length,
        length_slow: eval::robigo_rtapi_length_slow,
        altvec_dataptr_or_null: altrep::robigo_rtapi_altvec_dataptr_or_null,
        altinteger_elt: altrep::robigo_rtapi_altinteger_elt,
        altreal_elt: altrep::robigo_rtapi_altreal_elt,
        altlogical_elt: altrep::robigo_rtapi_altlogical_elt,
        altraw_elt: altrep::robigo_rtapi_altraw_elt,
        altcomplex_elt: altrep::robigo_rtapi_altcomplex_elt,
        altstring_set_elt: altrep::robigo_rtapi_altstring_set_elt,
        altlist_elt: altrep::robigo_rtapi_altlist_elt,
        altlist_set_elt: altrep::robigo_rtapi_altlist_set_elt,
        unwind_protect: unwind::robigo_rtapi_unwind_protect,
        alt_get_region: altregion::robigo_rtapi_alt_get_region,
        alt_is_sorted: altregion::robigo_rtapi_alt_is_sorted,
        alt_no_na: altregion::robigo_rtapi_alt_no_na,
        scalar_complex: memory::robigo_rtapi_scalar_complex,
        check_interrupt: unwind::robigo_rtapi_check_interrupt,
        get_attrib: eval::robigo_rtapi_get_attrib,
        as_integer: eval::robigo_rtapi_as_integer,
        as_logical: eval::robigo_rtapi_as_logical,
        as_real: eval::robigo_rtapi_as_real,
        as_bool: eval::robigo_rtapi_as_bool,
        install: memory::robigo_rtapi_install,
        mk_char_len_ce: memory::robigo_rtapi_mk_char_len_ce,
        can_read: can_read_for_c,
        interrupt_quiet: interrupt_quiet_for_c,
        find_symbol: find_symbol_for_c,
        find_char: find_char_for_c,
        alloc_vector_quiet: memory::robigo_rtapi_alloc_vector_quiet,
        alloc_vector: memory::robigo_rtapi_alloc_vector,
        scalar_integer: memory::robigo_rtapi_scalar_integer,
        scalar_real: memory::robigo_rtapi_scalar_real,
        scalar_logical: memory::robigo_rtapi_scalar_logical,
        printname: errors::robigo_rtapi_printname,
        env_frame: envir::robigo_rtapi_env_frame,
        env_set_enclos: envir::robigo_rtapi_env_set_enclos,
        try_catch: trycatch::robigo_rtapi_try_catch,
        push_error_handler: trycatch::robigo_rtapi_push_error_handler,
        set_handler_stack: trycatch::robigo_rtapi_set_handler_stack,
        note_dir_listed: support::robigo_rtapi_note_dir_listed,
        conn_write_formatted: connections::robigo_rtapi_conn_write_formatted,
        ge_xspline: graphics::robigo_rtapi_ge_xspline,
    };
    // SAFETY: writes an immutable function-pointer table of static Rust fns once during install.
    unsafe { robigo_rtapi_set_rust_hooks(&hooks) };
}

fn init_process_symbols(cx: &Cx) {
    #[cfg(not(robigo_no_c))]
    {
        // api.c was compiled with a robigo_layout.h: a stale or mixed build (an
        // archive of another checkout's, a reused OUT_DIR) fails here, before
        // api.c reads a word of any object
        check_layout();
        init_api_hooks();
    }
    R_NilValue.store(cx.nil().sexp().as_ptr().cast(), std::sync::atomic::Ordering::Release);
    #[cfg(not(robigo_no_c))]
    {
        std::hint::black_box(EXPORTS.as_ptr());
        std::hint::black_box(libr_stubs().as_ptr());
        keep_data_exports();
    }
}

/// Allocate an immutable length-1 character vector containing `bytes` and root
/// it in a `Global` (kept at crate root in hot `.text` so startup `install`
/// paths never fault `.text.cold` pages for `attrib` or `envir`).
pub(crate) fn alloc_immutable_char1_global(cx: &mut Cx, bytes: &[u8]) -> Option<robigo_rtcore::Global> {
    cx.scope(|cx, s| {
        let o = s.out(cx);
        let r = o.root();
        cx.build(o, |cx| {
            let mut v = cx.alloc_vector::<robigo_rtcore::Char<'_>>(1)?;
            v.set(0, cx.mk_char(bytes, robigo_rtcore::Encoding::Native)?);
            let v = v.finish();
            // SAFETY: fresh length-1 vector of this isolate, marked immutable.
            unsafe { v.as_ref().sexp().mark_not_mutable() };
            Ok(v.into())
        })
        .ok()
        .map(|()| cx.global(r.bind(cx)))
    })
}

fn exit_cleanup_graphics(cx: &mut Cx) {
    if graphics::state::is_initialized(cx) {
        graphics::devices::kill_all_devices(cx);
    }
}

/// Make `cx`'s isolate one that runs package C code: `.Call` and
/// `dyn.load` bound (run after [`robigo_rt::install`], before base boots,
/// whose stubs go only where nothing is defined), the base DLL in the table, and the export table touched so
/// that every export is linked.
pub fn install(cx: &mut Cx) {
    init_process_symbols(cx);
    attrib::install(cx);
    envir::install(cx);
    sysutils::install(cx);
    rdynload::install(cx);
    dotcode::install(cx);
    connections::install(cx);
    trycatch::install(cx);
    support::install(cx);
    graphics::state::install(cx);
    cx.set_ext(robigo_rt::repl::ExitCleanupHook(exit_cleanup_graphics));
}

pub(crate) fn can_snapshot(cx: &Cx) -> Result<(), &'static str> {
    robigo_rt::can_snapshot(cx)?;
    graphics::state::can_snapshot(cx)?;
    pkgs::grdevices::state::can_snapshot(cx)?;
    if robigo_stdpkgs::stats_part2::ts_arima::has_active_states(cx) {
        return Err("active Starma states present");
    }
    if support::is_initialized(cx) {
        return Err("C support state already initialized");
    }
    if sysutils::has_na_roots(cx) {
        return Err("R_print NA roots already initialized");
    }
    Ok(())
}

pub(crate) fn restore_after_load(
    cx: &mut Cx,
    restored: &mut robigo_rtcore::RestoredExts,
    dll_snap: rdynload::DllSnapshot,
) -> Result<(), robigo_rtcore::PersistError> {
    init_process_symbols(cx);
    attrib::restore_after_load(cx, restored)?;
    envir::restore_after_load(cx, restored)?;
    sysutils::install(cx);
    // Install `graphics::state` BEFORE `rdynload::restore_after_load` so
    // rebuilding `grDevices` and `graphics` built-in DLLs can register their
    // color callbacks and base graphics system onto `GraphicsState`.
    graphics::state::install(cx);
    cx.set_ext(robigo_rt::repl::ExitCleanupHook(exit_cleanup_graphics));
    rdynload::restore_after_load(cx, dll_snap)?;
    dotcode::install(cx);
    connections::install(cx);
    trycatch::install(cx);
    support::install(cx);
    pkgs::methods::restore_after_load(cx, restored)?;
    trycatch::restore_after_load(cx, restored)?;
    Ok(())
}

/// One "not implemented yet" stub of a libR entry (build.rs's
/// `libr_stubs.c`): its name, and the stub's address. The name resolves to
/// the stub unless robigo exports a real function of that name.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct LibrStub {
    name: *const std::ffi::c_char,
    pub stub: *const (),
}

// SAFETY: a static string and a function's address, both immutable.
unsafe impl Sync for LibrStub {}

impl LibrStub {
    pub fn name(&self) -> &'static str {
        // SAFETY: build.rs writes each name as a C string literal of a C name
        // (ASCII), which lives as long as the program.
        unsafe { std::ffi::CStr::from_ptr(self.name) }.to_str().expect("robigo-rtapi: a stub name is ASCII")
    }
}

/// The stubs of the libR entries GNU R 4.6.2 offers packages
/// (`crates/robigo-rtapi/libr-4.6.tsv`), one per function an installed header
/// declares; [`install`] touches the table so that every stub is linked.
#[cfg(not(robigo_no_c))]
pub fn libr_stubs() -> &'static [LibrStub] {
    #[allow(clashing_extern_declarations)]
    unsafe extern "C" {
        static robigo_libr_stubs: [LibrStub; 0];
        static robigo_libr_stubs_len: usize;
    }
    // SAFETY: a constant of libr_stubs.c, which has `n` entries.
    unsafe { std::slice::from_raw_parts((&raw const robigo_libr_stubs).cast::<LibrStub>(), robigo_libr_stubs_len) }
}

#[cfg(robigo_no_c)]
pub fn libr_stubs() -> &'static [LibrStub] {
    &[]
}

/// The layout `api.c` was compiled with (the table of its
/// `robigo_layout.h`), and the heap's (`robigo_heap::layout::TABLE`): equal,
/// or `api.c` reads the wrong words. The header is written from the same
/// table, so a difference is a stale build. [`install`] checks it once per
/// process start.
#[cfg(not(robigo_no_c))]
pub fn check_layout() {
    #[allow(clashing_extern_declarations)]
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

#[cfg(robigo_no_c)]
pub fn check_layout() {}
