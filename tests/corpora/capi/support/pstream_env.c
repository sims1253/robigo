#include <R.h>
#include <Rinternals.h>

/* the C API nanonext and mori use besides the stream API */

SEXP pe_frame(SEXP env)
{
    /* nanonext walks FRAME(env) as CAR(env) */
    int n = 0;
    for (SEXP f = CAR(env); f != R_NilValue; f = CDR(f))
        n++;
    return ScalarInteger(n);
}

SEXP pe_set_enclos(SEXP env, SEXP enclos)
{
    SETCDR(env, enclos);
    return CDR(env);
}

SEXP pe_try(SEXP expr, SEXP rho)
{
    int err = 0;
    SEXP v = R_tryEvalSilent(expr, rho, &err);
    Rprintf("error: %d\n", err);
    return err ? R_NilValue : v;
}

SEXP pe_attributes(SEXP x)
{
    return R_getAttributes(x);
}
