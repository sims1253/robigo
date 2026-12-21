//! Pure-Rust port of GNU R 4.6.2's `stats/src/optim.c`, `stats/src/optimize.c`,
//! `stats/src/integrate.c`, and `stats/src/zeroin.c`:
//! - `optim`, `optimhess` (reusing `crate::appl::{nmmin, samin, vmmin, cgmin, lbfgsb}`)
//! - `call_dqags`, `call_dqagi` (reusing `crate::appl::{Rdqags, Rdqagi}`)
//! - `nlm` (reusing `crate::appl::{optif9, fdhess}`)
//! - `do_fmin` (`Brent_fmin`) and `zeroin2` (`R_zeroin2`)
//!
//! The `appl`-calling entry points (`optim`, `optimhess`, `call_dqags`,
//! `call_dqagi`, `nlm`) stay in C mode (no Rust `Drop` values on the stack
//! across `R_alloc`/`Rf_eval`/`Rf_error`/`appl::*` calls), matching `crate::appl`.

#[cfg(not(robigo_no_c))]
mod c_optim {
    use robigo_heap::{NA_INTEGER, NA_LOGICAL};
    use robigo_rtcore::Sexp;
    use robigo_rtcore::types::*;
    use robigo_stdpkgs::stats::common::is_na_real;
    use std::ffi::{CStr, c_char, c_int, c_void};

    unsafe extern "C" {
        fn R_alloc(n: usize, size: c_int) -> *mut c_char;
        fn Rf_error(fmt: *const c_char, ...) -> !;
        fn Rf_warning(fmt: *const c_char, ...);
        fn Rprintf(fmt: *const c_char, ...);
        fn Rf_allocVector(t: c_int, n: isize) -> Sexp;
        fn Rf_allocMatrix(t: c_int, nrow: c_int, ncol: c_int) -> Sexp;
        fn Rf_ScalarReal(x: f64) -> Sexp;
        fn Rf_mkChar(name: *const c_char) -> Sexp;
        fn Rf_mkString(s: *const c_char) -> Sexp;
        fn Rf_install(name: *const c_char) -> Sexp;
        fn Rf_lang2(s: Sexp, t: Sexp) -> Sexp;
        fn Rf_eval(e: Sexp, rho: Sexp) -> Sexp;
        fn Rf_coerceVector(v: Sexp, t: c_int) -> Sexp;
        fn Rf_duplicate(s: Sexp) -> Sexp;
        fn Rf_getAttrib(vec: Sexp, name: Sexp) -> Sexp;
        fn Rf_setAttrib(vec: Sexp, name: Sexp, val: Sexp) -> Sexp;
        fn Rf_asInteger(x: Sexp) -> c_int;
        fn Rf_asReal(x: Sexp) -> f64;
        fn Rf_asLogical(x: Sexp) -> c_int;
        fn Rf_isNull(s: Sexp) -> c_int;
        fn Rf_isFunction(s: Sexp) -> c_int;
        fn Rf_isString(s: Sexp) -> c_int;
        fn Rf_isNewList(s: Sexp) -> c_int;
        fn Rf_isNumeric(s: Sexp) -> c_int;
        fn Rf_isReal(s: Sexp) -> c_int;
        fn Rf_isInteger(s: Sexp) -> c_int;
        fn TYPEOF(x: Sexp) -> c_int;
        fn LENGTH(x: Sexp) -> c_int;
        fn CAR(e: Sexp) -> Sexp;
        fn CDR(e: Sexp) -> Sexp;
        fn SETCADR(x: Sexp, y: Sexp) -> Sexp;
        fn REAL(x: Sexp) -> *mut f64;
        fn INTEGER(x: Sexp) -> *mut c_int;
        fn VECTOR_ELT(x: Sexp, i: isize) -> Sexp;
        fn SET_VECTOR_ELT(x: Sexp, i: isize, v: Sexp) -> Sexp;
        fn STRING_ELT(x: Sexp, i: isize) -> Sexp;
        fn SET_STRING_ELT(x: Sexp, i: isize, v: Sexp);
        fn R_CHAR(x: Sexp) -> *const c_char;
        fn NO_REFERENCES(x: Sexp) -> c_int;
        fn MARK_NOT_MUTABLE(x: Sexp);
        fn Rf_protect(s: Sexp) -> Sexp;
        fn Rf_unprotect(n: c_int);
        fn R_ProtectWithIndex(s: Sexp, ipx: *mut c_int);
        fn R_Reprotect(s: Sexp, ipx: c_int);
    }

    #[inline]
    unsafe fn maybe_referenced(x: Sexp) -> bool {
        // SAFETY: active isolate.
        unsafe { NO_REFERENCES(x) == 0 }
    }

    #[inline]
    unsafe fn nil_sexp() -> Sexp {
        // SAFETY: called in C mode inside active isolate; reads without allocating.
        unsafe { robigo_rtcore::enter_leaf(|cx| cx.nil().sexp()) }
    }

    #[inline]
    unsafe fn names_sym() -> Sexp {
        // SAFETY: active isolate; `"names"` is an interned base symbol.
        unsafe { Rf_install(c"names".as_ptr()) }
    }

    #[inline]
    unsafe fn dimnames_sym() -> Sexp {
        // SAFETY: active isolate; `"dimnames"` is an interned base symbol.
        unsafe { Rf_install(c"dimnames".as_ptr()) }
    }

    #[inline]
    unsafe fn r_alloc_f64(n: usize) -> *mut f64 {
        // SAFETY: active isolate, 8-byte aligned.
        unsafe { R_alloc(n, std::mem::size_of::<f64>() as c_int).cast::<f64>() }
    }

    #[inline]
    unsafe fn r_alloc_i32(n: usize) -> *mut c_int {
        // SAFETY: active isolate.
        unsafe { R_alloc(n, std::mem::size_of::<c_int>() as c_int).cast::<c_int>() }
    }

    // =========================================================================
    // optim.c
    // =========================================================================

    use crate::appl::OptStruct;

    #[cold]
    unsafe fn get_list_element(list: Sexp, name: &CStr) -> Sexp {
        // SAFETY: called in C mode inside active isolate.
        unsafe {
            if Rf_isNewList(list) == 0 {
                Rf_error(c"invalid argument type".as_ptr());
            }
            let mut elmt = nil_sexp();
            let names = Rf_getAttrib(list, names_sym());
            if TYPEOF(names) != STRSXP as c_int {
                return elmt;
            }
            let n = LENGTH(list);
            for i in 0..n {
                let s = R_CHAR(STRING_ELT(names, i as isize));
                if libc::strcmp(s, name.as_ptr()) == 0 {
                    elmt = VECTOR_ELT(list, i as isize);
                    break;
                }
            }
            elmt
        }
    }

    #[cold]
    unsafe extern "C" fn fminfn(n: c_int, p: *mut f64, ex: *mut c_void) -> f64 {
        // SAFETY: C-mode callback invoked by appl optimizers with valid `ex = *mut OptStruct`.
        unsafe {
            let os = &*(ex.cast::<OptStruct>());
            let mut ipx: c_int = 0;
            let x = Rf_protect(Rf_allocVector(REALSXP as c_int, n as isize));
            if Rf_isNull(os.names) == 0 {
                Rf_setAttrib(x, names_sym(), os.names);
            }
            let rx = REAL(x);
            for i in 0..(n as usize) {
                let pi = *p.add(i);
                if !pi.is_finite() {
                    Rf_error(c"non-finite value supplied by optim".as_ptr());
                }
                *rx.add(i) = pi * (*os.parscale.add(i));
            }
            SETCADR(os.r_fcall, x);
            let mut s = Rf_eval(os.r_fcall, os.r_env);
            R_ProtectWithIndex(s, &mut ipx);
            s = Rf_coerceVector(s, REALSXP as c_int);
            R_Reprotect(s, ipx);
            if LENGTH(s) != 1 {
                Rf_error(c"objective function in optim evaluates to length %d not 1".as_ptr(), LENGTH(s));
            }
            let val = *REAL(s) / os.fnscale;
            Rf_unprotect(2);
            val
        }
    }

