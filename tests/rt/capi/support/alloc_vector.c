// allocVector and the scalar constructors from package C (#1191): the
// vector each type and length gets, what a character vector and a list
// start with, the shared logical values, the errors, and many small
// vectors kept alive across collections.
#include <R.h>
#include <Rinternals.h>
#include <string.h>

// allocVector(type, n), its contents set where C would set them: an atomic
// vector's elements to 1..n (raw: their low byte; complex: i + 0i), a
// character vector's and a list's left as allocVector made them
SEXP rt_av_make(SEXP type, SEXP n) {
    SEXPTYPE t = (SEXPTYPE) asInteger(type);
    R_xlen_t len = (R_xlen_t) asReal(n);
    SEXP x = PROTECT(allocVector(t, len));
    for (R_xlen_t i = 0; i < len; i++) {
        switch (t) {
        case LGLSXP: LOGICAL(x)[i] = (int) (i & 1); break;
        case INTSXP: INTEGER(x)[i] = (int) i + 1; break;
        case REALSXP: REAL(x)[i] = (double) i + 1; break;
        case CPLXSXP: COMPLEX(x)[i].r = (double) i + 1; COMPLEX(x)[i].i = 0; break;
        case RAWSXP: RAW(x)[i] = (Rbyte) (i + 1); break;
        default: break;
        }
    }
    UNPROTECT(1);
    return x;
}

// ScalarInteger, ScalarReal and ScalarLogical of each value of v, in a list
SEXP rt_av_scalars(SEXP v) {
    R_xlen_t n = XLENGTH(v);
    SEXP ans = PROTECT(allocVector(VECSXP, 3 * n));
    for (R_xlen_t i = 0; i < n; i++) {
        double d = REAL(v)[i];
        int k = ISNAN(d) ? NA_INTEGER : (int) d;
        SET_VECTOR_ELT(ans, 3 * i, ScalarInteger(k));
        SET_VECTOR_ELT(ans, 3 * i + 1, ScalarReal(d));
        SET_VECTOR_ELT(ans, 3 * i + 2, ScalarLogical(ISNAN(d) ? NA_LOGICAL : (int) d));
    }
    UNPROTECT(1);
    return ans;
}

// whether ScalarLogical gives the same object for the same value
SEXP rt_av_logical_shared(void) {
    SEXP ans = PROTECT(allocVector(LGLSXP, 3));
    LOGICAL(ans)[0] = ScalarLogical(1) == ScalarLogical(2);
    LOGICAL(ans)[1] = ScalarLogical(0) == ScalarLogical(0);
    LOGICAL(ans)[2] = ScalarLogical(NA_LOGICAL) == ScalarLogical(NA_LOGICAL);
    UNPROTECT(1);
    return ans;
}

// k vectors of type t (integer, double, character or list) and length
// i %% 40 (i = 0..k-1), each filled and stored in a list as it is made, so
// that the allocations cross blocks with everything before them alive, and
// a full collection (R_gc) after every 500th, which moves or keeps them in
// every GC mode; then every element checked against what was stored: TRUE,
// or an error naming the first that differs. (k stays small: under
// gctorture each allocation collects and traces all k kept so far.)
SEXP rt_av_many(SEXP type, SEXP count) {
    SEXPTYPE t = (SEXPTYPE) asInteger(type);
    int k = asInteger(count);
    if (t != INTSXP && t != REALSXP && t != STRSXP && t != VECSXP)
        error("rt_av_many: type %d is not one it fills and checks", (int) t);
    SEXP keep = PROTECT(allocVector(VECSXP, k));
    // a list's elements: two shared integers, so the allocations are the
    // vectors' own (under gctorture each one is a collection)
    SEXP parity = PROTECT(allocVector(VECSXP, 2));
    SET_VECTOR_ELT(parity, 0, ScalarInteger(0));
    SET_VECTOR_ELT(parity, 1, ScalarInteger(1));
    for (int i = 0; i < k; i++) {
        int len = i % 40;
        SEXP x = allocVector(t, len);
        SET_VECTOR_ELT(keep, i, x);
        for (int j = 0; j < len; j++) {
            if (t == INTSXP)
                INTEGER(x)[j] = j;
            else if (t == REALSXP)
                REAL(x)[j] = j;
            else if (t == STRSXP)
                SET_STRING_ELT(x, j, mkChar(j % 2 ? "b" : "a"));
            else if (t == VECSXP)
                SET_VECTOR_ELT(x, j, VECTOR_ELT(parity, j % 2));
        }
        if (i % 500 == 499)
            R_gc();
    }
    for (int i = 0; i < k; i++) {
        SEXP x = VECTOR_ELT(keep, i);
        int len = i % 40;
        if (XLENGTH(x) != len || TYPEOF(x) != (int) t)
            error("vector %d: length %d, type %d", i, (int) XLENGTH(x), TYPEOF(x));
        for (int j = 0; j < len; j++) {
            int ok;
            if (t == INTSXP)
                ok = INTEGER(x)[j] == j;
            else if (t == REALSXP)
                ok = REAL(x)[j] == j;
            else if (t == STRSXP)
                ok = strcmp(CHAR(STRING_ELT(x, j)), j % 2 ? "b" : "a") == 0;
            else
                ok = VECTOR_ELT(x, j) == VECTOR_ELT(parity, j % 2);
            if (!ok)
                error("vector %d: element %d is not the one stored", i, j);
        }
    }
    UNPROTECT(2);
    return ScalarLogical(1);
}
