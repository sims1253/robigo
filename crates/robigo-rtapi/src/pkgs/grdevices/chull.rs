//! Thin C-ABI shim for `grDevices::chull`.
//!
//! Pure-Rust implementation lives in `robigo_stdpkgs::grdevices::chull`.

use super::run_native;
use robigo_rtcore::{CSexp, Ref};

/// `.Call(C_chull, x)`.
// R: chull.c:chull
pub(super) extern "C" fn chull(x: CSexp) -> CSexp {
    // SAFETY: called via `.Call` with a valid SEXP on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, s| {
                let xr = s.root(cx, Ref::from_sexp(x.into_sexp(), cx));
                robigo_stdpkgs::grdevices::chull::chull_impl(cx, s, xr)
            })
        })
    }
}