    #[cold]
    unsafe extern "C" fn fmingr(n: c_int, p: *mut f64, df: *mut f64, ex: *mut c_void) {
        // SAFETY: C-mode callback invoked by appl optimizers with valid `ex = *mut OptStruct`.
        unsafe {
            let os = &*(ex.cast::<OptStruct>());
            let mut ipx_s: c_int = 0;
            let mut ipx_x: c_int = 0;

            if Rf_isNull(os.r_gcall) == 0 {
                let x = Rf_protect(Rf_allocVector(REALSXP as c_int, n as isize));
                if Rf_isNull(os.names) == 0 {
                    Rf_setAttrib(x, names_sym(), os.names);
                }
                let rx = REAL(x);
                for i in 0..(n as usize) {
                    let pi = *p.add(i);
                    if !pi.is_finite() {
                        Rf_error(c"non-finite value supplied by optim".as_ptr());
                    }
                    *rx.add(i) = pi * (*os.parscale.add(i));
                }
                SETCADR(os.r_gcall, x);
                let mut s = Rf_eval(os.r_gcall, os.r_env);
                R_ProtectWithIndex(s, &mut ipx_s);
                s = Rf_coerceVector(s, REALSXP as c_int);
                R_Reprotect(s, ipx_s);
                if LENGTH(s) != n {
                    Rf_error(c"gradient in optim evaluated to length %d not %d".as_ptr(), LENGTH(s), n);
                }
                let rs = REAL(s);
                for i in 0..(n as usize) {
                    *df.add(i) = *rs.add(i) * (*os.parscale.add(i)) / os.fnscale;
                }
                Rf_unprotect(2);
            } else {
                let mut x = Rf_allocVector(REALSXP as c_int, n as isize);
                R_ProtectWithIndex(x, &mut ipx_x);
                Rf_setAttrib(x, names_sym(), os.names);
                MARK_NOT_MUTABLE(x);
                for i in 0..(n as usize) {
                    *REAL(x).add(i) = *p.add(i) * (*os.parscale.add(i));
                }
                SETCADR(os.r_fcall, x);
                if os.usebounds == 0 {
                    for i in 0..(n as usize) {
                        let eps = *os.ndeps.add(i);
                        if maybe_referenced(x) {
                            x = Rf_duplicate(x);
                            R_Reprotect(x, ipx_x);
                            SETCADR(os.r_fcall, x);
                        }
                        *REAL(x).add(i) = (*p.add(i) + eps) * (*os.parscale.add(i));
                        let mut s = Rf_eval(os.r_fcall, os.r_env);
                        R_ProtectWithIndex(s, &mut ipx_s);
                        s = Rf_coerceVector(s, REALSXP as c_int);
                        R_Reprotect(s, ipx_s);
                        if LENGTH(s) != 1 {
                            Rf_error(c"objective function in optim evaluates to length %d not 1".as_ptr(), LENGTH(s));
                        }
                        let val1 = *REAL(s) / os.fnscale;
                        if maybe_referenced(x) {
                            x = Rf_duplicate(x);
                            R_Reprotect(x, ipx_x);
                            SETCADR(os.r_fcall, x);
                        }
                        *REAL(x).add(i) = (*p.add(i) - eps) * (*os.parscale.add(i));
                        s = Rf_eval(os.r_fcall, os.r_env);
                        R_Reprotect(s, ipx_s);
                        s = Rf_coerceVector(s, REALSXP as c_int);
                        R_Reprotect(s, ipx_s);
                        if LENGTH(s) != 1 {
                            Rf_error(c"objective function in optim evaluates to length %d not 1".as_ptr(), LENGTH(s));
                        }
                        let val2 = *REAL(s) / os.fnscale;
                        let d = (val1 - val2) / (2.0 * eps);
                        *df.add(i) = d;
                        if !d.is_finite() {
                            Rf_error(c"non-finite finite-difference value [%d]".as_ptr(), (i + 1) as c_int);
                        }
                        if maybe_referenced(x) {
                            x = Rf_duplicate(x);
                            R_Reprotect(x, ipx_x);
                            SETCADR(os.r_fcall, x);
                        }
                        *REAL(x).add(i) = *p.add(i) * (*os.parscale.add(i));
                        Rf_unprotect(1);
                    }
                } else {
                    for i in 0..(n as usize) {
                        let mut eps = *os.ndeps.add(i);
                        let mut epsused = eps;
                        let mut tmp = *p.add(i) + eps;
                        if tmp > *os.upper.add(i) {
                            tmp = *os.upper.add(i);
                            epsused = tmp - *p.add(i);
                        }
                        if maybe_referenced(x) {
                            x = Rf_duplicate(x);
                            R_Reprotect(x, ipx_x);
                            SETCADR(os.r_fcall, x);
                        }
                        *REAL(x).add(i) = tmp * (*os.parscale.add(i));
                        let mut s = Rf_eval(os.r_fcall, os.r_env);
                        R_ProtectWithIndex(s, &mut ipx_s);
                        s = Rf_coerceVector(s, REALSXP as c_int);
                        R_Reprotect(s, ipx_s);
                        if LENGTH(s) != 1 {
                            Rf_error(c"objective function in optim evaluates to length %d not 1".as_ptr(), LENGTH(s));
                        }
                        let val1 = *REAL(s) / os.fnscale;
                        tmp = *p.add(i) - eps;
                        if tmp < *os.lower.add(i) {
                            tmp = *os.lower.add(i);
                            eps = *p.add(i) - tmp;
                        }
                        if maybe_referenced(x) {
                            x = Rf_duplicate(x);
                            R_Reprotect(x, ipx_x);
                            SETCADR(os.r_fcall, x);
                        }
                        *REAL(x).add(i) = tmp * (*os.parscale.add(i));
                        s = Rf_eval(os.r_fcall, os.r_env);
                        R_Reprotect(s, ipx_s);
                        s = Rf_coerceVector(s, REALSXP as c_int);
                        R_Reprotect(s, ipx_s);
                        if LENGTH(s) != 1 {
                            Rf_error(c"objective function in optim evaluates to length %d not 1".as_ptr(), LENGTH(s));
                        }
                        let val2 = *REAL(s) / os.fnscale;
                        let d = (val1 - val2) / (epsused + eps);
                        *df.add(i) = d;
                        if !d.is_finite() {
                            Rf_error(c"non-finite finite-difference value [%d]".as_ptr(), (i + 1) as c_int);
                        }
                        if maybe_referenced(x) {
                            x = Rf_duplicate(x);
                            R_Reprotect(x, ipx_x);
                            SETCADR(os.r_fcall, x);
                        }
                        *REAL(x).add(i) = *p.add(i) * (*os.parscale.add(i));
                        Rf_unprotect(1);
                    }
                }
                Rf_unprotect(1);
            }
        }
    }

