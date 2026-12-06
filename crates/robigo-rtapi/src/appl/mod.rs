//! Pure-Rust ports of GNU R 4.6.2's `src/appl/` optimization and numerical
//! integration routines:
//! - `optim.rs`: `vmmin`, `nmmin`, `cgmin`, `samin`, `lbfgsb` (`src/appl/optim.c`)
//! - `lbfgsb.rs`: `setulb` (`src/appl/lbfgsb.c`)
//! - `uncmin.rs`: `optif9`, `fdhess` (`src/appl/uncmin.c`)
//! - `integrate.rs`: `Rdqags`, `Rdqagi` (`src/appl/integrate.c`)
//!
//! All functions here stay in C mode (`Kind::C` in `EXPORTS`): they hold no
//! Rust `Drop` values across callbacks, `R_alloc`, `Rf_error`, or
//! `R_CheckUserInterrupt`, so a `longjmp` on error or interrupt unwinds
//! cleanly with zero leaks (scratch memory uses `R_alloc`/`S_alloc` or stack
//! arrays of `Copy` types, matching GNU R).

mod integrate;
mod lbfgsb;
mod optim;
mod uncmin;

pub use integrate::{Rdqagi, Rdqags};
pub(crate) use optim::OptStruct;
pub use optim::{cgmin, lbfgsb, nmmin, samin, vmmin};
pub use uncmin::{fdhess, optif9};

use robigo_rtcore::Sexp;
use std::ffi::{c_char, c_int, c_void};

pub type OptimFn = unsafe extern "C" fn(c_int, *mut f64, *mut c_void) -> f64;
pub use uncmin::FcnP as OptimGr;
pub type IntegrFn = unsafe extern "C" fn(*mut f64, c_int, *mut c_void);

unsafe extern "C" {
    pub(self) fn R_alloc(n: usize, size: c_int) -> *mut c_char;
    pub(self) fn S_alloc(n: libc::c_long, size: c_int) -> *mut c_char;
    pub(self) fn Rf_error(fmt: *const c_char, ...) -> !;
    pub(self) fn Rprintf(fmt: *const c_char, ...);
    pub(self) fn GetRNGstate();
    pub(self) fn PutRNGstate();
    pub(self) fn unif_rand() -> f64;
    pub(self) fn norm_rand() -> f64;
    pub(self) fn Rf_isNull(s: Sexp) -> c_int;
    pub(self) fn Rf_allocVector(t: c_int, n: isize) -> Sexp;
    pub(self) fn REAL(x: Sexp) -> *mut f64;
    pub(self) fn SETCADR(x: Sexp, y: Sexp) -> Sexp;
    pub(self) fn Rf_eval(e: Sexp, rho: Sexp) -> Sexp;
    pub(self) fn Rf_coerceVector(v: Sexp, t: c_int) -> Sexp;
    pub(self) fn LENGTH(x: Sexp) -> c_int;
    pub(self) fn Rf_protect(s: Sexp) -> Sexp;
    pub(self) fn Rf_unprotect(n: c_int);
    pub(self) fn R_ProtectWithIndex(s: Sexp, ipx: *mut c_int);
    pub(self) fn R_Reprotect(s: Sexp, ipx: c_int);
}

#[inline]
unsafe fn r_alloc_f64(n: usize) -> *mut f64 {
    // SAFETY: called inside an active isolate during an appl routine; R_alloc returns 8-byte aligned memory.
    unsafe { R_alloc(n, std::mem::size_of::<f64>() as c_int).cast::<f64>() }
}

#[inline]
unsafe fn s_alloc_f64(n: usize) -> *mut f64 {
    debug_assert!(n <= libc::c_long::MAX as usize, "S_alloc length exceeds c_long");
    // SAFETY: called inside an active isolate during an appl routine; S_alloc returns zeroed 8-byte aligned memory.
    unsafe { S_alloc(n as libc::c_long, std::mem::size_of::<f64>() as c_int).cast::<f64>() }
}

#[inline]
unsafe fn r_alloc_i32(n: usize) -> *mut c_int {
    // SAFETY: called inside an active isolate during an appl routine; R_alloc returns aligned memory.
    unsafe { R_alloc(n, std::mem::size_of::<c_int>() as c_int).cast::<c_int>() }
}

#[inline]
unsafe fn r_error(msg: &std::ffi::CStr) -> ! {
    // SAFETY: valid NUL-terminated format and message strings; Rf_error diverges via longjmp.
    unsafe { Rf_error(c"%s".as_ptr(), msg.as_ptr()) }
}
