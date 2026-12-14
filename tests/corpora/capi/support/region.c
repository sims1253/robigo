// altrep.c's typed accessors for C code (wk, readxl, vroom, checkmate):
// REAL/LOGICAL/RAW/COMPLEX_GET_REGION, the *_IS_SORTED and *_NO_NA hints,
// R_altrep_class_name/package and DATAPTR_RW, over plain vectors, base's
// compact sequences and a package's ALTREP classes.
//
// elt_vec: a vector of any atomic type whose data1 is a plain vector of that
// type and whose only methods are Length and Elt, so GET_REGION copies
// through Elt (the default Get_region) and the hints are the defaults.
// dp_int: an integer vector with Length and Dataptr only, whose Dataptr
// refuses a read-only request: GNU R's default Elt (`INTEGER(x)[i]`) asks
// for the writable pointer.
// hinted: a double vector with its own Get_region (a reversed copy, so a
// read through it is told from one through Elt), Is_sorted and No_NA.
#include <R.h>
#include <Rinternals.h>
#include <R_ext/Altrep.h>
#include <R_ext/Rdynload.h>

static R_altrep_class_t elt_int, elt_real, elt_lgl, elt_raw, elt_cplx, elt_str, dp_int, hinted;

static R_xlen_t ev_Length(SEXP x) { return XLENGTH(R_altrep_data1(x)); }
static int ei_Elt(SEXP x, R_xlen_t i) { return INTEGER(R_altrep_data1(x))[i]; }
static double er_Elt(SEXP x, R_xlen_t i) { return REAL(R_altrep_data1(x))[i]; }
static int el_Elt(SEXP x, R_xlen_t i) { return LOGICAL(R_altrep_data1(x))[i]; }
static Rbyte eb_Elt(SEXP x, R_xlen_t i) { return RAW(R_altrep_data1(x))[i]; }
static Rcomplex ec_Elt(SEXP x, R_xlen_t i) { return COMPLEX(R_altrep_data1(x))[i]; }
static SEXP es_Elt(SEXP x, R_xlen_t i) { return STRING_ELT(R_altrep_data1(x), i); }
static void *ev_Dataptr(SEXP x, Rboolean writeable) { return DATAPTR_RW(R_altrep_data1(x)); }
static void *dp_Dataptr(SEXP x, Rboolean writeable) {
    if (!writeable) error("dp_int: a read-only Dataptr request");
    return DATAPTR_RW(R_altrep_data1(x));
}

static R_xlen_t h_Get_region(SEXP x, R_xlen_t i, R_xlen_t n, double *buf) {
    SEXP d = R_altrep_data1(x);
    R_xlen_t size = XLENGTH(d);
    if (i < 0 || i >= size)
        return 0;
    R_xlen_t ncopy = size - i > n ? n : size - i;
    for (R_xlen_t k = 0; k < ncopy; k++)
        buf[k] = -REAL(d)[k + i];
    return ncopy;
}
static int h_Is_sorted(SEXP x) { return SORTED_INCR; }
static int h_No_NA(SEXP x) { return 1; }
static int s_Is_sorted(SEXP x) { return SORTED_DECR; }

// region(x, i, n): list(count, the elements copied), the buffer n long
// and filled with a marker first, so a copy past ncopy shows
SEXP capi_region(SEXP x, SEXP si, SEXP sn) {
    R_xlen_t i = (R_xlen_t) asReal(si), n = (R_xlen_t) asReal(sn), got = 0;
    SEXP buf = PROTECT(allocVector(TYPEOF(x), n));
    switch (TYPEOF(x)) {
    case INTSXP:
        for (R_xlen_t k = 0; k < n; k++) INTEGER(buf)[k] = -99;
        got = INTEGER_GET_REGION(x, i, n, INTEGER(buf));
        break;
    case REALSXP:
        for (R_xlen_t k = 0; k < n; k++) REAL(buf)[k] = -99;
        got = REAL_GET_REGION(x, i, n, REAL(buf));
        break;
    case LGLSXP:
        for (R_xlen_t k = 0; k < n; k++) LOGICAL(buf)[k] = -99;
        got = LOGICAL_GET_REGION(x, i, n, LOGICAL(buf));
        break;
    case RAWSXP:
        for (R_xlen_t k = 0; k < n; k++) RAW(buf)[k] = 0x99;
        got = RAW_GET_REGION(x, i, n, RAW(buf));
        break;
    case CPLXSXP:
        for (R_xlen_t k = 0; k < n; k++) { COMPLEX(buf)[k].r = -99; COMPLEX(buf)[k].i = -99; }
        got = COMPLEX_GET_REGION(x, i, n, COMPLEX(buf));
        break;
    default:
        error("no region of a %s", type2char(TYPEOF(x)));
    }
    SEXP ans = PROTECT(allocVector(VECSXP, 2));
    SET_VECTOR_ELT(ans, 0, ScalarReal((double) got));
    SET_VECTOR_ELT(ans, 1, buf);
    UNPROTECT(2);
    return ans;
}