    /// `.External2(C_optim, par, fn, gr, method, control, lower, upper)`
    // R: stats/src/optim.c:optim
    #[cold]
    pub unsafe extern "C" fn optim_ext(_call: Sexp, _op: Sexp, mut args: Sexp, rho: Sexp) -> Sexp {
        // SAFETY: C-mode `.External2` entry point; no Rust `Drop` values live across C API calls.
        unsafe {
            args = CDR(args);
            let os = R_alloc(1, std::mem::size_of::<OptStruct>() as c_int).cast::<OptStruct>();
            std::ptr::write(
                os,
                OptStruct {
                    r_fcall: nil_sexp(),
                    r_gcall: nil_sexp(),
                    r_env: rho,
                    ndeps: std::ptr::null_mut(),
                    fnscale: 1.0,
                    parscale: std::ptr::null_mut(),
                    usebounds: 0,
                    lower: std::ptr::null_mut(),
                    upper: std::ptr::null_mut(),
                    names: nil_sexp(),
                },
            );
            let mut par = CAR(args);
            (*os).names = Rf_getAttrib(par, names_sym());
            args = CDR(args);
            let fn_s = CAR(args);
            if Rf_isFunction(fn_s) == 0 {
                Rf_error(c"'fn' is not a function".as_ptr());
            }
            args = CDR(args);
            let gr = CAR(args);
            args = CDR(args);
            let method = CAR(args);
            if Rf_isString(method) == 0 || LENGTH(method) != 1 {
                Rf_error(c"invalid '%s' argument".as_ptr(), c"method".as_ptr());
            }
            let tn = R_CHAR(STRING_ELT(method, 0));
            args = CDR(args);
            let options = CAR(args);
            (*os).r_fcall = Rf_protect(Rf_lang2(fn_s, nil_sexp()));
            let mut par_index: c_int = 0;
            par = Rf_coerceVector(par, REALSXP as c_int);
            R_ProtectWithIndex(par, &mut par_index);
            if maybe_referenced(par) {
                par = Rf_duplicate(par);
                R_Reprotect(par, par_index);
            }
            let npar = LENGTH(par);
            let dpar = r_alloc_f64(npar as usize);
            let opar = r_alloc_f64(npar as usize);
            let mut trace = Rf_asInteger(get_list_element(options, c"trace"));
            (*os).fnscale = Rf_asReal(get_list_element(options, c"fnscale"));
            let mut tmp = get_list_element(options, c"parscale");
            if LENGTH(tmp) != npar {
                Rf_error(c"'parscale' is of the wrong length".as_ptr());
            }
            tmp = Rf_protect(Rf_coerceVector(tmp, REALSXP as c_int));
            (*os).parscale = r_alloc_f64(npar as usize);
            for i in 0..(npar as usize) {
                *(*os).parscale.add(i) = *REAL(tmp).add(i);
            }
            Rf_unprotect(1);
            for i in 0..(npar as usize) {
                *dpar.add(i) = *REAL(par).add(i) / (*(*os).parscale.add(i));
            }

            let res = Rf_protect(Rf_allocVector(VECSXP as c_int, 5));
            let names = Rf_protect(Rf_allocVector(STRSXP as c_int, 5));
            SET_STRING_ELT(names, 0, Rf_mkChar(c"par".as_ptr()));
            SET_STRING_ELT(names, 1, Rf_mkChar(c"value".as_ptr()));
            SET_STRING_ELT(names, 2, Rf_mkChar(c"counts".as_ptr()));
            SET_STRING_ELT(names, 3, Rf_mkChar(c"convergence".as_ptr()));
            SET_STRING_ELT(names, 4, Rf_mkChar(c"message".as_ptr()));
            Rf_setAttrib(res, names_sym(), names);
            Rf_unprotect(1);

            let value = Rf_protect(Rf_allocVector(REALSXP as c_int, 1));
            let counts = Rf_protect(Rf_allocVector(INTSXP as c_int, 2));
            let countnames = Rf_protect(Rf_allocVector(STRSXP as c_int, 2));
            SET_STRING_ELT(countnames, 0, Rf_mkChar(c"function".as_ptr()));
            SET_STRING_ELT(countnames, 1, Rf_mkChar(c"gradient".as_ptr()));
            Rf_setAttrib(counts, names_sym(), countnames);
            Rf_unprotect(1);
            let conv = Rf_protect(Rf_allocVector(INTSXP as c_int, 1));

            let abstol = Rf_asReal(get_list_element(options, c"abstol"));
            let reltol = Rf_asReal(get_list_element(options, c"reltol"));
            let maxit = Rf_asInteger(get_list_element(options, c"maxit"));
            if maxit == NA_INTEGER {
                Rf_error(c"'maxit' is not an integer".as_ptr());
            }

            let mut val = 0.0f64;
            let mut ifail: c_int = 0;
            let mut fncount: c_int = 0;
            let mut grcount: c_int = 0;

            if libc::strcmp(tn, c"Nelder-Mead".as_ptr()) == 0 {
                let alpha = Rf_asReal(get_list_element(options, c"alpha"));
                let beta = Rf_asReal(get_list_element(options, c"beta"));
                let gamm = Rf_asReal(get_list_element(options, c"gamma"));
                crate::appl::nmmin(
                    npar,
                    dpar,
                    opar,
                    &mut val,
                    fminfn,
                    &mut ifail,
                    abstol,
                    reltol,
                    os.cast::<c_void>(),
                    alpha,
                    beta,
                    gamm,
                    trace,
                    &mut fncount,
                    maxit,
                );
                for i in 0..(npar as usize) {
                    *REAL(par).add(i) = *opar.add(i) * (*(*os).parscale.add(i));
                }
                grcount = NA_INTEGER;
            } else if libc::strcmp(tn, c"SANN".as_ptr()) == 0 {
                let tmax = Rf_asInteger(get_list_element(options, c"tmax"));
                let temp = Rf_asReal(get_list_element(options, c"temp"));
                if trace != 0 {
                    trace = Rf_asInteger(get_list_element(options, c"REPORT"));
                }
                if tmax == NA_INTEGER || tmax < 1 {
                    Rf_error(c"'tmax' is not a positive integer".as_ptr());
                }
                if Rf_isNull(gr) == 0 {
                    if Rf_isFunction(gr) == 0 {
                        Rf_error(c"'gr' is not a function".as_ptr());
                    }
                    (*os).r_gcall = Rf_protect(Rf_lang2(gr, nil_sexp()));
                } else {
                    (*os).r_gcall = Rf_protect(nil_sexp());
                }
                crate::appl::samin(npar, dpar, &mut val, fminfn, maxit, tmax, temp, trace, os.cast::<c_void>());
                for i in 0..(npar as usize) {
                    *REAL(par).add(i) = *dpar.add(i) * (*(*os).parscale.add(i));
                }
                fncount = if npar > 0 { maxit } else { 1 };
                grcount = NA_INTEGER;
                Rf_unprotect(1);
            } else if libc::strcmp(tn, c"BFGS".as_ptr()) == 0 {
                let nreport = Rf_asInteger(get_list_element(options, c"REPORT"));
                if Rf_isNull(gr) == 0 {
                    if Rf_isFunction(gr) == 0 {
                        Rf_error(c"'gr' is not a function".as_ptr());
                    }
                    (*os).r_gcall = Rf_protect(Rf_lang2(gr, nil_sexp()));
                } else {
                    (*os).r_gcall = Rf_protect(nil_sexp());
                    let mut ndeps = get_list_element(options, c"ndeps");
                    if LENGTH(ndeps) != npar {
                        Rf_error(c"'ndeps' is of the wrong length".as_ptr());
                    }
                    (*os).ndeps = r_alloc_f64(npar as usize);
                    ndeps = Rf_protect(Rf_coerceVector(ndeps, REALSXP as c_int));
                    for i in 0..(npar as usize) {
                        *(*os).ndeps.add(i) = *REAL(ndeps).add(i);
                    }
                    Rf_unprotect(1);
                }
                let mask = r_alloc_i32(npar as usize);
                for i in 0..(npar as usize) {
                    *mask.add(i) = 1;
                }
                crate::appl::vmmin(
                    npar,
                    dpar,
                    &mut val,
                    fminfn,
                    fmingr,
                    maxit,
                    trace,
                    mask,
                    abstol,
                    reltol,
                    nreport,
                    os.cast::<c_void>(),
                    &mut fncount,
                    &mut grcount,
                    &mut ifail,
                );
                for i in 0..(npar as usize) {
                    *REAL(par).add(i) = *dpar.add(i) * (*(*os).parscale.add(i));
                }
                Rf_unprotect(1);
            } else if libc::strcmp(tn, c"CG".as_ptr()) == 0 {
                let cg_type = Rf_asInteger(get_list_element(options, c"type"));
                if Rf_isNull(gr) == 0 {
                    if Rf_isFunction(gr) == 0 {
                        Rf_error(c"'gr' is not a function".as_ptr());
                    }
                    (*os).r_gcall = Rf_protect(Rf_lang2(gr, nil_sexp()));
                } else {
                    (*os).r_gcall = Rf_protect(nil_sexp());
                    let mut ndeps = get_list_element(options, c"ndeps");
                    if LENGTH(ndeps) != npar {
                        Rf_error(c"'ndeps' is of the wrong length".as_ptr());
                    }
                    (*os).ndeps = r_alloc_f64(npar as usize);
                    ndeps = Rf_protect(Rf_coerceVector(ndeps, REALSXP as c_int));
                    for i in 0..(npar as usize) {
                        *(*os).ndeps.add(i) = *REAL(ndeps).add(i);
                    }
                    Rf_unprotect(1);
                }
                crate::appl::cgmin(
                    npar,
                    dpar,
                    opar,
                    &mut val,
                    fminfn,
                    fmingr,
                    &mut ifail,
                    abstol,
                    reltol,
                    os.cast::<c_void>(),
                    cg_type,
                    trace,
                    &mut fncount,
                    &mut grcount,
                    maxit,
                );
                for i in 0..(npar as usize) {
                    *REAL(par).add(i) = *opar.add(i) * (*(*os).parscale.add(i));
                }
                Rf_unprotect(1);
            } else if libc::strcmp(tn, c"L-BFGS-B".as_ptr()) == 0 {
                let lower = r_alloc_f64(npar as usize);
                let upper = r_alloc_f64(npar as usize);
                let nbd = r_alloc_i32(npar as usize);
                let mut msg = [0 as c_char; 60];

                let nreport = Rf_asInteger(get_list_element(options, c"REPORT"));
                let factr = Rf_asReal(get_list_element(options, c"factr"));
                let pgtol = Rf_asReal(get_list_element(options, c"pgtol"));
                let lmm = Rf_asInteger(get_list_element(options, c"lmm"));
                if Rf_isNull(gr) == 0 {
                    if Rf_isFunction(gr) == 0 {
                        Rf_error(c"'gr' is not a function".as_ptr());
                    }
                    (*os).r_gcall = Rf_protect(Rf_lang2(gr, nil_sexp()));
                } else {
                    (*os).r_gcall = Rf_protect(nil_sexp());
                    let mut ndeps = get_list_element(options, c"ndeps");
                    if LENGTH(ndeps) != npar {
                        Rf_error(c"'ndeps' is of the wrong length".as_ptr());
                    }
                    (*os).ndeps = r_alloc_f64(npar as usize);
                    ndeps = Rf_protect(Rf_coerceVector(ndeps, REALSXP as c_int));
                    for i in 0..(npar as usize) {
                        *(*os).ndeps.add(i) = *REAL(ndeps).add(i);
                    }
                    Rf_unprotect(1);
                }
                args = CDR(args);
                let slower = CAR(args);
                args = CDR(args);
                let supper = CAR(args);
                for i in 0..(npar as usize) {
                    let lo = *REAL(slower).add(i) / (*(*os).parscale.add(i));
                    let hi = *REAL(supper).add(i) / (*(*os).parscale.add(i));
                    *lower.add(i) = lo;
                    *upper.add(i) = hi;
                    *nbd.add(i) = match (lo.is_finite(), hi.is_finite()) {
                        (false, false) => 0,
                        (true, false) => 1,
                        (true, true) => 2,
                        (false, true) => 3,
                    };
                }
                (*os).usebounds = 1;
                (*os).lower = lower;
                (*os).upper = upper;
                crate::appl::lbfgsb(
                    npar,
                    lmm,
                    dpar,
                    lower,
                    upper,
                    nbd,
                    &mut val,
                    fminfn,
                    fmingr,
                    &mut ifail,
                    os.cast::<c_void>(),
                    factr,
                    pgtol,
                    &mut fncount,
                    &mut grcount,
                    maxit,
                    msg.as_mut_ptr(),
                    trace,
                    nreport,
                );
                for i in 0..(npar as usize) {
                    *REAL(par).add(i) = *dpar.add(i) * (*(*os).parscale.add(i));
                }
                Rf_unprotect(1);
                let smsg = Rf_protect(Rf_mkString(msg.as_ptr()));
                SET_VECTOR_ELT(res, 4, smsg);
                Rf_unprotect(1);
            } else {
                Rf_error(c"unknown 'method'".as_ptr());
            }

            if Rf_isNull((*os).names) == 0 {
                Rf_setAttrib(par, names_sym(), (*os).names);
            }
            *REAL(value) = val * (*os).fnscale;
            SET_VECTOR_ELT(res, 0, par);
            SET_VECTOR_ELT(res, 1, value);
            *INTEGER(counts) = fncount;
            *INTEGER(counts).add(1) = grcount;
            SET_VECTOR_ELT(res, 2, counts);
            *INTEGER(conv) = ifail;
            SET_VECTOR_ELT(res, 3, conv);
            Rf_unprotect(6);
            res
        }
    }

