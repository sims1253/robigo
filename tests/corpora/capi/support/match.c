// Matching from C: Rf_match (in the base environment) and Rf_matchE.
// R: main/unique.c:match, matchE, match5
#include <R.h>
#include <Rinternals.h>

// not in GNU R 4.6.2's API headers (Defn.h); utils calls it
SEXP Rf_matchE(SEXP, SEXP, int, SEXP);

// Rf_match(table, x, nomatch).
SEXP capi_match(SEXP table, SEXP x, SEXP nomatch) {
    return Rf_match(table, x, asInteger(nomatch));
}

// Rf_matchE(table, x, nomatch, env).
SEXP capi_matchE(SEXP table, SEXP x, SEXP nomatch, SEXP env) {
    return Rf_matchE(table, x, asInteger(nomatch), env);
}
