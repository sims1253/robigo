#include <R.h>
#include <Rinternals.h>
#include <R_ext/Rdynload.h>

static SEXP twice(SEXP x)
{
    SEXP c = PROTECT(coerceVector(x, REALSXP));
    SEXP r = PROTECT(duplicate(c));
    for (R_xlen_t i = 0; i < XLENGTH(r); i++)
        REAL(r)[i] *= 2;
    UNPROTECT(2);
    return r;
}

/* An error from compiled code: the host's R_tryEval must catch it. */
static SEXP checkpos(SEXP n)
{
    int v = asInteger(n);
    if (v <= 0)
        error("'n' must be positive, not %d", v);
    return ScalarInteger(v);
}

static SEXP globalenv(void)
{
    return R_GlobalEnv;
}

static const R_CallMethodDef calls[] = {
    {"twice", (DL_FUNC) &twice, 1},
    {"checkpos", (DL_FUNC) &checkpos, 1},
    {"globalenv", (DL_FUNC) &globalenv, 0},
    {NULL, NULL, 0}
};

void R_init_embedpkg(DllInfo *dll)
{
    R_registerRoutines(dll, NULL, calls, NULL, NULL);
    R_useDynamicSymbols(dll, FALSE);
}