    /// `.External2(C_optimhess, par, fn, gr, control)`
    // R: stats/src/optim.c:optimhess
    #[cold]
    pub unsafe extern "C" fn optimhess_ext(_call: Sexp, _op: Sexp, mut args: Sexp, rho: Sexp) -> Sexp {
        // SAFETY: C-mode `.External2` entry point; no Rust `Drop` values live across C API calls.
        unsafe {
            args = CDR(args);
            let os = R_alloc(1, std::mem::size_of::<OptStruct>() as c_int).cast::<OptStruct>();
            std::ptr::write(
                os,
                OptStruct {
                    r_fcall: nil_sexp(),
                    r_gcall: nil_sexp(),
                    r_env: rho,
                    ndeps: std::ptr::null_mut(),
                    fnscale: 1.0,
                    parscale: std::ptr::null_mut(),
                    usebounds: 0,
                    lower: std::ptr::null_mut(),
                    upper: std::ptr::null_mut(),
                    names: nil_sexp(),
                },
            );
            let mut par = CAR(args);
            let npar = LENGTH(par);
            (*os).names = Rf_getAttrib(par, names_sym());
            args = CDR(args);
            let fn_s = CAR(args);
            if Rf_isFunction(fn_s) == 0 {
                Rf_error(c"'fn' is not a function".as_ptr());
            }
            args = CDR(args);
            let gr = CAR(args);
            args = CDR(args);
            let options = CAR(args);
            (*os).fnscale = Rf_asReal(get_list_element(options, c"fnscale"));
            let mut tmp = get_list_element(options, c"parscale");
            if LENGTH(tmp) != npar {
                Rf_error(c"'parscale' is of the wrong length".as_ptr());
            }
            tmp = Rf_protect(Rf_coerceVector(tmp, REALSXP as c_int));
            (*os).parscale = r_alloc_f64(npar as usize);
            for i in 0..(npar as usize) {
                *(*os).parscale.add(i) = *REAL(tmp).add(i);
            }
            Rf_unprotect(1);
            (*os).r_fcall = Rf_protect(Rf_lang2(fn_s, nil_sexp()));
            par = Rf_protect(Rf_coerceVector(par, REALSXP as c_int));
            if Rf_isNull(gr) == 0 {
                if Rf_isFunction(gr) == 0 {
                    Rf_error(c"'gr' is not a function".as_ptr());
                }
                (*os).r_gcall = Rf_protect(Rf_lang2(gr, nil_sexp()));
            } else {
                (*os).r_gcall = Rf_protect(nil_sexp());
            }
            let mut ndeps = get_list_element(options, c"ndeps");
            if LENGTH(ndeps) != npar {
                Rf_error(c"'ndeps' is of the wrong length".as_ptr());
            }
            (*os).ndeps = r_alloc_f64(npar as usize);
            ndeps = Rf_protect(Rf_coerceVector(ndeps, REALSXP as c_int));
            for i in 0..(npar as usize) {
                *(*os).ndeps.add(i) = *REAL(ndeps).add(i);
            }
            Rf_unprotect(1);

            let ans = Rf_protect(Rf_allocMatrix(REALSXP as c_int, npar, npar));
            let dpar = r_alloc_f64(npar as usize);
            for i in 0..(npar as usize) {
                *dpar.add(i) = *REAL(par).add(i) / (*(*os).parscale.add(i));
            }
            let df1 = r_alloc_f64(npar as usize);
            let df2 = r_alloc_f64(npar as usize);
            let nu = npar as usize;
            for i in 0..nu {
                let eps = *(*os).ndeps.add(i) / (*(*os).parscale.add(i));
                *dpar.add(i) += eps;
                fmingr(npar, dpar, df1, os.cast::<c_void>());
                *dpar.add(i) -= 2.0 * eps;
                fmingr(npar, dpar, df2, os.cast::<c_void>());
                for j in 0..nu {
                    *REAL(ans).add(i * nu + j) = (*os).fnscale * (*df1.add(j) - *df2.add(j))
                        / (2.0 * eps * (*(*os).parscale.add(i)) * (*(*os).parscale.add(j)));
                }
                *dpar.add(i) += eps;
            }
            for i in 0..nu {
                for j in 0..i {
                    let avg = 0.5 * (*REAL(ans).add(i * nu + j) + *REAL(ans).add(j * nu + i));
                    *REAL(ans).add(i * nu + j) = avg;
                    *REAL(ans).add(j * nu + i) = avg;
                }
            }
            let nm = Rf_getAttrib(par, names_sym());
            if Rf_isNull(nm) == 0 {
                let dm = Rf_protect(Rf_allocVector(VECSXP as c_int, 2));
                SET_VECTOR_ELT(dm, 0, Rf_duplicate(nm));
                SET_VECTOR_ELT(dm, 1, Rf_duplicate(nm));
                Rf_setAttrib(ans, dimnames_sym(), dm);
                Rf_unprotect(1);
            }
            Rf_unprotect(4);
            ans
        }
    }

    // =========================================================================
    // integrate.c
    // =========================================================================

    #[repr(C)]
    struct IntStruct {
        f: Sexp,
        env: Sexp,
    }

    #[cold]
    unsafe extern "C" fn r_int_fn(x: *mut f64, n: c_int, ex: *mut c_void) {
        // SAFETY: C-mode callback invoked by `Rdqags`/`Rdqagi` with valid `IntStruct`.
        unsafe {
            let is = &*(ex.cast::<IntStruct>());
            let args = Rf_protect(Rf_allocVector(REALSXP as c_int, n as isize));
            let ra = REAL(args);
            for i in 0..(n as usize) {
                *ra.add(i) = *x.add(i);
            }
            let tmp = Rf_protect(Rf_lang2(is.f, args));
            let mut resultsxp = Rf_protect(Rf_eval(tmp, is.env));
            if LENGTH(resultsxp) != n {
                Rf_error(c"evaluation of function gave a result of wrong length".as_ptr());
            }
            if TYPEOF(resultsxp) == INTSXP as c_int {
                resultsxp = Rf_coerceVector(resultsxp, REALSXP as c_int);
            } else if TYPEOF(resultsxp) != REALSXP as c_int {
                Rf_error(c"evaluation of function gave a result of wrong type".as_ptr());
            }
            let rr = REAL(resultsxp);
            for i in 0..(n as usize) {
                let v = *rr.add(i);
                *x.add(i) = v;
                if !v.is_finite() {
                    Rf_error(c"non-finite function value".as_ptr());
                }
            }
            Rf_unprotect(3);
        }
    }

    /// `.External(C_call_dqags, f, env, lower, upper, epsabs, epsrel, limit)`
    // R: stats/src/integrate.c:call_dqags
    #[cold]
    pub unsafe extern "C" fn call_dqags_ext(mut args: Sexp) -> Sexp {
        // SAFETY: C-mode `.External` entry point; no Rust `Drop` values live across C API calls.
        unsafe {
            args = CDR(args);
            let mut is = IntStruct { f: CAR(args), env: nil_sexp() };
            args = CDR(args);
            is.env = CAR(args);
            args = CDR(args);
            if LENGTH(CAR(args)) > 1 {
                Rf_error(c"'%s' must be of length one".as_ptr(), c"lower".as_ptr());
            }
            let mut lower = Rf_asReal(CAR(args));
            args = CDR(args);
            if LENGTH(CAR(args)) > 1 {
                Rf_error(c"'%s' must be of length one".as_ptr(), c"upper".as_ptr());
            }
            let mut upper = Rf_asReal(CAR(args));
            args = CDR(args);
            let mut epsabs = Rf_asReal(CAR(args));
            args = CDR(args);
            let mut epsrel = Rf_asReal(CAR(args));
            args = CDR(args);
            let mut limit = Rf_asInteger(CAR(args));
            let mut lenw = 4 * limit;
            let iwork = r_alloc_i32(limit as usize);
            let work = r_alloc_f64(lenw as usize);
            let (mut result, mut abserr) = (0.0f64, 0.0f64);
            let (mut neval, mut ier, mut last) = (0 as c_int, 0 as c_int, 0 as c_int);

            crate::appl::Rdqags(
                r_int_fn,
                (&raw mut is).cast::<c_void>(),
                &mut lower,
                &mut upper,
                &mut epsabs,
                &mut epsrel,
                &mut result,
                &mut abserr,
                &mut neval,
                &mut ier,
                &mut limit,
                &mut lenw,
                &mut last,
                iwork,
                work,
            );

            let ans = Rf_protect(Rf_allocVector(VECSXP as c_int, 4));
            let ansnames = Rf_protect(Rf_allocVector(STRSXP as c_int, 4));
            SET_STRING_ELT(ansnames, 0, Rf_mkChar(c"value".as_ptr()));
            SET_VECTOR_ELT(ans, 0, Rf_allocVector(REALSXP as c_int, 1));
            *REAL(VECTOR_ELT(ans, 0)) = result;
            SET_STRING_ELT(ansnames, 1, Rf_mkChar(c"abs.error".as_ptr()));
            SET_VECTOR_ELT(ans, 1, Rf_allocVector(REALSXP as c_int, 1));
            *REAL(VECTOR_ELT(ans, 1)) = abserr;
            SET_STRING_ELT(ansnames, 2, Rf_mkChar(c"subdivisions".as_ptr()));
            SET_VECTOR_ELT(ans, 2, Rf_allocVector(INTSXP as c_int, 1));
            *INTEGER(VECTOR_ELT(ans, 2)) = last;
            SET_STRING_ELT(ansnames, 3, Rf_mkChar(c"ierr".as_ptr()));
            SET_VECTOR_ELT(ans, 3, Rf_allocVector(INTSXP as c_int, 1));
            *INTEGER(VECTOR_ELT(ans, 3)) = ier;
            Rf_setAttrib(ans, names_sym(), ansnames);
            Rf_unprotect(2);
            ans
        }
    }

