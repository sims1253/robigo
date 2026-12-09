// R_nrow and R_ncol (R 4.6.0's API for nrow()/ncol() from C, which Rcpp's
// DataFrame uses): data frames by their row names, compact or not, the
// rest by dim() as nrows()/ncols().
// R: main/attrib.c:R_nrow, R_ncol
#include <R.h>
#include <Rinternals.h>

SEXP capi_nrow_ncol(SEXP x) {
    SEXP out = PROTECT(allocVector(REALSXP, 2));
    REAL(out)[0] = (double) R_nrow(x);
    REAL(out)[1] = (double) R_ncol(x);
    UNPROTECT(1);
    return out;
}

SEXP capi_ncol(SEXP x) {
    return ScalarReal((double) R_ncol(x));
}
