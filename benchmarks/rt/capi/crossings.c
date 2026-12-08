/* The C boundary's crossings, as calls-rows.toml's `capi` rows measure
 * them (docs/g3.md §13; docs/ledger/g4/2026-12-08-capi-scalar-alloc.md).
 * The rows' setup compiles this file against the running R's own headers
 * (R.home("include")) and loads it, so robigo-rt and GNU R run the same C.
 *
 * Each routine but the two no-ops makes `k` crossings of one kind in a C
 * loop, so that one row iteration is k operations and the `.Call` around
 * them is a small, equal share on both sides. */
#include <R.h>
#include <Rinternals.h>

static volatile int sink_i;
static volatile double sink_d;
static SEXP volatile sink_x;

SEXP capi_noop3(SEXP a, SEXP b, SEXP c) { return R_NilValue; }

SEXP capi_noop_ext(SEXP args) { return R_NilValue; }

SEXP capi_protect(SEXP k)
{
    int n = INTEGER(k)[0];
    for (int i = 0; i < n; i++) {
        PROTECT(k);
        UNPROTECT(1);
    }
    return R_NilValue;
}

/* allocVector(type, 1) k times; the results are dropped */
SEXP capi_alloc1(SEXP type, SEXP k)
{
    SEXPTYPE t = (SEXPTYPE) INTEGER(type)[0];
    int n = INTEGER(k)[0];
    for (int i = 0; i < n; i++)
        sink_x = Rf_allocVector(t, 1);
    return R_NilValue;
}

SEXP capi_scalar_real(SEXP k)
{
    int n = INTEGER(k)[0];
    for (int i = 0; i < n; i++)
        sink_x = Rf_ScalarReal((double) i);
    return R_NilValue;
}

SEXP capi_scalar_integer(SEXP k)
{
    int n = INTEGER(k)[0];
    for (int i = 0; i < n; i++)
        sink_x = Rf_ScalarInteger(i);
    return R_NilValue;
}

SEXP capi_scalar_logical(SEXP k)
{
    int n = INTEGER(k)[0];
    for (int i = 0; i < n; i++)
        sink_x = Rf_ScalarLogical(i & 1);
    return R_NilValue;
}

SEXP capi_mkstring(SEXP k)
{
    int n = INTEGER(k)[0];
    for (int i = 0; i < n; i++)
        sink_x = Rf_mkString("capi");
    return R_NilValue;
}

SEXP capi_eval(SEXP call, SEXP env, SEXP k)
{
    int n = INTEGER(k)[0];
    for (int i = 0; i < n; i++)
        sink_x = Rf_eval(call, env);
    return R_NilValue;
}

SEXP capi_tryeval(SEXP call, SEXP env, SEXP k)
{
    int n = INTEGER(k)[0], err = 0;
    for (int i = 0; i < n; i++)
        sink_x = R_tryEval(call, env, &err);
    if (err)
        error("capi_tryeval: the benchmarked call failed");
    return R_NilValue;
}

/* INTEGER_ELT(x, i) for i in 0..k-1 (x at least k long) */
SEXP capi_integer_elt(SEXP x, SEXP k)
{
    int n = INTEGER(k)[0], s = 0;
    for (int i = 0; i < n; i++)
        s += INTEGER_ELT(x, i);
    sink_i = s;
    return R_NilValue;
}

/* REAL_ELT(x, i) for i in 0..k-1 (x at least k long) */
SEXP capi_real_elt(SEXP x, SEXP k)
{
    int n = INTEGER(k)[0];
    double s = 0;
    for (int i = 0; i < n; i++)
        s += REAL_ELT(x, i);
    sink_d = s;
    return R_NilValue;
}