    /// `.External(C_call_dqagi, f, env, bound, inf, epsabs, epsrel, limit)`
    // R: stats/src/integrate.c:call_dqagi
    #[cold]
    pub unsafe extern "C" fn call_dqagi_ext(mut args: Sexp) -> Sexp {
        // SAFETY: C-mode `.External` entry point; no Rust `Drop` values live across C API calls.
        unsafe {
            args = CDR(args);
            let mut is = IntStruct { f: CAR(args), env: nil_sexp() };
            args = CDR(args);
            is.env = CAR(args);
            args = CDR(args);
            if LENGTH(CAR(args)) > 1 {
                Rf_error(c"'%s' must be of length one".as_ptr(), c"bound".as_ptr());
            }
            let mut bound = Rf_asReal(CAR(args));
            args = CDR(args);
            let mut inf = Rf_asInteger(CAR(args));
            args = CDR(args);
            let mut epsabs = Rf_asReal(CAR(args));
            args = CDR(args);
            let mut epsrel = Rf_asReal(CAR(args));
            args = CDR(args);
            let mut limit = Rf_asInteger(CAR(args));
            let mut lenw = 4 * limit;
            let iwork = r_alloc_i32(limit as usize);
            let work = r_alloc_f64(lenw as usize);
            let (mut result, mut abserr) = (0.0f64, 0.0f64);
            let (mut neval, mut ier, mut last) = (0 as c_int, 0 as c_int, 0 as c_int);

            crate::appl::Rdqagi(
                r_int_fn,
                (&raw mut is).cast::<c_void>(),
                &mut bound,
                &mut inf,
                &mut epsabs,
                &mut epsrel,
                &mut result,
                &mut abserr,
                &mut neval,
                &mut ier,
                &mut limit,
                &mut lenw,
                &mut last,
                iwork,
                work,
            );

            let ans = Rf_protect(Rf_allocVector(VECSXP as c_int, 4));
            let ansnames = Rf_protect(Rf_allocVector(STRSXP as c_int, 4));
            SET_STRING_ELT(ansnames, 0, Rf_mkChar(c"value".as_ptr()));
            SET_VECTOR_ELT(ans, 0, Rf_allocVector(REALSXP as c_int, 1));
            *REAL(VECTOR_ELT(ans, 0)) = result;
            SET_STRING_ELT(ansnames, 1, Rf_mkChar(c"abs.error".as_ptr()));
            SET_VECTOR_ELT(ans, 1, Rf_allocVector(REALSXP as c_int, 1));
            *REAL(VECTOR_ELT(ans, 1)) = abserr;
            SET_STRING_ELT(ansnames, 2, Rf_mkChar(c"subdivisions".as_ptr()));
            SET_VECTOR_ELT(ans, 2, Rf_allocVector(INTSXP as c_int, 1));
            *INTEGER(VECTOR_ELT(ans, 2)) = last;
            SET_STRING_ELT(ansnames, 3, Rf_mkChar(c"ierr".as_ptr()));
            SET_VECTOR_ELT(ans, 3, Rf_allocVector(INTSXP as c_int, 1));
            *INTEGER(VECTOR_ELT(ans, 3)) = ier;
            Rf_setAttrib(ans, names_sym(), ansnames);
            Rf_unprotect(2);
            ans
        }
    }

    // =========================================================================
    // optimize.c: nlm (C-mode wrapper over appl::optif9 & appl::fdhess)
    // =========================================================================

    const FT_SIZE: c_int = 5;

    #[repr(C)]
    struct FTable {
        fval: f64,
        x: *mut f64,
        grad: *mut f64,
        hess: *mut f64,
    }

    #[repr(C)]
    struct FunctionInfo {
        r_fcall: Sexp,
        r_env: Sexp,
        have_gradient: c_int,
        have_hessian: c_int,
        ft_size: c_int,
        ft_last: c_int,
        ftable: *mut FTable,
    }

    #[cold]
    unsafe fn ft_init(n: c_int, ft_size: c_int, state: *mut FunctionInfo) {
        // SAFETY: called in C mode inside active isolate.
        unsafe {
            let have_grad = (*state).have_gradient != 0;
            let have_hess = (*state).have_hessian != 0;
            let ftable = R_alloc(ft_size as usize, std::mem::size_of::<FTable>() as c_int).cast::<FTable>();
            for i in 0..(ft_size as usize) {
                let entry = ftable.add(i);
                (*entry).fval = 0.0;
                (*entry).x = r_alloc_f64(n as usize);
                for j in 0..(n as usize) {
                    *(*entry).x.add(j) = f64::MAX;
                }
                (*entry).grad = if have_grad { r_alloc_f64(n as usize) } else { std::ptr::null_mut() };
                (*entry).hess =
                    if have_grad && have_hess { r_alloc_f64((n * n) as usize) } else { std::ptr::null_mut() };
            }
            (*state).ftable = ftable;
            (*state).ft_size = ft_size;
            (*state).ft_last = -1;
        }
    }

    #[cold]
    unsafe fn ft_store(n: c_int, f: f64, x: *const f64, grad: *const f64, hess: *const f64, state: *mut FunctionInfo) {
        // SAFETY: `ftable` was initialized by `ft_init` with `n` elements.
        unsafe {
            (*state).ft_last += 1;
            let ind = ((*state).ft_last % (*state).ft_size) as usize;
            let entry = (*state).ftable.add(ind);
            (*entry).fval = f;
            std::ptr::copy_nonoverlapping(x, (*entry).x, n as usize);
            if !grad.is_null() {
                std::ptr::copy_nonoverlapping(grad, (*entry).grad, n as usize);
                if !hess.is_null() {
                    std::ptr::copy_nonoverlapping(hess, (*entry).hess, (n * n) as usize);
                }
            }
        }
    }

    #[cold]
    unsafe fn ft_lookup(n: c_int, x: *const f64, state: *mut FunctionInfo) -> c_int {
        // SAFETY: `ftable` was initialized by `ft_init`.
        unsafe {
            let ft_last = (*state).ft_last;
            let ft_size = (*state).ft_size;
            for i in 0..ft_size {
                let mut ind = (ft_last - i) % ft_size;
                if ind < 0 {
                    ind += ft_size;
                }
                let ftx = (*(*state).ftable.add(ind as usize)).x;
                if !ftx.is_null() {
                    let mut matched = true;
                    for j in 0..(n as usize) {
                        if *x.add(j) != *ftx.add(j) {
                            matched = false;
                            break;
                        }
                    }
                    if matched {
                        return ind;
                    }
                }
            }
            -1
        }
    }

    #[cold]
    unsafe extern "C" fn nlm_fcn(n: c_int, x: *mut f64, f: *mut f64, arg_state: *mut c_void) {
        // SAFETY: C-mode callback invoked by `optif9`/`fdhess`.
        unsafe {
            let state = arg_state.cast::<FunctionInfo>();
            let ind = ft_lookup(n, x, state);
            if ind >= 0 {
                *f = (*(*state).ftable.add(ind as usize)).fval;
                return;
            }
            let s = Rf_allocVector(REALSXP as c_int, n as isize);
            SETCADR((*state).r_fcall, s);
            for i in 0..(n as usize) {
                let xi = *x.add(i);
                if !xi.is_finite() {
                    Rf_error(c"non-finite value supplied by 'nlm'".as_ptr());
                }
                *REAL(s).add(i) = xi;
            }
            let s = Rf_protect(Rf_eval((*state).r_fcall, (*state).r_env));
            let ty = TYPEOF(s);
            if ty == INTSXP as c_int {
                if LENGTH(s) != 1 {
                    Rf_error(c"invalid function value in 'nlm' optimizer".as_ptr());
                }
                let v = *INTEGER(s);
                if v == NA_INTEGER {
                    Rf_warning(c"NA replaced by maximum positive value".as_ptr());
                    *f = f64::MAX;
                } else {
                    *f = v as f64;
                }
            } else if ty == REALSXP as c_int {
                if LENGTH(s) != 1 {
                    Rf_error(c"invalid function value in 'nlm' optimizer".as_ptr());
                }
                let v = *REAL(s);
                if !v.is_finite() {
                    if v == f64::NEG_INFINITY {
                        Rf_warning(c"-Inf replaced by maximally negative value".as_ptr());
                        *f = -f64::MAX;
                    } else {
                        let lbl = if v.is_nan() { c"NA/NaN" } else { c"Inf" };
                        Rf_warning(c"%s replaced by maximum positive value".as_ptr(), lbl.as_ptr());
                        *f = f64::MAX;
                    }
                } else {
                    *f = v;
                }
            } else {
                Rf_error(c"invalid function value in 'nlm' optimizer".as_ptr());
            }
            let mut g: *const f64 = std::ptr::null();
            let mut h: *const f64 = std::ptr::null();
            if (*state).have_gradient != 0 {
                let gs =
                    Rf_protect(Rf_coerceVector(Rf_getAttrib(s, Rf_install(c"gradient".as_ptr())), REALSXP as c_int));
                if LENGTH(gs) != n {
                    Rf_error(c"probable coding error in analytic gradient".as_ptr());
                }
                g = REAL(gs);
                if (*state).have_hessian != 0 {
                    let hs =
                        Rf_protect(Rf_coerceVector(Rf_getAttrib(s, Rf_install(c"hessian".as_ptr())), REALSXP as c_int));
                    if LENGTH(hs) != n * n {
                        Rf_error(c"probable coding error in analytic Hessian".as_ptr());
                    }
                    h = REAL(hs);
                }
            }
            ft_store(n, *f, x, g, h, state);
            Rf_unprotect(1 + (*state).have_gradient + (*state).have_hessian);
        }
    }

