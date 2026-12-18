// libR entries the G4 package census found missing (crates/robigo-rtapi/libr-4.6.tsv):
// GetOptionWidth (readr, readxl, vroom), setVar (survival), copyMatrix and
// the log-space sums (Matrix), R_forceAndCall (purrr), R_atof (foreign),
// R_RunWeakRefFinalizer (igraph), and the rest of Rmath's and util.c's
// that sources name: R_strtod, IS_SCALAR, log1mexp, pow1p, dpois_raw,
// Rtanpi, dpsifn; and the data symbols R_CStackLimit, R_CStackStart,
// R_CStackDir (rJava) and R_NamespaceRegistry (cpp11, Rcpp, rlang).
#define ENABLE_LEGACY_NONAPI_VARS // R_NamespaceRegistry (Rinternals.h:1252)
#include <stdint.h>
#include <R.h>
#include <Rinternals.h>
#include <Rmath.h>
#include <R_ext/Rdynload.h>

SEXP capi_width(void) { return ScalarInteger(Rf_GetOptionWidth()); }

SEXP capi_setvar(SEXP sym, SEXP val, SEXP rho) {
    Rf_setVar(sym, val, rho);
    return R_NilValue;
}

SEXP capi_copymatrix(SEXP s, SEXP t, SEXP byrow) {
    SEXP d = PROTECT(duplicate(s));
    Rf_copyMatrix(d, t, (Rboolean) asLogical(byrow));
    UNPROTECT(1);
    return d;
}

SEXP capi_math(SEXP x, SEXP y) {
    double a = asReal(x), b = asReal(y);
    SEXP ans = PROTECT(allocVector(REALSXP, 6));
    REAL(ans)[0] = Rf_logspace_add(a, b);
    REAL(ans)[1] = Rf_logspace_sub(a, b);
    REAL(ans)[2] = Rf_log1mexp(a);
    REAL(ans)[3] = Rf_pow1p(a, b);
    REAL(ans)[4] = Rf_dpois_raw(a, b, 0);
    REAL(ans)[5] = Rf_dpois_raw(a, b, 1);
    UNPROTECT(1);
    return ans;
}

SEXP capi_tanpi(SEXP x) { return ScalarReal(Rtanpi(asReal(x))); }

SEXP capi_dpsifn(SEXP x, SEXP n, SEXP m) {
    int mm = asInteger(m), nz = -1, ierr = -1;
    if (mm == NA_INTEGER || mm < 1) error("capi_dpsifn: m must be >= 1");
    SEXP ans = PROTECT(allocVector(REALSXP, mm + 2));
    Rf_dpsifn(asReal(x), asInteger(n), 1, mm, REAL(ans), &nz, &ierr);
    REAL(ans)[mm] = nz;
    REAL(ans)[mm + 1] = ierr;
    UNPROTECT(1);
    return ans;
}

// list(R_atof(s), R_strtod(s), what R_strtod left)
SEXP capi_strtod(SEXP s) {
    if (TYPEOF(s) != STRSXP || Rf_length(s) < 1) error("capi_strtod: needs a non-empty character vector");
    const char *c = CHAR(STRING_ELT(s, 0));
    char *end = NULL;
    SEXP ans = PROTECT(allocVector(VECSXP, 3));
    SET_VECTOR_ELT(ans, 0, ScalarReal(R_atof(c)));
    SET_VECTOR_ELT(ans, 1, ScalarReal(R_strtod(c, &end)));
    SET_VECTOR_ELT(ans, 2, mkString(end));
    UNPROTECT(1);
    return ans;
}

SEXP capi_force_and_call(SEXP call, SEXP n, SEXP rho) {
    return R_forceAndCall(call, asInteger(n), rho);
}

SEXP capi_run_finalizer(SEXP w) {
    R_RunWeakRefFinalizer(w);
    return R_NilValue;
}

SEXP capi_weakref(SEXP key, SEXP fin) { return R_MakeWeakRef(key, R_NilValue, fin, FALSE); }

static void c_fin(SEXP key) { Rprintf("C finalizer ran\n"); }

SEXP capi_weakref_c(SEXP key) { return R_MakeWeakRefC(key, R_NilValue, c_fin, FALSE); }

SEXP capi_is_scalar(SEXP x, SEXP type) { return ScalarLogical(IS_SCALAR(x, asInteger(type))); }

// The data symbols packages use (rJava, cpp11, Rcpp, rlang): declared
// the way rJava's init.c declares the C stack words, its own extern.
extern uintptr_t R_CStackLimit;
extern uintptr_t R_CStackStart;
extern int R_CStackDir;

SEXP capi_cstack(void) {
    char here;
    SEXP ans = PROTECT(allocVector(INTSXP, 3));
    INTEGER(ans)[0] = R_CStackLimit == (uintptr_t) -1 ? NA_INTEGER : (int) R_CStackLimit;
    INTEGER(ans)[1] = R_CStackDir;
    intptr_t usage = R_CStackDir * (intptr_t) (R_CStackStart - (uintptr_t) &here);
    INTEGER(ans)[2] = usage > 0 && (R_CStackLimit == (uintptr_t) -1 || usage < (intptr_t) R_CStackLimit);
    UNPROTECT(1);
    return ans;
}

SEXP capi_cstack_set(SEXP lim) {
    uintptr_t old = R_CStackLimit;
    R_CStackLimit = (uintptr_t) asInteger(lim);
    return ScalarInteger((int) old);
}

SEXP capi_ns_registry(void) { return R_NamespaceRegistry; }

static const R_CallMethodDef calls[] = {
    {"capi_width", (DL_FUNC) &capi_width, 0},
    {"capi_setvar", (DL_FUNC) &capi_setvar, 3},
    {"capi_copymatrix", (DL_FUNC) &capi_copymatrix, 3},
    {"capi_math", (DL_FUNC) &capi_math, 2},
    {"capi_tanpi", (DL_FUNC) &capi_tanpi, 1},
    {"capi_dpsifn", (DL_FUNC) &capi_dpsifn, 3},
    {"capi_strtod", (DL_FUNC) &capi_strtod, 1},
    {"capi_force_and_call", (DL_FUNC) &capi_force_and_call, 3},
    {"capi_run_finalizer", (DL_FUNC) &capi_run_finalizer, 1},
    {"capi_weakref", (DL_FUNC) &capi_weakref, 2},
    {"capi_weakref_c", (DL_FUNC) &capi_weakref_c, 1},
    {"capi_is_scalar", (DL_FUNC) &capi_is_scalar, 2},
    {"capi_cstack", (DL_FUNC) &capi_cstack, 0},
    {"capi_cstack_set", (DL_FUNC) &capi_cstack_set, 1},
    {"capi_ns_registry", (DL_FUNC) &capi_ns_registry, 0},
    {NULL, NULL, 0}
};

void R_init_libr_misc(DllInfo *dll) { R_registerRoutines(dll, NULL, calls, NULL, NULL); }