// hints(x): c(is_sorted, no_na) for its type (LOGICAL has no IS_SORTED
// for packages: NA there)
SEXP capi_hints(SEXP x) {
    SEXP ans = PROTECT(allocVector(INTSXP, 2));
    switch (TYPEOF(x)) {
    case INTSXP: INTEGER(ans)[0] = INTEGER_IS_SORTED(x); INTEGER(ans)[1] = INTEGER_NO_NA(x); break;
    case REALSXP: INTEGER(ans)[0] = REAL_IS_SORTED(x); INTEGER(ans)[1] = REAL_NO_NA(x); break;
    case LGLSXP: INTEGER(ans)[0] = NA_INTEGER; INTEGER(ans)[1] = LOGICAL_NO_NA(x); break;
    case STRSXP: INTEGER(ans)[0] = STRING_IS_SORTED(x); INTEGER(ans)[1] = STRING_NO_NA(x); break;
    default: error("no hints of a %s", type2char(TYPEOF(x)));
    }
    UNPROTECT(1);
    return ans;
}

SEXP capi_class(SEXP x) {
    SEXP ans = PROTECT(allocVector(VECSXP, 2));
    SET_VECTOR_ELT(ans, 0, R_altrep_class_name(x));
    SET_VECTOR_ELT(ans, 1, R_altrep_class_package(x));
    UNPROTECT(1);
    return ans;
}

// a copy of x with its first element set through DATAPTR_RW
SEXP capi_dataptr_rw(SEXP x) {
    SEXP y = PROTECT(duplicate(x));
    switch (TYPEOF(y)) {
    case INTSXP: ((int *) DATAPTR_RW(y))[0] = 42; break;
    case REALSXP: ((double *) DATAPTR_RW(y))[0] = 42; break;
    default: error("no DATAPTR_RW case for a %s", type2char(TYPEOF(y)));
    }
    UNPROTECT(1);
    return y;
}

SEXP capi_elt_vec(SEXP data) {
    R_altrep_class_t c;
    switch (TYPEOF(data)) {
    case INTSXP: c = elt_int; break;
    case REALSXP: c = elt_real; break;
    case LGLSXP: c = elt_lgl; break;
    case RAWSXP: c = elt_raw; break;
    case CPLXSXP: c = elt_cplx; break;
    case STRSXP: c = elt_str; break;
    default: error("no elt_vec of a %s", type2char(TYPEOF(data)));
    }
    return R_new_altrep(c, data, R_NilValue);
}

SEXP capi_hinted(SEXP data) { return R_new_altrep(hinted, data, R_NilValue); }
SEXP capi_dp_int(SEXP data) { return R_new_altrep(dp_int, data, R_NilValue); }

static const R_CallMethodDef calls[] = {
    {"capi_region", (DL_FUNC) &capi_region, 3},
    {"capi_hints", (DL_FUNC) &capi_hints, 1},
    {"capi_class", (DL_FUNC) &capi_class, 1},
    {"capi_dataptr_rw", (DL_FUNC) &capi_dataptr_rw, 1},
    {"capi_elt_vec", (DL_FUNC) &capi_elt_vec, 1},
    {"capi_hinted", (DL_FUNC) &capi_hinted, 1},
    {"capi_dp_int", (DL_FUNC) &capi_dp_int, 1},
    {NULL, NULL, 0}
};

void R_init_region(DllInfo *dll) {
    R_registerRoutines(dll, NULL, calls, NULL, NULL);
    elt_int = R_make_altinteger_class("elt_int", "region", dll);
    R_set_altrep_Length_method(elt_int, ev_Length);
    R_set_altvec_Dataptr_method(elt_int, ev_Dataptr);
    R_set_altinteger_Elt_method(elt_int, ei_Elt);
    elt_real = R_make_altreal_class("elt_real", "region", dll);
    R_set_altrep_Length_method(elt_real, ev_Length);
    R_set_altvec_Dataptr_method(elt_real, ev_Dataptr);
    R_set_altreal_Elt_method(elt_real, er_Elt);
    elt_lgl = R_make_altlogical_class("elt_lgl", "region", dll);
    R_set_altrep_Length_method(elt_lgl, ev_Length);
    R_set_altvec_Dataptr_method(elt_lgl, ev_Dataptr);
    R_set_altlogical_Elt_method(elt_lgl, el_Elt);
    elt_raw = R_make_altraw_class("elt_raw", "region", dll);
    R_set_altrep_Length_method(elt_raw, ev_Length);
    R_set_altvec_Dataptr_method(elt_raw, ev_Dataptr);
    R_set_altraw_Elt_method(elt_raw, eb_Elt);
    elt_cplx = R_make_altcomplex_class("elt_cplx", "region", dll);
    R_set_altrep_Length_method(elt_cplx, ev_Length);
    R_set_altvec_Dataptr_method(elt_cplx, ev_Dataptr);
    R_set_altcomplex_Elt_method(elt_cplx, ec_Elt);
    elt_str = R_make_altstring_class("elt_str", "region", dll);
    R_set_altrep_Length_method(elt_str, ev_Length);
    R_set_altvec_Dataptr_method(elt_str, ev_Dataptr);
    R_set_altstring_Elt_method(elt_str, es_Elt);
    R_set_altstring_Is_sorted_method(elt_str, s_Is_sorted);
    dp_int = R_make_altinteger_class("dp_int", "region", dll);
    R_set_altrep_Length_method(dp_int, ev_Length);
    R_set_altvec_Dataptr_method(dp_int, dp_Dataptr);
    hinted = R_make_altreal_class("hinted", "region", dll);
    R_set_altrep_Length_method(hinted, ev_Length);
    R_set_altvec_Dataptr_method(hinted, ev_Dataptr);
    R_set_altreal_Elt_method(hinted, er_Elt);
    R_set_altreal_Get_region_method(hinted, h_Get_region);
    R_set_altreal_Is_sorted_method(hinted, h_Is_sorted);
    R_set_altreal_No_NA_method(hinted, h_No_NA);
}