    #[cold]
    unsafe extern "C" fn nlm_cd1fcn(n: c_int, x: *mut f64, g: *mut f64, arg_state: *mut c_void) {
        // SAFETY: C-mode callback invoked by `optif9`.
        unsafe {
            let state = arg_state.cast::<FunctionInfo>();
            let mut ind = ft_lookup(n, x, state);
            if ind < 0 {
                nlm_fcn(n, x, g, arg_state);
                ind = ft_lookup(n, x, state);
                if ind < 0 {
                    Rf_error(c"function value caching for optimization is seriously confused".as_ptr());
                }
            }
            std::ptr::copy_nonoverlapping((*(*state).ftable.add(ind as usize)).grad, g, n as usize);
        }
    }

    #[cold]
    unsafe extern "C" fn nlm_cd2fcn(_nr: c_int, n: c_int, x: *mut f64, h: *mut f64, arg_state: *mut c_void) {
        // SAFETY: C-mode callback invoked by `optif9`.
        unsafe {
            let state = arg_state.cast::<FunctionInfo>();
            let mut ind = ft_lookup(n, x, state);
            if ind < 0 {
                nlm_fcn(n, x, h, arg_state);
                ind = ft_lookup(n, x, state);
                if ind < 0 {
                    Rf_error(c"function value caching for optimization is seriously confused".as_ptr());
                }
            }
            let nu = n as usize;
            let src = (*(*state).ftable.add(ind as usize)).hess;
            for j in 0..nu {
                let off = j * (nu + 1);
                std::ptr::copy_nonoverlapping(src.add(off), h.add(off), nu - j);
            }
        }
    }

    #[cold]
    unsafe fn fixparam(p: Sexp, n: &mut c_int) -> *mut f64 {
        // SAFETY: called in C mode inside active isolate.
        unsafe {
            if Rf_isNumeric(p) == 0 {
                Rf_error(c"numeric parameter expected".as_ptr());
            }
            if *n != 0 {
                if LENGTH(p) != *n {
                    Rf_error(c"conflicting parameter lengths".as_ptr());
                }
            } else {
                if LENGTH(p) <= 0 {
                    Rf_error(c"invalid parameter length".as_ptr());
                }
                *n = LENGTH(p);
            }
            let x = r_alloc_f64(*n as usize);
            let ty = TYPEOF(p);
            if ty == LGLSXP as c_int || ty == INTSXP as c_int {
                let ip = INTEGER(p);
                for i in 0..(*n as usize) {
                    let v = *ip.add(i);
                    if v == NA_INTEGER {
                        Rf_error(c"missing value in parameter".as_ptr());
                    }
                    *x.add(i) = v as f64;
                }
            } else if ty == REALSXP as c_int {
                let rp = REAL(p);
                for i in 0..(*n as usize) {
                    let v = *rp.add(i);
                    if !v.is_finite() {
                        Rf_error(c"missing value in parameter".as_ptr());
                    }
                    *x.add(i) = v;
                }
            } else {
                Rf_error(c"invalid parameter type".as_ptr());
            }
            x
        }
    }

    #[cold]
    unsafe fn opterror(nerr: c_int) -> ! {
        // SAFETY: Rf_error diverges via longjmp.
        unsafe {
            match nerr {
                -1 => Rf_error(c"non-positive number of parameters in nlm".as_ptr()),
                -2 => Rf_error(c"nlm is inefficient for 1-d problems".as_ptr()),
                -3 => Rf_error(c"invalid gradient tolerance in nlm".as_ptr()),
                -4 => Rf_error(c"invalid iteration limit in nlm".as_ptr()),
                -5 => Rf_error(c"minimization function has no good digits in nlm".as_ptr()),
                -6 => Rf_error(c"no analytic gradient to check in nlm!".as_ptr()),
                -7 => Rf_error(c"no analytic Hessian to check in nlm!".as_ptr()),
                -21 => Rf_error(c"probable coding error in analytic gradient".as_ptr()),
                -22 => Rf_error(c"probable coding error in analytic Hessian".as_ptr()),
                _ => Rf_error(c"*** unknown error message (msg = %d) in nlm()\n*** should not happen!".as_ptr(), nerr),
            }
        }
    }

    #[cold]
    unsafe fn optcode(code: c_int) {
        // SAFETY: valid C string literals.
        unsafe {
            match code {
                1 => {
                    Rprintf(c"Relative gradient close to zero.\n".as_ptr());
                    Rprintf(c"Current iterate is probably solution.\n".as_ptr());
                }
                2 => {
                    Rprintf(c"Successive iterates within tolerance.\n".as_ptr());
                    Rprintf(c"Current iterate is probably solution.\n".as_ptr());
                }
                3 => {
                    Rprintf(c"Last global step failed to locate a point lower than x.\n".as_ptr());
                    Rprintf(
                    c"Either x is an approximate local minimum of the function,\nthe function is too non-linear for this algorithm,\nor steptol is too large.\n"
                        .as_ptr(),
                );
                }
                4 => {
                    Rprintf(c"Iteration limit exceeded.  Algorithm failed.\n".as_ptr());
                }
                5 => {
                    Rprintf(
                    c"Maximum step size exceeded 5 consecutive times.\nEither the function is unbounded below,\nbecomes asymptotic to a finite value\nfrom above in some direction,\nor stepmx is too small.\n"
                        .as_ptr(),
                );
                }
                _ => {}
            }
            Rprintf(c"\n".as_ptr());
        }
    }

    /// `.External2(C_nlm, f, p, hessian, typsize, fscale, msg, ndigit, gradtol, stepmax, steptol, iterlim)`
    // R: stats/src/optimize.c:nlm
    #[cold]
    pub unsafe extern "C" fn nlm_ext(_call: Sexp, _op: Sexp, mut args: Sexp, rho: Sexp) -> Sexp {
        // SAFETY: C-mode `.External2` entry point; no Rust `Drop` values live across C API calls.
        unsafe {
            args = CDR(args);
            let state = R_alloc(1, std::mem::size_of::<FunctionInfo>() as c_int).cast::<FunctionInfo>();

            let mut v = CAR(args);
            if Rf_isFunction(v) == 0 {
                Rf_error(c"attempt to minimize non-function".as_ptr());
            }
            (*state).r_fcall = Rf_protect(Rf_lang2(v, nil_sexp()));
            args = CDR(args);

            let mut n: c_int = 0;
            let x = fixparam(CAR(args), &mut n);
            args = CDR(args);

            let mut want_hessian = Rf_asLogical(CAR(args));
            if want_hessian == NA_LOGICAL {
                want_hessian = 0;
            }
            args = CDR(args);

            let typsiz = fixparam(CAR(args), &mut n);
            args = CDR(args);

            let fscale = Rf_asReal(CAR(args));
            if is_na_real(fscale) {
                Rf_error(c"invalid NA value in parameter".as_ptr());
            }
            args = CDR(args);

            let omsg = Rf_asInteger(CAR(args));
            let mut msg = omsg;
            if msg == NA_INTEGER {
                Rf_error(c"invalid NA value in parameter".as_ptr());
            }
            args = CDR(args);

            let ndigit = Rf_asInteger(CAR(args));
            if ndigit == NA_INTEGER {
                Rf_error(c"invalid NA value in parameter".as_ptr());
            }
            args = CDR(args);

            let gradtl = Rf_asReal(CAR(args));
            if is_na_real(gradtl) {
                Rf_error(c"invalid NA value in parameter".as_ptr());
            }
            args = CDR(args);

            let stepmx = Rf_asReal(CAR(args));
            if is_na_real(stepmx) {
                Rf_error(c"invalid NA value in parameter".as_ptr());
            }
            args = CDR(args);

            let steptol = Rf_asReal(CAR(args));
            if is_na_real(steptol) {
                Rf_error(c"invalid NA value in parameter".as_ptr());
            }
            args = CDR(args);

            let itnlim = Rf_asInteger(CAR(args));
            if itnlim == NA_INTEGER {
                Rf_error(c"invalid NA value in parameter".as_ptr());
            }

            (*state).r_env = rho;
            let mut iagflg: c_int = 0;
            let mut iahflg: c_int = 0;
            (*state).have_gradient = 0;
            (*state).have_hessian = 0;
            let grad_sym = Rf_install(c"gradient".as_ptr());
            let hess_sym = Rf_install(c"hessian".as_ptr());

            v = Rf_allocVector(REALSXP as c_int, n as isize);
            for i in 0..(n as usize) {
                *REAL(v).add(i) = *x.add(i);
            }
            SETCADR((*state).r_fcall, v);
            let mut value = Rf_protect(Rf_eval((*state).r_fcall, (*state).r_env));

            v = Rf_getAttrib(value, grad_sym);
            if v != nil_sexp() {
                if LENGTH(v) == n && (Rf_isReal(v) != 0 || Rf_isInteger(v) != 0) {
                    iagflg = 1;
                    (*state).have_gradient = 1;
                    v = Rf_getAttrib(value, hess_sym);
                    if v != nil_sexp() {
                        if LENGTH(v) == n * n && (Rf_isReal(v) != 0 || Rf_isInteger(v) != 0) {
                            iahflg = 1;
                            (*state).have_hessian = 1;
                        } else {
                            Rf_warning(c"hessian supplied is of the wrong length or mode, so ignored".as_ptr());
                        }
                    }
                } else {
                    Rf_warning(c"gradient supplied is of the wrong length or mode, so ignored".as_ptr());
                }
            }
            Rf_unprotect(1);

            if ((msg / 4) % 2) != 0 && iahflg == 0 {
                msg -= 4;
            }
            if ((msg / 2) % 2) != 0 && iagflg == 0 {
                msg -= 2;
            }
            ft_init(n, FT_SIZE, state);

            let method: c_int = 1;
            let iexp: c_int = if iahflg != 0 { 0 } else { 1 };
            let dlt = 1.0f64;

            let xpls = r_alloc_f64(n as usize);
            let gpls = r_alloc_f64(n as usize);
            let a = r_alloc_f64((n * n) as usize);
            let wrk = r_alloc_f64((8 * n) as usize);
            let mut fpls = 0.0f64;
            let mut code: c_int = 0;
            let mut itncnt: c_int = 0;

            crate::appl::optif9(
                n,
                n,
                x,
                nlm_fcn,
                nlm_cd1fcn,
                nlm_cd2fcn,
                state.cast::<c_void>(),
                typsiz,
                fscale,
                method,
                iexp,
                &mut msg,
                ndigit,
                itnlim,
                iagflg,
                iahflg,
                dlt,
                gradtl,
                stepmx,
                steptol,
                xpls,
                &mut fpls,
                gpls,
                &mut code,
                a,
                wrk,
                &mut itncnt,
            );

            if msg < 0 {
                opterror(msg);
            }
            if code != 0 && (omsg & 8) == 0 {
                optcode(code);
            }

            let names: Sexp;
            if want_hessian != 0 {
                value = Rf_protect(Rf_allocVector(VECSXP as c_int, 6));
                names = Rf_protect(Rf_allocVector(STRSXP as c_int, 6));
                crate::appl::fdhess(
                    n,
                    xpls,
                    fpls,
                    nlm_fcn,
                    state.cast::<c_void>(),
                    a,
                    n,
                    wrk,
                    wrk.add(n as usize),
                    ndigit,
                    typsiz,
                );
                let nu = n as usize;
                for i in 0..nu {
                    for j in 0..i {
                        *a.add(i + j * nu) = *a.add(j + i * nu);
                    }
                }
            } else {
                value = Rf_protect(Rf_allocVector(VECSXP as c_int, 5));
                names = Rf_protect(Rf_allocVector(STRSXP as c_int, 5));
            }

            let mut k = 0isize;
            SET_STRING_ELT(names, k, Rf_mkChar(c"minimum".as_ptr()));
            SET_VECTOR_ELT(value, k, Rf_ScalarReal(fpls));
            k += 1;

            SET_STRING_ELT(names, k, Rf_mkChar(c"estimate".as_ptr()));
            let est = Rf_allocVector(REALSXP as c_int, n as isize);
            SET_VECTOR_ELT(value, k, est);
            for i in 0..(n as usize) {
                *REAL(est).add(i) = *xpls.add(i);
            }
            k += 1;

            SET_STRING_ELT(names, k, Rf_mkChar(c"gradient".as_ptr()));
            let gr_v = Rf_allocVector(REALSXP as c_int, n as isize);
            SET_VECTOR_ELT(value, k, gr_v);
            for i in 0..(n as usize) {
                *REAL(gr_v).add(i) = *gpls.add(i);
            }
            k += 1;

            if want_hessian != 0 {
                SET_STRING_ELT(names, k, Rf_mkChar(c"hessian".as_ptr()));
                let hm = Rf_allocMatrix(REALSXP as c_int, n, n);
                SET_VECTOR_ELT(value, k, hm);
                for i in 0..((n * n) as usize) {
                    *REAL(hm).add(i) = *a.add(i);
                }
                k += 1;
            }

            SET_STRING_ELT(names, k, Rf_mkChar(c"code".as_ptr()));
            let cv = Rf_allocVector(INTSXP as c_int, 1);
            SET_VECTOR_ELT(value, k, cv);
            *INTEGER(cv) = code;
            k += 1;

            SET_STRING_ELT(names, k, Rf_mkChar(c"iterations".as_ptr()));
            let iv = Rf_allocVector(INTSXP as c_int, 1);
            SET_VECTOR_ELT(value, k, iv);
            *INTEGER(iv) = itncnt;

            Rf_setAttrib(value, names_sym(), names);
            Rf_unprotect(3);
            value
        }
    }
}

#[cfg(robigo_no_c)]
mod c_optim {
    use robigo_rtcore::{CSexp, ScanSegment, Sexp};

    unsafe fn not_yet_ext(feature: &str) -> CSexp {
        let mut seg = ScanSegment::new();
        let lo = (&seg as *const ScanSegment) as usize;
        // SAFETY: called via `.External`/`.External2` on the isolate's thread.
        unsafe {
            crate::entry::run::<Sexp>(lo, &mut seg, |cx| {
                Err(cx.error(&format!("robigo: '{feature}' is not implemented yet")))
            })
        }
    }

    pub unsafe extern "C" fn optim_ext(_call: CSexp, _op: CSexp, _args: CSexp, _rho: CSexp) -> CSexp {
        // SAFETY: delegates to `not_yet_ext` with no droppable locals.
        unsafe { not_yet_ext("stats::optim on wasm32") }
    }

    pub unsafe extern "C" fn optimhess_ext(_call: CSexp, _op: CSexp, _args: CSexp, _rho: CSexp) -> CSexp {
        // SAFETY: delegates to `not_yet_ext` with no droppable locals.
        unsafe { not_yet_ext("stats::optimHess on wasm32") }
    }

    pub unsafe extern "C" fn call_dqags_ext(_args: CSexp) -> CSexp {
        // SAFETY: delegates to `not_yet_ext` with no droppable locals.
        unsafe { not_yet_ext("stats::integrate on wasm32") }
    }

    pub unsafe extern "C" fn call_dqagi_ext(_args: CSexp) -> CSexp {
        // SAFETY: delegates to `not_yet_ext` with no droppable locals.
        unsafe { not_yet_ext("stats::integrate on wasm32") }
    }

    pub unsafe extern "C" fn nlm_ext(_call: CSexp, _op: CSexp, _args: CSexp, _rho: CSexp) -> CSexp {
        // SAFETY: delegates to `not_yet_ext` with no droppable locals.
        unsafe { not_yet_ext("stats::nlm on wasm32") }
    }
}

pub(super) use c_optim::{call_dqagi_ext, call_dqags_ext, nlm_ext, optim_ext, optimhess_ext};

use robigo_heap::NA_INTEGER;
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, RResult, Root, Scope, Sexp};
use robigo_stdpkgs::stats::common::*;

// =========================================================================
// optimize.c (Brent_fmin / do_fmin) & zeroin.c (R_zeroin2 / zeroin2)
// =========================================================================

#[cold]
fn eval_scalar_fn(cx: &mut Cx, f_fn: Root<'_>, rho: Root<'_>, x: f64, err_msg: &str) -> RResult<f64> {
    cx.scope(|cx, s| {
        let sx = scalar_real(cx, s, x)?;
        let call = make_call(cx, s, f_fn, &[sx])?;
        let o = s.out(cx);
        let res = o.root();
        cx.eval(call, rho, o)?;
        match res.bind(cx).sexptype() {
            INTSXP => {
                if xlength(cx, res)? != 1 {
                    return Err(cx.error(err_msg));
                }
                let v = read_int_vec(cx, res)?[0];
                if v == NA_INTEGER {
                    cx.warning("NA replaced by maximum positive value")?;
                    Ok(f64::MAX)
                } else {
                    Ok(v as f64)
                }
            }
            REALSXP => {
                if xlength(cx, res)? != 1 {
                    return Err(cx.error(err_msg));
                }
                let v = read_real_vec(cx, res)?[0];
                if !v.is_finite() {
                    if v == f64::NEG_INFINITY {
                        cx.warning("-Inf replaced by maximally negative value")?;
                        Ok(-f64::MAX)
                    } else {
                        let lbl = if v.is_nan() { "NA/NaN" } else { "Inf" };
                        cx.warning(&format!("{lbl} replaced by maximum positive value"))?;
                        Ok(f64::MAX)
                    }
                } else {
                    Ok(v)
                }
            }
            _ => Err(cx.error(err_msg)),
        }
    })
}

/// Brent's 1-D minimization (`stats/src/optimize.c:Brent_fmin`).
// R: stats/src/optimize.c:Brent_fmin
#[cold]
fn brent_fmin(ax: f64, bx: f64, tol: f64, mut f: impl FnMut(f64) -> RResult<f64>) -> RResult<f64> {
    let c = (3.0 - 5.0_f64.sqrt()) * 0.5;
    let eps = f64::EPSILON.sqrt();

    let mut a = ax;
    let mut b = bx;
    let mut v = a + c * (b - a);
    let mut w = v;
    let mut x = v;
    let mut d = 0.0f64;
    let mut e = 0.0f64;
    let mut fx = f(x)?;
    let mut fv = fx;
    let mut fw = fx;
    let tol3 = tol / 3.0;

    loop {
        let xm = (a + b) * 0.5;
        let tol1 = eps * x.abs() + tol3;
        let t2 = tol1 * 2.0;

        if (x - xm).abs() <= t2 - (b - a) * 0.5 {
            break;
        }
        let mut p = 0.0;
        let mut q = 0.0;
        let mut r = 0.0;
        if e.abs() > tol1 {
            r = (x - w) * (fx - fv);
            q = (x - v) * (fx - fw);
            p = (x - v) * q - (x - w) * r;
            q = (q - r) * 2.0;
            if q > 0.0 {
                p = -p;
            } else {
                q = -q;
            }
            r = e;
            e = d;
        }

        if p.abs() >= (q * 0.5 * r).abs() || p <= q * (a - x) || p >= q * (b - x) {
            e = if x < xm { b - x } else { a - x };
            d = c * e;
        } else {
            d = p / q;
            let u = x + d;
            if u - a < t2 || b - u < t2 {
                d = if x >= xm { -tol1 } else { tol1 };
            }
        }

        let u = if d.abs() >= tol1 {
            x + d
        } else if d > 0.0 {
            x + tol1
        } else {
            x - tol1
        };

        let fu = f(u)?;

        if fu <= fx {
            if u < x {
                b = x;
            } else {
                a = x;
            }
            v = w;
            w = x;
            x = u;
            fv = fw;
            fw = fx;
            fx = fu;
        } else {
            if u < x {
                a = u;
            } else {
                b = u;
            }
            if fu <= fw || w == x {
                v = w;
                fv = fw;
                w = u;
                fw = fu;
            } else if fu <= fv || v == x || v == w {
                v = u;
                fv = fu;
            }
        }
    }
    Ok(x)
}

/// `.External2(C_do_fmin, f, lower, upper, tol)`
// R: stats/src/optimize.c:do_fmin
#[cold]
pub(super) fn do_fmin(
    cx: &mut Cx,
    s: Scope<'_>,
    _call: Root<'_>,
    _op: Root<'_>,
    args: Root<'_>,
    rho: Root<'_>,
) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let items = pairlist_to_vec(cx, s, args);
    let args = if items.is_empty() { &items[..] } else { &items[1..] };
    let v = *args.first().ok_or_else(|| cx.error("attempt to minimize non-function"))?;
    if !matches!(v.bind(cx).sexptype(), CLOSXP | BUILTINSXP | SPECIALSXP) {
        return Err(cx.error("attempt to minimize non-function"));
    }
    let xmin = as_real(cx, args[1])?;
    if !xmin.is_finite() {
        return Err(cx.error("invalid 'xmin' value"));
    }
    let xmax = as_real(cx, args[2])?;
    if !xmax.is_finite() {
        return Err(cx.error("invalid 'xmax' value"));
    }
    if xmin >= xmax {
        return Err(cx.error("'xmin' not less than 'xmax'"));
    }
    let tol = as_real(cx, args[3])?;
    if !tol.is_finite() || tol <= 0.0 {
        return Err(cx.error("invalid 'tol' value"));
    }
    let res = brent_fmin(xmin, xmax, tol, |x| eval_scalar_fn(cx, v, rho, x, "invalid function value in 'optimize'"))?;
    let ans = scalar_real(cx, s, res)?;
    Ok(sexp(cx, ans))
}

/// Brent's root finder (`stats/src/zeroin.c:R_zeroin2`).
// R: stats/src/zeroin.c:R_zeroin2
#[cold]
#[allow(clippy::too_many_arguments)]
fn r_zeroin2(
    ax: f64,
    bx: f64,
    mut fa: f64,
    mut fb: f64,
    tol_out: &mut f64,
    maxit_out: &mut i32,
    mut f: impl FnMut(f64) -> RResult<f64>,
) -> RResult<f64> {
    let mut a = ax;
    let mut b = bx;
    let mut c = a;
    let mut fc = fa;
    let mut maxit = *maxit_out + 1;
    let tol = *tol_out;

    if fa == 0.0 {
        *tol_out = 0.0;
        *maxit_out = 0;
        return Ok(a);
    }
    if fb == 0.0 {
        *tol_out = 0.0;
        *maxit_out = 0;
        return Ok(b);
    }

    while {
        let keep = maxit != 0;
        maxit -= 1;
        keep
    } {
        let prev_step = b - a;
        if fc.abs() < fb.abs() {
            a = b;
            b = c;
            c = a;
            fa = fb;
            fb = fc;
            fc = fa;
        }
        let tol_act = 2.0 * f64::EPSILON * b.abs() + tol / 2.0;
        let mut new_step = (c - b) / 2.0;

        if new_step.abs() <= tol_act || fb == 0.0 {
            *maxit_out -= maxit;
            *tol_out = (c - b).abs();
            return Ok(b);
        }

        if prev_step.abs() >= tol_act && fa.abs() > fb.abs() {
            let cb = c - b;
            let (mut p, mut q) = if a == c {
                let t1 = fb / fa;
                (cb * t1, 1.0 - t1)
            } else {
                let q0 = fa / fc;
                let t1 = fb / fc;
                let t2 = fb / fa;
                (t2 * (cb * q0 * (q0 - t1) - (b - a) * (t1 - 1.0)), (q0 - 1.0) * (t1 - 1.0) * (t2 - 1.0))
            };
            if p > 0.0 {
                q = -q;
            } else {
                p = -p;
            }
            if p < (0.75 * cb * q - (tol_act * q).abs() / 2.0) && p < (prev_step * q / 2.0).abs() {
                new_step = p / q;
            }
        }

        if new_step.abs() < tol_act {
            new_step = if new_step > 0.0 { tol_act } else { -tol_act };
        }
        a = b;
        fa = fb;
        b += new_step;
        fb = f(b)?;
        if (fb > 0.0 && fc > 0.0) || (fb < 0.0 && fc < 0.0) {
            c = a;
            fc = fa;
        }
    }

    *tol_out = (c - b).abs();
    *maxit_out = -1;
    Ok(b)
}

/// `.External2(C_zeroin2, f, ax, bx, f.ax, f.bx, tol, maxiter)`
// R: stats/src/optimize.c:zeroin2
#[cold]
pub(super) fn zeroin2(
    cx: &mut Cx,
    s: Scope<'_>,
    _call: Root<'_>,
    _op: Root<'_>,
    args: Root<'_>,
    rho: Root<'_>,
) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let items = pairlist_to_vec(cx, s, args);
    let args = if items.is_empty() { &items[..] } else { &items[1..] };
    let v = *args.first().ok_or_else(|| cx.error("attempt to minimize non-function"))?;
    if !matches!(v.bind(cx).sexptype(), CLOSXP | BUILTINSXP | SPECIALSXP) {
        return Err(cx.error("attempt to minimize non-function"));
    }
    let xmin = as_real(cx, args[1])?;
    if !xmin.is_finite() {
        return Err(cx.error("invalid 'xmin' value"));
    }
    let xmax = as_real(cx, args[2])?;
    if !xmax.is_finite() {
        return Err(cx.error("invalid 'xmax' value"));
    }
    if xmin >= xmax {
        return Err(cx.error("'xmin' not less than 'xmax'"));
    }
    let f_ax = as_real(cx, args[3])?;
    if is_na_real(f_ax) {
        return Err(cx.error("NA value for 'f.lower' is not allowed"));
    }
    let f_bx = as_real(cx, args[4])?;
    if is_na_real(f_bx) {
        return Err(cx.error("NA value for 'f.upper' is not allowed"));
    }
    let mut tol = as_real(cx, args[5])?;
    if !tol.is_finite() || tol <= 0.0 {
        return Err(cx.error("invalid 'tol' value"));
    }
    let mut iter = as_integer(cx, args[6])?;
    if iter <= 0 {
        return Err(cx.error("'maxiter' must be positive"));
    }

    let root = r_zeroin2(xmin, xmax, f_ax, f_bx, &mut tol, &mut iter, |x| {
        eval_scalar_fn(cx, v, rho, x, "invalid function value in 'zeroin'")
    })?;
    let ans = alloc_real_copy(cx, s, &[root, iter as f64, tol])?;
    Ok(sexp(cx, ans))
}
